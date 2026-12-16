mod ssh;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "omni-tunnel",
    version,
    about = "Connect to an SSH server with a private key or password"
)]
struct Cli {
    /// Private key file
    #[arg(short, long, value_name = "IDENTITY_FILE")]
    identity_file: Option<PathBuf>,

    /// Password for password authentication
    #[arg(long, value_name = "PASSWORD")]
    password: Option<String>,

    /// SSH port
    #[arg(short, long, value_name = "PORT", default_value_t = 22)]
    port: u16,

    /// Login name; overrides USER in USER@HOST
    #[arg(short = 'l', long, value_name = "LOGIN_NAME")]
    login_name: Option<String>,

    /// Destination: [USER@]HOST
    #[arg(value_name = "[USER@]HOST")]
    destination: String,
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("omni-tunnel: {err:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();

    let (dest_user, host) = parse_destination(&cli.destination)?;
    let user = match cli.login_name {
        Some(login_name) if !login_name.is_empty() => Some(login_name),
        Some(_) => bail!("login name must not be empty"),
        None => dest_user,
    };
    let user = user
        .filter(|user| !user.is_empty())
        .context("no login name: use -l LOGIN_NAME or USER@HOST")?;

    if cli.identity_file.is_none() && cli.password.is_none() {
        bail!("at least one of -i IDENTITY_FILE or --password PASSWORD is required");
    }

    ssh::connect_and_hold(
        &host,
        cli.port,
        &user,
        cli.identity_file.as_deref(),
        cli.password.as_deref(),
    )
    .await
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
