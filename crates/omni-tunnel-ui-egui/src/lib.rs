//! egui/eframe desktop view for omni-tunnel.
//!
//! This crate contains all egui, eframe, and tray-icon code. The application
//! state and runtime live in `omni-tunnel-app`, so replacing this crate with a
//! different native UI toolkit does not require touching the core.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use anyhow::{Context as _, Result};
use eframe::egui;
use omni_tunnel_app::{
    AppController, AppEvent, LogLevel, LogRecord, ProfileSourceKind, create_profile,
    profile_source_kind, save_profile_document,
};
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

mod global_view;
mod log_view;
mod profile_editor;
mod settings;
mod tray;

use log_view::{format_log_record, log_matches, render_log_row};
use profile_editor::{EditorAction, ProfileEditor};
use settings::{
    GuiSettings, initial_profiles_source, load_settings, pick_profile_directory, pick_profile_file,
    save_settings,
};
use tray::{Tray, TrayAction, autostart, install_tray_handlers, started_hidden};

const MAX_LOG_RECORDS: usize = 5000;
const PROFILE_MENU_PREFIX: &str = "profile:";

/// Show or hide the macOS Dock icon.
///
/// With the window hidden the app is reachable through the menu bar tray
/// only, so it should not also appear in the Dock. Showing the window makes
/// it a regular app again.
#[cfg(target_os = "macos")]
fn set_dock_icon_visible(visible: bool) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let policy = if visible {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    };
    let _ = app.setActivationPolicy(policy);
}

#[cfg(not(target_os = "macos"))]
fn set_dock_icon_visible(_visible: bool) {}

pub struct DesktopApp {
    controller: AppController,
    page: Page,
    profiles_source: String,
    saved_profiles: Option<PathBuf>,
    enabled_profiles: Vec<PathBuf>,
    profile_editor: Option<ProfileEditor>,
    source_error: Option<String>,
    logs: VecDeque<LogRecord>,
    log_level: LogLevel,
    log_search: String,
    log_follow: bool,
    tray: Option<Tray>,
    tray_events: Option<Receiver<TrayAction>>,
    tray_error: Option<String>,
    quitting: bool,
    awaiting_first_frame: bool,
    start_hidden: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Global,
    Profiles,
    Logs,
}

fn page_subtitle(page: Page) -> &'static str {
    match page {
        Page::Global => "SSH tunnels, proxies & forwarding",
        Page::Profiles => "Profile sources & saved configurations",
        Page::Logs => "Connection & task logs",
    }
}

fn apply_theme(ctx: &egui::Context) {
    let mut dark = egui::Visuals::dark();
    dark.panel_fill = egui::Color32::from_rgb(13, 17, 23);
    dark.window_fill = egui::Color32::from_rgb(15, 22, 32);
    dark.faint_bg_color = egui::Color32::from_rgb(22, 31, 40);
    dark.extreme_bg_color = egui::Color32::from_rgb(10, 15, 20);
    dark.widgets.inactive.bg_fill = egui::Color32::from_rgb(24, 35, 46);
    dark.widgets.hovered.bg_fill = egui::Color32::from_rgb(31, 45, 58);
    dark.widgets.active.bg_fill = egui::Color32::from_rgb(42, 154, 162);
    dark.selection.bg_fill = egui::Color32::from_rgb(42, 154, 162);
    ctx.set_visuals_of(egui::Theme::Dark, dark);

    let mut light = egui::Visuals::light();
    light.panel_fill = egui::Color32::from_rgb(246, 248, 250);
    light.window_fill = egui::Color32::from_rgb(255, 255, 255);
    light.faint_bg_color = egui::Color32::from_rgb(234, 238, 242);
    light.extreme_bg_color = egui::Color32::WHITE;
    light.widgets.inactive.bg_fill = egui::Color32::from_rgb(255, 255, 255);
    light.widgets.hovered.bg_fill = egui::Color32::from_rgb(234, 238, 242);
    light.widgets.active.bg_fill = egui::Color32::from_rgb(216, 240, 242);
    light.selection.bg_fill = egui::Color32::from_rgb(27, 127, 136);
    ctx.set_visuals_of(egui::Theme::Light, light);
}

