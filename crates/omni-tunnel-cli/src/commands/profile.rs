use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Args;
use omni_tunnel_core::commands::profile;
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, Reporter};
use omni_tunnel_terminal::ProcessTerminal;

#[derive(Debug, Args)]
pub struct ProfileArgs {
    /// Path to the TOML profile configuration
    #[arg(
        short = 'c',
        long = "config",
        value_name = "CONFIG",
        default_value = "config.toml"
    )]
    pub config: PathBuf,
}

#[tracing::instrument(
    skip_all,
    name = "profile",
    fields(tasks = profile_config.tasks.len()),
    level = "info"
)]
pub async fn run(
    target: &ConnectionTarget,
    user: String,
    profile_config: profile::ProfileConfig,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    let tasks = profile_config.tasks;
    let profile_io = profile::ProfileIo::stdio(Some(Arc::new(ProcessTerminal)));
    let profile_reporter = reporter.clone();
    runtime::run_persistent(
        connect,
        move |connection, shutdown| {
            let tasks = tasks.clone();
            let user = user.clone();
            let io = profile_io.clone();
            let reporter = profile_reporter.clone();
            async move { profile::run(connection, tasks, user, io, reporter, shutdown).await }
        },
        reporter,
    )
    .await
}
