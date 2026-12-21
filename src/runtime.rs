use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::ssh::Connection;

pub struct Shutdown {
    tx: Arc<watch::Sender<bool>>,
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

#[tracing::instrument(skip_all, level = "debug")]
pub async fn run_idle(connection: &Connection) -> Result<u8> {
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            result.context("failed to listen for Ctrl-C")?;
            tracing::debug!("Ctrl-C received");
            Ok(0)
        }
        result = connection.wait_closed() => result.map(|()| 0),
    }
}

#[tracing::instrument(skip_all, level = "debug")]
pub async fn run_single<F>(connection: Connection, shutdown: Shutdown, task: F) -> Result<u8>
where
    F: Future<Output = Result<u8>> + Send + 'static,
{
    let mut tasks = JoinSet::new();
    tasks.spawn(task);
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
