#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn single_instance_name() -> String {
    // On macOS `single_instance` treats the name as a file path. A relative
    // path depends on the process working directory, which is `/` for apps
    // launched from Finder, so creating the lock file fails with a permission
    // error and the app exits immediately. Use an absolute, writable path in
    // the per-user temporary directory instead.
    #[cfg(target_os = "macos")]
    {
        std::env::temp_dir()
            .join("omni-tunnel-gui.lock")
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(not(target_os = "macos"))]
    {
        "omni-tunnel-gui".to_owned()
    }
}

fn main() {
    let _instance = match single_instance::SingleInstance::new(&single_instance_name()) {
        Ok(instance) if instance.is_single() => instance,
        Ok(_) => {
            eprintln!("omni-tunnel-gui: already running");
            return;
        }
        Err(error) => {
            eprintln!("omni-tunnel-gui: failed to initialize single-instance guard: {error}");
            std::process::exit(1);
        }
    };

    if let Err(error) = omni_tunnel_ui_egui::run() {
        eprintln!("omni-tunnel-gui: {error:#}");
        std::process::exit(1);
    }
}
