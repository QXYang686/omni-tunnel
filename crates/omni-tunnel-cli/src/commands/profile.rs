use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Args;
use omni_tunnel_app::{ConnectionTarget, ProfileConfig, Reporter};

#[derive(Debug, Args)]
pub struct ProfileArgs {
    /// Path to the TOML profile configuration
    #[arg(
        short = 'c',
        long = "config",
        value_name = "CONFIG",
        default_value = "config.toml"
    )]
    pub config: PathBuf,
}

pub async fn run(
    target: &ConnectionTarget,
    user: String,
    profile_config: ProfileConfig,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    omni_tunnel_app::operations::profile(target, &user, profile_config, reporter).await
}
