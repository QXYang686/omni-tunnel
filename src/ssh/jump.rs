use std::path::PathBuf;
use std::str::FromStr;

use anyhow::Result;

use super::{Connection, auth};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpHosts {
    pub hops: Vec<JumpSpec>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JumpSpec {
    pub user: Option<String>,
    pub host: String,
    pub port: u16,
}

impl FromStr for JumpHosts {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        if value.is_empty() {
            return Err("jump destination must not be empty".to_owned());
        }

        let mut hops = Vec::new();
        for part in value.split(',') {
            if part.is_empty() {
                return Err("jump destination must not contain an empty hop".to_owned());
            }
            hops.push(part.parse::<JumpSpec>()?);
        }
        Ok(Self { hops })
    }
}

impl FromStr for JumpSpec {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let (user, rest) = match value.rsplit_once('@') {
            Some((user, host)) => (Some(user.to_owned()), host),
            None => (None, value),
        };
        if user.as_deref() == Some("") {
            return Err("jump user must not be empty".to_owned());
        }
        let (host, port) = parse_host_port(rest)?;
        Ok(Self { user, host, port })
    }
}

fn parse_host_port(value: &str) -> std::result::Result<(String, u16), String> {
    if value.is_empty() {
        return Err("jump host must not be empty".to_owned());
    }

    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return Err("unclosed '[' in jump destination".to_owned());
        };
        let port = if after.is_empty() {
            22
        } else if let Some(port) = after.strip_prefix(':') {
            parse_port(port)?
        } else {
            return Err("unexpected characters after ']' in jump destination".to_owned());
        };
        (host, port)
    } else if value.matches(':').count() == 1 {
        let (host, port) = value.rsplit_once(':').expect("one colon");
        (host, parse_port(port)?)
    } else {
        (value, 22)
    };

    if host.is_empty() {
        return Err("jump host must not be empty".to_owned());
    }
    Ok((host.to_owned(), port))
}

fn parse_port(value: &str) -> std::result::Result<u16, String> {
    value
        .parse::<u16>()
        .map_err(|_| format!("invalid jump port '{value}'"))
}

/// Connect to the target through the given jump hosts. Jump hosts are
/// authenticated, but the returned target connection is left unauthenticated.
pub async fn connect_target(
    target_host: &str,
    target_port: u16,
    target_user: &str,
    jumps: Option<&JumpHosts>,
    identity_files: &[PathBuf],
    password: Option<&str>,
) -> Result<Connection> {
    let mut chain = Vec::new();
    let mut incoming_stream = None;

    if let Some(jumps) = jumps {
        for (index, spec) in jumps.hops.iter().enumerate() {
            let user = spec.user.as_deref().unwrap_or(target_user);
            let mut hop = match incoming_stream.take() {
                Some(stream) => Connection::connect_stream(stream, &spec.host, spec.port).await?,
                None => Connection::connect(&spec.host, spec.port).await?,
            };
            auth::authenticate(&mut hop, user, identity_files, password).await?;

            let (next_host, next_port) = match jumps.hops.get(index + 1) {
                Some(next) => (next.host.as_str(), next.port),
                None => (target_host, target_port),
            };
            incoming_stream = Some(hop.open_direct_tcpip_stream(next_host, next_port).await?);
            chain.push(hop);
        }
    }

    let mut connection = match incoming_stream {
        Some(stream) => Connection::connect_stream(stream, target_host, target_port).await?,
        None => Connection::connect(target_host, target_port).await?,
    };
    connection.set_jumps(chain);
    Ok(connection)
}
