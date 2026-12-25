use anyhow::{Context, Result, bail};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::task::JoinSet;
use tracing::Instrument;

use crate::runtime::CancellationToken;

enum WriterEvent {
    Data(Vec<u8>),
    Eof,
    Resize { cols: u32, rows: u32 },
}

#[tracing::instrument(
    skip_all,
    name = "session_channel",
    fields(send_resizes = resizes.is_some()),
    level = "debug"
)]
pub(crate) async fn run_channel<S, I, O, E>(
    mut reader: ChannelReadHalf,
    writer: ChannelWriteHalf<S>,
    mut stdin: I,
    mut stdout: O,
    mut stderr: E,
    resizes: Option<tokio::sync::mpsc::UnboundedReceiver<(u32, u32)>>,
    shutdown: CancellationToken,
) -> Result<u8>
where
    S: From<(russh::ChannelId, ChannelMsg)> + Send + Sync + 'static,
    I: AsyncRead + Unpin + Send + 'static,
    O: AsyncWrite + Unpin,
    E: AsyncWrite + Unpin,
{
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel::<WriterEvent>();
    let mut child_tasks = JoinSet::new();

    let stdin_tx = events_tx.clone();
    child_tasks.spawn(
        async move {
            let mut buf = [0u8; 8192];
            loop {
                match stdin.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdin_tx.send(WriterEvent::Data(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = stdin_tx.send(WriterEvent::Eof);
        }
        .instrument(tracing::debug_span!("session_stdin")),
    );

    if let Some(mut resize_rx) = resizes {
        let events = events_tx.clone();
        child_tasks.spawn(
            async move {
                while let Some((cols, rows)) = resize_rx.recv().await {
                    if events.send(WriterEvent::Resize { cols, rows }).is_err() {
                        break;
                    }
                }
            }
            .instrument(tracing::debug_span!("session_resize")),
        );
    }
    drop(events_tx);

    child_tasks.spawn(
        async move {
            while let Some(event) = events_rx.recv().await {
                match event {
                    WriterEvent::Data(chunk) => {
                        if writer.data_bytes(chunk).await.is_err() {
                            return;
                        }
                    }
                    WriterEvent::Eof => {
                        if writer.eof().await.is_err() {
                            return;
                        }
                    }
                    WriterEvent::Resize { cols, rows } => {
                        if writer.window_change(cols, rows, 0, 0).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
        .instrument(tracing::debug_span!("session_writer")),
    );

    let mut exit_status = None;
    let mut exit_signal = false;
    let mut cancelled = false;
    let mut stdout_bytes = 0u64;
    let mut stderr_bytes = 0u64;

    let pump_result: Result<()> = async {
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    cancelled = true;
                    break;
                }
                message = reader.wait() => {
                    let Some(msg) = message else {
                        break;
                    };
                    match msg {
                        ChannelMsg::Data { data } => {
                            stdout_bytes = stdout_bytes.saturating_add(data.len() as u64);
                            stdout
                                .write_all(&data)
                                .await
                                .context("failed to write remote stdout")?;
                            stdout.flush().await.context("failed to flush stdout")?;
                        }
                        ChannelMsg::ExtendedData { data, ext: 1 } => {
                            stderr_bytes = stderr_bytes.saturating_add(data.len() as u64);
                            stderr
                                .write_all(&data)
                                .await
                                .context("failed to write remote stderr")?;
                            stderr.flush().await.context("failed to flush stderr")?;
                        }
                        ChannelMsg::ExitStatus {
                            exit_status: status,
                        } => {
                            exit_status = Some(status);
                        }
                        ChannelMsg::ExitSignal { .. } => {
                            exit_signal = true;
                        }
                        ChannelMsg::Close => break,
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }
    .await;

    child_tasks.abort_all();
    while let Some(result) = child_tasks.join_next().await {
        if let Err(err) = result
            && !err.is_cancelled()
        {
            tracing::warn!(error = %err, "session I/O task failed");
        }
    }
    pump_result?;

    if cancelled {
        tracing::debug!(stdout_bytes, stderr_bytes, "session channel cancelled");
        return Ok(0);
    }

    if let Some(status) = exit_status {
        tracing::debug!(
            exit_status = status,
            stdout_bytes,
            stderr_bytes,
            "session channel finished"
        );
        return Ok((status & 0xff) as u8);
    }
    if exit_signal {
        tracing::debug!(
            stdout_bytes,
            stderr_bytes,
            "remote session terminated by a signal"
        );
        bail!("remote session terminated by a signal");
    }
    tracing::debug!(
        stdout_bytes,
        stderr_bytes,
        "remote session returned no exit status"
    );
    bail!("remote session did not return an exit status");
}
