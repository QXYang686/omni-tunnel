use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tracing::Instrument;

use crate::spec::{ForwardSpec, ProxyForwardSpec, WebForwardSpec};

pub mod agent;
pub mod auth;
pub mod jump;
pub mod supervisor;

use supervisor::ConnectionEvent;

struct Client {
    events: mpsc::Sender<ConnectionEvent>,
}

impl Client {
    async fn send_event(&self, event: ConnectionEvent) {
        if let Err(err) = self.events.send(event).await {
            tracing::debug!("connection supervisor is no longer accepting events");
            match err.0 {
                ConnectionEvent::AgentForwardChannel { reply, .. }
                | ConnectionEvent::ForwardedTcpipChannel { reply, .. } => {
                    reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                }
                _ => {}
            }
        }
    }
}

impl client::Handler for Client {
    type Error = russh::Error;

    // Host key verification is intentionally out of scope for this version.
    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        self.send_event(ConnectionEvent::AgentForwardChannel { channel, reply })
            .await;
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        self.send_event(ConnectionEvent::ForwardedTcpipChannel {
            channel,
            reply,
            connected_address: connected_address.to_owned(),
            connected_port,
        })
        .await;
        Ok(())
    }
}

#[derive(Clone)]
/// A connected SSH client that has not authenticated yet.
pub struct Connection {
    handle: Arc<AsyncMutex<client::Handle<Client>>>,
    events: mpsc::Sender<ConnectionEvent>,
    _supervisor: Arc<supervisor::SupervisorGuard>,
    host: String,
    port: u16,
    jumps: Vec<Connection>,
    span: tracing::Span,
}

impl Connection {
    /// Establish the TCP connection and complete the SSH handshake.
    pub async fn connect(host: &str, port: u16) -> Result<Self> {
        let connection_span = tracing::debug_span!(
            "connection",
            host = %host,
            port = port,
            user = tracing::field::Empty
        );
        let span = connection_span.clone();
        async move {
            let config = Arc::new(client::Config::default());
            let (events, receiver) = mpsc::channel(64);
            let client = Client {
                events: events.clone(),
            };
            let handle = client::connect(config, (host, port), client)
                .await
                .with_context(|| format!("failed to connect to {host}:{port}"))?;
            let supervisor = supervisor::spawn_supervisor(receiver);

            Ok(Self {
                handle: Arc::new(AsyncMutex::new(handle)),
                events,
                _supervisor: supervisor,
                host: host.to_owned(),
                port,
                jumps: Vec::new(),
                span,
            })
        }
        .instrument(connection_span)
        .await
    }

