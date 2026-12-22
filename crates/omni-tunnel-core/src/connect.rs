use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use anyhow::Result;

use crate::spec::JumpHosts;
use crate::ssh::{Connection, auth, jump};

/// Everything needed to establish an authenticated SSH connection.
#[derive(Clone)]
pub struct ConnectionTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub identity_file: Vec<PathBuf>,
    pub password: Option<String>,
    pub jump: Option<JumpHosts>,
    pub remote_helper: Option<PathBuf>,
}

pub async fn establish_connection(target: &ConnectionTarget) -> Result<Connection> {
    let jump_hops = target
        .jump
        .as_ref()
        .map(|jump| jump.hops.len())
        .unwrap_or(0);
    tracing::debug!(
        host = %target.host,
        port = target.port,
        user = %target.user,
        jump_hops,
        identity_files = target.identity_file.len(),
        password_auth = target.password.is_some(),
        remote_helper = target.remote_helper.is_some(),
        "establishing SSH connection"
    );
    let connection = jump::connect_target(
        &target.host,
        target.port,
        &target.user,
        target.jump.as_ref(),
        &target.identity_file,
        target.password.as_deref(),
    )
    .await?;
    auth::authenticate(
        &connection,
        &target.user,
        &target.identity_file,
        target.password.as_deref(),
    )
    .await?;
    tracing::info!(
        host = %target.host,
        port = target.port,
        user = %target.user,
        jump_hops,
        identity_files = target.identity_file.len(),
        password_auth = target.password.is_some(),
        remote_helper = target.remote_helper.is_some(),
        "SSH connection ready"
    );
    if let Some(path) = &target.remote_helper {
        let helper = crate::helper::upload(&connection, path).await?;
        connection.set_remote_helper(helper);
    }
    Ok(connection)
}

pub type ConnectFuture = Pin<Box<dyn Future<Output = Result<Connection>> + Send>>;

/// Build a reusable connect callback for `runtime::run_persistent`.
pub fn connector(target: ConnectionTarget) -> impl FnMut() -> ConnectFuture {
    move || {
        let target = target.clone();
        Box::pin(async move { establish_connection(&target).await })
    }
}
