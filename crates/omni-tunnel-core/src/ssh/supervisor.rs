use std::sync::Arc;

use russh::client::{ChannelOpenHandle, Msg};
use russh::{Channel, ChannelOpenFailure};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinSet};
use tracing::Instrument;

use super::agent::AgentForwarder;
use crate::proxy::{self, web};
use crate::spec::{
    ForwardSpec, ProxyForwardSpec, WebForwardSpec, find_remote_proxy, find_remote_target,
    find_remote_web,
};

pub(crate) enum ConnectionEvent {
    SetAgentForwarder {
        forwarder: Arc<AgentForwarder>,
        done: oneshot::Sender<()>,
    },
    AddRemoteForward {
        rule: ForwardSpec,
        done: oneshot::Sender<()>,
    },
    AddRemoteProxy {
        proxy: ProxyForwardSpec,
        done: oneshot::Sender<()>,
    },
    AddRemoteWeb {
        spec: WebForwardSpec,
        done: oneshot::Sender<()>,
    },
    AgentForwardChannel {
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
    },
    ForwardedTcpipChannel {
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        connected_address: String,
        connected_port: u32,
    },
    Shutdown {
        done: oneshot::Sender<()>,
    },
}

pub(crate) struct SupervisorGuard {
    abort: AbortHandle,
}

impl Drop for SupervisorGuard {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

pub(crate) fn spawn_supervisor(receiver: mpsc::Receiver<ConnectionEvent>) -> Arc<SupervisorGuard> {
    let parent = tracing::Span::current();
    let task = tokio::spawn(ConnectionSupervisor::new(receiver).run().instrument(parent));
    Arc::new(SupervisorGuard {
        abort: task.abort_handle(),
    })
}

struct ConnectionSupervisor {
    events: mpsc::Receiver<ConnectionEvent>,
    agent_forwarder: Option<Arc<AgentForwarder>>,
    remote_forwards: Vec<ForwardSpec>,
    remote_proxies: Vec<ProxyForwardSpec>,
    remote_web: Vec<WebForwardSpec>,
    tasks: JoinSet<()>,
}

impl ConnectionSupervisor {
    fn new(events: mpsc::Receiver<ConnectionEvent>) -> Self {
        Self {
            events,
            agent_forwarder: None,
            remote_forwards: Vec::new(),
            remote_proxies: Vec::new(),
            remote_web: Vec::new(),
            tasks: JoinSet::new(),
        }
    }

    #[tracing::instrument(skip_all, name = "connection_supervisor", level = "debug")]
    async fn run(mut self) {
        let mut shutdown_done = None;
        loop {
            tokio::select! {
                event = self.events.recv() => match event {
                    Some(ConnectionEvent::Shutdown { done }) => {
                        tracing::debug!("connection supervisor shutting down");
                        shutdown_done = Some(done);
                        break;
                    }
                    Some(event) => self.handle_event(event).await,
                    None => break,
                },
                Some(result) = self.tasks.join_next(), if !self.tasks.is_empty() => {
                    if let Err(err) = result
                        && !err.is_cancelled()
                    {
                        tracing::warn!(error = %err, "connection channel task failed");
                    }
                }
            }
        }

        self.tasks.abort_all();
        while let Some(result) = self.tasks.join_next().await {
            if let Err(err) = result
                && !err.is_cancelled()
            {
                tracing::warn!(error = %err, "connection channel task failed while stopping");
            }
        }
        if let Some(done) = shutdown_done {
            let _ = done.send(());
        }
    }

