#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let _instance = match single_instance::SingleInstance::new("omni-tunnel-gui") {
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
