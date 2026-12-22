//! UI-agnostic application state and runtime controller.
//!
//! The desktop frontend talks to this crate through plain Rust state snapshots
//! and events. No UI toolkit types are exposed here, so the view layer can be
//! replaced independently.

use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use anyhow::{Context as _, Result};
use omni_tunnel_core::commands::profile::{self, ConnectionConfig, ProfileIo, TaskSpec};
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, Reporter};
use omni_tunnel_core::stdio::IoStreams;
use tokio::io::AsyncWrite;
use tokio::sync::mpsc;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::prelude::*;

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
}

#[derive(Clone, Debug, Default)]
pub struct TaskStatus {
    pub label: String,
    pub kind: String,
    pub running: bool,
    pub last_code: Option<u8>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct AppState {
    pub state: RunState,
    pub config_path: Option<PathBuf>,
    pub host: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub tasks: Vec<TaskStatus>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug)]
pub enum AppEvent {
    Log(String),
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
            let _ = self.events.send(AppEvent::Log(text.to_owned()));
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
}

impl LogWriter {
    fn new(events: mpsc::UnboundedSender<AppEvent>) -> Self {
        Self { events }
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
            let _ = self
                .events
                .send(AppEvent::Log(format!("[task output] {text}")));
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
    id: u64,
    generation: Arc<AtomicU64>,
    state: Arc<Mutex<AppState>>,
    events: mpsc::UnboundedSender<AppEvent>,
}

impl EventReporter {
    fn is_current(&self) -> bool {
        self.generation.load(Ordering::SeqCst) == self.id
    }

    fn update_state(&self, update: impl FnOnce(&mut AppState)) {
        if !self.is_current() {
            return;
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            update(&mut state);
        }
        let _ = self.events.send(AppEvent::StateChanged);
    }

    fn log(&self, message: String) {
        if self.is_current() {
            let _ = self.events.send(AppEvent::Log(message));
        }
    }
}

impl Reporter for EventReporter {
    fn connected(&self) {
        self.update_state(|state| {
            state.state = RunState::Running;
            state.last_error = None;
        });
    }

    fn reconnecting(&self, delay: std::time::Duration) {
        self.update_state(|state| {
            state.state = RunState::Reconnecting;
            state.last_error = None;
            for task in &mut state.tasks {
                task.running = false;
            }
        });
        self.log(format!(
            "connection lost; reconnecting in {:.1}s",
            delay.as_secs_f64()
        ));
    }

    fn reconnected(&self) {
        self.update_state(|state| {
            state.state = RunState::Running;
            state.last_error = None;
        });
    }

    fn reconnect_failed(&self, error: &anyhow::Error) {
        self.update_state(|state| {
            state.last_error = Some(format!("{error:#}"));
        });
        self.log(format!("reconnect failed: {error:#}"));
    }

    fn task_started(&self, label: &str, kind: &str) {
        self.update_state(|state| {
            if let Some(task) = state.tasks.iter_mut().find(|task| task.label == label) {
                task.kind = kind.to_owned();
                task.running = true;
                task.last_error = None;
            }
        });
    }

    fn task_finished(&self, label: &str, result: &Result<u8, String>) {
        self.update_state(|state| {
            if let Some(task) = state.tasks.iter_mut().find(|task| task.label == label) {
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

pub struct AppController {
    runtime: tokio::runtime::Runtime,
    state: Arc<Mutex<AppState>>,
    events: mpsc::UnboundedSender<AppEvent>,
    event_rx: mpsc::UnboundedReceiver<AppEvent>,
    generation: Arc<AtomicU64>,
    active: Mutex<Option<tokio::task::AbortHandle>>,
}

impl AppController {
    pub fn new() -> Result<Self> {
        let (events, event_rx) = mpsc::unbounded_channel();
        let runtime = tokio::runtime::Runtime::new().context("failed to start async runtime")?;
        let state = Arc::new(Mutex::new(AppState::default()));
        let generation = Arc::new(AtomicU64::new(0));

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
            events,
            event_rx,
            generation,
            active: Mutex::new(None),
        })
    }

    pub fn state_snapshot(&self) -> AppState {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn try_recv_event(&mut self) -> Option<AppEvent> {
        self.event_rx.try_recv().ok()
    }

    pub fn start_profile(&self, path: PathBuf) -> Result<()> {
        self.stop_active();
        let profile = profile::load(&path)?;
        let target = connection_target(profile.connection)?;
        let tasks = profile.tasks;
        let task_statuses = tasks
            .iter()
            .enumerate()
            .map(|(index, task)| TaskStatus {
                label: format!("task {} ({})", index + 1, task.kind()),
                kind: task.kind().to_owned(),
                ..TaskStatus::default()
            })
            .collect();

        let id = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *state = AppState {
                state: RunState::Connecting,
                config_path: Some(path),
                host: Some(target.host.clone()),
                user: Some(target.user.clone()),
                port: Some(target.port),
                tasks: task_statuses,
                last_error: None,
            };
        }
        let _ = self.events.send(AppEvent::StateChanged);

        let state = self.state.clone();
        let generation = self.generation.clone();
        let events = self.events.clone();
        let user = target.user.clone();
        let handle = self.runtime.spawn(run_profile_session(
            id, target, tasks, user, state, generation, events,
        ));
        *self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle.abort_handle());
        Ok(())
    }

    pub fn stop_profile(&self) {
        self.stop_active();
        self.generation.fetch_add(1, Ordering::SeqCst);
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.state = RunState::Stopped;
            state.last_error = None;
            for task in &mut state.tasks {
                task.running = false;
            }
        }
        let _ = self.events.send(AppEvent::StateChanged);
    }

    fn stop_active(&self) {
        if let Some(handle) = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            handle.abort();
        }
    }
}

impl Drop for AppController {
    fn drop(&mut self) {
        self.stop_active();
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
        remote_helper: connection.remote_helper,
    })
}

fn profile_io(events: mpsc::UnboundedSender<AppEvent>) -> ProfileIo {
    let stdio_events = events.clone();
    let stdio: profile::IoStreamsFactory = Arc::new(move || {
        IoStreams::new(
            tokio::io::empty(),
            LogWriter::new(stdio_events.clone()),
            LogWriter::new(stdio_events.clone()),
        )
    });
    let stderr: profile::StderrFactory = Arc::new(move || Box::new(LogWriter::new(events.clone())));
    ProfileIo::new(stdio, stderr, false)
}

async fn run_profile_session(
    id: u64,
    target: ConnectionTarget,
    tasks: Vec<TaskSpec>,
    user: String,
    state: Arc<Mutex<AppState>>,
    generation: Arc<AtomicU64>,
    events: mpsc::UnboundedSender<AppEvent>,
) {
    let reporter = Arc::new(EventReporter {
        id,
        generation: generation.clone(),
        state: state.clone(),
        events: events.clone(),
    });
    let io = profile_io(events.clone());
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

    if generation.load(Ordering::SeqCst) != id {
        return;
    }
    {
        let mut state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.state = RunState::Stopped;
        for task in &mut state.tasks {
            task.running = false;
        }
        state.last_error = match result {
            Ok(0) => None,
            Ok(code) => Some(format!("profile exited with status {code}")),
            Err(err) => {
                state.state = RunState::Error;
                Some(format!("{err:#}"))
            }
        };
    }
    let _ = events.send(AppEvent::StateChanged);
}
