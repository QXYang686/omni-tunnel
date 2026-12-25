use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use omni_tunnel_core::commands::profile::{self, ProfileConfig};
use omni_tunnel_core::connect::ConnectionTarget;
use omni_tunnel_core::spec::JumpHosts;
use omni_tunnel_core::ssh::agent::LocalAgentConfig;
use omni_tunnel_core::ssh::auth;

/// Connection inputs supplied by a frontend before profile and CLI settings
/// are merged.
#[derive(Default)]
pub struct ConnectOptions {
    pub destination: Option<String>,
    pub login_name: Option<String>,
    pub identity_file: Vec<PathBuf>,
    pub password: Option<String>,
    pub jump: Option<JumpHosts>,
    pub port: Option<u16>,
    pub profile: Option<PathBuf>,
}

/// Connection settings and the loaded profile after merging frontend options
/// with the profile configuration.
pub struct ResolvedConnection {
    pub target: ConnectionTarget,
    pub user: String,
    pub profile: Option<ProfileConfig>,
}

pub fn resolve_connection(options: ConnectOptions) -> Result<ResolvedConnection> {
    let ConnectOptions {
        destination,
        login_name,
        identity_file,
        password,
        jump,
        port,
        profile,
    } = options;

    let profile_config = match profile {
        Some(path) => Some(profile::load(&path)?),
        None => None,
    };

    let cli_destination = match destination.as_deref() {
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

    let login_name = match login_name.as_deref() {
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

    let port = port
        .or_else(|| config_connection.and_then(|connection| connection.port))
        .unwrap_or(22);
    let identity_file = if identity_file.is_empty() {
        config_connection
            .map(|connection| connection.identity_file.clone())
            .unwrap_or_default()
    } else {
        identity_file
    };
    let password =
        password.or_else(|| config_connection.and_then(|connection| connection.password.clone()));
    let jump = jump.or_else(|| config_connection.and_then(|connection| connection.jump.clone()));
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

    Ok(ResolvedConnection {
        target,
        user,
        profile: profile_config,
    })
}

fn parse_destination(destination: &str) -> Result<(Option<String>, String)> {
    let (user, host) = match destination.rsplit_once('@') {
        Some((user, host)) => (Some(user.to_owned()), host),
        None => (None, destination),
    };

    if host.is_empty() {
        bail!("destination host must not be empty");
    }
    if host.contains('@') {
        bail!("invalid destination: {destination}");
    }

    Ok((user, host.to_owned()))
}