fn tab_button(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let dark = ui.visuals().dark_mode;
    let (fill, stroke, text) = if selected {
        if dark {
            (
                egui::Color32::from_rgb(23, 52, 58),
                egui::Color32::from_rgb(42, 154, 162),
                egui::Color32::from_rgb(143, 227, 232),
            )
        } else {
            (
                egui::Color32::from_rgb(216, 240, 242),
                egui::Color32::from_rgb(153, 203, 208),
                egui::Color32::from_rgb(27, 127, 136),
            )
        }
    } else {
        (
            egui::Color32::TRANSPARENT,
            egui::Color32::TRANSPARENT,
            ui.visuals().text_color(),
        )
    };
    ui.add(
        egui::Button::new(egui::RichText::new(label).size(12.5).color(text))
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, stroke))
            .corner_radius(egui::CornerRadius::same(16))
            .min_size(egui::vec2(0.0, 32.0)),
    )
    .clicked()
}

impl DesktopApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self> {
        apply_theme(&cc.egui_ctx);
        let controller = AppController::new()?;
        let settings = load_settings();
        let profiles_source = initial_profiles_source(&settings);
        let mut saved_profiles = settings.profiles.clone();
        let mut enabled_profiles = settings.enabled_profiles.clone();
        enabled_profiles.sort();
        enabled_profiles.dedup();
        let hide_at_start = started_hidden();
        if hide_at_start {
            set_dock_icon_visible(false);
        }
        let mut source_error = None;
        let mut startup_errors = Vec::new();
        match controller.set_profile_source(Path::new(profiles_source.trim())) {
            Ok(entries) => {
                saved_profiles = Some(PathBuf::from(profiles_source.trim()));
                for path in &enabled_profiles {
                    if entries.iter().any(|entry| &entry.path == path)
                        && let Err(err) = controller.start_profile(path)
                    {
                        startup_errors.push(format!(
                            "failed to start profile {}: {err:#}",
                            path.display()
                        ));
                    }
                }
            }
            Err(err) => source_error = Some(format!("{err:#}")),
        }

        let state = controller.state_snapshot();
        let (tray, tray_events, tray_error) = match Tray::new(&state) {
            Ok(tray) => {
                let events = install_tray_handlers(&cc.egui_ctx);
                (Some(tray), Some(events), None)
            }
            Err(err) => {
                tracing::warn!(error = %err, "tray icon unavailable");
                (None, None, Some(format!("{err:#}")))
            }
        };
        // Without a tray icon there would be no way to reach a hidden window.
        let start_hidden = hide_at_start && tray.is_some();
        if hide_at_start && !start_hidden {
            set_dock_icon_visible(true);
        }

