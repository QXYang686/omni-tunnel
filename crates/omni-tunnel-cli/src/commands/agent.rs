use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::{ArgGroup, Args};
use omni_tunnel_app::{ConnectionTarget, LocalAgentConfig, Reporter};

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

pub async fn run(
    target: &ConnectionTarget,
    user: String,
    args: AgentArgs,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let local_agent = match args.agent {
        None => LocalAgentConfig::Disabled,
        Some(None) => LocalAgentConfig::Default,
        Some(Some(path)) if path.is_empty() => {
            bail!("local agent socket/pipe path must not be empty")
        }
        Some(Some(path)) => LocalAgentConfig::Path(path),
    };
    omni_tunnel_app::operations::agent(target, &user, args.identity_file, local_agent, reporter)
        .await
}
