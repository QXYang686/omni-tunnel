//! Reusable connection, forwarding, profile, and SFTP runtime.
//!
//! The crate is intentionally free of CLI argument parsing and GUI toolkit
//! dependencies so that it can be shared by the command-line and desktop
//! applications.

pub mod commands;
pub mod connect;
pub(crate) mod helper;
pub(crate) mod net;
pub mod proxy;
pub mod runtime;
pub(crate) mod session;
pub mod sftp;
pub mod spec;
pub mod ssh;
pub mod stdio;
pub mod terminal;
