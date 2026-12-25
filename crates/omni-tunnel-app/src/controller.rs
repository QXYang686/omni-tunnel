use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use omni_tunnel_core::commands::profile::{self, ConnectionConfig, ProfileIo, TaskSpec};
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime;
use omni_tunnel_core::stdio::IoStreams;
use tokio::sync::mpsc;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;

use super::logging::{EventReporter, LogWriter, StructuredLogLayer, log_filter};
use super::profile_source::load_profile_source;
use super::state::{
    AppEvent, AppState, LogLevel, ProfileEntry, ProfileState, ProfileTopology, RunState, TaskStatus,
};
use super::topology::build_topology;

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
    log_filter: tracing_subscriber::reload::Handle<Targets, tracing_subscriber::Registry>,
    next_session_id: AtomicU64,
}

impl AppController {
    pub fn new() -> Result<Self> {
        let (events, event_rx) = mpsc::unbounded_channel();
        let runtime = tokio::runtime::Runtime::new().context("failed to start async runtime")?;
        let state = Arc::new(Mutex::new(AppState::default()));

        let (filter, log_filter): (
            _,
            tracing_subscriber::reload::Handle<Targets, tracing_subscriber::Registry>,
        ) = tracing_subscriber::reload::Layer::new(log_filter(LogLevel::Debug));
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(StructuredLogLayer::new(events.clone()))
            .try_init();

        Ok(Self {
            runtime,
            state,
            sessions: Mutex::new(HashMap::new()),
            ops: Mutex::new(()),
            events,
            event_rx,
            log_filter,
            // 0 means "no session"; real session ids start at 1.
            next_session_id: AtomicU64::new(1),
        })
    }

    /// Change the tracing level for omni-tunnel's own targets at runtime.
    pub fn set_log_level(&self, level: LogLevel) -> Result<()> {
        self.log_filter
            .modify(|filter| *filter = log_filter(level))
            .context("failed to update the tracing log level")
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

    /// Resolve `source` into profiles and install them, preserving runtime
    /// state for profile paths that are still present.
    pub fn set_profile_source(&self, source: &Path) -> Result<Vec<ProfileEntry>> {
        let entries = load_profile_source(source)?;
        self.set_profiles(entries.clone());
        Ok(entries)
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
    connection
        .context("profile must define a [connection] section")?
        .to_target()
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
#[tracing::instrument(
    skip_all,
    name = "profile",
    fields(profile = %name, path = %path.display(), tasks = tasks.len()),
    level = "info"
)]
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
    let reporter = Arc::new(EventReporter::new(
        path.clone(),
        name.clone(),
        session_id,
        state.clone(),
        events.clone(),
    ));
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
    use crate::state::{EndpointSide, FlowProtocol, HostInfo};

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
    fn set_profile_source_resolves_and_installs_profiles() {
        let path = test_path("source");
        std::fs::write(&path, "[[tasks]]\ntype = \"shell\"\n").expect("write profile");

        let controller = AppController::new().unwrap();
        let entries = controller
            .set_profile_source(&path)
            .expect("profile source should load");
        let _ = std::fs::remove_file(&path);

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, path);
        assert_eq!(
            entries[0].name,
            path.file_stem().unwrap().to_string_lossy().into_owned()
        );
        let state = controller.state_snapshot();
        assert_eq!(state.profiles.len(), 1);
        assert_eq!(state.profiles[0].path, path);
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
