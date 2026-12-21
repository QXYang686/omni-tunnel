use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use tokio::task::JoinSet;
use tracing::Instrument;

use super::{agent, exec, forward, shell, watchdog};
use crate::runtime::{Shutdown, ShutdownSignal};
use crate::spec::{ForwardRule, JumpHosts};
use crate::ssh::Connection;
use crate::stdio::IoStreams;
use crate::terminal::Console;

const DEFAULT_WATCHDOG_INTERVAL: u64 = 5;
const DEFAULT_WATCHDOG_COUNT: u32 = 3;

pub struct ProfileConfig {
    pub connection: Option<ConnectionConfig>,
    pub tasks: Vec<TaskSpec>,
}

pub struct ConnectionConfig {
    pub host: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Vec<PathBuf>,
    pub password: Option<String>,
    pub jump: Option<JumpHosts>,
    pub remote_helper: Option<PathBuf>,
}

#[derive(Clone)]
pub enum TaskSpec {
    Exec {
        command: String,
    },
    Shell,
    Agent {
        identity_file: Vec<PathBuf>,
        use_local_agent: bool,
    },
    Forward {
        local: Vec<ForwardRule>,
        remote: Vec<ForwardRule>,
    },
    Watchdog {
        interval: u64,
        count: u32,
    },
}

