use std::path::PathBuf;

use anyhow::{Context as _, Result};

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct GuiSettings {
    pub(crate) profiles: Option<PathBuf>,
    #[serde(default)]
    pub(crate) enabled_profiles: Vec<PathBuf>,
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

pub(crate) fn load_settings() -> GuiSettings {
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

pub(crate) fn save_settings(settings: &GuiSettings) -> Result<()> {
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

pub(crate) fn initial_profiles_source(settings: &GuiSettings) -> String {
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

pub(crate) fn pick_profile_file(source: &str) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new()
        .set_title("Select profile config or manifest")
        .add_filter("TOML", &["toml"]);
    if let Some(directory) = current_picker_directory(source) {
        dialog = dialog.set_directory(directory);
    }
    dialog.pick_file()
}

pub(crate) fn pick_profile_directory(source: &str) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title("Select profiles directory");
    if let Some(directory) = current_picker_directory(source) {
        dialog = dialog.set_directory(directory);
    }
    dialog.pick_folder()
}
