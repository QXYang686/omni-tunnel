use anyhow::{Result, bail};

use omni_tunnel_app::{ConnectOptions, ConnectionTarget, ProfileConfig, resolve_connection};

use crate::cli::{Cli, Command};

/// Connection settings and command data after merging CLI options with the
/// profile configuration.
pub struct ResolvedCli {
    pub target: ConnectionTarget,
    pub user: String,
    pub command: Option<Command>,
    pub profile: Option<ProfileConfig>,
}

pub fn resolve(cli: Cli) -> Result<ResolvedCli> {
    if matches!(&cli.command, Some(Command::Internal(_))) {
        bail!("internal helper mode must be handled before resolving connection settings");
    }

    let profile = match &cli.command {
        Some(Command::Profile(args)) => Some(args.config.clone()),
        _ => None,
    };

    let resolved = resolve_connection(ConnectOptions {
        destination: cli.destination,
        login_name: cli.connect.login_name,
        identity_file: cli.connect.identity_file,
        password: cli.connect.password,
        jump: cli.connect.jump,
        port: cli.connect.port,
        profile,
    })?;

    Ok(ResolvedCli {
        target: resolved.target,
        user: resolved.user,
        command: cli.command,
        profile: resolved.profile,
    })
}
