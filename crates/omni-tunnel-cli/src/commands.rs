use std::future::Future;

use anyhow::Result;
use omni_tunnel_core::connect::{ConnectionTarget, establish_connection};
use omni_tunnel_core::runtime::{self, CancellationToken};
use omni_tunnel_core::ssh::Connection;

pub mod agent;
pub mod exec;
pub mod forward;
pub mod idle;
pub mod internal;
pub mod profile;
pub mod sftp;
pub mod shell;
pub mod watchdog;

pub(crate) async fn run_once<F, Fut>(target: &ConnectionTarget, task: F) -> Result<u8>
where
    F: FnOnce(Connection, CancellationToken) -> Fut,
    Fut: Future<Output = Result<u8>> + Send + 'static,
{
    let connection = establish_connection(target).await?;
    let shutdown = CancellationToken::new();
    let task = task(connection.clone(), shutdown.child_token());
    let result = runtime::run_single(connection.clone(), shutdown, task).await;
    connection.disconnect().await;
    result
}
