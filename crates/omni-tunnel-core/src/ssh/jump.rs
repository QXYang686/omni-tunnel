use std::path::PathBuf;

use anyhow::Result;
use tracing::Instrument;

use crate::spec::JumpHosts;

use super::agent::LocalAgentConfig;
use super::{Connection, auth};

/// Connect to the target through the given jump hosts. Jump hosts are
/// authenticated, but the returned target connection is left unauthenticated.
#[tracing::instrument(
    skip_all,
    fields(
        target_host = %target_host,
        target_port = target_port,
        hops = jumps.map(|jumps| jumps.hops.len()).unwrap_or(0)
    ),
    level = "debug"
)]
pub async fn connect_target(
    target_host: &str,
    target_port: u16,
    target_user: &str,
    jumps: Option<&JumpHosts>,
    identity_files: &[PathBuf],
    password: Option<&str>,
    local_agent: &LocalAgentConfig,
) -> Result<Connection> {
    let mut chain = Vec::new();
    let mut incoming_stream = None;

    if let Some(jumps) = jumps {
        for (index, spec) in jumps.hops.iter().enumerate() {
            let user = spec.user.as_deref().unwrap_or(target_user);
            tracing::debug!(
                hop = index + 1,
                host = %spec.host,
                port = spec.port,
                user,
                "connecting through jump host"
            );
            let hop = match incoming_stream.take() {
                Some(stream) => Connection::connect_stream(stream, &spec.host, spec.port).await?,
                None => Connection::connect(&spec.host, spec.port).await?,
            };
            hop.span().record("user", user);
            auth::authenticate(&hop, user, identity_files, password, local_agent)
                .instrument(hop.span())
                .await?;

            let (next_host, next_port) = match jumps.hops.get(index + 1) {
                Some(next) => (next.host.as_str(), next.port),
                None => (target_host, target_port),
            };
            tracing::debug!(
                hop = index + 1,
                target_host = %next_host,
                target_port = next_port,
                "opening channel to next hop"
            );
            incoming_stream = Some(
                hop.open_direct_tcpip_stream(next_host, next_port)
                    .instrument(hop.span())
                    .await?,
            );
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
