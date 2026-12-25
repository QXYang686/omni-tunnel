use std::num::NonZeroU64;
use std::sync::Arc;

use anyhow::Result;
use clap::Args;
use omni_tunnel_core::commands::watchdog;
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, Reporter};

#[derive(Debug, Args)]
pub struct WatchdogArgs {
    /// Heartbeat interval in seconds
    #[arg(long, value_name = "SECONDS", default_value = "5")]
    pub interval: NonZeroU64,

    /// Number of consecutive missed heartbeats allowed
    #[arg(long, value_name = "COUNT", default_value_t = 3)]
    pub count: u32,
}

#[tracing::instrument(skip_all, name = "watchdog", level = "debug")]
pub async fn run(
    target: &ConnectionTarget,
    args: WatchdogArgs,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    let interval = args.interval.get();
    let count = args.count;
    runtime::run_persistent(
        connect,
        move |connection, shutdown| async move {
            watchdog::run(connection, interval, count, shutdown).await
        },
        reporter,
    )
    .await
}
