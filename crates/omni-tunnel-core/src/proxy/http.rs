use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt};

use super::Target;

const MAX_HTTP_HEADER_SIZE: usize = 16 * 1024;

pub async fn send_connect_established<S>(stream: &mut S) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .context("failed to write HTTP proxy response")?;
    stream
        .flush()
        .await
        .context("failed to flush HTTP proxy response")
}

pub async fn send_failure<S>(stream: &mut S) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    stream
        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await
        .context("failed to write HTTP proxy error response")?;
    stream
        .flush()
        .await
        .context("failed to flush HTTP proxy error response")
}

pub async fn read_connect_request<S>(stream: &mut S) -> Result<Target>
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
