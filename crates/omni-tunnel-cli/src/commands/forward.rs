use std::sync::Arc;

use anyhow::Result;
use clap::{ArgGroup, Args};
use omni_tunnel_app::{ConnectionTarget, ForwardRule, Reporter};

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("forward_direction")
        .required(true)
        .multiple(true)
        .args(["local", "remote"])
))]
pub struct ForwardArgs {
    /// Local forward: [bind:]port:host:hostport | socks5://[bind:]port | http://[bind:]port | web://[bind:]port
    #[arg(short = 'L', long = "local", value_name = "LOCAL")]
    pub local: Vec<ForwardRule>,

    /// Remote forward: [bind:]port:host:hostport | socks5://[bind:]port | http://[bind:]port | web://[bind:]port
    #[arg(short = 'R', long = "remote", value_name = "REMOTE")]
    pub remote: Vec<ForwardRule>,
}

pub async fn run(
    target: &ConnectionTarget,
    args: ForwardArgs,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    omni_tunnel_app::operations::forward(target, args.local, args.remote, reporter).await
}
