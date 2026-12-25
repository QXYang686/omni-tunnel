use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Subcommand};
use omni_tunnel_app::ConnectionTarget;
use omni_tunnel_app::sftp::{SftpCommand as AppSftpCommand, run as run_sftp};

#[derive(Debug, Args)]
pub struct SftpArgs {
    #[command(subcommand)]
    pub command: SftpCommand,
}

#[derive(Debug, Subcommand)]
pub enum SftpCommand {
    /// Upload a local file
    Put(SftpPutArgs),

    /// Download a remote file
    Get(SftpGetArgs),
}

#[derive(Debug, Args)]
pub struct SftpPutArgs {
    /// Local file to upload
    #[arg(value_name = "LOCAL_PATH")]
    pub local: PathBuf,

    /// Remote destination path; defaults to the local file name
    #[arg(value_name = "REMOTE_PATH")]
    pub remote: Option<String>,

    /// Preserve permission bits and timestamps
    #[arg(short = 'p', long)]
    pub preserve: bool,

    /// Set destination permissions (octal, 0000-0777)
    #[arg(
        long,
        value_name = "MODE",
        value_parser = parse_mode,
        conflicts_with = "preserve"
    )]
    pub mode: Option<u32>,
}

#[derive(Debug, Args)]
pub struct SftpGetArgs {
    /// Remote file to download
    #[arg(value_name = "REMOTE_PATH")]
    pub remote: String,

    /// Local destination path; defaults to the remote file name
    #[arg(value_name = "LOCAL_PATH")]
    pub local: Option<PathBuf>,

    /// Preserve permission bits and timestamps
    #[arg(short = 'p', long)]
    pub preserve: bool,

    /// Set local file permissions (octal, 0000-0777)
    #[arg(
        long,
        value_name = "MODE",
        value_parser = parse_mode,
        conflicts_with = "preserve"
    )]
    pub mode: Option<u32>,
}

fn parse_mode(value: &str) -> std::result::Result<u32, String> {
    let value = value.strip_prefix("0o").unwrap_or(value);
    let mode =
        u32::from_str_radix(value, 8).map_err(|_| format!("invalid octal mode '{value}'"))?;
    if mode > 0o777 {
        return Err("mode must be between 0000 and 0777".to_owned());
    }
    Ok(mode)
}

pub async fn run(target: &ConnectionTarget, args: SftpArgs) -> Result<u8> {
    let command = match args.command {
        SftpCommand::Put(args) => AppSftpCommand::Put {
            local: args.local,
            remote: args.remote,
            preserve: args.preserve,
            mode: args.mode,
        },
        SftpCommand::Get(args) => AppSftpCommand::Get {
            remote: args.remote,
            local: args.local,
            preserve: args.preserve,
            mode: args.mode,
        },
    };
    run_sftp(target, command).await
}
