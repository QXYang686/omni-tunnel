mod cli;
mod ssh;

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;

use cli::{Cli, Command, parse_destination};
use ssh::{Connection, agent, auth, exec, forward, shell};

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("omni-tunnel: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<u8> {
    let cli = Cli::parse();

    let (dest_user, host) = parse_destination(&cli.destination)?;
    let user = match cli.connect.login_name.as_deref() {
        Some(login_name) if !login_name.is_empty() => Some(login_name.to_owned()),
        Some(_) => bail!("login name must not be empty"),
        None => dest_user,
    };
    let user = user
        .filter(|user| !user.is_empty())
        .context("no login name: use -l LOGIN_NAME or USER@HOST")?;

    if cli.connect.identity_file.is_none()
        && cli.connect.password.is_none()
        && !auth::agent_configured()
    {
        bail!(
            "at least one of -i IDENTITY_FILE, --password PASSWORD, or an SSH agent (SSH_AUTH_SOCK) is required"
        );
    }

    let mut connection = Connection::connect(&host, cli.connect.port).await?;
    auth::authenticate(
        &mut connection,
        &user,
        cli.connect.identity_file.as_deref(),
        cli.connect.password.as_deref(),
    )
    .await?;

    let result = match cli.command {
        None => connection.hold(&user).await.map(|()| 0),
        Some(Command::Exec(args)) => exec::run(&connection, &args.command_string()).await,
        Some(Command::Shell) => shell::run(&connection).await,
        Some(Command::Agent(args)) => {
            let _session =
                agent::start_session(&connection, &args.identity_file, args.agent).await?;
            connection.hold(&user).await.map(|()| 0)
        }
        Some(Command::Forward(args)) => {
            forward::run(&connection, &args.local, &args.remote).await?;
            Ok(0)
        }
    };

    connection.disconnect().await;
    result
}
