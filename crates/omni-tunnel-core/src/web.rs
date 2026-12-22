use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufStream,
};
use tokio::net::TcpStream;

pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_HTTP_HEADER_SIZE: usize = 32 * 1024;
const MAX_CLIENT_HELLO_SIZE: usize = 64 * 1024;

pub struct Sniffed {
    pub host: String,
    pub prefix: Vec<u8>,
}

/// Read enough of the initial client data to determine the requested web
/// hostname. The consumed bytes are returned in `prefix` so they can be sent
/// to the real target unchanged.
#[tracing::instrument(skip_all, level = "debug")]
pub async fn read_request<S>(stream: &mut S) -> Result<Sniffed>
where
    S: AsyncRead + AsyncBufRead + Unpin,
{
    let first = {
        let buffered = stream
            .fill_buf()
            .await
            .context("failed to read initial web byte")?;
        if buffered.is_empty() {
            bail!("connection closed before web request");
        }
        buffered[0]
    };

    if first == 0x16 {
        read_tls_request(stream).await
    } else {
        read_http_request(stream).await
    }
}

/// Serve a remote listener connection: sniff the requested hostname over the
/// SSH channel, connect to that target from this machine, and relay traffic.
#[tracing::instrument(skip_all, fields(target_port = target_port), level = "debug")]
pub async fn serve_reverse<S>(stream: S, target_port: u16) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut stream = BufStream::new(stream);
    let sniffed = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_request(&mut stream))
        .await
        .context("web request timed out")??;
    tracing::debug!(
        host = %sniffed.host,
        port = target_port,
        "connecting to remote web target"
    );
    let mut target = TcpStream::connect((sniffed.host.as_str(), target_port))
        .await
        .with_context(|| format!("failed to connect to {}:{target_port}", sniffed.host))?;
    target
        .write_all(&sniffed.prefix)
        .await
        .context("failed to forward initial web bytes")?;
    target.flush().await?;
    match tokio::io::copy_bidirectional(&mut stream, &mut target).await {
        Ok((sent, received)) => tracing::debug!(
            host = %sniffed.host,
            port = target_port,
            sent_bytes = sent,
            received_bytes = received,
            "remote web connection finished"
        ),
        Err(err) => tracing::debug!(
            host = %sniffed.host,
            port = target_port,
            error = %err,
            "remote web connection failed during relay"
        ),
    }
    Ok(())
}

async fn read_tls_request<S>(stream: &mut S) -> Result<Sniffed>
where
    S: AsyncRead + Unpin,
{
    let mut handshake = Vec::new();
    let mut prefix = Vec::new();

    loop {
        let mut header = [0u8; 5];
        stream
            .read_exact(&mut header)
            .await
            .context("failed to read TLS record header")?;
        if header[0] != 0x16 {
            bail!("expected a TLS handshake record");
        }

        let record_length = usize::from(u16::from_be_bytes([header[3], header[4]]));
        if prefix.len() + header.len() + record_length > MAX_CLIENT_HELLO_SIZE {
            bail!("TLS ClientHello is too large");
        }
        let mut body = vec![0u8; record_length];
        stream
            .read_exact(&mut body)
            .await
            .context("failed to read TLS record body")?;
        prefix.extend_from_slice(&header);
        prefix.extend_from_slice(&body);
        handshake.extend_from_slice(&body);

        if handshake.len() < 4 {
            continue;
        }
        if handshake[0] != 0x01 {
            bail!("first TLS handshake message is not ClientHello");
        }
        let message_length = (usize::from(handshake[1]) << 16)
            | (usize::from(handshake[2]) << 8)
            | usize::from(handshake[3]);
        if message_length == 0 || message_length + 4 > MAX_CLIENT_HELLO_SIZE {
            bail!("TLS ClientHello has an invalid length");
        }
        if handshake.len() > message_length + 4 {
            // The first record may contain more than the ClientHello. Keep the
            // extra bytes in `prefix` as part of the handshake bytes to relay.
            handshake.truncate(message_length + 4);
        }
        if handshake.len() == message_length + 4 {
            let host = parse_client_hello_sni(&handshake[4..])?;
            return Ok(Sniffed { host, prefix });
        }
    }
}