    pub(crate) async fn connect_stream<S>(stream: S, host: &str, port: u16) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let connection_span = tracing::debug_span!(
            "connection",
            host = %host,
            port = port,
            user = tracing::field::Empty,
            via = "jump"
        );
        let span = connection_span.clone();
        async move {
            let config = Arc::new(client::Config::default());
            let (events, receiver) = mpsc::channel(64);
            let client = Client {
                events: events.clone(),
            };
            let handle = client::connect_stream(config, stream, client)
                .await
                .with_context(|| format!("failed to connect to {host}:{port} through jump host"))?;
            let supervisor = supervisor::spawn_supervisor(receiver);

            Ok(Self {
                handle: Arc::new(AsyncMutex::new(handle)),
                events,
                _supervisor: supervisor,
                host: host.to_owned(),
                port,
                jumps: Vec::new(),
                span,
            })
        }
        .instrument(connection_span)
        .await
    }

    pub(crate) async fn open_direct_tcpip_stream(
        &self,
        host: &str,
        port: u16,
    ) -> Result<russh::ChannelStream<russh::client::Msg>> {
        let channel = self
            .open_direct_tcpip_channel(host, port, "127.0.0.1", 0)
            .await?;
        Ok(channel.into_stream())
    }

    pub(crate) fn set_jumps(&mut self, jumps: Vec<Connection>) {
        self.jumps = jumps;
    }

    async fn request(
        &self,
        make_event: impl FnOnce(oneshot::Sender<()>) -> ConnectionEvent,
    ) -> Result<()> {
        let (done, wait) = oneshot::channel();
        self.events
            .send(make_event(done))
            .await
            .context("connection supervisor is no longer running")?;
        wait.await
            .context("connection supervisor stopped before acknowledging request")?;
        Ok(())
    }

    async fn shutdown_supervisor(&self) {
        let (done, wait) = oneshot::channel();
        if self
            .events
            .send(ConnectionEvent::Shutdown { done })
            .await
            .is_ok()
        {
            let _ = wait.await;
        }
    }

    pub(crate) async fn set_agent_forwarder(&self, forwarder: agent::AgentForwarder) -> Result<()> {
        self.request(|done| ConnectionEvent::SetAgentForwarder {
            forwarder: Arc::new(forwarder),
            done,
        })
        .await
    }

    pub fn endpoint(&self) -> (&str, u16) {
        (&self.host, self.port)
    }

    /// Span covering this connection's lifetime and its child tasks.
    pub(crate) fn span(&self) -> tracing::Span {
        self.span.clone()
    }

    pub(crate) async fn add_remote_forward(&self, rule: ForwardSpec) -> Result<()> {
        self.request(|done| ConnectionEvent::AddRemoteForward { rule, done })
            .await
    }

    pub(crate) async fn add_remote_proxy(&self, proxy: ProxyForwardSpec) -> Result<()> {
        self.request(|done| ConnectionEvent::AddRemoteProxy { proxy, done })
            .await
    }

    pub(crate) async fn add_remote_web(&self, spec: WebForwardSpec) -> Result<()> {
        self.request(|done| ConnectionEvent::AddRemoteWeb { spec, done })
            .await
    }

    #[tracing::instrument(skip(self), level = "debug")]
    pub(crate) async fn open_session_channel(&self) -> Result<russh::Channel<russh::client::Msg>> {
        let handle = self.handle.lock().await;
        handle
            .channel_open_session()
            .await
            .context("failed to open session channel")
    }

    #[tracing::instrument(
        skip(self),
        fields(
            host = %host,
            port = port,
            originator_address = %originator_address,
            originator_port = originator_port
        ),
        level = "debug"
    )]
    pub(crate) async fn open_direct_tcpip_channel(
        &self,
        host: &str,
        port: u16,
        originator_address: &str,
        originator_port: u16,
    ) -> Result<russh::Channel<russh::client::Msg>> {
        let handle = self.handle.lock().await;
        handle
            .channel_open_direct_tcpip(
                host.to_owned(),
                u32::from(port),
                originator_address.to_owned(),
                u32::from(originator_port),
            )
            .await
            .with_context(|| format!("failed to open direct-tcpip channel to {host}:{port}"))
    }

    #[tracing::instrument(skip(self), fields(address = %address, port = port), level = "debug")]
    pub(crate) async fn tcpip_forward(&self, address: &str, port: u16) -> Result<u32> {
        let handle = self.handle.lock().await;
        handle
            .tcpip_forward(address.to_owned(), u32::from(port))
            .await
            .with_context(|| format!("failed to request remote forward {address}:{port}"))
    }

    #[tracing::instrument(skip(self), fields(host = %self.host, port = self.port), level = "debug")]
    pub(crate) async fn wait_closed(&self) -> Result<()> {
        loop {
            if self.handle.lock().await.is_closed() {
                tracing::debug!("SSH connection closed");
                self.shutdown_supervisor().await;
                bail!("connection closed by {}:{}", self.host, self.port);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    pub(crate) async fn is_closed(&self) -> bool {
        self.handle.lock().await.is_closed()
    }

    async fn disconnect_handle(&self) {
        let handle = self.handle.lock().await;
        handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await
            .ok();
    }

    #[tracing::instrument(skip(self), fields(host = %self.host, port = self.port), level = "debug")]
    pub async fn disconnect(&self) {
        self.shutdown_supervisor().await;
        self.disconnect_handle().await;
        for jump in &self.jumps {
            jump.shutdown_supervisor().await;
            jump.disconnect_handle().await;
        }
    }
}
