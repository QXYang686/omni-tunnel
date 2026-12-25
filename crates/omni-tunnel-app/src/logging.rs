use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use anyhow::Result;
use omni_tunnel_core::runtime::Reporter;
use tokio::io::AsyncWrite;
use tokio::sync::mpsc;
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::Targets;
use tracing_subscriber::layer::{Context as LayerContext, Layer};
use tracing_subscriber::registry::LookupSpan;

use super::state::{
    AppEvent, AppState, LogLevel, LogRecord, ProfileState, RunState, elapsed_since_start,
};

pub(crate) fn log_filter(level: LogLevel) -> Targets {
    Targets::new()
        .with_default(LevelFilter::WARN)
        .with_target("omni_tunnel_core", level.as_level_filter())
        .with_target("omni_tunnel_app", level.as_level_filter())
        .with_target("omni_tunnel_ui_egui", level.as_level_filter())
}

pub(crate) struct StructuredLogLayer {
    events: mpsc::UnboundedSender<AppEvent>,
}

impl StructuredLogLayer {
    pub(crate) fn new(events: mpsc::UnboundedSender<AppEvent>) -> Self {
        Self { events }
    }
}

#[derive(Clone, Default)]
struct SpanLogFields {
    fields: Vec<(String, String)>,
}

#[derive(Default)]
struct FieldVisitor {
    message: Option<String>,
    fields: Vec<(String, String)>,
}

impl FieldVisitor {
    fn record_field(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.message = Some(value);
        } else {
            self.fields.push((field.name().to_owned(), value));
        }
    }
}

impl Visit for FieldVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.record_field(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_field(field, value.to_owned());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.record_field(field, value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.record_field(field, value.to_string());
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.record_field(field, value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.record_field(field, value.to_string());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.record_field(field, value.to_string());
    }
}

impl<S> Layer<S> for StructuredLogLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: LayerContext<'_, S>,
    ) {
        let mut visitor = FieldVisitor::default();
        attrs.record(&mut visitor);
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(SpanLogFields {
                fields: visitor.fields,
            });
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: LayerContext<'_, S>) {
        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);
        let spans: Vec<String> = ctx
            .event_scope(event)
            .map(|scope| {
                scope
                    .from_root()
                    .map(|span| {
                        let fields = span
                            .extensions()
                            .get::<SpanLogFields>()
                            .map(|fields| fields.fields.clone())
                            .unwrap_or_default();
                        format_span(span.name(), &fields)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let metadata = event.metadata();
        let record = LogRecord {
            elapsed: elapsed_since_start(),
            level: LogLevel::from_tracing(metadata.level()),
            target: metadata.target().to_owned(),
            message: visitor.message.unwrap_or_default(),
            fields: visitor.fields,
            spans,
            profile: None,
        };
        let _ = self.events.send(AppEvent::Log(record));
    }
}

fn format_span(name: &str, fields: &[(String, String)]) -> String {
    if fields.is_empty() {
        name.to_owned()
    } else {
        let fields = fields
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{name}{{{fields}}}")
    }
}

pub(crate) struct LogWriter {
    events: mpsc::UnboundedSender<AppEvent>,
    profile: String,
}

impl LogWriter {
    pub(crate) fn new(events: mpsc::UnboundedSender<AppEvent>, profile: String) -> Self {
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
            let _ = self.events.send(AppEvent::Log(
                LogRecord::new(LogLevel::Info, "task", format!("[task output] {text}"))
                    .with_profile(Some(self.profile.clone())),
            ));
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

pub(crate) struct EventReporter {
    path: PathBuf,
    name: String,
    session_id: u64,
    state: Arc<Mutex<AppState>>,
    events: mpsc::UnboundedSender<AppEvent>,
}

impl EventReporter {
    pub(crate) fn new(
        path: PathBuf,
        name: String,
        session_id: u64,
        state: Arc<Mutex<AppState>>,
        events: mpsc::UnboundedSender<AppEvent>,
    ) -> Self {
        Self {
            path,
            name,
            session_id,
            state,
            events,
        }
    }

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

    fn log(&self, level: LogLevel, message: String) {
        if self.is_current() {
            let _ = self.events.send(AppEvent::Log(
                LogRecord::new(level, "omni_tunnel_app", message)
                    .with_profile(Some(self.name.clone())),
            ));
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
        self.log(
            LogLevel::Warn,
            format!(
                "connection lost; reconnecting in {:.1}s",
                delay.as_secs_f64()
            ),
        );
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
        self.log(LogLevel::Warn, format!("reconnect failed: {error:#}"));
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
