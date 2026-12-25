use anyhow::{Context, Result, bail};

use omni_tunnel_core::commands::profile::{self, ProfileConfig};
use omni_tunnel_core::connect::ConnectionTarget;
use omni_tunnel_core::ssh::agent::LocalAgentConfig;
use omni_tunnel_core::ssh::auth;

use crate::cli::{Cli, Command, parse_destination};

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

    let profile_config = match &cli.command {
        Some(Command::Profile(args)) => Some(profile::load(&args.config)?),
        _ => None,
    };

    let cli_destination = match cli.destination.as_deref() {
        Some(destination) => Some(parse_destination(destination)?),
        None => None,
    };
    let cli_dest_user = cli_destination.as_ref().and_then(|(user, _)| user.clone());
    let cli_dest_host = cli_destination.as_ref().map(|(_, host)| host.clone());

    let config_connection = profile_config
        .as_ref()
        .and_then(|profile| profile.connection.as_ref());
    let host = cli_dest_host
        .or_else(|| config_connection.and_then(|connection| connection.host.clone()))
        .context("no destination host: provide [USER@]HOST or connection.host in the profile")?;

    let login_name = match cli.connect.login_name.as_deref() {
        Some(login_name) if !login_name.is_empty() => Some(login_name.to_owned()),
        Some(_) => bail!("login name must not be empty"),
        None => None,
    };
    let user = login_name
        .or(cli_dest_user)
        .or_else(|| config_connection.and_then(|connection| connection.user.clone()))
        .filter(|user| !user.is_empty())
        .context(
            "no login name: use -l LOGIN_NAME, USER@HOST, or connection.user in the profile",
        )?;

    let port = cli
        .connect
        .port
        .or_else(|| config_connection.and_then(|connection| connection.port))
        .unwrap_or(22);
    let identity_file = if cli.connect.identity_file.is_empty() {
        config_connection
            .map(|connection| connection.identity_file.clone())
            .unwrap_or_default()
    } else {
        cli.connect.identity_file.clone()
    };
    let password = cli
        .connect
        .password
        .clone()
        .or_else(|| config_connection.and_then(|connection| connection.password.clone()));
    let jump = cli
        .connect
        .jump
        .clone()
        .or_else(|| config_connection.and_then(|connection| connection.jump.clone()));
    let local_agent = config_connection
        .map(|connection| connection.agent.clone())
        .unwrap_or(LocalAgentConfig::Default);

    if identity_file.is_empty() && password.is_none() && !auth::agent_available(&local_agent) {
        bail!(
            "at least one of -i IDENTITY_FILE, --password PASSWORD, or an SSH agent (SSH_AUTH_SOCK or connection.agent) is required"
        );
    }

    let target = ConnectionTarget {
        host,
        port,
        user: user.clone(),
        identity_file,
        password,
        jump,
        local_agent,
    };

    Ok(ResolvedCli {
        target,
        user,
        command: cli.command,
        profile: profile_config,
    })
}
