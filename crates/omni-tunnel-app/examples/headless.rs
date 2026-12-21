use std::path::PathBuf;
use std::time::Duration;

use omni_tunnel_app::{AppController, AppEvent};

fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config.toml".to_owned());
    let mut controller = AppController::new()?;
    controller.start_profile(PathBuf::from(path))?;
    let mut last_status = String::new();
    loop {
        while let Some(event) = controller.try_recv_event() {
            if let AppEvent::Log(line) = event {
                println!("LOG {line}");
            }
        }
        let state = controller.state_snapshot();
        let status = format!(
            "{}|{}",
            state.state.label(),
            state.last_error.clone().unwrap_or_default()
        );
        if status != last_status {
            println!("STATE {status}");
            last_status = status;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
