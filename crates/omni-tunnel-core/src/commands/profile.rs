use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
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

/// Editable on-disk profile document.
///
/// This mirrors the TOML schema and is used by frontends that edit profiles
/// without hand-writing TOML. Paths stay exactly as written (including `~` and
/// relative paths); [`validate_document`] resolves them against the profile's
/// directory.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDocument {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<ConnectionDocument>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<TaskDocument>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionDocument {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub identity_file: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jump: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentSetting>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum TaskDocument {
    Exec {
        command: String,
    },
    Shell,
    Agent {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        identity_file: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<AgentSetting>,
    },
    Forward {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        local: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remote: Vec<String>,
    },
    Watchdog {
        #[serde(default = "default_watchdog_interval")]
        interval: u64,
        #[serde(default = "default_watchdog_count")]
        count: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AgentSetting {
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
    let document = load_document(path)?;
    let base_dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    decode_document(document, base_dir, path)
        .with_context(|| format!("failed to parse profile {}", path.display()))
}

/// Reads a profile file as an editable document without resolving paths.
pub fn load_document(path: &Path) -> Result<ProfileDocument> {
    let contents = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read profile {}", path.display()))?;
    toml::from_str(&contents).with_context(|| format!("failed to parse profile {}", path.display()))
}

/// Validates a document using `path` only to resolve relative paths and to
/// label errors.
pub fn validate_document(path: &Path, document: &ProfileDocument) -> Result<ProfileConfig> {
    let base_dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    decode_document(document.clone(), base_dir, path)
        .with_context(|| format!("failed to parse profile {}", path.display()))
}

/// Serializes a document to TOML without validating it.
pub fn document_to_toml(document: &ProfileDocument) -> Result<String> {
    toml::to_string_pretty(document).context("failed to serialize profile configuration")
}

/// Validates and writes a profile document to `path`.
pub fn save_document(path: &Path, document: &ProfileDocument) -> Result<()> {
    validate_document(path, document)?;
    let contents = document_to_toml(document)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    std::fs::write(path, contents)
        .with_context(|| format!("failed to write profile {}", path.display()))?;
    Ok(())
}

fn decode_document(
    document: ProfileDocument,
    base_dir: &Path,
    path: &Path,
) -> Result<ProfileConfig> {
    let connection = document
        .connection
        .map(|connection| parse_connection(connection, base_dir))
        .transpose()?;
    let mut tasks = Vec::with_capacity(document.tasks.len());
    for (index, raw_task) in document.tasks.into_iter().enumerate() {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSourceKind {
    Directory,
    SingleFile,
    Manifest,
}

/// Expands `~` and determines whether `source` is a directory, a single
/// profile file, or a manifest.
pub fn resolve_source(source: &Path) -> Result<(PathBuf, ProfileSourceKind)> {
    let expanded = expand_home(source.to_path_buf());
    let metadata = std::fs::metadata(&expanded)
        .with_context(|| format!("failed to read profile source {}", expanded.display()))?;
    if metadata.is_dir() {
        return Ok((expanded, ProfileSourceKind::Directory));
    }
    if !metadata.is_file() {
        bail!(
            "profile source {} is neither a file nor a directory",
            expanded.display()
        );
    }
    let contents = std::fs::read_to_string(&expanded)
        .with_context(|| format!("failed to read profile file {}", expanded.display()))?;
    let document: toml::Value = toml::from_str(&contents)
        .with_context(|| format!("failed to parse TOML file {}", expanded.display()))?;
    let is_manifest = document
        .as_table()
        .is_some_and(|table| table.contains_key("profiles"));
    let kind = if is_manifest {
        ProfileSourceKind::Manifest
    } else {
        ProfileSourceKind::SingleFile
    };
    Ok((expanded, kind))
}

pub fn source_kind(source: &Path) -> Result<ProfileSourceKind> {
    Ok(resolve_source(source)?.1)
}

/// Appends a profile reference to an existing manifest, preserving the
/// existing text (including comments).
pub fn append_manifest_profile(
    manifest: &Path,
    name: Option<&str>,
    profile_path: &Path,
) -> Result<()> {
    #[derive(Serialize)]
    struct ManifestEntry<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<&'a str>,
        path: String,
    }

    let base_dir = manifest
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let path = profile_path
        .strip_prefix(base_dir)
        .unwrap_or(profile_path)
        .to_string_lossy()
        .into_owned();
    let entry = ManifestEntry {
        name: name.map(str::trim).filter(|name| !name.is_empty()),
        path,
    };
    let mut contents = std::fs::read_to_string(manifest)
        .with_context(|| format!("failed to read profile manifest {}", manifest.display()))?;
    if !contents.is_empty() && !contents.ends_with('\n') {
        contents.push('\n');
    }
    if !contents.is_empty() {
        contents.push('\n');
    }
    contents.push_str("[[profiles]]\n");
    contents
        .push_str(&toml::to_string(&entry).context("failed to serialize profile manifest entry")?);
    if !contents.ends_with('\n') {
        contents.push('\n');
    }
    std::fs::write(manifest, contents)
        .with_context(|| format!("failed to write profile manifest {}", manifest.display()))?;
    Ok(())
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

fn parse_connection(raw: ConnectionDocument, base_dir: &Path) -> Result<ConnectionConfig> {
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
        None | Some(AgentSetting::Enabled(true)) => LocalAgentConfig::Default,
        Some(AgentSetting::Enabled(false)) => LocalAgentConfig::Disabled,
        Some(AgentSetting::Path(path)) if path.is_empty() => {
            bail!("connection agent socket/pipe path must not be empty");
        }
        Some(AgentSetting::Path(path)) => LocalAgentConfig::Path(path),
    };
    let identity_file = raw
        .identity_file
        .into_iter()
        .map(PathBuf::from)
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

fn parse_task(raw: TaskDocument, base_dir: &Path) -> Result<TaskSpec> {
    match raw {
        TaskDocument::Exec { command } => {
            if command.trim().is_empty() {
                bail!("exec command must not be empty");
            }
            Ok(TaskSpec::Exec { command })
        }
        TaskDocument::Shell => Ok(TaskSpec::Shell),
        TaskDocument::Agent {
            identity_file,
            agent,
        } => {
            let local_agent = match agent {
                None | Some(AgentSetting::Enabled(false)) => LocalAgentConfig::Disabled,
                Some(AgentSetting::Enabled(true)) => LocalAgentConfig::Default,
                Some(AgentSetting::Path(path)) if path.is_empty() => {
                    bail!("agent task socket/pipe path must not be empty");
                }
                Some(AgentSetting::Path(path)) => LocalAgentConfig::Path(path),
            };
            if identity_file.is_empty() && local_agent == LocalAgentConfig::Disabled {
                bail!("agent task requires identity_file or agent = true/path");
            }
            let identity_file = identity_file
                .into_iter()
                .map(PathBuf::from)
                .map(|path| resolve_path(base_dir, path))
                .collect();
            Ok(TaskSpec::Agent {
                identity_file,
                local_agent,
            })
        }
        TaskDocument::Forward { local, remote } => {
            let local = parse_forward_rules(local, "local")?;
            let remote = parse_forward_rules(remote, "remote")?;
            if local.is_empty() && remote.is_empty() {
                bail!("forward task requires at least one local or remote rule");
            }
            Ok(TaskSpec::Forward { local, remote })
        }
        TaskDocument::Watchdog { interval, count } => {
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

    fn parse_connection_agent(agent: Option<AgentSetting>) -> Result<ConnectionConfig> {
        parse_connection(
            ConnectionDocument {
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
            parse_connection_agent(Some(AgentSetting::Path("/tmp/agent.sock".to_owned())))
                .expect("connection should parse");
        assert_eq!(
            connection.agent,
            LocalAgentConfig::Path("/tmp/agent.sock".to_owned())
        );

        let connection = parse_connection_agent(Some(AgentSetting::Enabled(false)))
            .expect("connection should parse");
        assert_eq!(connection.agent, LocalAgentConfig::Disabled);
    }

    #[test]
    fn connection_agent_rejects_empty_path() {
        let error = match parse_connection_agent(Some(AgentSetting::Path(String::new()))) {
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

    #[test]
    fn document_round_trips_through_toml() {
        let document = ProfileDocument {
            connection: Some(ConnectionDocument {
                host: Some("example.com".to_owned()),
                user: Some("alice".to_owned()),
                port: Some(2222),
                identity_file: vec!["~/.ssh/id_ed25519".to_owned()],
                password: Some("secret".to_owned()),
                jump: Some("alice@jump.example.com".to_owned()),
                agent: Some(AgentSetting::Path("/tmp/agent.sock".to_owned())),
            }),
            tasks: vec![
                TaskDocument::Exec {
                    command: "echo ready".to_owned(),
                },
                TaskDocument::Agent {
                    identity_file: vec!["~/.ssh/id_ed25519".to_owned()],
                    agent: Some(AgentSetting::Enabled(true)),
                },
                TaskDocument::Forward {
                    local: vec!["9000:127.0.0.1:9001".to_owned()],
                    remote: vec!["socks5://127.0.0.1:1081".to_owned()],
                },
                TaskDocument::Watchdog {
                    interval: 5,
                    count: 3,
                },
            ],
        };

        let toml_text = document_to_toml(&document).expect("document should serialize");
        let parsed: ProfileDocument = toml::from_str(&toml_text).expect("document should parse");
        let config = validate_document(Path::new("profile.toml"), &parsed)
            .expect("serialized document should validate");

        assert_eq!(
            config.connection.expect("connection").host.as_deref(),
            Some("example.com")
        );
        assert_eq!(config.tasks.len(), 4);
        assert_eq!(
            config.tasks.iter().map(TaskSpec::kind).collect::<Vec<_>>(),
            vec!["exec", "agent", "forward", "watchdog"]
        );
        assert!(toml_text.contains("[[tasks]]"), "{toml_text}");

        let shell_document = ProfileDocument {
            connection: None,
            tasks: vec![TaskDocument::Shell],
        };
        let shell_toml = document_to_toml(&shell_document).expect("shell should serialize");
        assert!(shell_toml.contains("type = \"shell\""), "{shell_toml}");
        let shell_parsed: ProfileDocument =
            toml::from_str(&shell_toml).expect("shell should parse");
        validate_document(Path::new("profile.toml"), &shell_parsed)
            .expect("shell document should validate");
    }

    #[test]
    fn save_document_validates_and_writes_editable_profile() {
        let temp = TempProfileDir::new("save");
        let path = temp.path().join("saved.toml");
        let document = ProfileDocument {
            connection: Some(ConnectionDocument {
                host: Some("example.com".to_owned()),
                user: Some("alice".to_owned()),
                port: None,
                identity_file: Vec::new(),
                password: None,
                jump: None,
                agent: Some(AgentSetting::Enabled(false)),
            }),
            tasks: vec![TaskDocument::Watchdog {
                interval: 4,
                count: 2,
            }],
        };

        save_document(&path, &document).expect("document should save");
        let loaded = load_document(&path).expect("document should load");
        let config = load(&path).expect("profile should load");

        assert_eq!(loaded, document);
        assert_eq!(config.tasks.len(), 1);
        assert!(matches!(
            config.tasks[0],
            TaskSpec::Watchdog {
                interval: 4,
                count: 2
            }
        ));
    }

    #[test]
    fn save_document_rejects_invalid_document_without_writing() {
        let temp = TempProfileDir::new("save-invalid");
        let path = temp.path().join("invalid.toml");
        let document = ProfileDocument::default();

        let error = save_document(&path, &document).expect_err("empty profile should be rejected");

        assert!(
            format!("{error:#}").contains("at least one task"),
            "{error:#}"
        );
        assert!(!path.exists());
    }

    #[test]
    fn append_manifest_profile_preserves_existing_text() {
        let temp = TempProfileDir::new("manifest-append");
        let existing = temp.write("profiles/alpha.toml", "x = 1\n");
        let manifest = temp.write(
            "manifest.toml",
            "# keep this comment\n[[profiles]]\npath = \"profiles/alpha.toml\"\n",
        );
        let added = temp.write("profiles/beta.toml", "x = 1\n");

        append_manifest_profile(&manifest, Some("Beta"), &added)
            .expect("manifest entry should append");

        let contents = std::fs::read_to_string(&manifest).expect("read manifest");
        assert!(contents.starts_with("# keep this comment\n"), "{contents}");
        let profiles = load_set(&manifest).expect("manifest should load");
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].path, existing);
        assert_eq!(profiles[1].name, "Beta");
        assert_eq!(profiles[1].path, added);
    }

    #[test]
    fn example_configs_are_valid() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let config = load(&root.join("config.example.toml"))
            .expect("config.example.toml should be a valid profile");
        let profiles = load_set(&root.join("profiles.example.toml"))
            .expect("profiles.example.toml should be a valid manifest");

        assert_eq!(config.tasks.len(), 4);
        assert_eq!(profiles.len(), 3);
    }
}