        let mut app = Self {
            controller,
            page: Page::Global,
            profiles_source,
            saved_profiles,
            enabled_profiles,
            profile_editor: None,
            source_error,
            logs: VecDeque::new(),
            log_level: LogLevel::Debug,
            log_search: String::new(),
            log_follow: true,
            tray,
            tray_events,
            tray_error,
            quitting: false,
            awaiting_first_frame: true,
            start_hidden,
        };
        if let Some(error) = app.source_error.clone() {
            app.push_message(LogLevel::Error, format!("failed to load profiles: {error}"));
        }
        for error in startup_errors {
            app.push_message(LogLevel::Error, error);
        }
        if app.source_error.is_none() {
            app.persist_settings();
        }
        Ok(app)
    }

    fn push_record(&mut self, record: LogRecord) {
        self.logs.push_back(record);
        while self.logs.len() > MAX_LOG_RECORDS {
            self.logs.pop_front();
        }
    }

    fn push_message(&mut self, level: LogLevel, message: impl Into<String>) {
        self.push_record(LogRecord::new(level, "omni_tunnel_ui_egui", message));
    }

    fn persist_settings(&mut self) {
        let settings = GuiSettings {
            profiles: self.saved_profiles.clone(),
            enabled_profiles: self.enabled_profiles.clone(),
        };
        if let Err(err) = save_settings(&settings) {
            self.push_message(
                LogLevel::Error,
                format!("failed to save GUI settings: {err:#}"),
            );
        }
    }

    fn start_profile(&mut self, path: &Path) {
        if let Err(err) = self.controller.start_profile(path) {
            self.push_message(
                LogLevel::Error,
                format!("failed to start profile {}: {err:#}", path.display()),
            );
        }
    }

    fn stop_profile(&mut self, path: &Path) {
        self.controller.stop_profile(path);
    }

    fn reload_profiles(&mut self) {
        let source = self.profiles_source.trim().to_owned();
        if source.is_empty() {
            self.source_error = Some("profiles source is empty".to_owned());
            self.push_message(LogLevel::Error, "profiles source is empty");
            return;
        }
        match self.controller.set_profile_source(Path::new(&source)) {
            Ok(entries) => {
                let count = entries.len();
                self.source_error = None;
                self.saved_profiles = Some(PathBuf::from(&source));
                self.push_message(
                    LogLevel::Info,
                    format!("loaded {count} profile(s) from {source}"),
                );
                self.persist_settings();
            }
            Err(err) => {
                let message = format!("{err:#}");
                self.source_error = Some(message.clone());
                self.push_message(
                    LogLevel::Error,
                    format!("failed to load profiles: {message}"),
                );
            }
        }
    }

    fn set_editor_error(&mut self, message: String) {
        if let Some(editor) = &mut self.profile_editor {
            editor.error = Some(message);
        } else {
            self.push_message(LogLevel::Error, message);
        }
    }

    fn save_profile_editor(&mut self) {
        let prepared = {
            let Some(editor) = self.profile_editor.as_ref() else {
                return;
            };
            editor.to_document().map(|document| {
                (
                    document,
                    editor.path().map(Path::to_path_buf),
                    editor.name.clone(),
                )
            })
        };
        let (document, path, name) = match prepared {
            Ok(prepared) => prepared,
            Err(err) => {
                self.set_editor_error(format!("{err:#}"));
                return;
            }
        };
        let source = self.profiles_source.trim().to_owned();
        let result = match path {
            Some(path) => save_profile_document(&path, &document).map(|()| path),
            None => create_profile(Path::new(&source), &name, &document),
        };
        match result {
            Ok(saved) => {
                let was_active = self
                    .controller
                    .state_snapshot()
                    .profiles
                    .iter()
                    .any(|profile| profile.path == saved && profile.state.is_active());
                self.profile_editor = None;
                self.reload_profiles();
                if was_active {
                    self.start_profile(&saved);
                }
                self.push_message(LogLevel::Info, format!("saved profile {}", saved.display()));
            }
            Err(err) => self.set_editor_error(format!("{err:#}")),
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.start_hidden = false;
        set_dock_icon_visible(true);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn quit(&mut self, ctx: &egui::Context) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.controller.stop_all();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn tick(&mut self, ctx: &egui::Context) {
        if self.awaiting_first_frame && !self.start_hidden {
            // eframe 0.38 creates the window hidden and only reveals it after
            // the first full UI pass. While hidden it runs `logic` only, so
            // without this command `ui` never runs and the window never
            // becomes visible.
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        }

        while let Some(event) = self.controller.try_recv_event() {
            match event {
                AppEvent::Log(record) => self.push_record(record),
                AppEvent::StateChanged => {}
            }
        }

        let mut actions = Vec::new();
        if let Some(receiver) = &self.tray_events {
            while let Ok(action) = receiver.try_recv() {
                actions.push(action);
            }
        }
        for action in actions {
            match action {
                TrayAction::Menu(event) => {
                    let id = event.id.as_ref().to_owned();
                    match id.as_str() {
                        "show" => self.show_window(ctx),
                        "start-all" => {
                            let profiles = self.controller.state_snapshot().profiles;
                            for profile in profiles {
                                if !profile.state.is_active() {
                                    self.start_profile(&profile.path);
                                }
                            }
                        }
                        "stop-all" => self.controller.stop_all(),
                        "autostart" => self.toggle_autostart(),
                        "quit" => self.quit(ctx),
                        _ => {
                            if let Some(path) = id.strip_prefix(PROFILE_MENU_PREFIX) {
                                let path = PathBuf::from(path);
                                let active = self
                                    .controller
                                    .state_snapshot()
                                    .profiles
                                    .iter()
                                    .find(|profile| profile.path == path)
                                    .is_some_and(|profile| profile.state.is_active());
                                if active {
                                    self.stop_profile(&path);
                                } else {
                                    self.start_profile(&path);
                                }
                            }
                        }
                    }
                }
                TrayAction::Tray(event) => {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        self.show_window(ctx);
                    }
                }
            }
        }

        if !self.quitting && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            // The window is hidden now; keep the app in the menu bar only.
            set_dock_icon_visible(false);
        }

        let state = self.controller.state_snapshot();
        if let Some(tray) = &mut self.tray
            && let Err(err) = tray.sync(&state)
        {
            tracing::warn!(error = %err, "failed to update tray menu");
        }

        if !self.quitting && self.source_error.is_none() {
            let mut active: Vec<PathBuf> = state
                .profiles
                .iter()
                .filter(|profile| profile.state.is_active())
                .map(|profile| profile.path.clone())
                .collect();
            active.sort();
            active.dedup();
            if active != self.enabled_profiles {
                self.enabled_profiles = active;
                self.persist_settings();
            }
        }

        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn toggle_autostart(&mut self) {
        let Some(tray) = &mut self.tray else {
            return;
        };
        let requested = tray.autostart.is_checked();
        let result = autostart().and_then(|autostart| {
            let result = if requested {
                autostart.enable()
            } else {
                autostart.disable()
            };
            result.context("failed to update autostart")
        });
        if let Err(err) = result {
            tray.autostart.set_checked(!requested);
            self.push_message(LogLevel::Error, format!("{err:#}"));
        } else {
            tray.autostart_checked = requested;
            self.push_message(
                LogLevel::Info,
                if requested {
                    "enabled start at login"
                } else {
                    "disabled start at login"
                },
            );
        }
    }

    fn render(&mut self, ui: &mut egui::Ui) {
        let state = self.controller.state_snapshot();
        let (jump_count, flow_count) = global_view::summary(&state);
        let mut quit_clicked = false;
        let mut page = self.page;
        let mut reload_clicked = false;
        let mut pick_file_clicked = false;
        let mut pick_folder_clicked = false;
        let mut clear_logs = false;
        let mut copy_logs = false;
        let mut log_level = self.log_level;
        let mut log_search = self.log_search.clone();
        let mut log_follow = self.log_follow;
        let mut profile_actions: Vec<(PathBuf, bool)> = Vec::new();
        let mut edit_profile: Option<(PathBuf, String)> = None;
        let mut new_profile_clicked = false;
        let mut profiles_source = self.profiles_source.clone();
        let source_error = self.source_error.clone();
        let tray_error = self.tray_error.clone();

        egui::Panel::top("header").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new("omni-tunnel").size(24.0).strong());
                    ui.label(egui::RichText::new(page_subtitle(page)).size(12.0).weak());
                });
                ui.add_space(12.0);
                ui.separator();
                if tab_button(ui, page == Page::Global, "Global view") {
                    page = Page::Global;
                }
                if tab_button(ui, page == Page::Profiles, "Profiles source") {
                    page = Page::Profiles;
                }
                if tab_button(ui, page == Page::Logs, "Logs") {
                    page = Page::Logs;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Quit").clicked() {
                        quit_clicked = true;
                    }
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(
                            rect.center(),
                            4.0,
                            egui::Color32::from_rgb(63, 185, 80),
                        );
                        ui.label(format!("{jump_count} jump hosts · {flow_count} open flows"));
                    });
                });
            });
            if let Some(error) = &tray_error {
                ui.colored_label(
                    egui::Color32::from_rgb(180, 120, 40),
                    format!("Tray icon unavailable: {error}"),
                );
            }
        });
        if quit_clicked {
            self.quit(ui.ctx());
        }
        self.page = page;

        match page {
            Page::Global => {
                egui::CentralPanel::default().show(ui, |ui| {
                    global_view::show(ui, &state);
                });
            }
            Page::Profiles => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.label(egui::RichText::new("Profiles source").strong().size(16.0));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label("Profiles source:");
                        ui.add(
                            egui::TextEdit::singleline(&mut profiles_source)
                                .desired_width((ui.available_width() - 190.0).max(120.0)),
                        );
                        if ui.button("File...").clicked() {
                            pick_file_clicked = true;
                        }
                        if ui.button("Folder...").clicked() {
                            pick_folder_clicked = true;
                        }
                        if ui.button("Reload").clicked() {
                            reload_clicked = true;
                        }
                        if ui.button("New profile").clicked() {
                            new_profile_clicked = true;
                        }
                    });
                    if let Some(error) = &source_error {
                        ui.colored_label(egui::Color32::LIGHT_RED, error);
                    }
                    ui.separator();
                    if state.profiles.is_empty() {
                        ui.label("No profiles loaded.");
                    }
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for (index, profile) in state.profiles.iter().enumerate() {
                            ui.push_id(index, |ui| {
                                ui.group(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.strong(&profile.name);
                                        ui.label(profile.state.label());
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .add_enabled(
                                                        profile.state.is_active(),
                                                        egui::Button::new("Stop"),
                                                    )
                                                    .clicked()
                                                {
                                                    profile_actions
                                                        .push((profile.path.clone(), false));
                                                }
                                                if ui
                                                    .add_enabled(
                                                        !profile.state.is_active(),
                                                        egui::Button::new("Start"),
                                                    )
                                                    .clicked()
                                                {
                                                    profile_actions
                                                        .push((profile.path.clone(), true));
                                                }
                                                if ui.button("Edit").clicked() {
                                                    edit_profile = Some((
                                                        profile.path.clone(),
                                                        profile.name.clone(),
                                                    ));
                                                }
                                            },
                                        );
                                    });
                                    if let (Some(user), Some(host), Some(port)) =
                                        (&profile.user, &profile.host, profile.port)
                                    {
                                        ui.label(format!("Target: {user}@{host}:{port}"));
                                    } else {
                                        ui.label(format!("Path: {}", profile.path.display()));
                                    }
                                    if let Some(error) = &profile.last_error {
                                        ui.colored_label(egui::Color32::LIGHT_RED, error);
                                    }
                                    if !profile.tasks.is_empty() {
                                        ui.add_space(4.0);
                                        egui::Grid::new((index, "tasks"))
                                            .num_columns(4)
                                            .striped(true)
                                            .show(ui, |ui| {
                                                ui.strong("Task");
                                                ui.strong("Kind");
                                                ui.strong("State");
                                                ui.strong("Detail");
                                                ui.end_row();
                                                for task in &profile.tasks {
                                                    ui.label(&task.label);
                                                    ui.label(&task.kind);
                                                    ui.label(if task.running {
                                                        "running"
                                                    } else {
                                                        "stopped"
                                                    });
                                                    let detail = task
                                                        .last_error
                                                        .clone()
                                                        .or_else(|| {
                                                            task.last_code
                                                                .map(|code| format!("exit {code}"))
                                                        })
                                                        .unwrap_or_default();
                                                    ui.label(detail);
                                                    ui.end_row();
                                                }
                                            });
                                    }
                                });
                            });
                        }
                    });
                });
            }
            Page::Logs => {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new("Logs").strong().size(16.0));
                        ui.separator();
                        ui.label(egui::RichText::new("Level").weak());
                        for level in [
                            LogLevel::Trace,
                            LogLevel::Debug,
                            LogLevel::Info,
                            LogLevel::Warn,
                            LogLevel::Error,
                        ] {
                            if tab_button(ui, log_level == level, level.label()) {
                                log_level = level;
                            }
                        }
                        ui.separator();
                        ui.add(
                            egui::TextEdit::singleline(&mut log_search)
                                .hint_text("filter message, target, span, field…")
                                .desired_width(230.0),
                        );
                        ui.checkbox(&mut log_follow, "Follow");
                        if ui.button("Copy").clicked() {
                            copy_logs = true;
                        }
                        if ui.button("Clear").clicked() {
                            clear_logs = true;
                        }
                    });
                    ui.separator();
                    let query = log_search.trim().to_lowercase();
                    let total = self.logs.len();
                    let mut shown = 0usize;
                    egui::ScrollArea::vertical()
                        .stick_to_bottom(log_follow)
                        .show(ui, |ui| {
                            let mut any = false;
                            for record in &self.logs {
                                if record.level < log_level || !log_matches(record, &query) {
                                    continue;
                                }
                                any = true;
                                shown += 1;
                                render_log_row(ui, record);
                            }
                            if !any {
                                ui.label(if total == 0 {
                                    "No logs yet."
                                } else {
                                    "No logs match the current filter."
                                });
                            }
                        });
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("{shown} / {total} events"))
                                .weak()
                                .small(),
                        );
                    });
                    if copy_logs {
                        let text = self
                            .logs
                            .iter()
                            .filter(|record| {
                                record.level >= log_level && log_matches(record, &query)
                            })
                            .map(format_log_record)
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.ctx().copy_text(text);
                    }
                });
            }
        }

        if let Some((path, name)) = edit_profile {
            match ProfileEditor::open(&path, &name) {
                Ok(editor) => self.profile_editor = Some(editor),
                Err(err) => self.push_message(
                    LogLevel::Error,
                    format!("failed to open profile {}: {err:#}", path.display()),
                ),
            }
        }
        if new_profile_clicked {
            let source = self.profiles_source.trim().to_owned();
            match profile_source_kind(Path::new(&source)) {
                Ok(ProfileSourceKind::SingleFile) => self.push_message(
                    LogLevel::Error,
                    "cannot create a new profile while the source is a single profile file; choose a directory or a manifest",
                ),
                Ok(_) => self.profile_editor = Some(ProfileEditor::new()),
                Err(err) => self.push_message(
                    LogLevel::Error,
                    format!("failed to inspect profile source: {err:#}"),
                ),
            }
        }

        let mut editor_save = false;
        let mut editor_cancel = false;
        if let Some(editor) = self.profile_editor.as_mut() {
            let mut open = true;
            egui::Window::new("Configure profile")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_width(560.0)
                .show(ui.ctx(), |ui| match editor.show(ui) {
                    EditorAction::Save => editor_save = true,
                    EditorAction::Cancel => editor_cancel = true,
                    EditorAction::None => {}
                });
            if !open {
                editor_cancel = true;
            }
        }
        if editor_cancel {
            self.profile_editor = None;
        }
        if editor_save {
            self.save_profile_editor();
        }

        if clear_logs {
            self.logs.clear();
        }
        if log_level != self.log_level {
            match self.controller.set_log_level(log_level) {
                Ok(()) => self.log_level = log_level,
                Err(err) => {
                    self.push_message(LogLevel::Error, format!("failed to set log level: {err:#}"))
                }
            }
        }
        self.log_search = log_search;
        self.log_follow = log_follow;
        self.profiles_source = profiles_source;
        if pick_file_clicked {
            if let Some(path) = pick_profile_file(&self.profiles_source) {
                self.profiles_source = path.to_string_lossy().into_owned();
                self.reload_profiles();
            }
        } else if pick_folder_clicked {
            if let Some(path) = pick_profile_directory(&self.profiles_source) {
                self.profiles_source = path.to_string_lossy().into_owned();
                self.reload_profiles();
            }
        } else if reload_clicked {
            self.reload_profiles();
        }
        for (path, start) in profile_actions {
            if start {
                self.start_profile(&path);
            } else {
                self.stop_profile(&path);
            }
        }
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }
}

impl eframe::App for DesktopApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.tick(&ctx);
        self.render(ui);
        self.awaiting_first_frame = false;
    }
}

pub fn run() -> Result<()> {
    let options = eframe::NativeOptions {
        system_font_fallback: true,
        viewport: egui::ViewportBuilder::default()
            .with_title("omni-tunnel")
            .with_app_id("omni-tunnel")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "omni-tunnel",
        options,
        Box::new(|cc| {
            let app = DesktopApp::new(cc)
                .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { err.into() })?;
            Ok(Box::new(app))
        }),
    )
    .map_err(|err| anyhow::anyhow!("{err}"))
}
