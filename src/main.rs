mod cli;
mod commands;
mod helper;
mod internal;
mod proxy;
mod runtime;
mod session;
mod sftp;
mod spec;
mod ssh;
mod stdio;
mod terminal;
mod web;

use std::io::IsTerminal;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use tokio::io::AsyncWriteExt;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::fmt::format::FmtSpan;

use cli::{Cli, Command, parse_destination};
use commands::{agent, exec, forward, profile, sftp as sftp_command, shell, watchdog};
use runtime::Shutdown;
use ssh::{auth, jump};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing(cli.verbose);
    match run(cli).await {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("omni-tunnel: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn init_tracing(verbosity: u8) {
    let level = match verbosity {
        0 => LevelFilter::WARN,
        1 => LevelFilter::INFO,
        2 => LevelFilter::DEBUG,
        _ => LevelFilter::TRACE,
    };
    tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_span_events(FmtSpan::NEW | FmtSpan::CLOSE)
        .init();
}

async fn run(cli: Cli) -> Result<u8> {
    if let Some(Command::Internal(args)) = &cli.command {
        return internal::run(&args.command).await;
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
    let remote_helper = cli
        .connect
        .remote_helper
        .clone()
        .or_else(|| config_connection.and_then(|connection| connection.remote_helper.clone()));

    if identity_file.is_empty() && password.is_none() && !auth::agent_configured() {
        bail!(
            "at least one of -i IDENTITY_FILE, --password PASSWORD, or an SSH agent (SSH_AUTH_SOCK) is required"
        );
    }

    let connection = jump::connect_target(
        &host,
        port,
        &user,
        jump.as_ref(),
        &identity_file,
        password.as_deref(),
    )
    .await?;
    auth::authenticate(&connection, &user, &identity_file, password.as_deref()).await?;
    tracing::info!(host = %host, port, user = %user, "SSH connection ready");
    if let Some(path) = &remote_helper {
        let helper = helper::upload(&connection, path).await?;
        connection.set_remote_helper(helper);
    }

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
        Some(Command::Profile(_)) => {
            let profile = profile_config.context("profile configuration was not loaded")?;
            profile::run(connection.clone(), profile.tasks, user).await
        }
        Some(Command::Sftp(args)) => {
            let shutdown = Shutdown::new();
            let task = sftp_command::run(connection.clone(), args, shutdown.signal());
            runtime::run_single(connection.clone(), shutdown, task).await
        }
        Some(Command::Internal(_)) => {
            unreachable!("internal commands are handled before connecting")
        }
    };

    connection.disconnect().await;
    result
}
