use std::sync::Arc;

use anyhow::Result;
use clap::{ArgGroup, Args};
use omni_tunnel_core::commands::forward;
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, Reporter};
use omni_tunnel_core::spec::ForwardRule;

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

#[tracing::instrument(skip_all, name = "forward", level = "debug")]
pub async fn run(
    target: &ConnectionTarget,
    args: ForwardArgs,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    let local = args.local;
    let remote = args.remote;
    runtime::run_persistent(
        connect,
        move |connection, shutdown| {
            let local = local.clone();
            let remote = remote.clone();
            async move {
                forward::run(connection, local, remote, tokio::io::stderr(), shutdown).await
            }
        },
        reporter,
    )
    .await
}
