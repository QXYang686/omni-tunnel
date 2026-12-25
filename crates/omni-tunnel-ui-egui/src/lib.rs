//! egui/eframe desktop view for omni-tunnel.
//!
//! This crate contains all egui, eframe, and tray-icon code. The application
//! state and runtime live in `omni-tunnel-app`, so replacing this crate with a
//! different native UI toolkit does not require touching the core.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use anyhow::{Context as _, Result};
use auto_launch::{AutoLaunch, AutoLaunchBuilder};
use eframe::egui;
use omni_tunnel_app::{
    AppController, AppEvent, AppState, LogLevel, LogRecord, ProfileEntry, ProfileState,
};
use omni_tunnel_core::commands::profile;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

mod global_view;

const MAX_LOG_RECORDS: usize = 5000;
const PROFILE_MENU_PREFIX: &str = "profile:";

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct GuiSettings {
    profiles: Option<PathBuf>,
    #[serde(default)]
    enabled_profiles: Vec<PathBuf>,
    #[serde(default)]
    ui_fonts: Vec<PathBuf>,
}

fn settings_file() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|base| base.join("omni-tunnel").join("gui.toml"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(base.join("omni-tunnel").join("gui.toml"))
    }
}

fn load_settings() -> GuiSettings {
    let Some(path) = settings_file() else {
        return GuiSettings::default();
    };
    match std::fs::read_to_string(&path) {
        Ok(contents) => toml::from_str(&contents).unwrap_or_else(|err| {
            tracing::warn!(
                error = %err,
                path = %path.display(),
                "failed to parse GUI settings; using defaults"
            );
            GuiSettings::default()
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => GuiSettings::default(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                path = %path.display(),
                "failed to read GUI settings; using defaults"
            );
            GuiSettings::default()
        }
    }
}

fn save_settings(settings: &GuiSettings) -> Result<()> {
    let path = settings_file().context("could not determine the GUI settings path")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    let contents = toml::to_string(settings).context("failed to serialize GUI settings")?;
    std::fs::write(&path, contents)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

fn initial_profiles_source(settings: &GuiSettings) -> String {
    std::env::var("OMNI_TUNNEL_CONFIG")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            settings
                .profiles
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or_else(|| "config.toml".to_owned())
}

fn expand_home(path: PathBuf) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    path
}

fn current_picker_directory(source: &str) -> Option<PathBuf> {
    let source = source.trim();
    if source.is_empty() {
        return None;
    }
    let path = expand_home(PathBuf::from(source));
    if path.is_dir() {
        return Some(path);
    }
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() || !parent.is_dir() {
        return None;
    }
    Some(parent.to_path_buf())
}

fn pick_profile_file(source: &str) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new()
        .set_title("Select profile config or manifest")
        .add_filter("TOML", &["toml"]);
    if let Some(directory) = current_picker_directory(source) {
        dialog = dialog.set_directory(directory);
    }
    dialog.pick_file()
}

fn pick_profile_directory(source: &str) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title("Select profiles directory");
    if let Some(directory) = current_picker_directory(source) {
        dialog = dialog.set_directory(directory);
    }
    dialog.pick_folder()
}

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

struct TrayMenuParts {
    menu: Menu,
    status: MenuItem,
    show: MenuItem,
    start_all: MenuItem,
    stop_all: MenuItem,
    autostart: CheckMenuItem,
    quit: MenuItem,
    profiles: Vec<(PathBuf, CheckMenuItem)>,
}

struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    _show: MenuItem,
    start_all: MenuItem,
    stop_all: MenuItem,
    autostart: CheckMenuItem,
    _quit: MenuItem,
    profiles: Vec<(PathBuf, CheckMenuItem)>,
    autostart_checked: bool,
}

fn profile_menu_id(path: &Path) -> String {
    format!("{PROFILE_MENU_PREFIX}{}", path.to_string_lossy())
}

fn build_tray_menu(profiles: &[ProfileState], autostart_enabled: bool) -> Result<TrayMenuParts> {
    let menu = Menu::new();
    let status = MenuItem::with_id("status", "Status: 0/0 running", false, None);
    let show = MenuItem::with_id("show", "Show window", true, None);
    let start_all = MenuItem::with_id("start-all", "Start all", true, None);
    let stop_all = MenuItem::with_id("stop-all", "Stop all", false, None);
    let autostart =
        CheckMenuItem::with_id("autostart", "Start at login", true, autostart_enabled, None);
    let quit = MenuItem::with_id("quit", "Quit", true, None);

    let separator1 = PredefinedMenuItem::separator();
    let separator2 = PredefinedMenuItem::separator();
    let separator3 = PredefinedMenuItem::separator();
    menu.append_items(&[&status, &separator1])
        .context("failed to build tray menu")?;

    let mut profile_items = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let item = CheckMenuItem::with_id(
            profile_menu_id(&profile.path),
            format!("{} - {}", profile.name, profile.state.label()),
            true,
            profile.state.is_active(),
            None,
        );
        menu.append(&item).context("failed to build tray menu")?;
        profile_items.push((profile.path.clone(), item));
    }

    menu.append(&separator2)
        .context("failed to build tray menu")?;
    menu.append_items(&[&show, &start_all, &stop_all])
        .context("failed to build tray menu")?;
    menu.append(&separator3)
        .context("failed to build tray menu")?;
    menu.append_items(&[&autostart, &quit])
        .context("failed to build tray menu")?;

    Ok(TrayMenuParts {
        menu,
        status,
        show,
        start_all,
        stop_all,
        autostart,
        quit,
        profiles: profile_items,
    })
}

