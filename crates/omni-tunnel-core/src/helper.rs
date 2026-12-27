/// Fixed location of the helper binary on the remote host.
///
/// The binary is installed and updated outside omni-tunnel; it is never
/// uploaded by the client.
pub const REMOTE_HELPER_PATH: &str = "$HOME/.local/bin/omni-tunnel";

pub fn watchdog_command(interval: u64, count: u32) -> String {
    format!(
        "/bin/sh -c 'exec \"{}\" internal watchdog --interval {} --count {}'",
        REMOTE_HELPER_PATH, interval, count
    )
}

pub fn agent_setup_command() -> String {
    format!(
        "/bin/sh -c 'exec \"{}\" internal agent-setup'",
        REMOTE_HELPER_PATH
    )
}
