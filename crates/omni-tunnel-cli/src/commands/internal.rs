use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::watchdog::WatchdogArgs;

#[derive(Debug, Args)]
pub struct InternalArgs {
    #[command(subcommand)]
    pub command: InternalCommand,
}

#[derive(Debug, Subcommand)]
pub enum InternalCommand {
    /// Run the remote watchdog helper
    Watchdog(WatchdogArgs),

    /// Create the remote ~/.ssh/agent.sock symlink
    AgentSetup,
}

pub async fn run(command: &InternalCommand) -> Result<u8> {
    match command {
        InternalCommand::Watchdog(args) => {
            run_watchdog(args.interval.get(), args.count).await;
        }
        InternalCommand::AgentSetup => setup_agent_socket()?,
    }
    Ok(0)
}

async fn run_watchdog(interval: u64, count: u32) -> ! {
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut line = Vec::new();
    let timeout = Duration::from_secs(interval.saturating_mul(u64::from(count) + 1));

    loop {
        line.clear();
        match tokio::time::timeout(timeout, reader.read_until(b'\n', &mut line)).await {
            Ok(Ok(0)) => std::process::exit(0),
            Ok(Ok(_)) => {
                let text = String::from_utf8_lossy(&line);
                if let Some(id) = text.trim_end_matches(['\r', '\n']).strip_prefix("PING ")
                    && (stdout
                        .write_all(format!("PONG {id}\n").as_bytes())
                        .await
                        .is_err()
                        || stdout.flush().await.is_err())
                {
                    std::process::exit(0);
                }
            }
            Ok(Err(err)) => {
                write_stderr(&format!("remote watchdog read error: {err}\n"));
                std::process::exit(1);
            }
            Err(_) => {
                write_stderr(&format!(
                    "remote watchdog missed pings for {}s; disconnecting\n",
                    timeout.as_secs()
                ));
                kill_parent();
                std::process::exit(0);
            }
        }
    }
}

fn write_stderr(message: &str) {
    let mut stderr = std::io::stderr();
    let _ = stderr.write_all(message.as_bytes());
    let _ = stderr.flush();
}

#[cfg(unix)]
fn kill_parent() {
    unsafe {
        let parent = libc::getppid();
        if parent > 1 {
            libc::kill(parent, libc::SIGTERM);
        }
    }
}

#[cfg(not(unix))]
fn kill_parent() {}

fn setup_agent_socket() -> Result<()> {
    let _auth_socket = std::env::var_os("SSH_AUTH_SOCK")
        .filter(|value| !value.is_empty())
        .context("SSH_AUTH_SOCK is not set")?;
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .context("cannot determine home directory")?;
    let ssh_dir = PathBuf::from(home).join(".ssh");
    std::fs::create_dir_all(&ssh_dir)
        .with_context(|| format!("failed to create {}", ssh_dir.display()))?;

    let link = ssh_dir.join("agent.sock");
    match std::fs::remove_file(&link) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("failed to remove {}", link.display()));
        }
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&_auth_socket, &link)
            .with_context(|| format!("failed to create symlink {}", link.display()))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        anyhow::bail!("agent socket setup is only supported on Unix")
    }
}
