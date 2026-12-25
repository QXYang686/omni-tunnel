use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use tokio::io::AsyncWrite;

use crate::connect::ConnectionTarget;
use crate::spec::{ForwardRule, JumpHosts};
use crate::ssh::agent::LocalAgentConfig;
use crate::stdio::IoStreams;
use crate::terminal::Terminal;

mod run;
pub use run::run;

const DEFAULT_WATCHDOG_INTERVAL: u64 = 5;
const DEFAULT_WATCHDOG_COUNT: u32 = 3;

pub type IoStreamsFactory = Arc<dyn Fn() -> IoStreams + Send + Sync>;
pub type StderrFactory = Arc<dyn Fn() -> Box<dyn AsyncWrite + Unpin + Send> + Send + Sync>;

/// Supplies the task-local I/O used by profile tasks.
///
/// The CLI uses the process stdio, stderr, and a local terminal. The GUI can
/// supply empty stdin, log writers, and no local terminal.
#[derive(Clone)]
pub struct ProfileIo {
    stdio: IoStreamsFactory,
    stderr: StderrFactory,
    terminal: Option<Arc<dyn Terminal>>,
}

impl ProfileIo {
    pub fn stdio(terminal: Option<Arc<dyn Terminal>>) -> Self {
        Self {
            stdio: Arc::new(IoStreams::stdio),
            stderr: Arc::new(|| Box::new(tokio::io::stderr())),
            terminal,
        }
    }

    pub fn new(
        stdio: IoStreamsFactory,
        stderr: StderrFactory,
        terminal: Option<Arc<dyn Terminal>>,
    ) -> Self {
        Self {
            stdio,
            stderr,
            terminal,
        }
    }

    fn make_stdio(&self) -> IoStreams {
        (self.stdio)()
    }

    fn make_stderr(&self) -> Box<dyn AsyncWrite + Unpin + Send> {
        (self.stderr)()
    }

    fn terminal(&self) -> Option<Arc<dyn Terminal>> {
        self.terminal.clone()
    }
}

