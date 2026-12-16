use anyhow::{Context, Result};

use super::channel::WriterEvent;

#[cfg(unix)]
pub(super) fn terminal_size() -> (u32, u32) {
    for fd in [libc::STDOUT_FILENO, libc::STDIN_FILENO] {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) } == 0;
        if ok && size.ws_col > 0 && size.ws_row > 0 {
            return (u32::from(size.ws_col), u32::from(size.ws_row));
        }
    }
    (80, 24)
}

#[cfg(not(unix))]
pub(super) fn terminal_size() -> (u32, u32) {
    (80, 24)
}

#[cfg(unix)]
pub(super) fn spawn_resize_listener(
    events: tokio::sync::mpsc::UnboundedSender<WriterEvent>,
) -> Option<tokio::task::JoinHandle<()>> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut resized = signal(SignalKind::window_change()).ok()?;
    Some(tokio::spawn(async move {
        while resized.recv().await.is_some() {
            let (cols, rows) = terminal_size();
            if events.send(WriterEvent::Resize { cols, rows }).is_err() {
                break;
            }
        }
    }))
}

#[cfg(not(unix))]
pub(super) fn spawn_resize_listener(
    _events: tokio::sync::mpsc::UnboundedSender<WriterEvent>,
) -> Option<tokio::task::JoinHandle<()>> {
    None
}

#[cfg(unix)]
pub(super) struct RawTerminal {
    original: libc::termios,
}

#[cfg(unix)]
impl RawTerminal {
    pub(super) fn enable() -> Result<Option<Self>> {
        if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
            return Ok(None);
        }

        let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("failed to read terminal attributes");
        }

        let mut raw = original;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("failed to enable raw terminal mode");
        }

        Ok(Some(Self { original }))
    }
}

#[cfg(unix)]
impl Drop for RawTerminal {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.original);
        }
    }
}

#[cfg(not(unix))]
pub(super) struct RawTerminal;

#[cfg(not(unix))]
impl RawTerminal {
    pub(super) fn enable() -> Result<Option<Self>> {
        Ok(None)
    }
}
