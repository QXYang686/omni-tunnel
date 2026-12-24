use std::path::PathBuf;
use std::time::Duration;

use omni_tunnel_app::{AppController, AppEvent, ProfileEntry};

fn main() -> anyhow::Result<()> {
    let mut paths: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    if paths.is_empty() {
        paths.push(PathBuf::from("config.toml"));
    }
    let entries: Vec<ProfileEntry> = paths
        .into_iter()
        .map(|path| {
            let name = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            ProfileEntry { name, path }
        })
        .collect();

    let mut controller = AppController::new()?;
    controller.set_profiles(entries.clone());
    for entry in &entries {
        if let Err(err) = controller.start_profile(&entry.path) {
            println!("ERROR {}: {err:#}", entry.path.display());
        }
    }

    let mut last_status = String::new();
    loop {
        while let Some(event) = controller.try_recv_event() {
            match event {
                AppEvent::Log { profile, line } => match profile {
                    Some(profile) => println!("LOG [{profile}] {line}"),
                    None => println!("LOG {line}"),
                },
                AppEvent::StateChanged => {}
            }
        }
        let state = controller.state_snapshot();
        let status = state
            .profiles
            .iter()
            .map(|profile| {
                format!(
                    "{}|{}|{}",
                    profile.name,
                    profile.state.label(),
                    profile.last_error.clone().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(" ; ");
        if status != last_status {
            println!("STATE {status}");
            last_status = status;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
