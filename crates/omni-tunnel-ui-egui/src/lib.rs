//! egui/eframe desktop view for omni-tunnel.
//!
//! This crate contains all egui, eframe, and tray-icon code. The application
//! state and runtime live in `omni-tunnel-app`, so replacing this crate with a
//! different native UI toolkit does not require touching the core.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use anyhow::{Context as _, Result};
use auto_launch::{AutoLaunch, AutoLaunchBuilder};
use eframe::egui;
use omni_tunnel_app::{AppController, AppEvent, AppState, RunState};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const MAX_LOG_LINES: usize = 2000;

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

enum TrayAction {
    Menu(MenuEvent),
    Tray(TrayIconEvent),
}

struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    start: MenuItem,
    stop: MenuItem,
    autostart: CheckMenuItem,
}

impl Tray {
    fn new() -> Result<Self> {
        let menu = Menu::new();
        let status = MenuItem::with_id("status", "Status: Stopped", false, None);
        let show = MenuItem::with_id("show", "Show window", true, None);
        let start = MenuItem::with_id("start", "Start", true, None);
        let stop = MenuItem::with_id("stop", "Stop", false, None);
        let quit = MenuItem::with_id("quit", "Quit", true, None);
        let autostart_enabled = autostart()
            .ok()
            .and_then(|autostart| autostart.is_enabled().ok())
            .unwrap_or(false);
        let autostart =
            CheckMenuItem::with_id("autostart", "Start at login", true, autostart_enabled, None);
        let separator = PredefinedMenuItem::separator();
        let separator2 = PredefinedMenuItem::separator();
        menu.append_items(&[
            &status,
            &separator,
            &show,
            &start,
            &stop,
            &separator2,
            &autostart,
            &quit,
        ])
        .context("failed to build tray menu")?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("omni-tunnel")
            .with_icon(build_tray_icon()?)
            .build()
            .context("failed to create tray icon")?;

        Ok(Self {
            icon,
            status,
            start,
            stop,
            autostart,
        })
    }

    fn update(&self, state: &AppState) {
        self.status
            .set_text(format!("Status: {}", state.state.label()));
        self.start
            .set_enabled(matches!(state.state, RunState::Stopped | RunState::Error));
        self.stop
            .set_enabled(!matches!(state.state, RunState::Stopped));
        let _ = self
            .icon
            .set_tooltip(Some(format!("omni-tunnel: {}", state.state.label())));
    }
}

fn autostart() -> Result<AutoLaunch> {
    let path = std::env::current_exe().context("failed to find the application executable")?;
    let path = path.to_string_lossy();
    let mut builder = AutoLaunchBuilder::new();
    builder.set_app_name("omni-tunnel");
    builder.set_app_path(&path);
    builder.build().context("failed to configure autostart")
}

fn build_tray_icon() -> Result<tray_icon::Icon> {
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let center = (SIZE as f32 - 1.0) / 2.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let distance = (dx * dx + dy * dy).sqrt();
            let offset = (y * SIZE + x) * 4;
            if distance <= 14.0 {
                rgba[offset] = 32;
                rgba[offset + 1] = 150;
                rgba[offset + 2] = 160;
                rgba[offset + 3] = 255;
            }
            let in_bar = (10..=21).contains(&x)
                && ((9..=11).contains(&y) || (15..=17).contains(&y) || (21..=23).contains(&y));
            if in_bar {
                rgba[offset] = 245;
                rgba[offset + 1] = 250;
                rgba[offset + 2] = 250;
                rgba[offset + 3] = 255;
            }
        }
    }
    tray_icon::Icon::from_rgba(rgba, SIZE as u32, SIZE as u32)
        .context("failed to build tray icon image")
}

fn install_tray_handlers(ctx: &egui::Context) -> Receiver<TrayAction> {
    let (sender, receiver) = mpsc::channel();

    let menu_sender = sender.clone();
    let menu_ctx = ctx.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let _ = menu_sender.send(TrayAction::Menu(event));
        menu_ctx.request_repaint();
    })));

    let tray_ctx = ctx.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        let _ = sender.send(TrayAction::Tray(event));
        tray_ctx.request_repaint();
    }));

    receiver
}

pub struct DesktopApp {
    controller: AppController,
    config_path: String,
    logs: VecDeque<String>,
    tray: Option<Tray>,
    tray_events: Option<Receiver<TrayAction>>,
    tray_error: Option<String>,
    quitting: bool,
    awaiting_first_frame: bool,
    last_tray_state: Option<RunState>,
}

impl DesktopApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self> {
        let controller = AppController::new()?;
        let config_path =
            std::env::var("OMNI_TUNNEL_CONFIG").unwrap_or_else(|_| "config.toml".to_owned());

        let (tray, tray_events, tray_error) = match Tray::new() {
            Ok(tray) => {
                let events = install_tray_handlers(&cc.egui_ctx);
                (Some(tray), Some(events), None)
            }
            Err(err) => {
                tracing::warn!(error = %err, "tray icon unavailable");
                (None, None, Some(format!("{err:#}")))
            }
        };

