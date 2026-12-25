use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use anyhow::{Context, Result};
use auto_launch::{AutoLaunch, AutoLaunchBuilder};
use eframe::egui;
use omni_tunnel_app::{AppState, ProfileState};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::PROFILE_MENU_PREFIX;

pub(crate) enum TrayAction {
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

pub(crate) struct Tray {
    icon: TrayIcon,
    status: MenuItem,
    _show: MenuItem,
    start_all: MenuItem,
    stop_all: MenuItem,
    pub(crate) autostart: CheckMenuItem,
    _quit: MenuItem,
    profiles: Vec<(PathBuf, CheckMenuItem)>,
    pub(crate) autostart_checked: bool,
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
    pub(crate) fn new(state: &AppState) -> Result<Self> {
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

    pub(crate) fn sync(&mut self, state: &AppState) -> Result<()> {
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

pub(crate) fn autostart() -> Result<AutoLaunch> {
    let path = std::env::current_exe().context("failed to find the application executable")?;
    let path = path.to_string_lossy();
    let mut builder = AutoLaunchBuilder::new();
    builder.set_app_name("omni-tunnel");
    builder.set_app_path(&path);
    // Launch silently into the tray when started by the OS at login.
    builder.set_args(&["--hidden"]);
    builder.build().context("failed to configure autostart")
}

pub(crate) fn started_hidden() -> bool {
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

pub(crate) fn install_tray_handlers(ctx: &egui::Context) -> Receiver<TrayAction> {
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
