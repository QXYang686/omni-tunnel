mod cli;
mod commands;
mod proxy;
mod runtime;
mod session;
mod spec;
mod ssh;
mod stdio;
mod terminal;
mod web;

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use tokio::io::AsyncWriteExt;

use cli::{Cli, Command, parse_destination};
use commands::{agent, exec, forward, shell, watchdog};
use runtime::Shutdown;
use ssh::{auth, jump};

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

    if cli.connect.identity_file.is_empty()
        && cli.connect.password.is_none()
        && !auth::agent_configured()
    {
        bail!(
            "at least one of -i IDENTITY_FILE, --password PASSWORD, or an SSH agent (SSH_AUTH_SOCK) is required"
        );
    }

    let connection = jump::connect_target(
        &host,
        cli.connect.port,
        &user,
        cli.connect.jump.as_ref(),
        &cli.connect.identity_file,
        cli.connect.password.as_deref(),
    )
    .await?;
    auth::authenticate(
        &connection,
        &user,
        &cli.connect.identity_file,
        cli.connect.password.as_deref(),
    )
    .await?;

    let result = match cli.command {
        None => {
            let mut stderr = tokio::io::stderr();
            let (host, port) = connection.endpoint();
            stderr
                .write_all(
                    format!("connected to {user}@{host}:{port} (press Ctrl-C to exit)\n")
                        .as_bytes(),
                )
                .await?;
            stderr.flush().await?;
            runtime::run_idle(&connection).await
        }
        Some(Command::Exec(args)) => {
            let shutdown = Shutdown::new();
            let task = exec::run(
                connection.clone(),
                args.command_string(),
                stdio::IoStreams::stdio(),
                shutdown.signal(),
            );
            runtime::run_single(connection.clone(), shutdown, task).await
        }
        Some(Command::Shell) => {
            let shutdown = Shutdown::new();
            let task = shell::run(
                connection.clone(),
                stdio::IoStreams::stdio(),
                Some(terminal::Console),
                shutdown.signal(),
            );
            runtime::run_single(connection.clone(), shutdown, task).await
        }
        Some(Command::Agent(args)) => {
            let shutdown = Shutdown::new();
            let task = agent::run(
                connection.clone(),
                args.identity_file,
                args.agent,
                user,
                tokio::io::stderr(),
                shutdown.signal(),
            );
            runtime::run_single(connection.clone(), shutdown, task).await
        }
        Some(Command::Forward(args)) => {
            let shutdown = Shutdown::new();
            let task = forward::run(
                connection.clone(),
                args.local,
                args.remote,
                tokio::io::stderr(),
                shutdown.signal(),
            );
            runtime::run_single(connection.clone(), shutdown, task).await
        }
        Some(Command::Watchdog(args)) => {
            let shutdown = Shutdown::new();
            let task = watchdog::run(
                connection.clone(),
                args.interval.get(),
                args.count,
                shutdown.signal(),
            );
            runtime::run_single(connection.clone(), shutdown, task).await
        }
    };

    connection.disconnect().await;
    result
}
