use anyhow::Result;
use clap::Args;
use omni_tunnel_core::commands::shell;
use omni_tunnel_core::connect::ConnectionTarget;
use omni_tunnel_core::stdio::IoStreams;
use omni_tunnel_core::terminal::Console;

use super::run_once;

#[derive(Debug, Args)]
pub struct ShellArgs {}

#[tracing::instrument(skip_all, name = "shell", level = "debug")]
pub async fn run(target: &ConnectionTarget, _args: ShellArgs) -> Result<u8> {
    run_once(target, move |connection, signal| async move {
        shell::run(connection, IoStreams::stdio(), Some(Console), signal).await
    })
    .await
}