pub struct ProfileConfig {
    pub connection: Option<ConnectionConfig>,
    pub tasks: Vec<TaskSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileReference {
    pub name: String,
    pub path: PathBuf,
}

pub struct ConnectionConfig {
    pub host: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Vec<PathBuf>,
    pub password: Option<String>,
    pub jump: Option<JumpHosts>,
    pub agent: LocalAgentConfig,
}

impl ConnectionConfig {
    /// Builds a connection target from a profile that fully specifies its connection.
    pub fn to_target(&self) -> Result<ConnectionTarget> {
        Ok(ConnectionTarget {
            host: self
                .host
                .clone()
                .context("profile connection.host is required")?,
            user: self
                .user
                .clone()
                .context("profile connection.user is required")?,
            port: self.port.unwrap_or(22),
            identity_file: self.identity_file.clone(),
            password: self.password.clone(),
            jump: self.jump.clone(),
            local_agent: self.agent.clone(),
        })
    }
}

#[derive(Clone)]
pub enum TaskSpec {
    Exec {
        command: String,
    },
    Shell,
    Agent {
        identity_file: Vec<PathBuf>,
        local_agent: LocalAgentConfig,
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
    pub fn kind(&self) -> &'static str {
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
struct RawProfileManifest {
    profiles: Vec<RawProfileReference>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfileReference {
    name: Option<String>,
    path: PathBuf,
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
    #[serde(default)]
    agent: Option<RawAgentSetting>,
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
        agent: Option<RawAgentSetting>,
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

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawAgentSetting {
    Enabled(bool),
    Path(String),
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

/// Resolves a profile source into a list of individual profiles.
///
/// A directory is scanned for its direct `*.toml` regular files. A single
/// TOML file containing a top-level `profiles` key is read as a manifest;
/// otherwise the file itself is returned as one profile.
pub fn load_set(source: &Path) -> Result<Vec<ProfileReference>> {
    let expanded = expand_home(source.to_path_buf());
    let source = expanded.as_path();
    let metadata = std::fs::metadata(source)
        .with_context(|| format!("failed to read profile source {}", source.display()))?;
    if metadata.is_dir() {
        load_directory(source)
    } else if metadata.is_file() {
        load_file(source)
    } else {
        bail!(
            "profile source {} is neither a file nor a directory",
            source.display()
        );
    }
}

fn load_directory(source: &Path) -> Result<Vec<ProfileReference>> {
    let entries = std::fs::read_dir(source)
        .with_context(|| format!("failed to read profile directory {}", source.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| {
            format!(
                "failed to read entry in profile directory {}",
                source.display()
            )
        })?;
        let file_type = entry.file_type().with_context(|| {
            format!(
                "failed to inspect {} in profile directory {}",
                entry.path().display(),
                source.display()
            )
        })?;
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        let is_toml = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("toml"));
        if is_toml {
            files.push(path);
        }
    }
    if files.is_empty() {
        bail!(
            "profile directory {} contains no .toml files",
            source.display()
        );
    }
    files.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
    Ok(files
        .into_iter()
        .map(|path| {
            let name = file_stem(&path)
                .or_else(|| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            ProfileReference { name, path }
        })
        .collect())
}

fn load_file(source: &Path) -> Result<Vec<ProfileReference>> {
    let contents = std::fs::read_to_string(source)
        .with_context(|| format!("failed to read profile file {}", source.display()))?;
    let document: toml::Value = toml::from_str(&contents)
        .with_context(|| format!("failed to parse TOML file {}", source.display()))?;
    let is_manifest = document
        .as_table()
        .is_some_and(|table| table.contains_key("profiles"));
    if !is_manifest {
        return Ok(vec![ProfileReference {
            name: file_stem(source).unwrap_or_else(|| "default".to_owned()),
            path: source.to_path_buf(),
        }]);
    }

    let manifest: RawProfileManifest = toml::from_str(&contents)
        .with_context(|| format!("failed to parse profile manifest {}", source.display()))?;
    if manifest.profiles.is_empty() {
        bail!(
            "profile manifest {} does not list any profiles",
            source.display()
        );
    }
    let base_dir = source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut profiles = Vec::with_capacity(manifest.profiles.len());
    let mut seen = HashSet::new();
    for (index, entry) in manifest.profiles.into_iter().enumerate() {
        if entry.path.as_os_str().is_empty() {
            bail!(
                "profile manifest {} entry {} has an empty path",
                source.display(),
                index + 1
            );
        }
        let path = resolve_path(base_dir, entry.path);
        if !seen.insert(path.clone()) {
            bail!(
                "profile manifest {} lists profile path {} more than once",
                source.display(),
                path.display()
            );
        }
        let name = entry
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| file_stem(&path).unwrap_or_else(|| "default".to_owned()));
        profiles.push(ProfileReference { name, path });
    }
    Ok(profiles)
}

fn file_stem(path: &Path) -> Option<String> {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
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
    let agent = match raw.agent {
        None | Some(RawAgentSetting::Enabled(true)) => LocalAgentConfig::Default,
        Some(RawAgentSetting::Enabled(false)) => LocalAgentConfig::Disabled,
        Some(RawAgentSetting::Path(path)) if path.is_empty() => {
            bail!("connection agent socket/pipe path must not be empty");
        }
        Some(RawAgentSetting::Path(path)) => LocalAgentConfig::Path(path),
    };
    let identity_file = raw
        .identity_file
        .into_iter()
        .map(|path| resolve_path(base_dir, path))
        .collect();
    Ok(ConnectionConfig {
        host: raw.host,
        user: raw.user,
        port: raw.port,
        identity_file,
        password: raw.password,
        jump,
        agent,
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
            let local_agent = match agent {
                None | Some(RawAgentSetting::Enabled(false)) => LocalAgentConfig::Disabled,
                Some(RawAgentSetting::Enabled(true)) => LocalAgentConfig::Default,
                Some(RawAgentSetting::Path(path)) if path.is_empty() => {
                    bail!("agent task socket/pipe path must not be empty");
                }
                Some(RawAgentSetting::Path(path)) => LocalAgentConfig::Path(path),
            };
            if identity_file.is_empty() && local_agent == LocalAgentConfig::Disabled {
                bail!("agent task requires identity_file or agent = true/path");
            }
            let identity_file = identity_file
                .into_iter()
                .map(|path| resolve_path(base_dir, path))
                .collect();
            Ok(TaskSpec::Agent {
                identity_file,
                local_agent,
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
        && let Some(home) = home_dir()
    {
        return home.join(rest);
    }
    path
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }

    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_connection_agent(agent: Option<RawAgentSetting>) -> Result<ConnectionConfig> {
        parse_connection(
            RawConnection {
                host: None,
                user: None,
                port: None,
                identity_file: Vec::new(),
                password: None,
                jump: None,
                agent,
            },
            Path::new("."),
        )
    }

    #[test]
    fn connection_agent_defaults_to_platform_default() {
        let connection = parse_connection_agent(None).expect("connection should parse");
        assert_eq!(connection.agent, LocalAgentConfig::Default);
    }

    #[test]
    fn connection_agent_accepts_socket_path_and_false() {
        let connection =
            parse_connection_agent(Some(RawAgentSetting::Path("/tmp/agent.sock".to_owned())))
                .expect("connection should parse");
        assert_eq!(
            connection.agent,
            LocalAgentConfig::Path("/tmp/agent.sock".to_owned())
        );

        let connection = parse_connection_agent(Some(RawAgentSetting::Enabled(false)))
            .expect("connection should parse");
        assert_eq!(connection.agent, LocalAgentConfig::Disabled);
    }

    #[test]
    fn connection_agent_rejects_empty_path() {
        let error = match parse_connection_agent(Some(RawAgentSetting::Path(String::new()))) {
            Err(error) => error,
            Ok(_) => panic!("empty agent path should be rejected"),
        };
        assert!(error.to_string().contains("must not be empty"));
    }

    struct TempProfileDir {
        path: PathBuf,
    }

    impl TempProfileDir {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};

            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            let path = std::env::temp_dir().join(format!(
                "omni-tunnel-profile-set-{}-{label}-{nanos}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::create_dir_all(&path).expect("create temp directory");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write(&self, relative: &str, contents: &str) -> PathBuf {
            let path = self.path.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create temp parent directory");
            }
            std::fs::write(&path, contents).expect("write temp file");
            path
        }
    }

    impl Drop for TempProfileDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn load_set_returns_single_profile_file() {
        let temp = TempProfileDir::new("single");
        let file = temp.write("my-profile.toml", "[[tasks]]\ntype = \"shell\"\n");

        let profiles = load_set(&file).expect("single profile file should load");

        assert_eq!(
            profiles,
            vec![ProfileReference {
                name: "my-profile".to_owned(),
                path: file,
            }]
        );
    }

    #[test]
    fn load_set_scans_directory_in_filename_order() {
        let temp = TempProfileDir::new("directory");
        let first = temp.write("a.TOML", "x = 1\n");
        let second = temp.write("b.toml", "x = 1\n");
        temp.write("ignored.txt", "x = 1\n");
        temp.write("nested/c.toml", "x = 1\n");
        std::fs::create_dir_all(temp.path().join("directory.toml"))
            .expect("create directory named like a profile");

        let profiles = load_set(temp.path()).expect("directory should load");

        assert_eq!(
            profiles,
            vec![
                ProfileReference {
                    name: "a".to_owned(),
                    path: first,
                },
                ProfileReference {
                    name: "b".to_owned(),
                    path: second,
                },
            ]
        );
    }

    #[test]
    fn load_set_reads_manifest_relative_paths_and_default_names() {
        let temp = TempProfileDir::new("manifest");
        temp.write("profiles/alpha.toml", "x = 1\n");
        temp.write("profiles/beta.toml", "x = 1\n");
        temp.write("profiles/gamma.toml", "x = 1\n");
        let absolute = temp.write("profiles/absolute.toml", "x = 1\n");
        let manifest = temp.write(
            "manifest.toml",
            &format!(
                "profiles = [\n\
                 {{ path = \"profiles/alpha.toml\" }},\n\
                 {{ name = \"custom\", path = \"profiles/beta.toml\" }},\n\
                 {{ name = \"\", path = \"profiles/gamma.toml\" }},\n\
                 {{ name = \"absolute\", path = {:?} }},\n\
                 ]\n",
                absolute.display().to_string()
            ),
        );

        let profiles = load_set(&manifest).expect("manifest should load");

        assert_eq!(
            profiles,
            vec![
                ProfileReference {
                    name: "alpha".to_owned(),
                    path: temp.path().join("profiles/alpha.toml"),
                },
                ProfileReference {
                    name: "custom".to_owned(),
                    path: temp.path().join("profiles/beta.toml"),
                },
                ProfileReference {
                    name: "gamma".to_owned(),
                    path: temp.path().join("profiles/gamma.toml"),
                },
                ProfileReference {
                    name: "absolute".to_owned(),
                    path: absolute,
                },
            ]
        );
    }

    #[test]
    fn load_set_rejects_directory_without_profiles() {
        let temp = TempProfileDir::new("empty-directory");

        let error = load_set(temp.path()).expect_err("empty directory should be rejected");
        let message = format!("{error:#}");

        assert!(message.contains("contains no .toml files"), "{message}");
        assert!(
            message.contains(&temp.path().display().to_string()),
            "{message}"
        );
    }

    #[test]
    fn load_set_rejects_empty_manifest() {
        let temp = TempProfileDir::new("empty-manifest");
        let manifest = temp.write("manifest.toml", "profiles = []\n");

        let error = load_set(&manifest).expect_err("empty manifest should be rejected");
        let message = format!("{error:#}");

        assert!(message.contains("does not list any profiles"), "{message}");
        assert!(
            message.contains(&manifest.display().to_string()),
            "{message}"
        );
    }

    #[test]
    fn load_set_rejects_manifest_with_empty_path() {
        let temp = TempProfileDir::new("manifest-empty-path");
        let manifest = temp.write(
            "manifest.toml",
            "profiles = [{ name = \"empty\", path = \"\" }]\n",
        );

        let error = load_set(&manifest).expect_err("empty manifest path should be rejected");
        let message = format!("{error:#}");

        assert!(message.contains("has an empty path"), "{message}");
        assert!(
            message.contains(&manifest.display().to_string()),
            "{message}"
        );
    }

    #[test]
    fn load_set_rejects_manifest_with_duplicate_path() {
        let temp = TempProfileDir::new("manifest-duplicate");
        let manifest = temp.write(
            "manifest.toml",
            "profiles = [{ path = \"a.toml\" }, { name = \"second\", path = \"a.toml\" }]\n",
        );

        let error = load_set(&manifest).expect_err("duplicate manifest path should be rejected");
        let message = format!("{error:#}");

        assert!(message.contains("more than once"), "{message}");
        assert!(
            message.contains(&manifest.display().to_string()),
            "{message}"
        );
    }
}
