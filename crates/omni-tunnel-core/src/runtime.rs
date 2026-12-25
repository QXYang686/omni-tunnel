use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::Instrument;

use crate::ssh::Connection;

const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

pub struct Shutdown {
    tx: Arc<watch::Sender<bool>>,
}

/// Receives user-visible runtime events without depending on a particular
/// frontend. The CLI prints these to stderr; the GUI forwards them to its
/// event loop.
pub trait Reporter: Send + Sync + 'static {
    fn connected(&self) {}
    fn reconnecting(&self, delay: Duration);
    fn reconnected(&self);
    fn reconnect_failed(&self, error: &anyhow::Error);
    fn task_started(&self, _label: &str, _kind: &str) {}
    fn task_finished(&self, _label: &str, _result: &Result<u8, String>) {}
}

impl Shutdown {
    pub fn new() -> Self {
        let (tx, _) = watch::channel(false);
        Self { tx: Arc::new(tx) }
    }

    pub fn signal(&self) -> ShutdownSignal {
        ShutdownSignal {
            rx: self.tx.subscribe(),
        }
    }

    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct ShutdownSignal {
    rx: watch::Receiver<bool>,
}

impl ShutdownSignal {
    pub async fn cancelled(&mut self) {
        if *self.rx.borrow() {
            return;
        }
        while self.rx.changed().await.is_ok() {
            if *self.rx.borrow() {
                return;
            }
        }
    }
}

pub async fn run_single<F>(connection: Connection, shutdown: Shutdown, task: F) -> Result<u8>
where
    F: Future<Output = Result<u8>> + Send + 'static,
{
    let span = connection.span();
    run_single_inner(connection, shutdown, task)
        .instrument(span)
        .await
}

async fn run_single_inner<F>(connection: Connection, shutdown: Shutdown, task: F) -> Result<u8>
where
    F: Future<Output = Result<u8>> + Send + 'static,
{
    let mut tasks = JoinSet::new();
    tasks.spawn(task.instrument(connection.span()));
    let closed = connection.wait_closed();
    tokio::pin!(closed);
    let mut task_result = None;

    let control_result = tokio::select! {
        result = tokio::signal::ctrl_c() => {
            tracing::debug!("Ctrl-C received; stopping command");
            result.context("failed to listen for Ctrl-C").map(|()| 0)
        }
        result = &mut closed => result.map(|()| 0),
        joined = tasks.join_next() => {
            tracing::debug!("command task completed");
            task_result = Some(joined);
            Ok(0)
        }
    };

    shutdown.cancel();

    match task_result {
        Some(Some(joined)) => match joined {
            Ok(result) => result,
            Err(err) => Err(anyhow!("command task failed: {err}")),
        },
        Some(None) => Err(anyhow!("command task ended unexpectedly")),
        None => {
            match tokio::time::timeout(Duration::from_secs(2), async {
                while tasks.join_next().await.is_some() {}
            })
            .await
            {
                Ok(()) => {}
                Err(_) => {
                    tracing::debug!("command task did not stop in time; aborting");
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                }
            }
            control_result
        }
    }
}

enum AttemptResult {
    Interrupted,
    Lost,
    Finished(Result<u8>),
}

/// Run a long-lived command and reconnect/restart it whenever the SSH
/// connection is lost. Only failures after a successful initial connection
/// trigger reconnects.
pub async fn run_persistent<C, CF, S, SF>(
    mut connect: C,
    mut start: S,
    reporter: Arc<dyn Reporter>,
) -> Result<u8>
where
    C: FnMut() -> CF,
    CF: Future<Output = Result<Connection>>,
    S: FnMut(Connection, ShutdownSignal) -> SF,
    SF: Future<Output = Result<u8>> + Send + 'static,
{
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut connection = tokio::select! {
        _ = &mut ctrl_c => {
            tracing::debug!("Ctrl-C received while connecting");
            return Ok(0);
        }
        result = connect() => result?,
    };
    reporter.connected();
    let mut retry_delay = INITIAL_RETRY_DELAY;
    let mut reconnect_attempts = 0u32;

    loop {
        let attempt = {
            enum Outcome {
                Interrupted,
                Lost,
                Finished(Option<Result<Result<u8>, tokio::task::JoinError>>),
            }

            let shutdown = Shutdown::new();
            let mut tasks = JoinSet::new();
            let connection_span = connection.span();
            tasks.spawn(
                start(connection.clone(), shutdown.signal()).instrument(connection_span.clone()),
            );
            let closed = connection.wait_closed().instrument(connection_span);
            tokio::pin!(closed);

            let outcome = tokio::select! {
                _ = &mut ctrl_c => Outcome::Interrupted,
                _ = &mut closed => Outcome::Lost,
                joined = tasks.join_next() => Outcome::Finished(joined),
            };
            let task_finished = matches!(&outcome, Outcome::Finished(_));
            let mut connection_lost = matches!(&outcome, Outcome::Lost);
            if matches!(&outcome, Outcome::Finished(_)) {
                connection_lost = connection.is_closed().await;
            }

            shutdown.cancel();
            if task_finished {
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
            } else {
                match tokio::time::timeout(Duration::from_secs(2), async {
                    while tasks.join_next().await.is_some() {}
                })
                .await
                {
                    Ok(()) => {}
                    Err(_) => {
                        tracing::debug!("command task did not stop in time; aborting");
                        tasks.abort_all();
                        while tasks.join_next().await.is_some() {}
                    }
                }
            }

            let attempt = match outcome {
                Outcome::Interrupted => AttemptResult::Interrupted,
                Outcome::Lost => AttemptResult::Lost,
                Outcome::Finished(joined) if !connection_lost => {
                    let result = match joined {
                        Some(Ok(result)) => result,
                        Some(Err(err)) => Err(anyhow!("command task failed: {err}")),
                        None => Err(anyhow!("command task did not produce a result")),
                    };
                    AttemptResult::Finished(result)
                }
                Outcome::Finished(joined) => {
                    match joined {
                        Some(Err(err)) => {
                            tracing::debug!(
                                error = %err,
                                "command task failed as the connection closed"
                            );
                        }
                        _ => {
                            tracing::debug!("command finished while the connection was closed");
                        }
                    }
                    AttemptResult::Lost
                }
            };

            connection.disconnect().instrument(connection.span()).await;
            attempt
        };

        match attempt {
            AttemptResult::Interrupted => {
                tracing::debug!("Ctrl-C received; stopping persistent command");
                return Ok(0);
            }
            AttemptResult::Finished(result) => return result,
            AttemptResult::Lost => {}
        }

        loop {
            reconnect_attempts = reconnect_attempts.saturating_add(1);
            tracing::debug!(
                attempt = reconnect_attempts,
                delay = ?retry_delay,
                "waiting before reconnecting"
            );
            reporter.reconnecting(retry_delay);
            tokio::select! {
                _ = &mut ctrl_c => {
                    tracing::debug!("Ctrl-C received while waiting to reconnect");
                    return Ok(0);
                }
                _ = tokio::time::sleep(retry_delay) => {}
            }
            retry_delay = (retry_delay * 2).min(MAX_RETRY_DELAY);

            let result = tokio::select! {
                _ = &mut ctrl_c => {
                    tracing::debug!("Ctrl-C received while reconnecting");
                    return Ok(0);
                }
                result = connect() => result,
            };
            match result {
                Ok(new_connection) => {
                    tracing::info!(attempt = reconnect_attempts, "reconnected");
                    reporter.reconnected();
                    retry_delay = INITIAL_RETRY_DELAY;
                    reconnect_attempts = 0;
                    connection = new_connection;
                    break;
                }
                Err(err) => {
                    tracing::debug!(
                        attempt = reconnect_attempts,
                        error = %err,
                        "reconnect attempt failed"
                    );
                    reporter.reconnect_failed(&err);
                }
            }
        }
    }
}
