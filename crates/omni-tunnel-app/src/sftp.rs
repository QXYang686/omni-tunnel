use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use omni_tunnel_core::connect::ConnectionTarget;
use omni_tunnel_core::sftp::{GetOptions, PutOptions, SftpClient, get_file, put_file};
use omni_tunnel_core::ssh::Connection;

use super::operations::run_once;

pub enum SftpCommand {
    Put {
        local: PathBuf,
        remote: Option<String>,
        preserve: bool,
        mode: Option<u32>,
    },
    Get {
        remote: String,
        local: Option<PathBuf>,
        preserve: bool,
        mode: Option<u32>,
    },
}

#[tracing::instrument(skip_all, name = "sftp", level = "debug")]
pub async fn run(target: &ConnectionTarget, command: SftpCommand) -> Result<u8> {
    run_once(target, move |connection, _shutdown| async move {
        run_sftp(connection, command).await
    })
    .await
}

async fn run_sftp(connection: Connection, command: SftpCommand) -> Result<u8> {
    let mut client = SftpClient::connect(&connection).await?;
    let result = match command {
        SftpCommand::Put {
            local,
            remote,
            preserve,
            mode,
        } => {
            let remote = match remote {
                Some(remote) => remote,
                None => default_remote_path(&local)?,
            };
            put_file(&mut client, &local, &remote, PutOptions { preserve, mode }).await
        }
        SftpCommand::Get {
            remote,
            local,
            preserve,
            mode,
        } => {
            let local = match local {
                Some(local) => local,
                None => default_local_path(&remote)?,
            };
            get_file(&mut client, &remote, &local, GetOptions { preserve, mode }).await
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
