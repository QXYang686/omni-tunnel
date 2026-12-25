use anyhow::{Context, Result};

use crate::runtime::CancellationToken;
use crate::session::run_channel;
use crate::ssh::Connection;
use crate::stdio::IoStreams;

/// Run a command through an SSH exec request and return its exit code.
#[tracing::instrument(skip_all, name = "exec_session", fields(command = %command), level = "debug")]
pub async fn run(
    connection: Connection,
    command: String,
    io: IoStreams,
    shutdown: CancellationToken,
) -> Result<u8> {
    let channel = connection
        .open_session_channel()
        .await
        .context("failed to open session channel")?;
    channel
        .exec(true, command.to_owned())
        .await
        .context("failed to request remote command")?;

    let (reader, writer) = channel.split();
    let IoStreams {
        stdin,
        stdout,
        stderr,
    } = io;
    run_channel(reader, writer, stdin, stdout, stderr, None, shutdown).await
}
