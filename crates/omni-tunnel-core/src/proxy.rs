use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufStream,
};
use tokio::net::TcpStream;

use crate::spec::ProxyProtocol;

pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_HTTP_HEADER_SIZE: usize = 16 * 1024;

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
        ProxyProtocol::Socks5 => read_socks5_request(stream).await,
        ProxyProtocol::Http => read_http_connect_request(stream).await,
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
        ProxyProtocol::Socks5 => send_socks5_status(stream, 0x00).await,
        ProxyProtocol::Http => {
            stream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .context("failed to write HTTP proxy response")?;
            stream
                .flush()
                .await
                .context("failed to flush HTTP proxy response")
        }
    }
}

pub async fn send_failure<S>(stream: &mut S, protocol: ProxyProtocol) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match protocol {
        ProxyProtocol::Socks5 => send_socks5_status(stream, 0x01).await,
        ProxyProtocol::Http => {
            stream
                .write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await
                .context("failed to write HTTP proxy error response")?;
            stream
                .flush()
                .await
                .context("failed to flush HTTP proxy error response")
        }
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

async fn read_socks5_request<S>(stream: &mut S) -> Result<Target>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut greeting = [0u8; 2];
    stream
        .read_exact(&mut greeting)
        .await
        .context("failed to read SOCKS5 greeting")?;
    if greeting[0] != 5 {
        bail!("unsupported SOCKS version: {}", greeting[0]);
    }

    let method_count = usize::from(greeting[1]);
    if method_count == 0 {
        bail!("SOCKS5 client offered no authentication methods");
    }
    let mut methods = vec![0u8; method_count];
    stream
        .read_exact(&mut methods)
        .await
        .context("failed to read SOCKS5 authentication methods")?;
    if !methods.contains(&0x00) {
        stream.write_all(&[0x05, 0xff]).await?;
        stream.flush().await?;
        bail!("SOCKS5 client does not offer no-authentication");
    }
    stream
        .write_all(&[0x05, 0x00])
        .await
        .context("failed to write SOCKS5 method selection")?;
    stream.flush().await?;

    let mut request = [0u8; 4];
    stream
        .read_exact(&mut request)
        .await
        .context("failed to read SOCKS5 request")?;
    if request[0] != 5 {
        bail!("unsupported SOCKS5 request version: {}", request[0]);
    }
    if request[2] != 0 {
        bail!("invalid SOCKS5 reserved byte");
    }
    if request[1] != 0x01 {
        send_socks5_status(stream, 0x07).await?;
        bail!("unsupported SOCKS5 command: {}", request[1]);
    }

    let host = match request[3] {
        0x01 => {
            let mut address = [0u8; 4];
            stream
                .read_exact(&mut address)
                .await
                .context("failed to read SOCKS5 IPv4 address")?;
            Ipv4Addr::from(address).to_string()
        }
        0x03 => {
            let mut length = [0u8; 1];
            stream
                .read_exact(&mut length)
                .await
                .context("failed to read SOCKS5 domain length")?;
            let length = usize::from(length[0]);
            if length == 0 {
                bail!("SOCKS5 domain name is empty");
            }
            let mut domain = vec![0u8; length];
            stream
                .read_exact(&mut domain)
                .await
                .context("failed to read SOCKS5 domain name")?;
            String::from_utf8(domain).context("invalid SOCKS5 domain name")?
        }
        0x04 => {
            let mut address = [0u8; 16];
            stream
                .read_exact(&mut address)
                .await
                .context("failed to read SOCKS5 IPv6 address")?;
            Ipv6Addr::from(address).to_string()
        }
        address_type => bail!("unsupported SOCKS5 address type: {address_type}"),
    };

    let mut port = [0u8; 2];
    stream
        .read_exact(&mut port)
        .await
        .context("failed to read SOCKS5 target port")?;

    Ok(Target {
        host,
        port: u16::from_be_bytes(port),
    })
}

async fn send_socks5_status<S>(stream: &mut S, status: u8) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    let reply = [0x05, status, 0x00, 0x01, 0, 0, 0, 0, 0, 0];
    stream
        .write_all(&reply)
        .await
        .context("failed to write SOCKS5 response")?;
    stream
        .flush()
        .await
        .context("failed to flush SOCKS5 response")
}

async fn read_http_connect_request<S>(stream: &mut S) -> Result<Target>
where
    S: AsyncRead + AsyncWrite + AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    let read = stream
        .read_until(b'\n', &mut line)
        .await
        .context("failed to read HTTP proxy request line")?;
    if read == 0 {
        bail!("connection closed before HTTP proxy request line");
    }
    if line.len() > MAX_HTTP_HEADER_SIZE {
        bail!("HTTP proxy request headers are too large");
    }

    let request_line = std::str::from_utf8(&line)
        .context("invalid HTTP proxy request line")?
        .trim_end_matches(['\r', '\n']);
    let mut parts = request_line.split_whitespace();
    let method = parts.next().context("missing HTTP method")?;
    let authority = parts.next().context("missing HTTP CONNECT target")?;
    let version = parts.next().context("missing HTTP version")?;
    if parts.next().is_some() {
        bail!("unexpected fields in HTTP proxy request line");
    }
    if method != "CONNECT" {
        stream
            .write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
        stream.flush().await?;
        bail!("HTTP method {method} is not supported by the proxy");
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        bail!("unsupported HTTP version: {version}");
    }

    let target = parse_authority(authority)?;
    let mut header_bytes = line.len();
    loop {
        line.clear();
        let read = stream
            .read_until(b'\n', &mut line)
            .await
            .context("failed to read HTTP proxy headers")?;
        if read == 0 {
            bail!("connection closed before HTTP proxy headers completed");
        }
        header_bytes += read;
        if header_bytes > MAX_HTTP_HEADER_SIZE {
            bail!("HTTP proxy request headers are too large");
        }
        if line == b"\r\n" || line == b"\n" {
            break;
        }
    }

    Ok(target)
}

fn parse_authority(value: &str) -> Result<Target> {
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .context("unclosed IPv6 address in target")?;
        let port = after.strip_prefix(':').context("target port is required")?;
        (host, port)
    } else {
        let (host, port) = value.rsplit_once(':').context("target port is required")?;
        if host.contains(':') {
            bail!("IPv6 addresses must be enclosed in brackets");
        }
        (host, port)
    };

    if host.is_empty() {
        bail!("target host must not be empty");
    }
    let port = port.parse::<u16>().context("invalid target port")?;
    Ok(Target {
        host: host.to_owned(),
        port,
    })
}
