use std::time::Duration;

use anyhow::{Context, Result};
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, BufStream};
use tokio::net::TcpStream;

use crate::spec::ProxyProtocol;

mod http;
mod socks5;
pub mod web;

pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

/// Perform the proxy handshake and return the requested target without
/// resolving its hostname.
#[tracing::instrument(skip_all, fields(protocol = %protocol), level = "debug")]
pub async fn read_request<S>(stream: &mut S, protocol: ProxyProtocol) -> Result<Target>
where
    S: AsyncRead + AsyncWrite + AsyncBufRead + Unpin,
{
    let target = match protocol {
        ProxyProtocol::Socks5 => socks5::read_request(stream).await,
        ProxyProtocol::Http => http::read_connect_request(stream).await,
    }?;
    tracing::debug!(
        protocol = %protocol,
        host = %target.host,
        port = target.port,
        "proxy target parsed"
    );
    Ok(target)
}

pub async fn send_success<S>(stream: &mut S, protocol: ProxyProtocol) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match protocol {
        ProxyProtocol::Socks5 => socks5::send_status(stream, 0x00).await,
        ProxyProtocol::Http => http::send_connect_established(stream).await,
    }
}

pub async fn send_failure<S>(stream: &mut S, protocol: ProxyProtocol) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match protocol {
        ProxyProtocol::Socks5 => socks5::send_status(stream, 0x01).await,
        ProxyProtocol::Http => http::send_failure(stream).await,
    }
}

/// Serve a reverse proxy connection received from sshd: complete the SOCKS5
/// or HTTP handshake, connect to the requested target from this machine, and
/// relay the traffic over the SSH channel.
#[tracing::instrument(skip_all, fields(protocol = %protocol), level = "debug")]
pub async fn serve_reverse<S>(stream: S, protocol: ProxyProtocol) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut stream = BufStream::new(stream);
    let target = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_request(&mut stream, protocol))
        .await
        .context("proxy handshake timed out")??;
    tracing::debug!(
        protocol = %protocol,
        host = %target.host,
        port = target.port,
        "connecting to remote proxy target"
    );

    match TcpStream::connect((target.host.as_str(), target.port)).await {
        Ok(mut target_stream) => {
            send_success(&mut stream, protocol).await?;
            match tokio::io::copy_bidirectional(&mut stream, &mut target_stream).await {
                Ok((sent, received)) => tracing::debug!(
                    host = %target.host,
                    port = target.port,
                    sent_bytes = sent,
                    received_bytes = received,
                    "remote proxy connection finished"
                ),
                Err(err) => tracing::debug!(
                    host = %target.host,
                    port = target.port,
                    error = %err,
                    "remote proxy connection failed during relay"
                ),
            }
            Ok(())
        }
        Err(err) => {
            let _ = send_failure(&mut stream, protocol).await;
            Err(err)
                .with_context(|| format!("failed to connect to {}:{}", target.host, target.port))
        }
    }
}
