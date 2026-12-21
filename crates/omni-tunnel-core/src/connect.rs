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
