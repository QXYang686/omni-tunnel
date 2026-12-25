//! Outbound TCP connection helpers.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until};

/// Delay between starting connection attempts to different resolved addresses.
///
/// Starting the next address quickly avoids waiting for a blackholed address to
/// hit the operating system connect timeout before trying a working one.
const STAGGER_DELAY: Duration = Duration::from_millis(250);

/// Resolve `host` and connect to the first address that succeeds, starting
/// attempts in a Happy-Eyeballs-like staggered order rather than serially.
pub(crate) async fn connect_tcp(host: &str, port: u16) -> Result<TcpStream> {
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("failed to resolve {host}"))?
        .collect::<Vec<_>>();
    let addresses = interleave_addresses(addresses);
    if addresses.is_empty() {
        bail!("no addresses resolved for {host}");
    }

    let mut attempts = JoinSet::new();
    let mut next = 0usize;
    let mut errors = Vec::new();
    let mut deadline = Instant::now();

    loop {
        if next < addresses.len() && (attempts.is_empty() || Instant::now() >= deadline) {
            let address = addresses[next];
            next += 1;
            attempts.spawn(async move {
                let result = TcpStream::connect(address).await;
                (address, result)
            });
            deadline = Instant::now() + STAGGER_DELAY;
        }

        if attempts.is_empty() {
            if next >= addresses.len() {
                break;
            }
            continue;
        }

        tokio::select! {
            result = attempts.join_next(), if !attempts.is_empty() => {
                match result {
                    Some(Ok((_, Ok(stream)))) => return Ok(stream),
                    Some(Ok((address, Err(err)))) => errors.push(format!("{address}: {err}")),
                    Some(Err(err)) => errors.push(format!("connection attempt failed: {err}")),
                    None => {}
                }
            }
            _ = sleep_until(deadline) => {}
        }
    }

    let detail = if errors.is_empty() {
        String::new()
    } else {
        format!(": {}", errors.join("; "))
    };
    bail!("failed to connect to {host}:{port}{detail}")
}

fn interleave_addresses(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut unique = Vec::with_capacity(addresses.len());
    for address in addresses {
        if !unique.contains(&address) {
            unique.push(address);
        }
    }
    let prefer_ipv6 = unique.first().is_some_and(SocketAddr::is_ipv6);
    let mut ipv6 = unique
        .iter()
        .copied()
        .filter(SocketAddr::is_ipv6)
        .collect::<VecDeque<_>>();
    let mut ipv4 = unique
        .iter()
        .copied()
        .filter(SocketAddr::is_ipv4)
        .collect::<VecDeque<_>>();
    let mut ordered = Vec::with_capacity(unique.len());
    let mut take_ipv6 = prefer_ipv6;
    while !ipv6.is_empty() || !ipv4.is_empty() {
        let next = if take_ipv6 {
            ipv6.pop_front().or_else(|| ipv4.pop_front())
        } else {
            ipv4.pop_front().or_else(|| ipv6.pop_front())
        };
        if let Some(address) = next {
            ordered.push(address);
        }
        take_ipv6 = !take_ipv6;
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn interleaves_address_families() {
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, 22));
        let v4a = SocketAddr::from((Ipv4Addr::LOCALHOST, 22));
        let v4b = SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 22));
        let ordered = interleave_addresses(vec![v6, v4a, v4b]);
        assert_eq!(ordered, vec![v6, v4a, v4b]);
        let ordered = interleave_addresses(vec![v4a, v6, v4b]);
        assert_eq!(ordered, vec![v4a, v6, v4b]);
    }
}
