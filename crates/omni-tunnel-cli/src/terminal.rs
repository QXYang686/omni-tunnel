use anyhow::Result;
use omni_tunnel_core::terminal::{RawModeGuard, ResizeEvents, Terminal};

/// Terminal implementation backed by the current process's standard I/O.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ProcessTerminal;

impl Terminal for ProcessTerminal {
    fn size(&self) -> (u32, u32) {
        terminal_size()
    }

    fn enable_raw(&self) -> Result<Option<Box<dyn RawModeGuard>>> {
        enable_raw()
    }

    fn resize_events(&self) -> Option<ResizeEvents> {
        resize_events()
    }
}

#[cfg(unix)]
use anyhow::Context;

#[cfg(unix)]
fn terminal_size() -> (u32, u32) {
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
fn terminal_size() -> (u32, u32) {
    (80, 24)
}

#[cfg(unix)]
fn resize_events() -> Option<ResizeEvents> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut resized = signal(SignalKind::window_change()).ok()?;
    let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        while resized.recv().await.is_some() {
            let (cols, rows) = terminal_size();
            if events.send((cols, rows)).is_err() {
                break;
            }
        }
    });
    Some(ResizeEvents::new(receiver, task.abort_handle()))
}

#[cfg(not(unix))]
fn resize_events() -> Option<ResizeEvents> {
    None
}

#[cfg(unix)]
struct RawTerminal {
    original: libc::termios,
}

#[cfg(unix)]
impl RawModeGuard for RawTerminal {}

#[cfg(unix)]
fn enable_raw() -> Result<Option<Box<dyn RawModeGuard>>> {
    if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
        return Ok(None);
    }

    let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
    if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } != 0 {
        return Err(std::io::Error::last_os_error()).context("failed to read terminal attributes");
    }

    let mut raw = original;
    unsafe { libc::cfmakeraw(&mut raw) };
    if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
        return Err(std::io::Error::last_os_error()).context("failed to enable raw terminal mode");
    }

    Ok(Some(Box::new(RawTerminal { original })))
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
fn enable_raw() -> Result<Option<Box<dyn RawModeGuard>>> {
    Ok(None)
}
