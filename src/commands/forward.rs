use std::net::SocketAddr;

use anyhow::{Context, Result};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::runtime::ShutdownSignal;
use crate::spec::ForwardSpec;
use crate::ssh::Connection;

struct PendingLocal {
    stream: TcpStream,
    peer: SocketAddr,
    spec: ForwardSpec,
}

/// Start all local and remote forwards and keep running until Ctrl-C or the
/// connection closes.
pub async fn run(
    connection: Connection,
    local: Vec<ForwardSpec>,
    remote: Vec<ForwardSpec>,
    mut stderr: impl AsyncWrite + Unpin + Send + 'static,
    mut shutdown: ShutdownSignal,
) -> Result<u8> {
    let (pending_tx, mut pending_rx) = mpsc::unbounded_channel::<PendingLocal>();
    let mut listener_tasks = Vec::new();

    for spec in &local {
        let listener = TcpListener::bind((spec.bind_address.as_str(), spec.bind_port))
            .await
            .with_context(|| format!("failed to bind local forward {spec}"))?;
        let local_address = listener
            .local_addr()
            .context("failed to read local forward address")?;
        stderr
            .write_all(
                format!(
                    "forwarding local {local_address} -> {}:{}\n",
                    spec.host, spec.host_port
                )
                .as_bytes(),
            )
            .await?;

        let tx = pending_tx.clone();
        let target = spec.clone();
        listener_tasks.push(tokio::spawn(async move {
            while let Ok((stream, peer)) = listener.accept().await {
                if tx
                    .send(PendingLocal {
                        stream,
                        peer,
                        spec: target.clone(),
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }
    drop(pending_tx);

    for spec in &remote {
        if spec.bind_port != 0 {
            connection.add_remote_forward(spec.clone());
        }

        let returned_port = connection
            .tcpip_forward(&spec.bind_address, spec.bind_port)
            .await
            .with_context(|| {
                format!(
                    "failed to request remote forward {}:{}",
                    spec.bind_address, spec.bind_port
                )
            })?;
        let bound_port = if spec.bind_port == 0 {
            let port =
                u16::try_from(returned_port).context("remote forward returned an invalid port")?;
            let mut rule = spec.clone();
            rule.bind_port = port;
            connection.add_remote_forward(rule);
            port
        } else {
            spec.bind_port
        };
        stderr
            .write_all(
                format!(
                    "forwarding remote {}:{} -> {}:{}\n",
                    spec.bind_address, bound_port, spec.host, spec.host_port
                )
                .as_bytes(),
            )
            .await?;
    }

    let mut pump_tasks = JoinSet::new();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            Some(_) = pump_tasks.join_next(), if !pump_tasks.is_empty() => {}
            Some(pending) = pending_rx.recv() => {
                let channel = connection
                    .open_direct_tcpip_channel(
                        &pending.spec.host,
                        pending.spec.host_port,
                        &pending.peer.ip().to_string(),
                        pending.peer.port(),
                    )
                    .await;
                if let Ok(channel) = channel {
                    pump_tasks.spawn(async move {
                        let mut stream = pending.stream;
                        let mut channel_stream = channel.into_stream();
                        let _ =
                            tokio::io::copy_bidirectional(&mut stream, &mut channel_stream).await;
                    });
                }
            }
        }
    }

    for task in listener_tasks {
        task.abort();
    }
    pump_tasks.abort_all();
    while pump_tasks.join_next().await.is_some() {}
    Ok(0)
}