impl Tray {
    fn new(state: &AppState) -> Result<Self> {
        let autostart_enabled = autostart()
            .ok()
            .and_then(|autostart| autostart.is_enabled().ok())
            .unwrap_or(false);
        let parts = build_tray_menu(&state.profiles, autostart_enabled)?;

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(parts.menu))
            .with_tooltip("omni-tunnel")
            .with_icon(build_tray_icon()?)
            .build()
            .context("failed to create tray icon")?;

        Ok(Self {
            icon,
            status: parts.status,
            _show: parts.show,
            start_all: parts.start_all,
            stop_all: parts.stop_all,
            autostart: parts.autostart,
            _quit: parts.quit,
            profiles: parts.profiles,
            autostart_checked: autostart_enabled,
        })
    }

    fn sync(&mut self, state: &AppState) -> Result<()> {
        let same_profiles = self.profiles.len() == state.profiles.len()
            && self
                .profiles
                .iter()
                .zip(&state.profiles)
                .all(|((path, _), profile)| path == &profile.path);
        if !same_profiles {
            let parts = build_tray_menu(&state.profiles, self.autostart_checked)?;
            self.icon.set_menu(Some(Box::new(parts.menu)));
            self.status = parts.status;
            self._show = parts.show;
            self.start_all = parts.start_all;
            self.stop_all = parts.stop_all;
            self.autostart = parts.autostart;
            self._quit = parts.quit;
            self.profiles = parts.profiles;
        }

        for (path, item) in &self.profiles {
            if let Some(profile) = state.profiles.iter().find(|profile| &profile.path == path) {
                item.set_text(format!("{} - {}", profile.name, profile.state.label()));
                item.set_checked(profile.state.is_active());
            }
        }

        let running = state
            .profiles
            .iter()
            .filter(|profile| profile.state.is_active())
            .count();
        self.status.set_text(format!(
            "Status: {running}/{} running",
            state.profiles.len()
        ));
        self.start_all.set_enabled(
            state
                .profiles
                .iter()
                .any(|profile| !profile.state.is_active()),
        );
        self.stop_all.set_enabled(running > 0);
        let _ = self.icon.set_tooltip(Some(format!(
            "omni-tunnel: {running}/{} running",
            state.profiles.len()
        )));
        Ok(())
    }
}

fn autostart() -> Result<AutoLaunch> {
    let path = std::env::current_exe().context("failed to find the application executable")?;
    let path = path.to_string_lossy();
    let mut builder = AutoLaunchBuilder::new();
    builder.set_app_name("omni-tunnel");
    builder.set_app_path(&path);
    // Launch silently into the tray when started by the OS at login.
    builder.set_args(&["--hidden"]);
    builder.build().context("failed to configure autostart")
}

fn started_hidden() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|arg| arg == "--hidden" || arg == "--minimized")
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
    page: Page,
    profiles_source: String,
    saved_profiles: Option<PathBuf>,
    enabled_profiles: Vec<PathBuf>,
    ui_fonts: Vec<PathBuf>,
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

fn default_fallback_fonts() -> Vec<PathBuf> {
    #[allow(unused_mut)]
    let mut candidates = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let windows = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let fonts = windows.join("Fonts");
        candidates.extend(
            [
                "arialuni.ttf",
                "msyh.ttc",
                "msyh.ttf",
                "simhei.ttf",
                "simsun.ttc",
            ]
            .into_iter()
            .map(|name| fonts.join(name)),
        );
    }

    #[cfg(target_os = "macos")]
    {
        candidates.extend(
            [
                "/Library/Fonts/Arial Unicode.ttf",
                "/System/Library/Fonts/PingFang.ttc",
                "/System/Library/Fonts/STHeiti Light.ttc",
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
            ]
            .into_iter()
            .map(PathBuf::from),
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        candidates.extend(
            [
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJKsc-Regular.otf",
            ]
            .into_iter()
            .map(PathBuf::from),
        );
    }

    candidates
}

fn add_fallback_font(fonts: &mut egui::FontDefinitions, path: &Path, index: usize) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let name = format!("fallback-{index}");
    fonts
        .font_data
        .insert(name.clone(), Arc::new(egui::FontData::from_owned(bytes)));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push(name.clone());
    }
    true
}

