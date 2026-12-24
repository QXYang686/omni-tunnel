//! UI-agnostic application state and runtime controller.
//!
//! The desktop frontend talks to this crate through plain Rust state snapshots
//! and events. No UI toolkit types are exposed here, so the view layer can be
//! replaced independently.
//!
//! A controller owns one independent runtime session per profile path. Each
//! session gets a monotonically increasing id; events and state updates coming
//! from a session whose id no longer matches the profile are discarded.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use anyhow::{Context as _, Result};
use omni_tunnel_core::commands::profile::{self, ConnectionConfig, ProfileIo, TaskSpec};
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, Reporter};
use omni_tunnel_core::spec::{ForwardRule, ProxyProtocol};
use omni_tunnel_core::stdio::IoStreams;
use tokio::io::AsyncWrite;
use tokio::sync::mpsc;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::prelude::*;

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

#[derive(Clone, Debug)]
pub enum AppEvent {
    Log {
        profile: Option<String>,
        line: String,
    },
    StateChanged,
}

struct EventWriter {
    events: mpsc::UnboundedSender<AppEvent>,
}

impl EventWriter {
    fn send(&self, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_end_matches(['\r', '\n']);
        if !text.is_empty() {
            let _ = self.events.send(AppEvent::Log {
                profile: None,
                line: text.to_owned(),
            });
        }
    }
}

