use std::process::ExitCode;

use clap::Parser;
use omni_tunnel_cli::cli::Cli;
use omni_tunnel_cli::logging;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    logging::init_tracing(cli.verbose);
    match omni_tunnel_cli::run(cli).await {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("omni-tunnel: {err:#}");
            ExitCode::FAILURE
        }
    }
}
