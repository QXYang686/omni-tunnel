use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::{ArgGroup, Args};
use omni_tunnel_core::commands::agent;
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, Reporter};
use omni_tunnel_core::ssh::agent::LocalAgentConfig;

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

    /// Expose identities from the local ssh-agent; optional SOCKET|PIPE path
    #[arg(short = 'A', long, value_name = "SOCKET|PIPE", num_args = 0..=1)]
    pub agent: Option<Option<String>>,
}

#[tracing::instrument(skip_all, name = "agent", level = "debug")]
pub async fn run(
    target: &ConnectionTarget,
    user: String,
    args: AgentArgs,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    let identity_file = args.identity_file;
    let local_agent = match args.agent {
        None => LocalAgentConfig::Disabled,
        Some(None) => LocalAgentConfig::Default,
        Some(Some(path)) if path.is_empty() => {
            bail!("local agent socket/pipe path must not be empty")
        }
        Some(Some(path)) => LocalAgentConfig::Path(path),
    };
    runtime::run_persistent(
        connect,
        move |connection, shutdown| {
            let identity_file = identity_file.clone();
            let local_agent = local_agent.clone();
            let user = user.clone();
            async move {
                agent::run(
                    connection,
                    identity_file,
                    local_agent,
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
