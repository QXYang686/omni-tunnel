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
    tracing::debug!(
        ping_interval = ?heartbeat_interval,
        pong_timeout = ?ack_timeout,
        "watchdog ping-pong configured"
    );
    let mut heartbeat = tokio::time::interval(heartbeat_interval);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut errors = Vec::new();
    let mut response_buffer = Vec::new();
    let mut next_ping_id = 0u64;
    let mut last_sent_id = 0u64;
    let mut last_pong_id = 0u64;
    let mut ack_deadline = tokio::time::Instant::now() + ack_timeout;
    let result: Result<()> = loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                tracing::debug!("watchdog stopping: shutdown requested");
                break Ok(());
            }
            _ = tokio::time::sleep_until(ack_deadline) => {
                tracing::debug!(
                    ?ack_timeout,
                    next_ping_id,
                    last_pong_id,
                    "remote watchdog pong timed out"
                );
                let _ = connection.disconnect().await;
                break Err(anyhow::anyhow!(
                    "remote watchdog stopped responding for {:?}",
                    ack_timeout
                ));
            }
            _ = heartbeat.tick() => {
                next_ping_id = next_ping_id.wrapping_add(1);
                last_sent_id = next_ping_id;
                tracing::trace!(id = next_ping_id, "sending watchdog ping");
                let ping = format!("PING {next_ping_id}\n");
                if writer.data_bytes(ping.into_bytes()).await.is_err() {
                    tracing::debug!("failed to send watchdog ping");
                }
            }
            message = reader.wait() => match message {
                Some(ChannelMsg::Data { data }) if !data.is_empty() => {
                    response_buffer.extend_from_slice(&data);
                    if response_buffer.len() > 64 * 1024 {
                        response_buffer.clear();
                    }
                    while let Some(position) = response_buffer.iter().position(|byte| *byte == b'\n') {
                        let raw: Vec<u8> = response_buffer.drain(..=position).collect();
                        let line = String::from_utf8_lossy(&raw[..raw.len() - 1]);
                        let line = line.trim();
                        let Some(id) = line.strip_prefix("PONG ").and_then(|id| id.trim().parse::<u64>().ok()) else {
                            continue;
                        };
                        if id > last_pong_id && id <= last_sent_id {
                            last_pong_id = id;
                            ack_deadline = tokio::time::Instant::now() + ack_timeout;
                            tracing::trace!(id, "watchdog pong received");
                        }
                    }
                }
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    errors.extend_from_slice(&data);
                }
                Some(ChannelMsg::Close) | None => {
                    tracing::debug!(
                        last_pong_id,
                        next_ping_id,
                        "remote watchdog channel closed"
                    );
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
timeout=$((interval * (count + 1)))
while true; do
  line=
  if IFS= read -r -t "$timeout" line; then
    case "$line" in
      PING\ *) printf "PONG %s\n" "${{line#PING }}" ;;
    esac
  else
    rc=$?
    if [ "${{BASH_VERSINFO[0]:-0}}" -ge 4 ] && [ "$rc" -le 128 ]; then
      exit 0
    fi
    break
  fi
done
printf "remote watchdog missed pings for %ss; disconnecting\n" "$timeout" >&2
kill -TERM "$PPID" 2>/dev/null
exit 0
' _ {interval} {count}"#
    )
}
