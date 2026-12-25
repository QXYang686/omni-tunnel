use anyhow::Result;
use clap::Args;
use omni_tunnel_app::ConnectionTarget;

#[derive(Debug, Args)]
pub struct ShellArgs {}

pub async fn run(target: &ConnectionTarget, _args: ShellArgs) -> Result<u8> {
    omni_tunnel_app::operations::shell(target).await
}
