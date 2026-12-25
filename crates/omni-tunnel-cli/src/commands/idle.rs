use std::sync::Arc;

use anyhow::Result;
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, CancellationToken, Reporter};
use omni_tunnel_core::ssh::Connection;
use tokio::io::AsyncWriteExt;

#[tracing::instrument(skip_all, name = "idle", level = "debug")]
pub async fn run(
    target: &ConnectionTarget,
    user: String,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    runtime::run_persistent(
        connect,
        move |connection, shutdown| {
            let user = user.clone();
            async move { idle_session(connection, user, shutdown).await }
        },
        reporter,
    )
    .await
}

#[tracing::instrument(
    skip_all,
    name = "idle_session",
    fields(user = %user),
    level = "debug"
)]
async fn idle_session(
    connection: Connection,
    user: String,
    shutdown: CancellationToken,
) -> Result<u8> {
    let mut stderr = tokio::io::stderr();
    let (host, port) = {
        let (host, port) = connection.endpoint();
        (host.to_owned(), port)
    };
    stderr
        .write_all(format!("connected to {user}@{host}:{port} (press Ctrl-C to exit)\n").as_bytes())
        .await?;
    stderr.flush().await?;
    shutdown.cancelled().await;
    Ok(0)
}
