use anyhow::{Context, Result, bail};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use tokio::io::AsyncWriteExt;

use crate::terminal::resize_events;

pub(super) enum WriterEvent {
    Data(Vec<u8>),
    Eof,
    Resize { cols: u32, rows: u32 },
}

pub(super) async fn run_channel<S>(
    mut reader: ChannelReadHalf,
    writer: ChannelWriteHalf<S>,
    send_resizes: bool,
) -> Result<u8>
where
    S: From<(russh::ChannelId, ChannelMsg)> + Send + Sync + 'static,
{
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel::<WriterEvent>();

    let stdin_tx = events_tx.clone();
    std::thread::spawn(move || {
        use std::io::Read;

        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if stdin_tx.send(WriterEvent::Data(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = stdin_tx.send(WriterEvent::Eof);
    });

    let resize_task = if send_resizes {
        resize_events().map(|mut resize_rx| {
            let events = events_tx.clone();
            tokio::spawn(async move {
                while let Some((cols, rows)) = resize_rx.recv().await {
                    if events.send(WriterEvent::Resize { cols, rows }).is_err() {
                        break;
                    }
                }
            })
        })
    } else {
        None
    };
    drop(events_tx);

    let writer_task = tokio::spawn(async move {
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
    });

    let mut stdout = tokio::io::stdout();
    let mut stderr = tokio::io::stderr();
    let mut exit_status = None;
    let mut exit_signal = false;

    let pump_result: Result<()> = async {
        while let Some(msg) = reader.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    stdout
                        .write_all(&data)
                        .await
                        .context("failed to write remote stdout")?;
                    stdout.flush().await.context("failed to flush stdout")?;
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => {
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
        Ok(())
    }
    .await;

    writer_task.abort();
    if let Some(task) = resize_task {
        task.abort();
    }
    pump_result?;

    if let Some(status) = exit_status {
        return Ok((status & 0xff) as u8);
    }
    if exit_signal {
        bail!("remote session terminated by a signal");
    }
    bail!("remote session did not return an exit status");
}