    async fn handle_event(&mut self, event: ConnectionEvent) {
        match event {
            ConnectionEvent::SetAgentForwarder { forwarder, done } => {
                if self.agent_forwarder.is_none() {
                    self.agent_forwarder = Some(forwarder);
                }
                let _ = done.send(());
            }
            ConnectionEvent::AddRemoteForward { rule, done } => {
                self.remote_forwards.push(rule);
                let _ = done.send(());
            }
            ConnectionEvent::AddRemoteProxy { proxy, done } => {
                self.remote_proxies.push(proxy);
                let _ = done.send(());
            }
            ConnectionEvent::AddRemoteWeb { spec, done } => {
                self.remote_web.push(spec);
                let _ = done.send(());
            }
            ConnectionEvent::AgentForwardChannel { channel, reply } => {
                let agent = self.agent_forwarder.clone();
                let span = tracing::debug_span!("agent_forward_channel");
                self.tasks.spawn(
                    async move {
                        reply.accept().await;
                        tracing::debug!(
                            has_forwarder = agent.is_some(),
                            "accepted agent forwarding channel"
                        );
                        match agent {
                            Some(agent) => {
                                if let Err(err) = agent.serve_channel(channel).await {
                                    tracing::warn!(
                                        error = %err,
                                        "agent forwarding channel failed"
                                    );
                                }
                            }
                            None => {
                                tracing::debug!(
                                    "agent forwarding channel opened without a forwarder"
                                );
                            }
                        }
                    }
                    .instrument(span),
                );
            }
            ConnectionEvent::ForwardedTcpipChannel {
                channel,
                reply,
                connected_address,
                connected_port,
            } => {
                self.handle_forwarded_tcpip(channel, reply, &connected_address, connected_port);
            }
            ConnectionEvent::Shutdown { .. } => {}
        }
    }

    fn handle_forwarded_tcpip(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        connected_address: &str,
        connected_port: u32,
    ) {
        if let Some((host, port)) =
            find_remote_target(&self.remote_forwards, connected_address, connected_port)
        {
            let span = tracing::debug_span!("forwarded_tcpip", host = %host, port = port);
            self.tasks.spawn(
                async move {
                    match crate::net::connect_tcp(&host, port).await {
                        Ok(mut stream) => {
                            reply.accept().await;
                            let mut channel_stream = channel.into_stream();
                            match tokio::io::copy_bidirectional(&mut stream, &mut channel_stream)
                                .await
                            {
                                Ok((sent, received)) => tracing::debug!(
                                    sent_bytes = sent,
                                    received_bytes = received,
                                    "forwarded tcpip connection finished"
                                ),
                                Err(err) => tracing::debug!(
                                    error = %err,
                                    "forwarded tcpip connection failed during relay"
                                ),
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "remote forwarded target connection failed"
                            );
                            reply.reject(ChannelOpenFailure::ConnectFailed).await;
                        }
                    }
                }
                .instrument(span),
            );
            return;
        }

        if let Some(proxy) =
            find_remote_proxy(&self.remote_proxies, connected_address, connected_port)
        {
            let span = tracing::debug_span!("remote_proxy_channel", protocol = %proxy.protocol);
            self.tasks.spawn(
                async move {
                    reply.accept().await;
                    let stream = channel.into_stream();
                    if let Err(err) = proxy::serve_reverse(stream, proxy.protocol).await {
                        tracing::warn!(
                            protocol = %proxy.protocol,
                            error = %err,
                            "remote proxy connection failed"
                        );
                    }
                }
                .instrument(span),
            );
            return;
        }

        if let Some(web) = find_remote_web(&self.remote_web, connected_address, connected_port) {
            let span = tracing::debug_span!("remote_web_channel", port = web.bind_port);
            self.tasks.spawn(
                async move {
                    reply.accept().await;
                    let stream = channel.into_stream();
                    if let Err(err) = web::serve_reverse(stream, web.bind_port).await {
                        tracing::warn!(
                            port = web.bind_port,
                            error = %err,
                            "remote web connection failed"
                        );
                    }
                }
                .instrument(span),
            );
            return;
        }

        let span = tracing::debug_span!(
            "remote_channel_rejected",
            address = %connected_address,
            port = connected_port
        );
        self.tasks.spawn(
            async move {
                tracing::debug!("rejecting forwarded channel without a matching rule");
                reply.reject(ChannelOpenFailure::ConnectFailed).await;
            }
            .instrument(span),
        );
    }
}
