use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::client;
use russh::keys::PublicKeyOrCertificate;

pub mod agent;
pub mod auth;
mod channel;
pub mod exec;
pub mod shell;
mod terminal;

struct Client {
    agent: Arc<OnceLock<Arc<agent::AgentForwarder>>>,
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
        if let Some(agent) = self.agent.get().cloned() {
            tokio::spawn(async move {
                let _ = agent.serve_channel(channel).await;
            });
        }
        Ok(())
    }
}

/// A connected SSH client that has not authenticated yet.
pub struct Connection {
    handle: client::Handle<Client>,
    host: String,
    port: u16,
    agent_forwarder: Arc<OnceLock<Arc<agent::AgentForwarder>>>,
}

impl Connection {
    /// Establish the TCP connection and complete the SSH handshake.
    pub async fn connect(host: &str, port: u16) -> Result<Self> {
        let config = Arc::new(client::Config::default());
        let agent_forwarder = Arc::new(OnceLock::new());
        let client = Client {
            agent: agent_forwarder.clone(),
        };
        let handle = client::connect(config, (host, port), client)
            .await
            .with_context(|| format!("failed to connect to {host}:{port}"))?;

        Ok(Self {
            handle,
            host: host.to_owned(),
            port,
            agent_forwarder,
        })
    }

    pub(crate) fn set_agent_forwarder(&self, forwarder: agent::AgentForwarder) {
        let _ = self.agent_forwarder.set(Arc::new(forwarder));
    }

    /// Keep the connection open without opening any channels until Ctrl-C or
    /// the server closes it.
    pub async fn hold(&self, user: &str) -> Result<()> {
        eprintln!(
            "connected to {user}@{}:{} (press Ctrl-C to exit)",
            self.host, self.port
        );

        loop {
            tokio::select! {
                result = tokio::signal::ctrl_c() => {
                    result.context("failed to listen for Ctrl-C")?;
                    break;
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if self.handle.is_closed() {
                        bail!("connection closed by {}:{}", self.host, self.port);
                    }
                }
            }
        }

        Ok(())
    }

    pub async fn disconnect(&self) {
        self.handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await
            .ok();
    }
}
