use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;

use anyhow::{Context, Result};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::Connection;

/// A `[bind_address:]port:host:hostport` forwarding rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardSpec {
    pub bind_address: String,
    pub bind_port: u16,
    pub host: String,
    pub host_port: u16,
}

impl FromStr for ForwardSpec {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let fields = split_fields(value)?;
        let (bind_address, bind_port, host, host_port) = match fields.as_slice() {
            [port, host, host_port] => ("127.0.0.1", *port, *host, *host_port),
            [bind_address, port, host, host_port] => (*bind_address, *port, *host, *host_port),
            _ => return Err("expected [bind_address:]port:host:hostport".to_owned()),
        };

        let bind_address = match bind_address {
            "" => "127.0.0.1",
            "*" => "0.0.0.0",
            address => address,
        };
        let bind_address = unbracket(bind_address)?;
        let host = unbracket(host)?;
        if host.is_empty() {
            return Err("host must not be empty".to_owned());
        }

        let bind_port = bind_port
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{bind_port}'"))?;
        let host_port = host_port
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{host_port}'"))?;

        Ok(Self {
            bind_address: bind_address.to_owned(),
            bind_port,
            host: host.to_owned(),
            host_port,
        })
    }
}

impl fmt::Display for ForwardSpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}:{}:{}",
            self.bind_address, self.bind_port, self.host, self.host_port
        )
    }
}

fn split_fields(value: &str) -> std::result::Result<Vec<&str>, String> {
    let mut fields = Vec::new();
    let mut field_start = 0;
    let mut bracket_depth = 0u8;

    for (index, character) in value.char_indices() {
        match character {
            '[' => {
                bracket_depth = bracket_depth
                    .checked_add(1)
                    .filter(|depth| *depth == 1)
                    .ok_or_else(|| "invalid '[' in forwarding rule".to_owned())?;
            }
            ']' => {
                bracket_depth = bracket_depth
                    .checked_sub(1)
                    .ok_or_else(|| "unmatched ']' in forwarding rule".to_owned())?;
            }
            ':' if bracket_depth == 0 => {
                fields.push(&value[field_start..index]);
                field_start = index + 1;
            }
            _ => {}
        }
    }
    if bracket_depth != 0 {
        return Err("unclosed '[' in forwarding rule".to_owned());
    }
    fields.push(&value[field_start..]);
    Ok(fields)
}

fn unbracket(address: &str) -> std::result::Result<&str, String> {
    if let Some(inner) = address.strip_prefix('[') {
        return inner
            .strip_suffix(']')
            .ok_or_else(|| format!("unclosed '[' in address '{address}'"));
    }
    if address.contains(':') {
        return Err(format!(
            "IPv6 addresses must be enclosed in brackets: '{address}'"
        ));
    }
    Ok(address)
}

pub(crate) fn find_remote_target(
    rules: &[ForwardSpec],
    connected_address: &str,
    connected_port: u32,
) -> Option<(String, u16)> {
    if let Some(rule) = rules.iter().find(|rule| {
        u32::from(rule.bind_port) == connected_port && rule.bind_address == connected_address
    }) {
        return Some((rule.host.clone(), rule.host_port));
    }

    let mut matches = rules
        .iter()
        .filter(|rule| u32::from(rule.bind_port) == connected_port);
    let rule = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some((rule.host.clone(), rule.host_port))
}

struct PendingLocal {
    stream: TcpStream,
    peer: SocketAddr,
    spec: ForwardSpec,
}

/// Start all local and remote forwards and keep running until Ctrl-C or the
/// connection closes.
pub async fn run(
    connection: &Connection,
    local: &[ForwardSpec],
    remote: &[ForwardSpec],
) -> Result<u8> {
    let (pending_tx, mut pending_rx) = mpsc::unbounded_channel::<PendingLocal>();
    let mut listener_tasks = Vec::new();

    for spec in local {
        let listener = TcpListener::bind((spec.bind_address.as_str(), spec.bind_port))
            .await
            .with_context(|| format!("failed to bind local forward {spec}"))?;
        let local_address = listener
            .local_addr()
            .context("failed to read local forward address")?;
        eprintln!(
            "forwarding local {local_address} -> {}:{}",
            spec.host, spec.host_port
        );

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

    for spec in remote {
        if spec.bind_port != 0 {
            connection.add_remote_forward(spec.clone());
        }

        let returned_port = connection
            .handle
            .tcpip_forward(spec.bind_address.clone(), u32::from(spec.bind_port))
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
        eprintln!(
            "forwarding remote {}:{} -> {}:{}",
            spec.bind_address, bound_port, spec.host, spec.host_port
        );
    }

    let wait = connection.wait_until_closed();
    tokio::pin!(wait);
    let wait_result: Result<()> = loop {
        tokio::select! {
            result = &mut wait => break result,
            Some(pending) = pending_rx.recv() => {
                let channel = connection
                    .handle
                    .channel_open_direct_tcpip(
                        pending.spec.host.clone(),
                        u32::from(pending.spec.host_port),
                        pending.peer.ip().to_string(),
                        u32::from(pending.peer.port()),
                    )
                    .await;
                if let Ok(channel) = channel {
                    tokio::spawn(async move {
                        let mut stream = pending.stream;
                        let mut channel_stream = channel.into_stream();
                        let _ =
                            tokio::io::copy_bidirectional(&mut stream, &mut channel_stream).await;
                    });
                }
            }
        }
    };

    for task in listener_tasks {
        task.abort();
    }
    wait_result?;
    Ok(0)
}
