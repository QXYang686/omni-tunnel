use anyhow::Result;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::AbortHandle;

/// Platform-provided operations for the local interactive terminal.
pub trait Terminal: Send + Sync {
    fn size(&self) -> (u32, u32);
    fn enable_raw(&self) -> Result<Option<Box<dyn RawModeGuard>>>;
    fn resize_events(&self) -> Option<ResizeEvents>;
}

/// Restores the terminal state when dropped.
pub trait RawModeGuard: Send {}

/// A running terminal-resize watcher.
pub struct ResizeEvents {
    receiver: Option<UnboundedReceiver<(u32, u32)>>,
    abort_handle: AbortHandle,
}

impl ResizeEvents {
    pub fn new(receiver: UnboundedReceiver<(u32, u32)>, abort_handle: AbortHandle) -> Self {
        Self {
            receiver: Some(receiver),
            abort_handle,
        }
    }

    pub fn take_receiver(&mut self) -> Option<UnboundedReceiver<(u32, u32)>> {
        self.receiver.take()
    }
}

impl Drop for ResizeEvents {
    fn drop(&mut self) {
        self.abort_handle.abort();
    }
}
