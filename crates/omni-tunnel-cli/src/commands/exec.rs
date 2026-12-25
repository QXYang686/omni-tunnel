use anyhow::Result;
use clap::Args;
use omni_tunnel_app::ConnectionTarget;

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

pub async fn run(target: &ConnectionTarget, args: ExecArgs) -> Result<u8> {
    omni_tunnel_app::operations::exec(target, args.command_string()).await
}
