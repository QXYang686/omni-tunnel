use anyhow::{Context, Result};

use super::Connection;
use super::channel::run_channel;
use super::terminal::{RawTerminal, terminal_size};

/// Start an interactive shell, using a PTY when available, and return its exit
/// code.
pub async fn run(connection: &Connection) -> Result<u8> {
    let channel = connection
        .handle
        .channel_open_session()
        .await
        .context("failed to open session channel")?;

    let (cols, rows) = terminal_size();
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
    let raw = RawTerminal::enable()?;
    let result = run_channel(reader, writer, true).await;
    drop(raw);
    result
}
