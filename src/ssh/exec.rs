use anyhow::{Context, Result};

use super::Connection;
use super::channel::run_channel;

/// Run a command through an SSH exec request and return its exit code.
pub async fn run(connection: &Connection, command: &str) -> Result<u8> {
    let channel = connection
        .handle
        .channel_open_session()
        .await
        .context("failed to open session channel")?;
    channel
        .exec(true, command.to_owned())
        .await
        .context("failed to request remote command")?;

    let (reader, writer) = channel.split();
    run_channel(reader, writer, false).await
}
