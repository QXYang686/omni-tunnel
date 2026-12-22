use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::{ArgGroup, Args};
use omni_tunnel_core::commands::agent;
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, Reporter};

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("agent_identity")
        .required(true)
        .multiple(true)
        .args(["identity_file", "agent"])
))]
pub struct AgentArgs {
    /// Local private key to expose through the forwarded agent
    #[arg(short, long, value_name = "IDENTITY_FILE")]
    pub identity_file: Vec<PathBuf>,

    /// Also expose identities from the local ssh-agent
    #[arg(short = 'A', long)]
    pub agent: bool,
}

pub async fn run(
    target: &ConnectionTarget,
    user: String,
    args: AgentArgs,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    let identity_file = args.identity_file;
    let use_local_agent = args.agent;
    runtime::run_persistent(
        connect,
        move |connection, shutdown| {
            let identity_file = identity_file.clone();
            let user = user.clone();
            async move {
                agent::run(
                    connection,
                    identity_file,
                    use_local_agent,
                    user,
                    tokio::io::stderr(),
                    shutdown,
                )
                .await
            }
        },
        reporter,
    )
    .await
}
