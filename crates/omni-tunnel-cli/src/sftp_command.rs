use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::cli::{SftpArgs, SftpCommand};
use omni_tunnel_core::runtime::ShutdownSignal;
use omni_tunnel_core::sftp::{GetOptions, PutOptions, SftpClient, get_file, put_file};
use omni_tunnel_core::ssh::Connection;

#[tracing::instrument(skip_all, name = "sftp", level = "debug")]
pub async fn run(connection: Connection, args: SftpArgs, _shutdown: ShutdownSignal) -> Result<u8> {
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