impl io::Write for EventWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.send(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for EventWriter {
    type Writer = EventWriter;

    fn make_writer(&'a self) -> Self::Writer {
        Self {
            events: self.events.clone(),
        }
    }
}

struct LogWriter {
    events: mpsc::UnboundedSender<AppEvent>,
    profile: String,
}

impl LogWriter {
    fn new(events: mpsc::UnboundedSender<AppEvent>, profile: String) -> Self {
        Self { events, profile }
    }
}

impl AsyncWrite for LogWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let text = String::from_utf8_lossy(buf);
        let text = text.trim_end_matches(['\r', '\n']);
        if !text.is_empty() {
            let _ = self.events.send(AppEvent::Log {
                profile: Some(self.profile.clone()),
                line: format!("[task output] {text}"),
            });
        }
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

struct EventReporter {
    path: PathBuf,
    name: String,
    session_id: u64,
    state: Arc<Mutex<AppState>>,
    events: mpsc::UnboundedSender<AppEvent>,
}

impl EventReporter {
    fn update_profile(&self, update: impl FnOnce(&mut ProfileState)) {
        let updated =
            {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match state.profiles.iter_mut().find(|profile| {
                    profile.path == self.path && profile.session_id == self.session_id
                }) {
                    Some(profile) => {
                        update(profile);
                        true
                    }
                    None => false,
                }
            };
        if updated {
            let _ = self.events.send(AppEvent::StateChanged);
        }
    }

    fn is_current(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .profiles
            .iter()
            .any(|profile| profile.path == self.path && profile.session_id == self.session_id)
    }

    fn log(&self, message: String) {
        if self.is_current() {
            let _ = self.events.send(AppEvent::Log {
                profile: Some(self.name.clone()),
                line: message,
            });
        }
    }
}

impl Reporter for EventReporter {
    fn connected(&self) {
        self.update_profile(|profile| {
            profile.state = RunState::Running;
            profile.last_error = None;
        });
    }

    fn reconnecting(&self, delay: std::time::Duration) {
        self.update_profile(|profile| {
            profile.state = RunState::Reconnecting;
            profile.last_error = None;
            for task in &mut profile.tasks {
                task.running = false;
            }
        });
        self.log(format!(
            "connection lost; reconnecting in {:.1}s",
            delay.as_secs_f64()
        ));
    }

    fn reconnected(&self) {
        self.update_profile(|profile| {
            profile.state = RunState::Running;
            profile.last_error = None;
        });
    }

    fn reconnect_failed(&self, error: &anyhow::Error) {
        self.update_profile(|profile| {
            profile.last_error = Some(format!("{error:#}"));
        });
        self.log(format!("reconnect failed: {error:#}"));
    }

    fn task_started(&self, label: &str, kind: &str) {
        self.update_profile(|profile| {
            if let Some(task) = profile.tasks.iter_mut().find(|task| task.label == label) {
                task.kind = kind.to_owned();
                task.running = true;
                task.last_error = None;
            }
        });
    }

    fn task_finished(&self, label: &str, result: &Result<u8, String>) {
        self.update_profile(|profile| {
            if let Some(task) = profile.tasks.iter_mut().find(|task| task.label == label) {
                task.running = false;
                match result {
                    Ok(code) => {
                        task.last_code = Some(*code);
                        task.last_error = None;
                    }
                    Err(error) => {
                        task.last_code = None;
                        task.last_error = Some(error.clone());
                    }
                }
            }
        });
    }
}

struct SessionHandle {
    abort: tokio::task::AbortHandle,
    #[allow(dead_code)]
    session_id: u64,
}

pub struct AppController {
    runtime: tokio::runtime::Runtime,
    state: Arc<Mutex<AppState>>,
    sessions: Mutex<HashMap<PathBuf, SessionHandle>>,
    /// Serializes profile lifecycle operations without ever being taken while
    /// holding the state or session locks.
    ops: Mutex<()>,
    events: mpsc::UnboundedSender<AppEvent>,
    event_rx: mpsc::UnboundedReceiver<AppEvent>,
    next_session_id: AtomicU64,
}

impl AppController {
    pub fn new() -> Result<Self> {
        let (events, event_rx) = mpsc::unbounded_channel();
        let runtime = tokio::runtime::Runtime::new().context("failed to start async runtime")?;
        let state = Arc::new(Mutex::new(AppState::default()));

        let filter = Targets::new()
            .with_default(LevelFilter::WARN)
            .with_target("omni_tunnel_core", LevelFilter::DEBUG)
            .with_target("omni_tunnel_app", LevelFilter::DEBUG)
            .with_target("omni_tunnel_ui_egui", LevelFilter::DEBUG);
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_target(true)
                    .with_thread_ids(true)
                    .with_span_events(FmtSpan::NEW | FmtSpan::CLOSE)
                    .with_writer(EventWriter {
                        events: events.clone(),
                    }),
            )
            .try_init();

        Ok(Self {
            runtime,
            state,
            sessions: Mutex::new(HashMap::new()),
            ops: Mutex::new(()),
            events,
            event_rx,
            // 0 means "no session"; real session ids start at 1.
            next_session_id: AtomicU64::new(1),
        })
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, AppState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, SessionHandle>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_ops(&self) -> std::sync::MutexGuard<'_, ()> {
        self.ops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn next_session_id(&self) -> u64 {
        self.next_session_id.fetch_add(1, Ordering::SeqCst)
    }

    pub fn state_snapshot(&self) -> AppState {
        self.lock_state().clone()
    }

    pub fn try_recv_event(&mut self) -> Option<AppEvent> {
        self.event_rx.try_recv().ok()
    }

    /// Replace the profile list with `profiles`, preserving the runtime state
    /// of profiles whose path is still present.
    pub fn set_profiles(&self, profiles: Vec<ProfileEntry>) {
        let _ops = self.lock_ops();

        let removed_paths: Vec<PathBuf> = {
            let wanted: HashSet<&Path> =
                profiles.iter().map(|entry| entry.path.as_path()).collect();
            let state = self.lock_state();
            state
                .profiles
                .iter()
                .filter(|profile| !wanted.contains(profile.path.as_path()))
                .map(|profile| profile.path.clone())
                .collect()
        };

        // Abort removed sessions before their profiles leave the state.
        let aborted: Vec<tokio::task::AbortHandle> = {
            let mut sessions = self.lock_sessions();
            removed_paths
                .iter()
                .filter_map(|path| sessions.remove(path))
                .map(|session| session.abort)
                .collect()
        };
        for handle in aborted {
            handle.abort();
        }

        {
            let mut state = self.lock_state();
            let existing: HashMap<PathBuf, ProfileState> = state
                .profiles
                .drain(..)
                .map(|profile| (profile.path.clone(), profile))
                .collect();
            let mut next = Vec::with_capacity(profiles.len());
            for entry in profiles {
                let mut profile = match existing.get(&entry.path) {
                    Some(profile) => profile.clone(),
                    None => ProfileState {
                        path: entry.path.clone(),
                        ..ProfileState::default()
                    },
                };
                profile.name = entry.name;
                profile.path = entry.path;
                next.push(profile);
            }
            state.profiles = next;
        }

        let _ = self.events.send(AppEvent::StateChanged);
    }

    /// Start (or restart) the session for the profile at `path`.
    pub fn start_profile(&self, path: &Path) -> Result<()> {
        let _ops = self.lock_ops();

        // Any previous session for this profile is aborted first.
        if let Some(session) = self.lock_sessions().remove(path) {
            session.abort.abort();
        }

        let session_id = self.next_session_id();

        // Make sure the profile exists and invalidate updates from old sessions
        // before doing any file or connection parsing.
        {
            let mut state = self.lock_state();
            if let Some(profile) = state
                .profiles
                .iter_mut()
                .find(|profile| profile.path == path)
            {
                profile.session_id = session_id;
            } else {
                let name = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                state.profiles.push(ProfileState {
                    name,
                    path: path.to_path_buf(),
                    session_id,
                    ..ProfileState::default()
                });
            }
        }

        let loaded = (|| -> Result<(ConnectionTarget, Vec<TaskSpec>, ProfileTopology)> {
            let profile = profile::load(path)?;
            let target = connection_target(profile.connection)?;
            let topology = build_topology(&target, &profile.tasks);
            Ok((target, profile.tasks, topology))
        })();

        let (target, tasks, topology) = match loaded {
            Ok(loaded) => loaded,
            Err(err) => {
                {
                    let mut state = self.lock_state();
                    if let Some(profile) = state
                        .profiles
                        .iter_mut()
                        .find(|profile| profile.path == path)
                    {
                        profile.state = RunState::Error;
                        profile.last_error = Some(format!("{err:#}"));
                        profile.tasks.clear();
                        profile.topology = None;
                        profile.session_id = session_id;
                    }
                }
                let _ = self.events.send(AppEvent::StateChanged);
                return Err(err);
            }
        };

        let task_statuses = tasks
            .iter()
            .enumerate()
            .map(|(index, task)| TaskStatus {
                label: format!("task {} ({})", index + 1, task.kind()),
                kind: task.kind().to_owned(),
                ..TaskStatus::default()
            })
            .collect();

        let name = {
            let mut state = self.lock_state();
            let profile = state
                .profiles
                .iter_mut()
                .find(|profile| profile.path == path)
                .expect("profile was ensured above");
            profile.state = RunState::Connecting;
            profile.host = Some(target.host.clone());
            profile.user = Some(target.user.clone());
            profile.port = Some(target.port);
            profile.tasks = task_statuses;
            profile.topology = Some(topology);
            profile.last_error = None;
            profile.session_id = session_id;
            profile.name.clone()
        };
        let _ = self.events.send(AppEvent::StateChanged);

        let state = self.state.clone();
        let events = self.events.clone();
        let user = target.user.clone();
        let handle = self.runtime.spawn(run_profile_session(
            session_id,
            path.to_path_buf(),
            name,
            target,
            tasks,
            user,
            state,
            events,
        ));
        self.lock_sessions().insert(
            path.to_path_buf(),
            SessionHandle {
                abort: handle.abort_handle(),
                session_id,
            },
        );
        Ok(())
    }

    /// Stop the session for the profile at `path`.
    pub fn stop_profile(&self, path: &Path) {
        let _ops = self.lock_ops();

        if let Some(session) = self.lock_sessions().remove(path) {
            session.abort.abort();
        }

        let session_id = self.next_session_id();
        {
            let mut state = self.lock_state();
            if let Some(profile) = state
                .profiles
                .iter_mut()
                .find(|profile| profile.path == path)
            {
                profile.state = RunState::Stopped;
                profile.last_error = None;
                for task in &mut profile.tasks {
                    task.running = false;
                }
                profile.session_id = session_id;
            }
        }
        let _ = self.events.send(AppEvent::StateChanged);
    }

    /// Stop every session and reset every profile to [`RunState::Stopped`].
    pub fn stop_all(&self) {
        let _ops = self.lock_ops();

        let aborted: Vec<tokio::task::AbortHandle> = {
            let mut sessions = self.lock_sessions();
            sessions.drain().map(|(_, session)| session.abort).collect()
        };
        for handle in aborted {
            handle.abort();
        }

        {
            let mut state = self.lock_state();
            for profile in &mut state.profiles {
                profile.state = RunState::Stopped;
                profile.last_error = None;
                for task in &mut profile.tasks {
                    task.running = false;
                }
                profile.session_id = self.next_session_id();
            }
        }
        let _ = self.events.send(AppEvent::StateChanged);
    }
}

impl Drop for AppController {
    fn drop(&mut self) {
        let aborted: Vec<tokio::task::AbortHandle> = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .map(|(_, session)| session.abort)
            .collect();
        for handle in aborted {
            handle.abort();
        }
    }
}

fn connection_target(connection: Option<ConnectionConfig>) -> Result<ConnectionTarget> {
    let connection = connection.context("profile must define a [connection] section")?;
    Ok(ConnectionTarget {
        host: connection
            .host
            .context("profile connection.host is required")?,
        user: connection
            .user
            .context("profile connection.user is required")?,
        port: connection.port.unwrap_or(22),
        identity_file: connection.identity_file,
        password: connection.password,
        jump: connection.jump,
        local_agent: connection.agent,
    })
}

fn build_topology(target: &ConnectionTarget, tasks: &[TaskSpec]) -> ProfileTopology {
    let target_host = HostInfo {
        user: target.user.clone(),
        host: target.host.clone(),
        port: target.port,
    };
    let jumps: Vec<HostInfo> = target
        .jump
        .as_ref()
        .map(|jump| {
            jump.hops
                .iter()
                .map(|hop| HostInfo {
                    user: hop.user.clone().unwrap_or_else(|| target.user.clone()),
                    host: hop.host.clone(),
                    port: hop.port,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut flows = Vec::new();
    for task in tasks {
        if let TaskSpec::Forward { local, remote } = task {
            for rule in local {
                flows.push(flow_from_rule(rule, true, &target_host, &jumps));
            }
            for rule in remote {
                flows.push(flow_from_rule(rule, false, &target_host, &jumps));
            }
        }
    }
    ProfileTopology {
        target: Some(target_host),
        flows,
    }
}

fn flow_from_rule(
    rule: &ForwardRule,
    listener_is_local: bool,
    target: &HostInfo,
    jumps: &[HostInfo],
) -> FlowInfo {
    let listener_side = if listener_is_local {
        EndpointSide::Local
    } else {
        EndpointSide::Target
    };
    let exit_side = if listener_is_local {
        EndpointSide::Target
    } else {
        EndpointSide::Local
    };
    let route_jumps = if listener_is_local {
        jumps.to_vec()
    } else {
        jumps.iter().rev().cloned().collect()
    };
    match rule {
        ForwardRule::Tcp(spec) => {
            let exit_inside = if listener_is_local {
                is_loopback(&spec.host) || spec.host.eq_ignore_ascii_case(&target.host)
            } else {
                is_loopback(&spec.host)
            };
            FlowInfo {
                protocol: FlowProtocol::Tcp,
                listener_label: format_endpoint(
                    FlowProtocol::Tcp,
                    &spec.bind_address,
                    spec.bind_port,
                ),
                listener_side,
                exit_label: format_endpoint(FlowProtocol::Tcp, &spec.host, spec.host_port),
                exit_side,
                exit_inside,
                exit_is_egress: false,
                target: target.clone(),
                jumps: route_jumps,
            }
        }
        ForwardRule::Proxy(spec) => {
            let protocol = match spec.protocol {
                ProxyProtocol::Socks5 => FlowProtocol::Socks,
                ProxyProtocol::Http => FlowProtocol::Http,
            };
            FlowInfo {
                protocol,
                listener_label: format_endpoint(protocol, &spec.bind_address, spec.bind_port),
                listener_side,
                exit_label: "egress".to_owned(),
                exit_side,
                exit_inside: false,
                exit_is_egress: true,
                target: target.clone(),
                jumps: route_jumps,
            }
        }
        ForwardRule::Web(spec) => FlowInfo {
            protocol: FlowProtocol::Web,
            listener_label: format_endpoint(FlowProtocol::Web, &spec.bind_address, spec.bind_port),
            listener_side,
            exit_label: "egress".to_owned(),
            exit_side,
            exit_inside: false,
            exit_is_egress: true,
            target: target.clone(),
            jumps: route_jumps,
        },
    }
}

fn format_endpoint(protocol: FlowProtocol, address: &str, port: u16) -> String {
    let address = if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]")
    } else {
        address.to_owned()
    };
    format!("{}://{}:{}", protocol.label(), address, port)
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn profile_io(events: mpsc::UnboundedSender<AppEvent>, profile: String) -> ProfileIo {
    let stdio_events = events.clone();
    let stdio_profile = profile.clone();
    let stdio: profile::IoStreamsFactory = Arc::new(move || {
        IoStreams::new(
            tokio::io::empty(),
            LogWriter::new(stdio_events.clone(), stdio_profile.clone()),
            LogWriter::new(stdio_events.clone(), stdio_profile.clone()),
        )
    });
    let stderr: profile::StderrFactory =
        Arc::new(move || Box::new(LogWriter::new(events.clone(), profile.clone())));
    ProfileIo::new(stdio, stderr, false)
}

#[allow(clippy::too_many_arguments)]
async fn run_profile_session(
    session_id: u64,
    path: PathBuf,
    name: String,
    target: ConnectionTarget,
    tasks: Vec<TaskSpec>,
    user: String,
    state: Arc<Mutex<AppState>>,
    events: mpsc::UnboundedSender<AppEvent>,
) {
    let reporter = Arc::new(EventReporter {
        path: path.clone(),
        name: name.clone(),
        session_id,
        state: state.clone(),
        events: events.clone(),
    });
    let io = profile_io(events.clone(), name);
    let start_reporter = reporter.clone();
    let result = runtime::run_persistent(
        connector(target),
        move |connection, shutdown| {
            let tasks = tasks.clone();
            let io = io.clone();
            let user = user.clone();
            let reporter = start_reporter.clone();
            async move { profile::run(connection, tasks, user, io, reporter, shutdown).await }
        },
        reporter,
    )
    .await;

    let updated = {
        let mut state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match state
            .profiles
            .iter_mut()
            .find(|profile| profile.path == path && profile.session_id == session_id)
        {
            Some(profile) => {
                profile.state = RunState::Stopped;
                for task in &mut profile.tasks {
                    task.running = false;
                }
                match result {
                    Ok(0) => profile.last_error = None,
                    Ok(code) => {
                        profile.last_error = Some(format!("profile exited with status {code}"));
                    }
                    Err(err) => {
                        profile.state = RunState::Error;
                        profile.last_error = Some(format!("{err:#}"));
                    }
                }
                true
            }
            None => false,
        }
    };
    if updated {
        let _ = events.send(AppEvent::StateChanged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "omni-tunnel-app-test-{}-{name}.toml",
            std::process::id()
        ));
        path
    }

    fn drain_events(controller: &mut AppController) -> Vec<AppEvent> {
        let mut events = Vec::new();
        while let Some(event) = controller.try_recv_event() {
            events.push(event);
        }
        events
    }

    fn state_changed_count(events: &[AppEvent]) -> usize {
        events
            .iter()
            .filter(|event| matches!(event, AppEvent::StateChanged))
            .count()
    }

    fn fake_task(controller: &AppController) -> tokio::task::AbortHandle {
        controller
            .runtime
            .spawn(std::future::pending::<()>())
            .abort_handle()
    }

    #[test]
    fn run_state_activity() {
        assert!(!RunState::Stopped.is_active());
        assert!(!RunState::Error.is_active());
        assert!(RunState::Connecting.is_active());
        assert!(RunState::Running.is_active());
        assert!(RunState::Reconnecting.is_active());
    }

    #[test]
    fn set_profiles_preserves_existing_state_and_removes_absent_sessions() {
        let mut controller = AppController::new().unwrap();
        let a = test_path("set-a");
        let b = test_path("set-b");
        let c = test_path("set-c");
        controller.set_profiles(vec![
            ProfileEntry {
                name: "A".to_owned(),
                path: a.clone(),
            },
            ProfileEntry {
                name: "B".to_owned(),
                path: b.clone(),
            },
        ]);
        {
            let mut state = controller.lock_state();
            let profile = state
                .profiles
                .iter_mut()
                .find(|profile| profile.path == a)
                .unwrap();
            profile.state = RunState::Running;
            profile.session_id = 42;
            profile.host = Some("example.com".to_owned());
            profile.tasks = vec![TaskStatus {
                label: "task 1 (exec)".to_owned(),
                kind: "exec".to_owned(),
                running: true,
                ..TaskStatus::default()
            }];
            profile.last_error = Some("previous failure".to_owned());
        }
        controller.lock_sessions().insert(
            b.clone(),
            SessionHandle {
                abort: fake_task(&controller),
                session_id: 7,
            },
        );
        drain_events(&mut controller);

        controller.set_profiles(vec![
            ProfileEntry {
                name: "A renamed".to_owned(),
                path: a.clone(),
            },
            ProfileEntry {
                name: "C".to_owned(),
                path: c.clone(),
            },
        ]);

        let state = controller.state_snapshot();
        assert_eq!(state.profiles.len(), 2);
        let kept = &state.profiles[0];
        assert_eq!(kept.name, "A renamed");
        assert_eq!(kept.path, a);
        assert_eq!(kept.state, RunState::Running);
        assert_eq!(kept.session_id, 42);
        assert_eq!(kept.host.as_deref(), Some("example.com"));
        assert_eq!(kept.tasks.len(), 1);
        assert_eq!(kept.last_error.as_deref(), Some("previous failure"));

        let added = &state.profiles[1];
        assert_eq!(added.name, "C");
        assert_eq!(added.path, c);
        assert_eq!(added.state, RunState::Stopped);
        assert_eq!(added.session_id, 0);
        assert!(added.tasks.is_empty());
        assert!(added.last_error.is_none());

        // The removed profile's session is aborted and forgotten.
        assert!(!controller.lock_sessions().contains_key(&b));
        assert!(controller.lock_sessions().is_empty());
    }

    #[test]
    fn start_profile_failure_appends_profile_and_marks_error() {
        let controller = AppController::new().unwrap();
        let path = test_path("missing");
        let _ = std::fs::remove_file(&path);

        let result = controller.start_profile(&path);
        assert!(result.is_err());

        let state = controller.state_snapshot();
        assert_eq!(state.profiles.len(), 1);
        let profile = &state.profiles[0];
        assert_eq!(
            profile.name,
            path.file_stem().unwrap().to_string_lossy().into_owned()
        );
        assert_eq!(profile.path, path);
        assert_eq!(profile.state, RunState::Error);
        assert!(profile.last_error.is_some());
        assert!(profile.tasks.is_empty());
        assert!(profile.session_id > 0);
    }

    #[test]
    fn stop_profile_resets_state_and_invalidates_session() {
        let mut controller = AppController::new().unwrap();
        let path = test_path("stop");
        controller.set_profiles(vec![ProfileEntry {
            name: "P".to_owned(),
            path: path.clone(),
        }]);
        {
            let mut state = controller.lock_state();
            let profile = &mut state.profiles[0];
            profile.state = RunState::Reconnecting;
            profile.last_error = Some("boom".to_owned());
            profile.session_id = 7;
            profile.tasks = vec![TaskStatus {
                label: "task 1 (exec)".to_owned(),
                kind: "exec".to_owned(),
                running: true,
                ..TaskStatus::default()
            }];
        }
        controller.lock_sessions().insert(
            path.clone(),
            SessionHandle {
                abort: fake_task(&controller),
                session_id: 7,
            },
        );
        drain_events(&mut controller);

        controller.stop_profile(&path);

        let state = controller.state_snapshot();
        let profile = &state.profiles[0];
        assert_eq!(profile.state, RunState::Stopped);
        assert!(profile.last_error.is_none());
        assert!(!profile.tasks[0].running);
        assert_ne!(profile.session_id, 7);
        assert!(profile.session_id > 0);
        assert!(controller.lock_sessions().is_empty());
    }

    #[test]
    fn stop_all_stops_every_profile_with_one_event() {
        let mut controller = AppController::new().unwrap();
        let a = test_path("all-a");
        let b = test_path("all-b");
        controller.set_profiles(vec![
            ProfileEntry {
                name: "A".to_owned(),
                path: a.clone(),
            },
            ProfileEntry {
                name: "B".to_owned(),
                path: b.clone(),
            },
        ]);
        {
            let mut state = controller.lock_state();
            for profile in &mut state.profiles {
                profile.state = RunState::Running;
                profile.last_error = Some("boom".to_owned());
                profile.session_id = 11;
                profile.tasks = vec![TaskStatus {
                    label: "task 1 (exec)".to_owned(),
                    kind: "exec".to_owned(),
                    running: true,
                    ..TaskStatus::default()
                }];
            }
        }
        controller.lock_sessions().insert(
            a.clone(),
            SessionHandle {
                abort: fake_task(&controller),
                session_id: 11,
            },
        );
        controller.lock_sessions().insert(
            b.clone(),
            SessionHandle {
                abort: fake_task(&controller),
                session_id: 11,
            },
        );
        drain_events(&mut controller);

        controller.stop_all();

        let state = controller.state_snapshot();
        for profile in &state.profiles {
            assert_eq!(profile.state, RunState::Stopped);
            assert!(profile.last_error.is_none());
            assert!(!profile.tasks[0].running);
            assert_ne!(profile.session_id, 11);
        }
        assert!(controller.lock_sessions().is_empty());
        let events = drain_events(&mut controller);
        assert_eq!(state_changed_count(&events), 1);
    }

    #[test]
    fn topology_maps_local_and_remote_forward_rules() {
        let target = ConnectionTarget {
            host: "workstation.example.com".to_owned(),
            port: 22,
            user: "code".to_owned(),
            identity_file: Vec::new(),
            password: None,
            jump: Some("alice@jump.example.com:2222,bob@jump2:22".parse().unwrap()),
            local_agent: Default::default(),
        };
        let tasks = vec![TaskSpec::Forward {
            local: vec![
                "9000:192.168.1.1:80".parse().unwrap(),
                "9001:127.0.0.1:9001".parse().unwrap(),
                "socks5://127.0.0.1:1080".parse().unwrap(),
                "web://127.0.0.1:443".parse().unwrap(),
            ],
            remote: vec![
                "9002:127.0.0.1:9003".parse().unwrap(),
                "http://127.0.0.1:3128".parse().unwrap(),
            ],
        }];

        let topology = build_topology(&target, &tasks);
        assert_eq!(topology.flows.len(), 6);
        assert_eq!(
            topology.flows[0].jumps,
            vec![
                HostInfo {
                    user: "alice".to_owned(),
                    host: "jump.example.com".to_owned(),
                    port: 2222,
                },
                HostInfo {
                    user: "bob".to_owned(),
                    host: "jump2".to_owned(),
                    port: 22,
                },
            ]
        );
        assert_eq!(topology.flows[0].listener_side, EndpointSide::Local);
        assert_eq!(topology.flows[0].exit_side, EndpointSide::Target);
        assert_eq!(topology.flows[0].exit_label, "tcp://192.168.1.1:80");
        assert!(!topology.flows[0].exit_inside);
        assert!(!topology.flows[0].exit_is_egress);

        assert!(topology.flows[1].exit_inside);
        assert_eq!(topology.flows[1].exit_label, "tcp://127.0.0.1:9001");

        let socks = &topology.flows[2];
        assert_eq!(socks.protocol, FlowProtocol::Socks);
        assert_eq!(socks.listener_label, "socks://127.0.0.1:1080");
        assert_eq!(socks.exit_label, "egress");
        assert!(socks.exit_is_egress);
        assert_eq!(socks.exit_side, EndpointSide::Target);

        let web = &topology.flows[3];
        assert_eq!(web.protocol, FlowProtocol::Web);
        assert_eq!(web.listener_label, "web://127.0.0.1:443");

        let remote_tcp = &topology.flows[4];
        assert_eq!(remote_tcp.listener_side, EndpointSide::Target);
        assert_eq!(remote_tcp.exit_side, EndpointSide::Local);
        assert_eq!(remote_tcp.exit_label, "tcp://127.0.0.1:9003");
        assert!(remote_tcp.exit_inside);
        assert_eq!(
            remote_tcp.jumps,
            vec![
                HostInfo {
                    user: "bob".to_owned(),
                    host: "jump2".to_owned(),
                    port: 22,
                },
                HostInfo {
                    user: "alice".to_owned(),
                    host: "jump.example.com".to_owned(),
                    port: 2222,
                },
            ]
        );

        let remote_http = &topology.flows[5];
        assert_eq!(remote_http.protocol, FlowProtocol::Http);
        assert_eq!(remote_http.listener_side, EndpointSide::Target);
        assert_eq!(remote_http.exit_side, EndpointSide::Local);
        assert!(remote_http.exit_is_egress);
        assert_eq!(remote_http.exit_label, "egress");
    }
}
