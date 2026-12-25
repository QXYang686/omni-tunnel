use std::net::SocketAddr;

use anyhow::{Context, Result};
use tokio::io::{AsyncWrite, AsyncWriteExt, BufStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::Instrument;

use crate::proxy::{self, web};
use crate::runtime::CancellationToken;
use crate::spec::{ForwardRule, ForwardSpec, ProxyForwardSpec, WebForwardSpec};
use crate::ssh::Connection;

enum PendingLocal {
    Fixed {
        stream: TcpStream,
        peer: SocketAddr,
        spec: ForwardSpec,
    },
    Proxy {
        stream: TcpStream,
        peer: SocketAddr,
        spec: ProxyForwardSpec,
    },
    Web {
        stream: TcpStream,
        peer: SocketAddr,
        spec: WebForwardSpec,
    },
}

/// Start all local and remote forwards and keep running until Ctrl-C or the
/// connection closes.
#[tracing::instrument(
    skip_all,
    name = "forward_session",
    fields(local = local.len(), remote = remote.len()),
    level = "debug"
)]
pub async fn run(
    connection: Connection,
    local: Vec<ForwardRule>,
    remote: Vec<ForwardRule>,
    mut stderr: impl AsyncWrite + Unpin + Send + 'static,
    shutdown: CancellationToken,
) -> Result<u8> {
    let (pending_tx, mut pending_rx) = mpsc::unbounded_channel::<PendingLocal>();
    let mut listener_tasks = JoinSet::new();

    for rule in local {
        let (bind_address, bind_port) = match &rule {
            ForwardRule::Tcp(spec) => (spec.bind_address.as_str(), spec.bind_port),
            ForwardRule::Proxy(proxy) => (proxy.bind_address.as_str(), proxy.bind_port),
            ForwardRule::Web(spec) => (spec.bind_address.as_str(), spec.bind_port),
        };
        let listener = TcpListener::bind((bind_address, bind_port))
            .await
            .with_context(|| format!("failed to bind local forward {rule}"))?;
        let local_address = listener
            .local_addr()
            .context("failed to read local forward address")?;

        match rule {
            ForwardRule::Tcp(spec) => {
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
                let target = spec;
                let span = tracing::debug_span!(
                    "local_forward_listener",
                    address = %local_address,
                    kind = "tcp"
                );
                listener_tasks.spawn(
                    async move {
                        while let Ok((stream, peer)) = listener.accept().await {
                            tracing::debug!(peer = %peer, "accepted local forward connection");
                            if tx
                                .send(PendingLocal::Fixed {
                                    stream,
                                    peer,
                                    spec: target.clone(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    .instrument(span),
                );
            }
            ForwardRule::Proxy(spec) => {
                stderr
                    .write_all(
                        format!(
                            "listening {} proxy on {local_address} (local -> remote)\n",
                            spec.protocol
                        )
                        .as_bytes(),
                    )
                    .await?;

                let tx = pending_tx.clone();
                let target = spec;
                let span = tracing::debug_span!(
                    "local_forward_listener",
                    address = %local_address,
                    kind = "proxy"
                );
                listener_tasks.spawn(
                    async move {
                        while let Ok((stream, peer)) = listener.accept().await {
                            tracing::debug!(peer = %peer, "accepted local proxy connection");
                            if tx
                                .send(PendingLocal::Proxy {
                                    stream,
                                    peer,
                                    spec: target.clone(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    .instrument(span),
                );
            }
            ForwardRule::Web(spec) => {
                stderr
                    .write_all(
                        format!("listening web forward on {local_address} (local -> remote)\n")
                            .as_bytes(),
                    )
                    .await?;

                let tx = pending_tx.clone();
                let target = spec;
                let span = tracing::debug_span!(
                    "local_forward_listener",
                    address = %local_address,
                    kind = "web"
                );
                listener_tasks.spawn(
                    async move {
                        while let Ok((stream, peer)) = listener.accept().await {
                            tracing::debug!(peer = %peer, "accepted local web connection");
                            if tx
                                .send(PendingLocal::Web {
                                    stream,
                                    peer,
                                    spec: target.clone(),
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    .instrument(span),
                );
            }
        }
    }
    drop(pending_tx);

    for rule in remote {
        match rule {
            ForwardRule::Tcp(spec) => {
                if spec.bind_port != 0 {
                    connection.add_remote_forward(spec.clone()).await?;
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
                    let port = u16::try_from(returned_port)
                        .context("remote forward returned an invalid port")?;
                    let mut rule = spec.clone();
                    rule.bind_port = port;
                    connection.add_remote_forward(rule).await?;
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
            ForwardRule::Proxy(spec) => {
                if spec.bind_port != 0 {
                    connection.add_remote_proxy(spec.clone()).await?;
                }

                let returned_port = connection
                    .tcpip_forward(&spec.bind_address, spec.bind_port)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to request remote proxy {}:{}",
                            spec.bind_address, spec.bind_port
                        )
                    })?;
                let bound_port = if spec.bind_port == 0 {
                    let port = u16::try_from(returned_port)
                        .context("remote forward returned an invalid port")?;
                    let mut rule = spec.clone();
                    rule.bind_port = port;
                    connection.add_remote_proxy(rule).await?;
                    port
                } else {
                    spec.bind_port
                };
                stderr
                    .write_all(
                        format!(
                            "listening {} proxy on remote {}:{} (remote -> local)\n",
                            spec.protocol, spec.bind_address, bound_port
                        )
                        .as_bytes(),
                    )
                    .await?;
            }
            ForwardRule::Web(spec) => {
                connection.add_remote_web(spec.clone()).await?;
                connection
                    .tcpip_forward(&spec.bind_address, spec.bind_port)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to request remote web forward {}:{}",
                            spec.bind_address, spec.bind_port
                        )
                    })?;
                stderr
                    .write_all(
                        format!(
                            "listening web forward on remote {}:{} (remote -> local)\n",
                            spec.bind_address, spec.bind_port
                        )
                        .as_bytes(),
                    )
                    .await?;
            }
        }
    }

    let mut pump_tasks = JoinSet::new();
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            Some(result) = listener_tasks.join_next(), if !listener_tasks.is_empty() => {
                if let Err(err) = result {
                    tracing::warn!(error = %err, "local listener task failed");
                }
            }
            Some(_) = pump_tasks.join_next(), if !pump_tasks.is_empty() => {}
            Some(pending) = pending_rx.recv() => {
                match pending {
                    PendingLocal::Fixed { stream, peer, spec } => {
                        let connection = connection.clone();
                        let span = tracing::debug_span!(
                            "local_forward_connection",
                            host = %spec.host,
                            port = spec.host_port,
                            peer = %peer
                        );
                        pump_tasks.spawn(
                            async move {
                                let channel = connection
                                    .open_direct_tcpip_channel(
                                        &spec.host,
                                        spec.host_port,
                                        &peer.ip().to_string(),
                                        peer.port(),
                                    )
                                    .await;
                                match channel {
                                    Ok(channel) => {
                                        let mut stream = stream;
                                        let mut channel_stream = channel.into_stream();
                                        match tokio::io::copy_bidirectional(
                                            &mut stream,
                                            &mut channel_stream,
                                        )
                                        .await
                                        {
                                            Ok((sent, received)) => tracing::debug!(
                                                sent_bytes = sent,
                                                received_bytes = received,
                                                "local forward connection finished"
                                            ),
                                            Err(err) => tracing::debug!(
                                                error = %err,
                                                "local forward connection failed"
                                            ),
                                        }
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            host = %spec.host,
                                            port = spec.host_port,
                                            error = %err,
                                            "failed to open local forward channel"
                                        );
                                    }
                                }
                            }
                            .instrument(span),
                        );
                    }
                    PendingLocal::Proxy { stream, peer, spec } => {
                        let connection = connection.clone();
                        let span = tracing::debug_span!(
                            "local_proxy_connection",
                            protocol = %spec.protocol,
                            peer = %peer,
                            host = tracing::field::Empty,
                            port = tracing::field::Empty
                        );
                        pump_tasks.spawn(
                            async move {
                                if let Err(err) =
                                    serve_local_proxy(connection, stream, peer, spec).await
                                {
                                    tracing::warn!(error = %err, "local proxy connection failed");
                                }
                            }
                            .instrument(span),
                        );
                    }
                    PendingLocal::Web { stream, peer, spec } => {
                        let connection = connection.clone();
                        let span = tracing::debug_span!(
                            "local_web_connection",
                            port = spec.bind_port,
                            peer = %peer,
                            host = tracing::field::Empty
                        );
                        pump_tasks.spawn(
                            async move {
                                if let Err(err) =
                                    serve_local_web(connection, stream, peer, spec).await
                                {
                                    tracing::warn!(error = %err, "local web connection failed");
                                }
                            }
                            .instrument(span),
                        );
                    }
                }
            }
        }
    }

    listener_tasks.abort_all();
    while listener_tasks.join_next().await.is_some() {}
    pump_tasks.abort_all();
    while pump_tasks.join_next().await.is_some() {}
    Ok(0)
}

async fn serve_local_proxy(
    connection: Connection,
    stream: TcpStream,
    peer: SocketAddr,
    spec: ProxyForwardSpec,
) -> Result<()> {
    let mut stream = BufStream::new(stream);
    let target = tokio::time::timeout(
        proxy::HANDSHAKE_TIMEOUT,
        proxy::read_request(&mut stream, spec.protocol),
    )
    .await
    .context("proxy handshake timed out")??;
    tracing::Span::current().record("host", target.host.as_str());
    tracing::Span::current().record("port", target.port);
    tracing::debug!(
        protocol = %spec.protocol,
        host = %target.host,
        port = target.port,
        "local proxy target resolved"
    );

    match connection
        .open_direct_tcpip_channel(
            &target.host,
            target.port,
            &peer.ip().to_string(),
            peer.port(),
        )
        .await
    {
        Ok(channel) => {
            proxy::send_success(&mut stream, spec.protocol).await?;
            let mut channel_stream = channel.into_stream();
            match tokio::io::copy_bidirectional(&mut stream, &mut channel_stream).await {
                Ok((sent, received)) => tracing::debug!(
                    sent_bytes = sent,
                    received_bytes = received,
                    "local proxy connection finished"
                ),
                Err(err) => {
                    tracing::debug!(error = %err, "local proxy connection failed during relay")
                }
            }
            Ok(())
        }
        Err(err) => {
            let _ = proxy::send_failure(&mut stream, spec.protocol).await;
            Err(err)
        }
    }
}

async fn serve_local_web(
    connection: Connection,
    stream: TcpStream,
    peer: SocketAddr,
    spec: WebForwardSpec,
) -> Result<()> {
    let mut stream = BufStream::new(stream);
    let sniffed = tokio::time::timeout(proxy::HANDSHAKE_TIMEOUT, web::read_request(&mut stream))
        .await
        .context("web request timed out")??;
    tracing::Span::current().record("host", sniffed.host.as_str());
    tracing::debug!(
        host = %sniffed.host,
        port = spec.bind_port,
        "local web target resolved"
    );

    let mut channel_stream = connection
        .open_direct_tcpip_channel(
            &sniffed.host,
            spec.bind_port,
            &peer.ip().to_string(),
            peer.port(),
        )
        .await?
        .into_stream();
    channel_stream
        .write_all(&sniffed.prefix)
        .await
        .context("failed to forward initial web bytes")?;
    channel_stream.flush().await?;
    match tokio::io::copy_bidirectional(&mut stream, &mut channel_stream).await {
        Ok((sent, received)) => tracing::debug!(
            sent_bytes = sent,
            received_bytes = received,
            "local web connection finished"
        ),
        Err(err) => tracing::debug!(error = %err, "local web connection failed during relay"),
    }
    Ok(())
}
