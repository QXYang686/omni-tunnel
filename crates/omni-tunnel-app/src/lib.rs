//! UI-agnostic application state and runtime controller.
//!
//! The desktop frontend talks to this crate through plain Rust state snapshots
//! and events. No UI toolkit types are exposed here, so the view layer can be
//! replaced independently.
//!
//! A controller owns one independent runtime session per profile path. Each
//! session gets a monotonically increasing id; events and state updates coming
//! from a session whose id no longer matches the profile are discarded.
//!
//! The crate also resolves profile sources (a profile file, a manifest, or a
//! directory of profiles) so that view layers do not need to know the on-disk
//! layout, and exposes the connection use cases shared by the command-line and
//! desktop frontends.

mod controller;
mod logging;
mod profile_source;
mod state;
mod topology;

pub mod connection;
pub mod operations;
pub mod sftp;

pub use connection::{ConnectOptions, ResolvedConnection, resolve_connection};
pub use controller::AppController;
pub use omni_tunnel_core::commands::profile::ProfileConfig;
pub use omni_tunnel_core::connect::ConnectionTarget;
pub use omni_tunnel_core::runtime::Reporter;
pub use omni_tunnel_core::spec::{ForwardRule, JumpHosts};
pub use omni_tunnel_core::ssh::agent::LocalAgentConfig;
pub use profile_source::load_profile_source;
pub use state::*;
