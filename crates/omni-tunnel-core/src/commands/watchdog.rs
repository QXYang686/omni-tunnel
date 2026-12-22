use std::time::Duration;

use anyhow::{Context, Result};
use russh::ChannelMsg;

use crate::runtime::ShutdownSignal;
use crate::ssh::Connection;

/// Feed the remote watchdog until Ctrl-C, connection loss, or watchdog exit.
#[tracing::instrument(
    skip_all,
    fields(interval = interval, count = count),
    level = "debug"
)]
pub async fn run(
    connection: Connection,
    interval: u64,
    count: u32,
    mut shutdown: ShutdownSignal,
) -> Result<u8> {
    let helper = connection.remote_helper();
    tracing::debug!(using_helper = helper.is_some(), "using watchdog backend");
    let command = match helper {
        Some(helper) => helper.watchdog_command(interval, count),
        None => watchdog_command(interval, count),
    };
    let channel = connection
        .open_session_channel()
        .await
        .context("failed to open session channel")?;
    channel
        .exec(true, command)
        .await
        .context("failed to start remote watchdog")?;

    let (mut reader, writer) = channel.split();
    let heartbeat_interval = Duration::from_secs(interval);
    let ack_timeout = heartbeat_interval.saturating_mul(count.saturating_add(1));
    // Both remote watchdogs treat `interval` as the read timeout for one
    // heartbeat line. Sending heartbeats exactly every `interval` leaves no
    // headroom: a single scheduling or network delay makes the read time out,
    // which shifts the read phase so every following heartbeat also arrives
    // too late, falsely declaring a healthy connection dead. Send two
    // heartbeats per interval so a late one is still followed by a timely one
    // and a timeout cannot cascade.
    let send_interval = heartbeat_interval / 2;
    let mut heartbeat = tokio::time::interval(send_interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut errors = Vec::new();
    let mut ack_deadline = tokio::time::Instant::now() + ack_timeout;
    let result: Result<()> = loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                tracing::debug!("watchdog stopping: shutdown requested");
                break Ok(());
            }
            _ = tokio::time::sleep_until(ack_deadline) => {
                tracing::debug!(?ack_timeout, "remote watchdog acknowledgement timed out");
                let _ = connection.disconnect().await;
                break Err(anyhow::anyhow!(
                    "remote watchdog stopped responding for {:?}",
                    ack_timeout
                ));
            }
            _ = heartbeat.tick() => {
                tracing::trace!("sending watchdog heartbeat");
                if writer.data_bytes(vec![b'\n']).await.is_err() {
                    tracing::debug!("failed to send watchdog heartbeat");
                }
            }
            message = reader.wait() => match message {
                Some(ChannelMsg::Data { data }) if !data.is_empty() => {
                    tracing::trace!(bytes = data.len(), "watchdog acknowledgement received");
                    ack_deadline = tokio::time::Instant::now() + ack_timeout;
                }
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    errors.extend_from_slice(&data);
                }
                Some(ChannelMsg::Close) | None => {
                    tracing::debug!("remote watchdog channel closed");
                    let _ = connection.disconnect().await;
                    let detail = String::from_utf8_lossy(&errors);
                    let detail = detail.trim();
                    if detail.is_empty() {
                        break Err(anyhow::anyhow!("remote watchdog exited"));
                    }
                    break Err(anyhow::anyhow!("remote watchdog exited: {detail}"));
                }
                Some(_) => {}
            },
        }
    };

    result?;
    Ok(0)
}

fn watchdog_command(interval: u64, count: u32) -> String {
    format!(
        r#"exec bash -c '
interval=$1
count=$2
misses=0
while true; do
  if IFS= read -r -t "$interval" _; then
    misses=0
    printf "."
  else
    rc=$?
    if [ "${{BASH_VERSINFO[0]:-0}}" -ge 4 ] && [ "$rc" -le 128 ]; then
      exit 0
    fi
    misses=$((misses + 1))
    if [ "$misses" -gt "$count" ]; then
      printf "remote watchdog missed %s heartbeats; disconnecting\n" "$misses" >&2
      kill -TERM "$PPID" 2>/dev/null
      exit 0
    fi
  fi
done
' _ {interval} {count}"#
    )
}