fn parse_client_hello_sni(client_hello: &[u8]) -> Result<String> {
    let mut cursor = Cursor::new(client_hello);
    cursor.take(2).context("truncated ClientHello version")?;
    cursor.take(32).context("truncated ClientHello random")?;
    let session_id_length = usize::from(cursor.u8()?);
    cursor
        .take(session_id_length)
        .context("truncated ClientHello session id")?;
    let cipher_suites_length = usize::from(cursor.u16()?);
    cursor
        .take(cipher_suites_length)
        .context("truncated ClientHello cipher suites")?;
    let compression_methods_length = usize::from(cursor.u8()?);
    cursor
        .take(compression_methods_length)
        .context("truncated ClientHello compression methods")?;

    let extensions_length = usize::from(cursor.u16()?);
    let mut extensions = Cursor::new(
        cursor
            .take(extensions_length)
            .context("truncated ClientHello extensions")?,
    );
    while !extensions.is_empty() {
        let extension_type = extensions.u16()?;
        let extension_length = usize::from(extensions.u16()?);
        let extension = extensions.take(extension_length)?;
        if extension_type != 0x0000 {
            continue;
        }

        let mut server_names = Cursor::new(extension);
        let names_length = usize::from(server_names.u16()?);
        let mut names = Cursor::new(server_names.take(names_length)?);
        while !names.is_empty() {
            let name_type = names.u8()?;
            let name_length = usize::from(names.u16()?);
            let name = names.take(name_length)?;
            if name_type == 0x00 {
                let host = std::str::from_utf8(name).context("invalid SNI hostname")?;
                return normalize_host(host);
            }
        }
    }

    bail!("TLS ClientHello has no SNI hostname")
}

async fn read_http_request<S>(stream: &mut S) -> Result<Sniffed>
where
    S: AsyncBufRead + Unpin,
{
    let mut prefix = Vec::new();
    let mut line = Vec::new();
    let read = stream
        .read_until(b'\n', &mut line)
        .await
        .context("failed to read HTTP request line")?;
    if read == 0 {
        bail!("connection closed before HTTP request line");
    }
    if line.len() > MAX_HTTP_HEADER_SIZE {
        bail!("HTTP request headers are too large");
    }
    prefix.extend_from_slice(&line);

    let request_line = String::from_utf8_lossy(&line);
    let request_line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = request_line.split_whitespace();
    let _method = parts.next().context("missing HTTP method")?;
    let _target = parts.next().context("missing HTTP request target")?;
    let version = parts.next().context("missing HTTP version")?;
    if !version.starts_with("HTTP/") {
        bail!("unsupported HTTP request");
    }
    if parts.next().is_some() {
        bail!("unexpected fields in HTTP request line");
    }

    let mut host = None;
    loop {
        line.clear();
        let read = stream
            .read_until(b'\n', &mut line)
            .await
            .context("failed to read HTTP headers")?;
        if read == 0 {
            bail!("connection closed before HTTP headers completed");
        }
        if prefix.len() + line.len() > MAX_HTTP_HEADER_SIZE {
            bail!("HTTP request headers are too large");
        }
        prefix.extend_from_slice(&line);

        let header_line = String::from_utf8_lossy(&line);
        let header_line = header_line.trim_end_matches(['\r', '\n']);
        if header_line.is_empty() {
            break;
        }
        if let Some((name, value)) = header_line.split_once(':')
            && name.eq_ignore_ascii_case("host")
        {
            if host.is_some() {
                bail!("duplicate Host header");
            }
            host = Some(parse_host_header(value)?);
        }
    }

    let host = host.context("HTTP request has no Host header")?;
    Ok(Sniffed { host, prefix })
}

fn parse_host_header(value: &str) -> Result<String> {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .context("unclosed IPv6 address in Host header")?;
        if let Some(port) = after.strip_prefix(':') {
            port.parse::<u16>().context("invalid Host header port")?;
        } else if !after.is_empty() {
            bail!("invalid Host header");
        }
        return normalize_host(host);
    }

    if let Some((host, port)) = value.rsplit_once(':') {
        if host.contains(':') {
            bail!("IPv6 addresses in Host header must be enclosed in brackets");
        }
        port.parse::<u16>().context("invalid Host header port")?;
        return normalize_host(host);
    }

    normalize_host(value)
}

fn normalize_host(host: &str) -> Result<String> {
    let host = host.trim();
    if host.is_empty() {
        bail!("target host is empty");
    }
    if host
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        bail!("target host contains invalid characters");
    }
    Ok(host.to_owned())
}

struct Cursor<'a> {
    data: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        if self.data.len() < length {
            bail!("truncated TLS ClientHello");
        }
        let (head, tail) = self.data.split_at(length);
        self.data = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }
}
