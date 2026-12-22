use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};

use omni_tunnel_core::spec::JumpHosts;

use crate::commands::{
    agent::AgentArgs, exec::ExecArgs, forward::ForwardArgs, internal::InternalArgs,
    profile::ProfileArgs, sftp::SftpArgs, shell::ShellArgs, watchdog::WatchdogArgs,
};

#[derive(Debug, Parser)]
#[command(
    name = "omni-tunnel",
    version,
    about = "Connect to an SSH server with a private key, ssh-agent, or password",
    subcommand_precedence_over_arg = true
)]
pub struct Cli {
    #[command(flatten)]
    pub connect: ConnectArgs,

    /// Increase log verbosity (-v info, -vv debug, -vvv trace)
    #[arg(
        short = 'v',
        long = "verbose",
        action = clap::ArgAction::Count,
        global = true
    )]
    pub verbose: u8,

    /// Destination: [USER@]HOST; required unless the profile config provides it
    #[arg(value_name = "[USER@]HOST")]
    pub destination: Option<String>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Args)]
pub struct ConnectArgs {
    /// Private key file
    #[arg(short, long, value_name = "IDENTITY_FILE")]
    pub identity_file: Vec<PathBuf>,

    /// Password for password authentication
    #[arg(long, value_name = "PASSWORD")]
    pub password: Option<String>,

    /// Upload this helper binary to the remote after connecting
    #[arg(long, value_name = "FILE")]
    pub remote_helper: Option<PathBuf>,

    /// Jump host(s): [USER@]HOST[:PORT][,[USER@]HOST[:PORT]...]
    #[arg(short = 'J', long, value_name = "DESTINATION")]
    pub jump: Option<JumpHosts>,

    /// SSH port (default: 22)
    #[arg(short, long, value_name = "PORT")]
    pub port: Option<u16>,

    /// Login name; overrides USER in USER@HOST
    #[arg(short = 'l', long, value_name = "LOGIN_NAME")]
    pub login_name: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Execute a command on the remote host
    Exec(ExecArgs),

    /// Start an interactive shell on the remote host
    Shell(ShellArgs),

    /// Forward ssh-agent requests through the connection
    Agent(AgentArgs),

    /// Forward local and remote TCP ports
    Forward(ForwardArgs),

    /// Keep the connection alive with a client-fed remote watchdog
    Watchdog(WatchdogArgs),

    /// Run multiple configured tasks over one connection
    Profile(ProfileArgs),

    /// Transfer files over SFTP
    Sftp(SftpArgs),

    /// Internal helper modes used on remote hosts
    #[command(hide = true)]
    Internal(InternalArgs),
}

pub fn parse_destination(destination: &str) -> Result<(Option<String>, String)> {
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