fn install_fallback_fonts(ctx: &egui::Context, configured: &[PathBuf]) {
    let mut fonts = egui::FontDefinitions::default();
    let mut installed = 0usize;

    for path in configured {
        if add_fallback_font(&mut fonts, path, installed) {
            installed += 1;
            tracing::info!(font = %path.display(), "installed configured fallback font");
        } else {
            tracing::warn!(font = %path.display(), "configured fallback font could not be loaded");
        }
    }

    // One platform default fallback is enough for the common localized OS
    // messages; additional scripts can be supplied through `ui_fonts` without
    // changing the font-loading code.
    for path in default_fallback_fonts() {
        if add_fallback_font(&mut fonts, &path, installed) {
            installed += 1;
            tracing::info!(font = %path.display(), "installed platform fallback font");
            break;
        }
    }

    if installed == 0 {
        tracing::warn!("no fallback fonts found; some non-Latin text may not render");
        return;
    }
    ctx.set_fonts(fonts);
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

fn log_level_color(level: LogLevel) -> egui::Color32 {
    match level {
        LogLevel::Trace => egui::Color32::from_rgb(139, 148, 158),
        LogLevel::Debug => egui::Color32::from_rgb(88, 166, 255),
        LogLevel::Info => egui::Color32::from_rgb(63, 185, 80),
        LogLevel::Warn => egui::Color32::from_rgb(210, 153, 34),
        LogLevel::Error => egui::Color32::from_rgb(248, 81, 73),
    }
}

fn log_matches(record: &LogRecord, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    record.message.to_lowercase().contains(query)
        || record.target.to_lowercase().contains(query)
        || record
            .profile
            .as_deref()
            .is_some_and(|profile| profile.to_lowercase().contains(query))
        || record
            .spans
            .iter()
            .any(|span| span.to_lowercase().contains(query))
        || record.fields.iter().any(|(key, value)| {
            key.to_lowercase().contains(query) || value.to_lowercase().contains(query)
        })
}

fn render_log_row(ui: &mut egui::Ui, record: &LogRecord) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(
            egui::RichText::new(format!("+{:>7.3}s", record.elapsed.as_secs_f64()))
                .monospace()
                .weak(),
        );
        ui.label(
            egui::RichText::new(record.level.label())
                .monospace()
                .strong()
                .color(log_level_color(record.level)),
        );
        if let Some(profile) = &record.profile {
            ui.label(
                egui::RichText::new(format!("[{profile}]"))
                    .monospace()
                    .color(egui::Color32::from_rgb(42, 154, 162)),
            );
        }
        ui.label(egui::RichText::new(&record.target).monospace().weak());
        if !record.message.is_empty() {
            ui.label(&record.message);
        }
        for span in &record.spans {
            ui.label(egui::RichText::new(span).monospace().weak());
        }
        for (key, value) in &record.fields {
            ui.label(
                egui::RichText::new(format!("{key}={value}"))
                    .monospace()
                    .weak(),
            );
        }
    });
}

fn format_log_record(record: &LogRecord) -> String {
    let mut line = format!(
        "+{:.3}s {:<5} {}",
        record.elapsed.as_secs_f64(),
        record.level.label(),
        record.target
    );
    if let Some(profile) = &record.profile {
        line.push_str(&format!(" [{profile}]"));
    }
    if !record.message.is_empty() {
        line.push(' ');
        line.push_str(&record.message);
    }
    for span in &record.spans {
        line.push(' ');
        line.push_str(span);
    }
    for (key, value) in &record.fields {
        line.push_str(&format!(" {key}={value}"));
    }
    line
}

impl DesktopApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self> {
        apply_theme(&cc.egui_ctx);
        let controller = AppController::new()?;
        let settings = load_settings();
        install_fallback_fonts(&cc.egui_ctx, &settings.ui_fonts);
        let profiles_source = initial_profiles_source(&settings);
        let mut saved_profiles = settings.profiles.clone();
        let ui_fonts = settings.ui_fonts.clone();
        let mut enabled_profiles = settings.enabled_profiles.clone();
        enabled_profiles.sort();
        enabled_profiles.dedup();
        let hide_at_start = started_hidden();
        if hide_at_start {
            set_dock_icon_visible(false);
        }
        let mut source_error = None;
        let mut startup_errors = Vec::new();
        match profile::load_set(Path::new(profiles_source.trim())) {
            Ok(references) => {
                let (entries, available): (Vec<ProfileEntry>, Vec<PathBuf>) = references
                    .into_iter()
                    .map(|reference| {
                        (
                            ProfileEntry {
                                name: reference.name,
                                path: reference.path.clone(),
                            },
                            reference.path,
                        )
                    })
                    .unzip();
                controller.set_profiles(entries);
                saved_profiles = Some(PathBuf::from(profiles_source.trim()));
                for path in &enabled_profiles {
                    if available.iter().any(|candidate| candidate == path)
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
            ui_fonts,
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
            ui_fonts: self.ui_fonts.clone(),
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
        match profile::load_set(Path::new(&source)) {
            Ok(references) => {
                let count = references.len();
                self.controller.set_profiles(
                    references
                        .into_iter()
                        .map(|reference| ProfileEntry {
                            name: reference.name,
                            path: reference.path,
                        })
                        .collect(),
                );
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
