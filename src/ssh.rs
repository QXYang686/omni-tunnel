use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex as AsyncMutex;

use crate::helper::RemoteHelper;
use crate::spec::{
    ForwardSpec, ProxyForwardSpec, WebForwardSpec, find_remote_proxy, find_remote_target,
    find_remote_web,
};

pub mod agent;
pub mod auth;
pub mod jump;

struct Client {
    state: Arc<ClientState>,
}

struct ClientState {
    agent_forwarder: OnceLock<Arc<agent::AgentForwarder>>,
    remote_forwards: StdMutex<Vec<ForwardSpec>>,
    remote_proxies: StdMutex<Vec<ProxyForwardSpec>>,
    remote_web: StdMutex<Vec<WebForwardSpec>>,
    remote_helper: StdMutex<Option<RemoteHelper>>,
}

fn new_client_state() -> Arc<ClientState> {
    Arc::new(ClientState {
        agent_forwarder: OnceLock::new(),
        remote_forwards: StdMutex::new(Vec::new()),
        remote_proxies: StdMutex::new(Vec::new()),
        remote_web: StdMutex::new(Vec::new()),
        remote_helper: StdMutex::new(None),
    })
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
        reply.accept().await;
        if let Some(agent) = self.state.agent_forwarder.get().cloned() {
            tokio::spawn(async move {
                let _ = agent.serve_channel(channel).await;
            });
        }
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
        let target = self
            .state
            .remote_forwards
            .lock()
            .ok()
            .and_then(|rules| find_remote_target(&rules, connected_address, connected_port));

        if let Some((host, port)) = target {
            tokio::spawn(async move {
                match tokio::net::TcpStream::connect((host.as_str(), port)).await {
                    Ok(mut stream) => {
                        reply.accept().await;
                        let mut channel_stream = channel.into_stream();
                        let _ =
                            tokio::io::copy_bidirectional(&mut stream, &mut channel_stream).await;
                    }
                    Err(err) => {
                        tracing::warn!(
                            host = %host,
                            port,
                            error = %err,
                            "remote forwarded target connection failed"
                        );
                        reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                    }
                }
            });
            return Ok(());
        }

        let proxy = self
            .state
            .remote_proxies
            .lock()
            .ok()
            .and_then(|rules| find_remote_proxy(&rules, connected_address, connected_port));

        if let Some(proxy) = proxy {
            tokio::spawn(async move {
                reply.accept().await;
                let stream = channel.into_stream();
                if let Err(err) = crate::proxy::serve_reverse(stream, proxy.protocol).await {
                    tracing::warn!(
                        protocol = %proxy.protocol,
                        error = %err,
                        "remote proxy connection failed"
                    );
                }
            });
            return Ok(());
        }

        let web = self
            .state
            .remote_web
            .lock()
            .ok()
            .and_then(|rules| find_remote_web(&rules, connected_address, connected_port));

        let Some(web) = web else {
            reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
            return Ok(());
        };

        tokio::spawn(async move {
            reply.accept().await;
            let stream = channel.into_stream();
            if let Err(err) = crate::web::serve_reverse(stream, web.bind_port).await {
                tracing::warn!(
                    port = web.bind_port,
                    error = %err,
                    "remote web connection failed"
                );
            }
        });

        Ok(())
    }
}

#[derive(Clone)]
/// A connected SSH client that has not authenticated yet.
pub struct Connection {
    handle: Arc<AsyncMutex<client::Handle<Client>>>,
    host: String,
    port: u16,
    state: Arc<ClientState>,
    jumps: Vec<Connection>,
}

impl Connection {
    /// Establish the TCP connection and complete the SSH handshake.
    #[tracing::instrument(skip_all, fields(host = %host, port = port), level = "debug")]
    pub async fn connect(host: &str, port: u16) -> Result<Self> {
        let config = Arc::new(client::Config::default());
        let state = new_client_state();
        let client = Client {
            state: state.clone(),
        };
        let handle = client::connect(config, (host, port), client)
            .await
            .with_context(|| format!("failed to connect to {host}:{port}"))?;

        Ok(Self {
            handle: Arc::new(AsyncMutex::new(handle)),
            host: host.to_owned(),
            port,
            state,
            jumps: Vec::new(),
        })
    }

    #[tracing::instrument(skip_all, fields(host = %host, port = port), level = "debug")]
    pub(crate) async fn connect_stream<S>(stream: S, host: &str, port: u16) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let config = Arc::new(client::Config::default());
        let state = new_client_state();
        let client = Client {
            state: state.clone(),
        };
        let handle = client::connect_stream(config, stream, client)
            .await
            .with_context(|| format!("failed to connect to {host}:{port} through jump host"))?;

        Ok(Self {
            handle: Arc::new(AsyncMutex::new(handle)),
            host: host.to_owned(),
            port,
            state,
            jumps: Vec::new(),
        })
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

    pub(crate) fn set_agent_forwarder(&self, forwarder: agent::AgentForwarder) {
        let _ = self.state.agent_forwarder.set(Arc::new(forwarder));
    }

    pub(crate) fn endpoint(&self) -> (&str, u16) {
        (&self.host, self.port)
    }

    pub(crate) fn add_remote_forward(&self, rule: ForwardSpec) {
        if let Ok(mut rules) = self.state.remote_forwards.lock() {
            rules.push(rule);
        }
    }

    pub(crate) fn add_remote_proxy(&self, proxy: ProxyForwardSpec) {
        if let Ok(mut proxies) = self.state.remote_proxies.lock() {
            proxies.push(proxy);
        }
    }

    pub(crate) fn add_remote_web(&self, web: WebForwardSpec) {
        if let Ok(mut rules) = self.state.remote_web.lock() {
            rules.push(web);
        }
    }

    pub(crate) fn set_remote_helper(&self, helper: RemoteHelper) {
        if let Ok(mut slot) = self.state.remote_helper.lock() {
            *slot = Some(helper);
        }
    }

    pub(crate) fn remote_helper(&self) -> Option<RemoteHelper> {
        self.state
            .remote_helper
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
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
                bail!("connection closed by {}:{}", self.host, self.port);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    #[tracing::instrument(skip(self), fields(host = %self.host, port = self.port), level = "debug")]
    pub async fn disconnect(&self) {
        let handle = self.handle.lock().await;
        handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await
            .ok();
        drop(handle);
        for jump in &self.jumps {
            let handle = jump.handle.lock().await;
            handle
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await
                .ok();
        }
    }
}
