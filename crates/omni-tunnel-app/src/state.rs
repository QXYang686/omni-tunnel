use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tracing::level_filters::LevelFilter;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileEntry {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunState {
    #[default]
    Stopped,
    Connecting,
    Running,
    Reconnecting,
    Error,
}

impl RunState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::Connecting => "Connecting",
            Self::Running => "Running",
            Self::Reconnecting => "Reconnecting",
            Self::Error => "Error",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Connecting | Self::Running | Self::Reconnecting)
    }
}

#[derive(Clone, Debug, Default)]
pub struct TaskStatus {
    pub label: String,
    pub kind: String,
    pub running: bool,
    pub last_code: Option<u8>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HostInfo {
    pub user: String,
    pub host: String,
    pub port: u16,
}

impl HostInfo {
    pub fn label(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EndpointSide {
    Local,
    Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlowProtocol {
    Tcp,
    Socks,
    Http,
    Web,
}

impl FlowProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Socks => "socks",
            Self::Http => "http",
            Self::Web => "web",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FlowInfo {
    pub protocol: FlowProtocol,
    pub listener_label: String,
    pub listener_side: EndpointSide,
    pub exit_label: String,
    pub exit_side: EndpointSide,
    pub exit_inside: bool,
    pub exit_is_egress: bool,
    pub target: HostInfo,
    /// Jump hosts in the order they are traversed from listener to exit.
    pub jumps: Vec<HostInfo>,
}

#[derive(Clone, Debug, Default)]
pub struct ProfileTopology {
    pub target: Option<HostInfo>,
    pub flows: Vec<FlowInfo>,
}

#[derive(Clone, Debug, Default)]
pub struct ProfileState {
    pub name: String,
    pub path: PathBuf,
    pub state: RunState,
    pub host: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub tasks: Vec<TaskStatus>,
    pub last_error: Option<String>,
    pub topology: Option<ProfileTopology>,
    /// Internal: identifies the live runtime session so that updates from an
    /// aborted or replaced session can be dropped. Public only so the state can
    /// be cloned freely.
    pub session_id: u64,
}

#[derive(Clone, Debug, Default)]
pub struct AppState {
    pub profiles: Vec<ProfileState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    pub(crate) fn as_level_filter(self) -> LevelFilter {
        match self {
            Self::Trace => LevelFilter::TRACE,
            Self::Debug => LevelFilter::DEBUG,
            Self::Info => LevelFilter::INFO,
            Self::Warn => LevelFilter::WARN,
            Self::Error => LevelFilter::ERROR,
        }
    }

    pub(crate) fn from_tracing(level: &tracing::Level) -> Self {
        match *level {
            tracing::Level::TRACE => Self::Trace,
            tracing::Level::DEBUG => Self::Debug,
            tracing::Level::INFO => Self::Info,
            tracing::Level::WARN => Self::Warn,
            tracing::Level::ERROR => Self::Error,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LogRecord {
    /// Time elapsed since the controller (and tracing subscriber) started.
    pub elapsed: Duration,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
    pub fields: Vec<(String, String)>,
    pub spans: Vec<String>,
    pub profile: Option<String>,
}

impl LogRecord {
    pub fn new(level: LogLevel, target: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            elapsed: elapsed_since_start(),
            level,
            target: target.into(),
            message: message.into(),
            fields: Vec::new(),
            spans: Vec::new(),
            profile: None,
        }
    }

    pub fn with_profile(mut self, profile: Option<String>) -> Self {
        self.profile = profile;
        self
    }
}

pub(crate) fn elapsed_since_start() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

#[derive(Clone, Debug)]
pub enum AppEvent {
    Log(LogRecord),
    StateChanged,
}
