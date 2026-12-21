#[cfg(unix)]
use anyhow::Context;
use anyhow::Result;

#[cfg(unix)]
pub fn terminal_size() -> (u32, u32) {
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
pub fn terminal_size() -> (u32, u32) {
    (80, 24)
}

#[cfg(unix)]
pub fn resize_events() -> Option<ResizeEvents> {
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
    Some(ResizeEvents {
        receiver: Some(receiver),
        abort_handle: task.abort_handle(),
    })
}

#[cfg(not(unix))]
pub fn resize_events() -> Option<ResizeEvents> {
    None
}

pub struct ResizeEvents {
    receiver: Option<tokio::sync::mpsc::UnboundedReceiver<(u32, u32)>>,
    abort_handle: tokio::task::AbortHandle,
}

impl ResizeEvents {
    pub fn take_receiver(&mut self) -> Option<tokio::sync::mpsc::UnboundedReceiver<(u32, u32)>> {
        self.receiver.take()
    }
}

impl Drop for ResizeEvents {
    fn drop(&mut self) {
        self.abort_handle.abort();
    }
}

/// Local console used by the CLI's interactive shell.
#[derive(Clone, Copy)]
pub struct Console;

impl Console {
    pub fn size(&self) -> (u32, u32) {
        terminal_size()
    }

    pub fn enable_raw(&self) -> Result<Option<RawTerminal>> {
        RawTerminal::enable()
    }

    pub fn resize_events(&self) -> Option<ResizeEvents> {
        resize_events()
    }
}

#[cfg(unix)]
pub struct RawTerminal {
    original: libc::termios,
}

#[cfg(unix)]
impl RawTerminal {
    pub fn enable() -> Result<Option<Self>> {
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
pub struct RawTerminal;

#[cfg(not(unix))]
impl RawTerminal {
    pub fn enable() -> Result<Option<Self>> {
        Ok(None)
    }
}
