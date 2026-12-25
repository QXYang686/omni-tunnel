use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use tokio::task::JoinSet;
use tracing::Instrument;

use super::{ProfileIo, TaskSpec};
use crate::commands::{agent, exec, forward, shell, watchdog};
use crate::runtime::{Reporter, Shutdown, ShutdownSignal};
use crate::ssh::Connection;

#[tracing::instrument(skip_all, fields(tasks = tasks.len()), level = "info")]
pub async fn run(
    connection: Connection,
    tasks: Vec<TaskSpec>,
    user: String,
    io: ProfileIo,
    reporter: Arc<dyn Reporter>,
    mut parent_shutdown: ShutdownSignal,
) -> Result<u8> {
    let shutdown = Shutdown::new();
    let mut join_set = JoinSet::new();

    for (index, task) in tasks.into_iter().enumerate() {
        let kind = task.kind();
        let label = format!("task {} ({kind})", index + 1);
        let span = tracing::info_span!("profile_task", task = %label, kind);
        let task_connection = connection.clone();
        let signal = shutdown.signal();
        let user = user.clone();
        let task_io = io.clone();
        let task_reporter = reporter.clone();
        let task_label = label.clone();

        join_set.spawn(
            async move {
                tracing::debug!(task = %label, "profile task started");
                task_reporter.task_started(&task_label, kind);
                let result = match task {
                    TaskSpec::Exec { command } => {
                        exec::run(task_connection, command, task_io.make_stdio(), signal).await
                    }
                    TaskSpec::Shell => {
                        shell::run(
                            task_connection,
                            task_io.make_stdio(),
                            task_io.console(),
                            signal,
                        )
                        .await
                    }
                    TaskSpec::Agent {
                        identity_file,
                        local_agent,
                    } => {
                        agent::run(
                            task_connection,
                            identity_file,
                            local_agent,
                            user,
                            task_io.make_stderr(),
                            signal,
                        )
                        .await
                    }
                    TaskSpec::Forward { local, remote } => {
                        forward::run(
                            task_connection,
                            local,
                            remote,
                            task_io.make_stderr(),
                            signal,
                        )
                        .await
                    }
                    TaskSpec::Watchdog { interval, count } => {
                        watchdog::run(task_connection, interval, count, signal).await
                    }
                };
                let outcome = match &result {
                    Ok(code) => Ok(*code),
                    Err(err) => Err(format!("{err:#}")),
                };
                task_reporter.task_finished(&task_label, &outcome);
                tracing::debug!(
                    task = %label,
                    outcome = ?result.as_ref().map(|code| *code),
                    "profile task finished"
                );
                (label, result)
            }
            .instrument(span),
        );
    }

    let closed = connection.wait_closed();
    tokio::pin!(closed);
    let outcome: Result<u8> = loop {
        tokio::select! {
            _ = parent_shutdown.cancelled() => {
                tracing::debug!("profile stopping: shutdown requested");
                break Ok(0);
            }
            result = &mut closed => {
                tracing::debug!("profile stopping: SSH connection closed");
                break result.map(|()| 0);
            }
            joined = join_set.join_next(), if !join_set.is_empty() => {
                match joined {
                    Some(Ok((_label, Ok(0)))) => {
                        if join_set.is_empty() {
                            break Ok(0);
                        }
                    }
                    Some(Ok((label, Ok(code)))) => {
                        tracing::debug!(task = %label, code, "profile task returned non-zero status");
                        break Ok(code);
                    }
                    Some(Ok((label, Err(err)))) => {
                        tracing::debug!(task = %label, error = %err, "profile task failed");
                        break Err(err).context(format!("profile {label} failed"));
                    }
                    Some(Err(join_error)) => {
                        tracing::debug!(error = %join_error, "profile task join failed");
                        break Err(anyhow!("profile task failed: {join_error}"));
                    }
                    None => break Ok(0),
                }
            }
        }
    };

    shutdown.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while join_set.join_next().await.is_some() {}
    })
    .await;
    join_set.abort_all();
    while join_set.join_next().await.is_some() {}

    outcome
}