        Ok(Self {
            controller,
            config_path,
            logs: VecDeque::new(),
            tray,
            tray_events,
            tray_error,
            quitting: false,
            awaiting_first_frame: true,
            last_tray_state: None,
        })
    }

    fn push_log(&mut self, line: &str) {
        for line in line.lines() {
            self.logs.push_back(line.to_owned());
        }
        while self.logs.len() > MAX_LOG_LINES {
            self.logs.pop_front();
        }
    }

    fn start_profile(&mut self) {
        let path = self.config_path.trim();
        if path.is_empty() {
            self.push_log("config path is empty");
            return;
        }
        if let Err(err) = self.controller.start_profile(PathBuf::from(path)) {
            self.push_log(&format!("failed to start profile: {err:#}"));
        }
    }

    fn show_window(&self, ctx: &egui::Context) {
        set_dock_icon_visible(true);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn quit(&mut self, ctx: &egui::Context) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        self.controller.stop_profile();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn tick(&mut self, ctx: &egui::Context) {
        if self.awaiting_first_frame {
            // eframe 0.38 creates the window hidden and only reveals it after
            // the first full UI pass. While hidden it runs `logic` only, so
            // without this command `ui` never runs and the window never
            // becomes visible.
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
        }

        while let Some(event) = self.controller.try_recv_event() {
            if let AppEvent::Log(line) = event {
                self.push_log(&line);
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
                TrayAction::Menu(event) => match event.id.as_ref() {
                    "show" => self.show_window(ctx),
                    "start" => self.start_profile(),
                    "stop" => self.controller.stop_profile(),
                    "autostart" => self.toggle_autostart(),
                    "quit" => self.quit(ctx),
                    _ => {}
                },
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
        if self.last_tray_state != Some(state.state) {
            if let Some(tray) = &self.tray {
                tray.update(&state);
            }
            self.last_tray_state = Some(state.state);
        }

        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn toggle_autostart(&mut self) {
        let Some(tray) = &self.tray else {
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
            self.push_log(&format!("{err:#}"));
        } else {
            self.push_log(if requested {
                "enabled start at login"
            } else {
                "disabled start at login"
            });
        }
    }

    fn render(&mut self, ui: &mut egui::Ui) {
        let state = self.controller.state_snapshot();
        let mut quit_clicked = false;

        egui::Panel::top("header").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("omni-tunnel");
                ui.separator();
                ui.label(format!("Status: {}", state.state.label()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Quit").clicked() {
                        quit_clicked = true;
                    }
                });
            });
            if let Some(error) = &self.tray_error {
                ui.colored_label(
                    egui::Color32::from_rgb(180, 120, 40),
                    format!("Tray icon unavailable: {error}"),
                );
            }
        });
        if quit_clicked {
            self.quit(ui.ctx());
        }

        let mut clear_logs = false;
        egui::Panel::bottom("logs")
            .resizable(true)
            .default_size(220.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Logs");
                    if ui.button("Clear").clicked() {
                        clear_logs = true;
                    }
                });
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.logs {
                            ui.monospace(line);
                        }
                    });
            });
        if clear_logs {
            self.logs.clear();
        }

        let mut start_clicked = false;
        let mut stop_clicked = false;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Profile:");
                ui.add(
                    egui::TextEdit::singleline(&mut self.config_path)
                        .desired_width(ui.available_width() - 120.0),
                );
            });
            ui.horizontal(|ui| {
                let running = !matches!(state.state, RunState::Stopped);
                if ui
                    .add_enabled(!running, egui::Button::new("Start"))
                    .clicked()
                {
                    start_clicked = true;
                }
                if ui.add_enabled(running, egui::Button::new("Stop")).clicked() {
                    stop_clicked = true;
                }
                if ui.button("Reload config").clicked() {
                    self.start_profile();
                }
            });

            if let Some(error) = &state.last_error {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
            }

            ui.separator();
            if let (Some(user), Some(host), Some(port)) = (&state.user, &state.host, state.port) {
                ui.label(format!("Target: {user}@{host}:{port}"));
            } else {
                ui.label("Target: not loaded");
            }

            ui.add_space(8.0);
            ui.strong("Tasks");
            if state.tasks.is_empty() {
                ui.label("No profile loaded.");
            } else {
                egui::Grid::new("tasks")
                    .num_columns(4)
                    .striped(true)
                    .show(ui, |ui| {
                        ui.strong("Task");
                        ui.strong("Kind");
                        ui.strong("State");
                        ui.strong("Detail");
                        ui.end_row();
                        for task in &state.tasks {
                            ui.label(&task.label);
                            ui.label(&task.kind);
                            ui.label(if task.running { "running" } else { "stopped" });
                            let detail = task
                                .last_error
                                .clone()
                                .or_else(|| task.last_code.map(|code| format!("exit {code}")))
                                .unwrap_or_default();
                            ui.label(detail);
                            ui.end_row();
                        }
                    });
            }
        });

        if start_clicked {
            self.start_profile();
        }
        if stop_clicked {
            self.controller.stop_profile();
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
        viewport: egui::ViewportBuilder::default()
            .with_title("omni-tunnel")
            .with_app_id("omni-tunnel")
            .with_inner_size([920.0, 680.0])
            .with_min_inner_size([640.0, 440.0]),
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
