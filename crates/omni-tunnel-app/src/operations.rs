//! Connection-oriented use cases shared by frontends.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use omni_tunnel_core::commands::profile::{ProfileConfig, ProfileIo};
use omni_tunnel_core::commands::{
    agent, exec, forward, profile as profile_command, shell, watchdog,
};
use omni_tunnel_core::connect::{ConnectionTarget, connector, establish_connection};
use omni_tunnel_core::runtime::{self, Reporter, Shutdown, ShutdownSignal};
use omni_tunnel_core::spec::ForwardRule;
use omni_tunnel_core::ssh::Connection;
use omni_tunnel_core::ssh::agent::LocalAgentConfig;
use omni_tunnel_core::stdio::IoStreams;
use omni_tunnel_core::terminal::Console;

pub(crate) async fn run_once<F, Fut>(target: &ConnectionTarget, task: F) -> Result<u8>
where
    F: FnOnce(Connection, ShutdownSignal) -> Fut,
    Fut: Future<Output = Result<u8>> + Send + 'static,
{
    let connection = establish_connection(target).await?;
    let shutdown = Shutdown::new();
    let task = task(connection.clone(), shutdown.signal());
    let result = runtime::run_single(connection.clone(), shutdown, task).await;
    connection.disconnect().await;
    result
}

pub async fn idle(
    target: &ConnectionTarget,
    user: &str,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    use tokio::io::AsyncWriteExt;

    let connect = connector(target.clone());
    let user = user.to_owned();
    runtime::run_persistent(
        connect,
        move |connection, mut shutdown| {
            let user = user.clone();
            async move {
                let mut stderr = tokio::io::stderr();
                let (host, port) = {
                    let (host, port) = connection.endpoint();
                    (host.to_owned(), port)
                };
                stderr
                    .write_all(
                        format!("connected to {user}@{host}:{port} (press Ctrl-C to exit)\n")
                            .as_bytes(),
                    )
                    .await?;
                stderr.flush().await?;
                shutdown.cancelled().await;
                Ok(0)
            }
        },
        reporter,
    )
    .await
}

pub async fn exec(target: &ConnectionTarget, command: String) -> Result<u8> {
    run_once(target, move |connection, signal| async move {
        exec::run(connection, command, IoStreams::stdio(), signal).await
    })
    .await
}

pub async fn shell(target: &ConnectionTarget) -> Result<u8> {
    run_once(target, move |connection, signal| async move {
        shell::run(connection, IoStreams::stdio(), Some(Console), signal).await
    })
    .await
}

pub async fn agent(
    target: &ConnectionTarget,
    user: &str,
    identity_file: Vec<PathBuf>,
    local_agent: LocalAgentConfig,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    let user = user.to_owned();
    runtime::run_persistent(
        connect,
        move |connection, shutdown| {
            let identity_file = identity_file.clone();
            let local_agent = local_agent.clone();
            let user = user.clone();
            async move {
                agent::run(
                    connection,
                    identity_file,
                    local_agent,
                    user,
                    tokio::io::stderr(),
                    shutdown,
                )
                .await
            }
        },
        reporter,
    )
    .await
}

pub async fn forward(
    target: &ConnectionTarget,
    local: Vec<ForwardRule>,
    remote: Vec<ForwardRule>,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    runtime::run_persistent(
        connect,
        move |connection, shutdown| {
            let local = local.clone();
            let remote = remote.clone();
            async move {
                forward::run(connection, local, remote, tokio::io::stderr(), shutdown).await
            }
        },
        reporter,
    )
    .await
}

pub async fn watchdog(
    target: &ConnectionTarget,
    interval: u64,
    count: u32,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    runtime::run_persistent(
        connect,
        move |connection, shutdown| async move {
            watchdog::run(connection, interval, count, shutdown).await
        },
        reporter,
    )
    .await
}

pub async fn profile(
    target: &ConnectionTarget,
    user: &str,
    profile_config: ProfileConfig,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    let tasks = profile_config.tasks;
    let profile_io = ProfileIo::stdio();
    let user = user.to_owned();
    let profile_reporter = reporter.clone();
    runtime::run_persistent(
        connect,
        move |connection, shutdown| {
            let tasks = tasks.clone();
            let user = user.clone();
            let io = profile_io.clone();
            let reporter = profile_reporter.clone();
            async move {
                profile_command::run(connection, tasks, user, io, reporter, shutdown).await
            }
        },
        reporter,
    )
    .await
}
