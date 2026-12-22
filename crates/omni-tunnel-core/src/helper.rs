use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use russh::ChannelMsg;

use crate::ssh::Connection;

const REMOTE_HELPER_PATH: &str = "$HOME/.omni-tunnel-helper";
const UPLOAD_COMMAND: &str = r#"/bin/sh -c 'umask 077; cat > "$HOME/.omni-tunnel-helper" && chmod 700 "$HOME/.omni-tunnel-helper"'"#;

#[derive(Clone, Debug)]
pub struct RemoteHelper {
    remote_path: String,
}

impl RemoteHelper {
    pub fn watchdog_command(&self, interval: u64, count: u32) -> String {
        format!(
            "/bin/sh -c 'exec \"{}\" internal watchdog --interval {} --count {}'",
            self.remote_path, interval, count
        )
    }

    pub fn agent_setup_command(&self) -> String {
        format!(
            "/bin/sh -c 'exec \"{}\" internal agent-setup'",
            self.remote_path
        )
    }
}

#[tracing::instrument(skip_all, fields(local = %local_path.display()), level = "debug")]
pub async fn upload(connection: &Connection, local_path: &Path) -> Result<RemoteHelper> {
    let bytes = std::fs::read(local_path)
        .with_context(|| format!("failed to read helper {}", local_path.display()))?;
    if bytes.is_empty() {
        bail!("helper {} is empty", local_path.display());
    }
    tracing::info!(
        local = %local_path.display(),
        bytes = bytes.len(),
        remote = REMOTE_HELPER_PATH,
        "uploading remote helper"
    );
    let started = std::time::Instant::now();

    let channel = connection
        .open_session_channel()
        .await
        .context("failed to open helper upload channel")?;
    channel
        .exec(true, UPLOAD_COMMAND.to_owned())
        .await
        .context("failed to start helper upload")?;
    let (mut reader, writer) = channel.split();

    for chunk in bytes.chunks(32 * 1024) {
        writer
            .data_bytes(chunk.to_vec())
            .await
            .context("failed to upload helper binary")?;
    }
    writer
        .eof()
        .await
        .context("failed to finish helper upload")?;

    let mut exit_status = None;
    let mut errors = Vec::new();
    loop {
        match reader.wait().await {
            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => errors.extend_from_slice(&data),
            Some(ChannelMsg::ExitStatus {
                exit_status: status,
            }) => exit_status = Some(status),
            Some(ChannelMsg::Close) | None => break,
            Some(_) => {}
        }
    }

    if exit_status == Some(0) {
        tracing::info!(
            remote = REMOTE_HELPER_PATH,
            bytes = bytes.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "remote helper uploaded"
        );
        return Ok(RemoteHelper {
            remote_path: REMOTE_HELPER_PATH.to_owned(),
        });
    }

    let detail = String::from_utf8_lossy(&errors);
    let detail = detail.trim();
    Err(match exit_status {
        Some(status) if detail.is_empty() => {
            anyhow!("helper upload failed with exit status {status}")
        }
        Some(status) => anyhow!("helper upload failed with exit status {status}: {detail}"),
        None if detail.is_empty() => anyhow!("helper upload exited without a status"),
        None => anyhow!("helper upload exited without a status: {detail}"),
    })
}
