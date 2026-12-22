use std::sync::Arc;

use anyhow::{Context, Result, bail};
use omni_tunnel_core::runtime::Reporter;

use crate::cli::Command;
use crate::commands;
use crate::reporter::StderrReporter;
use crate::settings::ResolvedCli;

pub async fn run(resolved: ResolvedCli) -> Result<u8> {
    let ResolvedCli {
        target,
        user,
        command,
        profile,
    } = resolved;
    let reporter: Arc<dyn Reporter> = Arc::new(StderrReporter);

    match command {
        None => commands::idle::run(&target, user, reporter).await,
        Some(Command::Exec(args)) => commands::exec::run(&target, args).await,
        Some(Command::Shell(args)) => commands::shell::run(&target, args).await,
        Some(Command::Agent(args)) => commands::agent::run(&target, user, args, reporter).await,
        Some(Command::Forward(args)) => commands::forward::run(&target, args, reporter).await,
        Some(Command::Watchdog(args)) => commands::watchdog::run(&target, args, reporter).await,
        Some(Command::Profile(_)) => {
            let profile = profile.context("profile configuration was not loaded")?;
            commands::profile::run(&target, user, profile, reporter).await
        }
        Some(Command::Sftp(args)) => commands::sftp::run(&target, args).await,
        Some(Command::Internal(_)) => {
            bail!("internal helper mode must be handled before resolving connection settings")
        }
    }
}
