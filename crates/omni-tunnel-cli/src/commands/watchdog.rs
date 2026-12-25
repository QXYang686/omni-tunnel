use std::num::NonZeroU64;
use std::sync::Arc;

use anyhow::Result;
use clap::Args;
use omni_tunnel_app::{ConnectionTarget, Reporter};

#[derive(Debug, Args)]
pub struct WatchdogArgs {
    /// Heartbeat interval in seconds
    #[arg(long, value_name = "SECONDS", default_value = "5")]
    pub interval: NonZeroU64,

    /// Number of consecutive missed heartbeats allowed
    #[arg(long, value_name = "COUNT", default_value_t = 3)]
    pub count: u32,
}

pub async fn run(
    target: &ConnectionTarget,
    args: WatchdogArgs,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    omni_tunnel_app::operations::watchdog(target, args.interval.get(), args.count, reporter).await
}
