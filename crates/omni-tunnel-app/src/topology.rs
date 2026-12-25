use omni_tunnel_core::commands::profile::TaskSpec;
use omni_tunnel_core::connect::ConnectionTarget;
use omni_tunnel_core::spec::{ForwardRule, ProxyProtocol};

use super::state::{EndpointSide, FlowInfo, FlowProtocol, HostInfo, ProfileTopology};

pub(crate) fn build_topology(target: &ConnectionTarget, tasks: &[TaskSpec]) -> ProfileTopology {
    let target_host = HostInfo {
        user: target.user.clone(),
        host: target.host.clone(),
        port: target.port,
    };
    let jumps: Vec<HostInfo> = target
        .jump
        .as_ref()
        .map(|jump| {
            jump.hops
                .iter()
                .map(|hop| HostInfo {
                    user: hop.user.clone().unwrap_or_else(|| target.user.clone()),
                    host: hop.host.clone(),
                    port: hop.port,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut flows = Vec::new();
    for task in tasks {
        if let TaskSpec::Forward { local, remote } = task {
            for rule in local {
                flows.push(flow_from_rule(rule, true, &target_host, &jumps));
            }
            for rule in remote {
                flows.push(flow_from_rule(rule, false, &target_host, &jumps));
            }
        }
    }
    ProfileTopology {
        target: Some(target_host),
        flows,
    }
}

fn flow_from_rule(
    rule: &ForwardRule,
    listener_is_local: bool,
    target: &HostInfo,
    jumps: &[HostInfo],
) -> FlowInfo {
    let listener_side = if listener_is_local {
        EndpointSide::Local
    } else {
        EndpointSide::Target
    };
    let exit_side = if listener_is_local {
        EndpointSide::Target
    } else {
        EndpointSide::Local
    };
    let route_jumps = if listener_is_local {
        jumps.to_vec()
    } else {
        jumps.iter().rev().cloned().collect()
    };
    match rule {
        ForwardRule::Tcp(spec) => {
            let exit_inside = if listener_is_local {
                is_loopback(&spec.host) || spec.host.eq_ignore_ascii_case(&target.host)
            } else {
                is_loopback(&spec.host)
            };
            FlowInfo {
                protocol: FlowProtocol::Tcp,
                listener_label: format_endpoint(
                    FlowProtocol::Tcp,
                    &spec.bind_address,
                    spec.bind_port,
                ),
                listener_side,
                exit_label: format_endpoint(FlowProtocol::Tcp, &spec.host, spec.host_port),
                exit_side,
                exit_inside,
                exit_is_egress: false,
                target: target.clone(),
                jumps: route_jumps,
            }
        }
        ForwardRule::Proxy(spec) => {
            let protocol = match spec.protocol {
                ProxyProtocol::Socks5 => FlowProtocol::Socks,
                ProxyProtocol::Http => FlowProtocol::Http,
            };
            FlowInfo {
                protocol,
                listener_label: format_endpoint(protocol, &spec.bind_address, spec.bind_port),
                listener_side,
                exit_label: "egress".to_owned(),
                exit_side,
                exit_inside: false,
                exit_is_egress: true,
                target: target.clone(),
                jumps: route_jumps,
            }
        }
        ForwardRule::Web(spec) => FlowInfo {
            protocol: FlowProtocol::Web,
            listener_label: format_endpoint(FlowProtocol::Web, &spec.bind_address, spec.bind_port),
            listener_side,
            exit_label: "egress".to_owned(),
            exit_side,
            exit_inside: false,
            exit_is_egress: true,
            target: target.clone(),
            jumps: route_jumps,
        },
    }
}

fn format_endpoint(protocol: FlowProtocol, address: &str, port: u16) -> String {
    let address = if address.contains(':') && !address.starts_with('[') {
        format!("[{address}]")
    } else {
        address.to_owned()
    };
    format!("{}://{}:{}", protocol.label(), address, port)
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}
