use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use omni_tunnel_core::connect::ConnectionTarget;
use omni_tunnel_core::sftp::{GetOptions, PutOptions, SftpClient, get_file, put_file};
use omni_tunnel_core::ssh::Connection;

use super::run_once;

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

#[tracing::instrument(skip_all, name = "sftp", level = "debug")]
pub async fn run(target: &ConnectionTarget, args: SftpArgs) -> Result<u8> {
    run_once(target, move |connection, _shutdown| async move {
        run_sftp(connection, args).await
    })
    .await
}

#[tracing::instrument(skip_all, name = "sftp_session", level = "debug")]
async fn run_sftp(connection: Connection, args: SftpArgs) -> Result<u8> {
    let mut client = SftpClient::connect(&connection).await?;
    let result = match args.command {
        SftpCommand::Put(args) => {
            let remote = match args.remote {
                Some(remote) => remote,
                None => default_remote_path(&args.local)?,
            };
            put_file(
                &mut client,
                &args.local,
                &remote,
                PutOptions {
                    preserve: args.preserve,
                    mode: args.mode,
                },
            )
            .await
        }
        SftpCommand::Get(args) => {
            let local = match args.local {
                Some(local) => local,
                None => default_local_path(&args.remote)?,
            };
            get_file(
                &mut client,
                &args.remote,
                &local,
                GetOptions {
                    preserve: args.preserve,
                    mode: args.mode,
                },
            )
            .await
        }
    };

    if result.is_ok() {
        client.close().await?;
    }
    result?;
    Ok(0)
}

fn default_remote_path(local: &Path) -> Result<String> {
    local
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .context("local path has no file name; specify REMOTE_PATH")
}

fn default_local_path(remote: &str) -> Result<PathBuf> {
    let name = remote.rsplit('/').next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." {
        bail!("remote path has no file name; specify LOCAL_PATH");
    }
    Ok(PathBuf::from(name))
}
