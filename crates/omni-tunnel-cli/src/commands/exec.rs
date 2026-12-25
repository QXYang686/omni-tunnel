use anyhow::Result;
use clap::Args;
use omni_tunnel_core::commands::exec;
use omni_tunnel_core::connect::ConnectionTarget;
use omni_tunnel_core::stdio::IoStreams;

use super::run_once;

#[derive(Debug, Args)]
pub struct ExecArgs {
    /// Remote command and its arguments
    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "COMMAND"
    )]
    pub command: Vec<String>,
}

impl ExecArgs {
    fn command_string(&self) -> String {
        self.command.join(" ")
    }
}

#[tracing::instrument(skip_all, name = "exec", level = "debug")]
pub async fn run(target: &ConnectionTarget, args: ExecArgs) -> Result<u8> {
    let command = args.command_string();
    run_once(target, move |connection, signal| async move {
        exec::run(connection, command, IoStreams::stdio(), signal).await
    })
    .await
}
