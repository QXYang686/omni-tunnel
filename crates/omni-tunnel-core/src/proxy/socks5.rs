use std::net::{Ipv4Addr, Ipv6Addr};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::Target;

pub async fn read_request<S>(stream: &mut S) -> Result<Target>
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
        send_status(stream, 0x07).await?;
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

pub async fn send_status<S>(stream: &mut S, status: u8) -> Result<()>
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
