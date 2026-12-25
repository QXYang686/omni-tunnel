pub mod cli;
pub mod commands;
pub mod dispatch;
pub mod logging;
pub mod reporter;
pub mod settings;
mod terminal;

use anyhow::Result;

use cli::{Cli, Command};

pub async fn run(cli: Cli) -> Result<u8> {
    if let Some(Command::Internal(args)) = &cli.command {
        return commands::internal::run(&args.command).await;
    }
    let resolved = settings::resolve(cli)?;
    dispatch::run(resolved).await
}
