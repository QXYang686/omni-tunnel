use std::num::NonZeroU64;
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{ArgGroup, Args, Parser, Subcommand};

use crate::spec::{ForwardRule, JumpHosts};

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
    Shell,

    /// Forward ssh-agent requests through the connection
    Agent(AgentArgs),

    /// Forward local and remote TCP ports
    Forward(ForwardArgs),

    /// Keep the connection alive with a client-fed remote watchdog
    Watchdog(WatchdogArgs),

    /// Run multiple configured tasks over one connection
    Profile(ProfileArgs),

    /// Internal helper modes used on remote hosts
    #[command(hide = true)]
    Internal(InternalArgs),
}

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Remote command and its arguments
    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
}

impl ExecArgs {
    pub fn command_string(&self) -> String {
        self.command.join(" ")
    }
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("agent_identity")
        .required(true)
        .multiple(true)
        .args(["identity_file", "agent"])
))]
pub struct AgentArgs {
    /// Local private key to expose through the forwarded agent
    #[arg(short, long, value_name = "IDENTITY_FILE")]
    pub identity_file: Vec<PathBuf>,

    /// Also expose identities from the local ssh-agent
    #[arg(short = 'A', long)]
    pub agent: bool,
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("forward_direction")
        .required(true)
        .multiple(true)
        .args(["local", "remote"])
))]
pub struct ForwardArgs {
    /// Local forward: [bind:]port:host:hostport | socks5://[bind:]port | http://[bind:]port | web://[bind:]port
    #[arg(short = 'L', long = "local", value_name = "LOCAL")]
    pub local: Vec<ForwardRule>,

    /// Remote forward: [bind:]port:host:hostport | socks5://[bind:]port | http://[bind:]port | web://[bind:]port
    #[arg(short = 'R', long = "remote", value_name = "REMOTE")]
    pub remote: Vec<ForwardRule>,
}

#[derive(Debug, Args)]
pub struct WatchdogArgs {
    /// Heartbeat interval in seconds
    #[arg(long, value_name = "SECONDS", default_value = "5")]
    pub interval: NonZeroU64,

    /// Number of consecutive missed heartbeats allowed
    #[arg(long, value_name = "COUNT", default_value_t = 3)]
    pub count: u32,
}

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

#[derive(Debug, Args)]
pub struct InternalArgs {
    #[command(subcommand)]
    pub command: InternalCommand,
}

#[derive(Debug, Subcommand)]
pub enum InternalCommand {
    /// Run the remote watchdog helper
    Watchdog(WatchdogArgs),

    /// Create the remote ~/.ssh/agent.sock symlink
    AgentSetup,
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
