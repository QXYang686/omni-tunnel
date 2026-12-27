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
//! layout.

mod controller;
mod logging;
mod profile_source;
mod state;
mod topology;

pub use controller::AppController;
pub use omni_tunnel_core::commands::profile::{
    AgentSetting, ConnectionDocument, ProfileDocument, ProfileSourceKind, TaskDocument,
};
pub use profile_source::{
    create_profile, load_profile_document, load_profile_source, profile_source_kind,
    save_profile_document,
};
pub use state::*;
