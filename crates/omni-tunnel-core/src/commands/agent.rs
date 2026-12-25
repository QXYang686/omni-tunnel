use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use russh::ChannelMsg;
use tokio::io::{AsyncWrite, AsyncWriteExt};

use crate::helper;
use crate::runtime::CancellationToken;
use crate::ssh::Connection;
use crate::ssh::agent::{AgentForwarder, LocalAgentConfig};

/// Forward ssh-agent requests and link the remote agent socket to
/// `~/.ssh/agent.sock`, then keep the connection alive.
#[tracing::instrument(
    skip_all,
    name = "agent_session",
    fields(
        identity_files = identity_files.len(),
        local_agent = ?local_agent
    ),
    level = "debug"
)]
pub async fn run(
    connection: Connection,
    identity_files: Vec<PathBuf>,
    local_agent: LocalAgentConfig,
    user: String,
    mut stderr: impl AsyncWrite + Unpin + Send + 'static,
    shutdown: CancellationToken,
) -> Result<u8> {
    let forwarder = AgentForwarder::load(&identity_files, local_agent)?;
    connection.set_agent_forwarder(forwarder).await?;
    let setup_command = helper::agent_setup_command();

    let mut channel = connection
        .open_session_channel()
        .await
        .context("failed to open session channel")?;
    channel
        .agent_forward(true)
        .await
        .context("failed to request ssh-agent forwarding")?;
    channel
        .exec(true, setup_command)
        .await
        .context("failed to request remote agent socket setup")?;
    wait_for_agent_setup(&mut channel).await?;
    tracing::debug!("remote agent socket setup completed");
    drop(channel);

    let (host, port) = connection.endpoint();
    stderr
        .write_all(format!("connected to {user}@{host}:{port} (press Ctrl-C to exit)\n").as_bytes())
        .await?;
    stderr.flush().await?;

    shutdown.cancelled().await;
    Ok(0)
}

async fn wait_for_agent_setup(channel: &mut russh::Channel<russh::client::Msg>) -> Result<()> {
    let mut errors = Vec::new();
    let mut exit_status = None;

    loop {
        match channel.wait().await {
            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => errors.extend_from_slice(&data),
            Some(ChannelMsg::ExitStatus {
                exit_status: status,
            }) => exit_status = Some(status),
            Some(ChannelMsg::Close) | None => break,
            Some(_) => {}
        }
    }

    if exit_status == Some(0) {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&errors);
    let detail = stderr.trim();
    match exit_status {
        Some(status) if detail.is_empty() => {
            bail!("failed to link remote agent socket to ~/.ssh/agent.sock (exit status {status})")
        }
        Some(status) => bail!(
            "failed to link remote agent socket to ~/.ssh/agent.sock (exit status {status}): {detail}"
        ),
        None if detail.is_empty() => {
            bail!("remote agent socket setup did not return an exit status")
        }
        None => bail!("remote agent socket setup did not return an exit status: {detail}"),
    }
}
