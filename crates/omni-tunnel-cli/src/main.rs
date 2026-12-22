mod cli;
mod internal;
mod sftp_command;

use std::io::IsTerminal;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;
use tokio::io::AsyncWriteExt;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::fmt::format::FmtSpan;

use cli::{Cli, Command, parse_destination};
use omni_tunnel_core::commands::{agent, exec, forward, profile, shell, watchdog};
use omni_tunnel_core::connect::{ConnectionTarget, connector, establish_connection};
use omni_tunnel_core::runtime::{self, Reporter, Shutdown};
use omni_tunnel_core::ssh::auth;
use omni_tunnel_core::{stdio, terminal};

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
    let builder = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_span_events(FmtSpan::NEW | FmtSpan::CLOSE)
        .with_thread_ids(true);
    if verbosity >= 2 {
        builder.with_file(true).with_line_number(true).init();
    } else {
        builder.init();
    }
}

struct StderrReporter;

impl Reporter for StderrReporter {
    fn reconnecting(&self, delay: Duration) {
        eprintln!(
            "omni-tunnel: connection lost; reconnecting in {:.1}s",
            delay.as_secs_f64()
        );
    }

    fn reconnected(&self) {
        eprintln!("omni-tunnel: reconnected");
    }

    fn reconnect_failed(&self, error: &anyhow::Error) {
        eprintln!("omni-tunnel: reconnect failed: {error:#}");
    }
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

    let target = ConnectionTarget {
        host,
        port,
        user: user.clone(),
        identity_file,
        password,
        jump,
        remote_helper,
    };
    let reporter: Arc<dyn Reporter> = Arc::new(StderrReporter);

    match cli.command {
        None => {
            let connect = connector(target.clone());
            let idle_user = user.clone();
            runtime::run_persistent(
                connect,
                move |connection, mut shutdown| {
                    let user = idle_user.clone();
                    async move {
                        let mut stderr = tokio::io::stderr();
                        let (host, port) = {
                            let (host, port) = connection.endpoint();
                            (host.to_owned(), port)
                        };
                        stderr
                            .write_all(
                                format!(
                                    "connected to {user}@{host}:{port} (press Ctrl-C to exit)\n"
                                )
                                .as_bytes(),
                            )
                            .await?;
                        stderr.flush().await?;
                        shutdown.cancelled().await;
                        Ok(0)
                    }
                },
                reporter.clone(),
            )
            .await
        }
        Some(Command::Exec(args)) => {
            let connection = establish_connection(&target).await?;
            let shutdown = Shutdown::new();
            let task = exec::run(
                connection.clone(),
                args.command_string(),
                stdio::IoStreams::stdio(),
                shutdown.signal(),
            );
            let result = runtime::run_single(connection.clone(), shutdown, task).await;
            connection.disconnect().await;
            result
        }
        Some(Command::Shell) => {
            let connection = establish_connection(&target).await?;
            let shutdown = Shutdown::new();
            let task = shell::run(
                connection.clone(),
                stdio::IoStreams::stdio(),
                Some(terminal::Console),
                shutdown.signal(),
            );
            let result = runtime::run_single(connection.clone(), shutdown, task).await;
            connection.disconnect().await;
            result
        }
        Some(Command::Agent(args)) => {
            let connect = connector(target.clone());
            let identity_file = args.identity_file;
            let use_local_agent = args.agent;
            let agent_user = user.clone();
            runtime::run_persistent(
                connect,
                move |connection, shutdown| {
                    let identity_file = identity_file.clone();
                    let user = agent_user.clone();
                    async move {
                        agent::run(
                            connection,
                            identity_file,
                            use_local_agent,
                            user,
                            tokio::io::stderr(),
                            shutdown,
                        )
                        .await
                    }
                },
                reporter.clone(),
            )
            .await
        }
        Some(Command::Forward(args)) => {
            let connect = connector(target.clone());
            let local = args.local;
            let remote = args.remote;
            runtime::run_persistent(
                connect,
                move |connection, shutdown| {
                    let local = local.clone();
                    let remote = remote.clone();
                    async move {
                        forward::run(connection, local, remote, tokio::io::stderr(), shutdown).await
                    }
                },
                reporter.clone(),
            )
            .await
        }
        Some(Command::Watchdog(args)) => {
            let connect = connector(target.clone());
            let interval = args.interval.get();
            let count = args.count;
            runtime::run_persistent(
                connect,
                move |connection, shutdown| async move {
                    watchdog::run(connection, interval, count, shutdown).await
                },
                reporter.clone(),
            )
            .await
        }
        Some(Command::Profile(_)) => {
            let profile = profile_config.context("profile configuration was not loaded")?;
            let connect = connector(target.clone());
            let tasks = profile.tasks;
            let profile_user = user.clone();
            let profile_io = profile::ProfileIo::stdio();
            let profile_reporter = reporter.clone();
            runtime::run_persistent(connect, move |connection, shutdown| {
                let tasks = tasks.clone();
                let user = profile_user.clone();
                let io = profile_io.clone();
                let reporter = profile_reporter.clone();
                async move {
                    profile::run(connection, tasks, user, io, reporter, shutdown).await
                }
            }, reporter.clone())
            .await
        }
        Some(Command::Sftp(args)) => {
            let connection = establish_connection(&target).await?;
            let shutdown = Shutdown::new();
            let task = sftp_command::run(connection.clone(), args, shutdown.signal());
            let result = runtime::run_single(connection.clone(), shutdown, task).await;
            connection.disconnect().await;
            result
        }
        Some(Command::Internal(_)) => {
            unreachable!("internal commands are handled before connecting")
        }
    }
}
