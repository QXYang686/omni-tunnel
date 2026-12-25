use std::sync::Arc;

use anyhow::{Context, Result};

use crate::runtime::CancellationToken;
use crate::session::run_channel;
use crate::ssh::Connection;
use crate::stdio::IoStreams;
use crate::terminal::Terminal;

/// Start an interactive shell, using a PTY when available, and return its exit
/// code.
#[tracing::instrument(skip_all, name = "shell_session", level = "debug")]
pub async fn run(
    connection: Connection,
    io: IoStreams,
    terminal: Option<Arc<dyn Terminal>>,
    shutdown: CancellationToken,
) -> Result<u8> {
    let channel = connection
        .open_session_channel()
        .await
        .context("failed to open session channel")?;

    let (cols, rows) = terminal
        .as_ref()
        .map(|terminal| terminal.size())
        .unwrap_or((80, 24));
    let term = std::env::var("TERM").unwrap_or_else(|_| "xterm".to_owned());
    channel
        .request_pty(true, &term, cols, rows, 0, 0, &[])
        .await
        .context("failed to request PTY")?;
    channel
        .request_shell(true)
        .await
        .context("failed to request shell")?;

    let (reader, writer) = channel.split();
    let mut resize_events = terminal
        .as_ref()
        .and_then(|terminal| terminal.resize_events());
    let resizes = resize_events
        .as_mut()
        .and_then(|events| events.take_receiver());
    let raw = match terminal {
        Some(terminal) => terminal.enable_raw()?,
        None => None,
    };
    let IoStreams {
        stdin,
        stdout,
        stderr,
    } = io;
    let result = run_channel(reader, writer, stdin, stdout, stderr, resizes, shutdown).await;
    drop(resize_events);
    drop(raw);
    result
}
