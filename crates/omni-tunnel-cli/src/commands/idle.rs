use std::sync::Arc;

use anyhow::Result;
use omni_tunnel_core::connect::{ConnectionTarget, connector};
use omni_tunnel_core::runtime::{self, Reporter};
use tokio::io::AsyncWriteExt;

pub async fn run(
    target: &ConnectionTarget,
    user: String,
    reporter: Arc<dyn Reporter>,
) -> Result<u8> {
    let connect = connector(target.clone());
    runtime::run_persistent(
        connect,
        move |connection, mut shutdown| {
            let user = user.clone();
            async move {
                let mut stderr = tokio::io::stderr();
                let (host, port) = {
                    let (host, port) = connection.endpoint();
                    (host.to_owned(), port)
                };
                stderr
                    .write_all(
                        format!("connected to {user}@{host}:{port} (press Ctrl-C to exit)\n")
                            .as_bytes(),
                    )
                    .await?;
                stderr.flush().await?;
                shutdown.cancelled().await;
                Ok(0)
            }
        },
        reporter,
    )
    .await
}
