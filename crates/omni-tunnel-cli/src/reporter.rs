use std::time::Duration;

use omni_tunnel_core::runtime::Reporter;

pub struct StderrReporter;

impl Reporter for StderrReporter {
    fn reconnecting(&self, delay: Duration) {
        eprintln!(
            "omni-tunnel: connection lost; reconnecting in {:.1}s",
            delay.as_secs_f64()
        );
    }

    fn reconnected(&self) {
        eprintln!("omni-tunnel: reconnected");
    }

    fn reconnect_failed(&self, error: &anyhow::Error) {
        eprintln!("omni-tunnel: reconnect failed: {error:#}");
    }
}