impl TaskSpec {
    fn kind(&self) -> &'static str {
        match self {
            Self::Exec { .. } => "exec",
            Self::Shell => "shell",
            Self::Agent { .. } => "agent",
            Self::Forward { .. } => "forward",
            Self::Watchdog { .. } => "watchdog",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
    connection: Option<RawConnection>,
    #[serde(default)]
    tasks: Vec<RawTask>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConnection {
    host: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    #[serde(default)]
    identity_file: Vec<PathBuf>,
    password: Option<String>,
    jump: Option<String>,
    remote_helper: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum RawTask {
    Exec {
        command: String,
    },
    Shell,
    Agent {
        #[serde(default)]
        identity_file: Vec<PathBuf>,
        #[serde(default)]
        agent: bool,
    },
    Forward {
        #[serde(default)]
        local: Vec<String>,
        #[serde(default)]
        remote: Vec<String>,
    },
    Watchdog {
        #[serde(default = "default_watchdog_interval")]
        interval: u64,
        #[serde(default = "default_watchdog_count")]
        count: u32,
    },
}

fn default_watchdog_interval() -> u64 {
    DEFAULT_WATCHDOG_INTERVAL
}

fn default_watchdog_count() -> u32 {
    DEFAULT_WATCHDOG_COUNT
}

#[tracing::instrument(skip_all, fields(path = %path.display()), level = "debug")]
pub fn load(path: &Path) -> Result<ProfileConfig> {
    let contents = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read profile {}", path.display()))?;
    let raw: RawProfile = toml::from_str(&contents)
        .with_context(|| format!("failed to parse profile {}", path.display()))?;
    let base_dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let connection = raw
        .connection
        .map(|connection| parse_connection(connection, base_dir))
        .transpose()?;
    let mut tasks = Vec::with_capacity(raw.tasks.len());
    for (index, raw_task) in raw.tasks.into_iter().enumerate() {
        let task = parse_task(raw_task, base_dir)
            .with_context(|| format!("invalid task {} in {}", index + 1, path.display()))?;
        tasks.push(task);
    }

    validate_tasks(&tasks)?;
    tracing::debug!(
        path = %path.display(),
        tasks = tasks.len(),
        "loaded profile configuration"
    );
    Ok(ProfileConfig { connection, tasks })
}

fn parse_connection(raw: RawConnection, base_dir: &Path) -> Result<ConnectionConfig> {
    if raw.host.as_deref() == Some("") {
        bail!("connection.host must not be empty");
    }
    if raw.user.as_deref() == Some("") {
        bail!("connection.user must not be empty");
    }
    if raw.port == Some(0) {
        bail!("connection.port must be greater than zero");
    }
    let jump = match raw.jump {
        Some(value) => Some(
            value
                .parse::<JumpHosts>()
                .map_err(|error| anyhow!("invalid connection.jump: {error}"))?,
        ),
        None => None,
    };
    let identity_file = raw
        .identity_file
        .into_iter()
        .map(|path| resolve_path(base_dir, path))
        .collect();
    let remote_helper = raw.remote_helper.map(|path| resolve_path(base_dir, path));

    Ok(ConnectionConfig {
        host: raw.host,
        user: raw.user,
        port: raw.port,
        identity_file,
        password: raw.password,
        jump,
        remote_helper,
    })
}

fn parse_task(raw: RawTask, base_dir: &Path) -> Result<TaskSpec> {
    match raw {
        RawTask::Exec { command } => {
            if command.trim().is_empty() {
                bail!("exec command must not be empty");
            }
            Ok(TaskSpec::Exec { command })
        }
        RawTask::Shell => Ok(TaskSpec::Shell),
        RawTask::Agent {
            identity_file,
            agent,
        } => {
            if identity_file.is_empty() && !agent {
                bail!("agent task requires identity_file or agent = true");
            }
            let identity_file = identity_file
                .into_iter()
                .map(|path| resolve_path(base_dir, path))
                .collect();
            Ok(TaskSpec::Agent {
                identity_file,
                use_local_agent: agent,
            })
        }
        RawTask::Forward { local, remote } => {
            let local = parse_forward_rules(local, "local")?;
            let remote = parse_forward_rules(remote, "remote")?;
            if local.is_empty() && remote.is_empty() {
                bail!("forward task requires at least one local or remote rule");
            }
            Ok(TaskSpec::Forward { local, remote })
        }
        RawTask::Watchdog { interval, count } => {
            if interval == 0 {
                bail!("watchdog interval must be greater than zero");
            }
            Ok(TaskSpec::Watchdog { interval, count })
        }
    }
}

fn parse_forward_rules(rules: Vec<String>, direction: &str) -> Result<Vec<ForwardRule>> {
    rules
        .into_iter()
        .map(|rule| {
            rule.parse::<ForwardRule>()
                .map_err(|error| anyhow!("invalid {direction} forward rule '{rule}': {error}"))
        })
        .collect()
}

fn validate_tasks(tasks: &[TaskSpec]) -> Result<()> {
    if tasks.is_empty() {
        bail!("profile must contain at least one task");
    }

    let stdio_tasks = tasks
        .iter()
        .filter(|task| matches!(task, TaskSpec::Exec { .. } | TaskSpec::Shell))
        .count();
    if stdio_tasks > 1 {
        bail!("at most one exec or shell task is allowed in a profile");
    }

    let agent_tasks = tasks
        .iter()
        .filter(|task| matches!(task, TaskSpec::Agent { .. }))
        .count();
    if agent_tasks > 1 {
        bail!("at most one agent task is allowed in a profile");
    }

    Ok(())
}

fn resolve_path(base_dir: &Path, path: PathBuf) -> PathBuf {
    let path = expand_home(path);
    if path.is_absolute() {
        path
    } else {
        base_dir.join(path)
    }
}

fn expand_home(path: PathBuf) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    path
}

#[tracing::instrument(skip_all, fields(tasks = tasks.len()), level = "info")]
pub async fn run(
    connection: Connection,
    tasks: Vec<TaskSpec>,
    user: String,
    mut parent_shutdown: ShutdownSignal,
) -> Result<u8> {
    let shutdown = Shutdown::new();
    let mut join_set = JoinSet::new();

    for (index, task) in tasks.into_iter().enumerate() {
        let label = format!("task {} ({})", index + 1, task.kind());
        let span = tracing::info_span!("profile_task", task = %label, kind = task.kind());
        let task_connection = connection.clone();
        let signal = shutdown.signal();
        let user = user.clone();

        join_set.spawn(
            async move {
                tracing::debug!(task = %label, "profile task started");
                let result = match task {
                    TaskSpec::Exec { command } => {
                        exec::run(task_connection, command, IoStreams::stdio(), signal).await
                    }
                    TaskSpec::Shell => {
                        shell::run(task_connection, IoStreams::stdio(), Some(Console), signal).await
                    }
                    TaskSpec::Agent {
                        identity_file,
                        use_local_agent,
                    } => {
                        agent::run(
                            task_connection,
                            identity_file,
                            use_local_agent,
                            user,
                            tokio::io::stderr(),
                            signal,
                        )
                        .await
                    }
                    TaskSpec::Forward { local, remote } => {
                        forward::run(task_connection, local, remote, tokio::io::stderr(), signal)
                            .await
                    }
                    TaskSpec::Watchdog { interval, count } => {
                        watchdog::run(task_connection, interval, count, signal).await
                    }
                };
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
