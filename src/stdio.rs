use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;

/// The local input/output streams a command is allowed to use.
pub struct IoStreams {
    pub stdin: Box<dyn AsyncRead + Unpin + Send>,
    pub stdout: Box<dyn AsyncWrite + Unpin + Send>,
    pub stderr: Box<dyn AsyncWrite + Unpin + Send>,
}

impl IoStreams {
    pub fn new<I, O, E>(stdin: I, stdout: O, stderr: E) -> Self
    where
        I: AsyncRead + Unpin + Send + 'static,
        O: AsyncWrite + Unpin + Send + 'static,
        E: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
        }
    }

    pub fn stdio() -> Self {
        Self::new(StdioStdin::new(), tokio::io::stdout(), tokio::io::stderr())
    }
}

/// Wraps process stdin without using a Tokio blocking task, so dropping the
/// runtime does not wait for a terminal read that may never finish.
struct StdioStdin {
    receiver: mpsc::UnboundedReceiver<Vec<u8>>,
    chunk: Vec<u8>,
    offset: usize,
}

impl StdioStdin {
    fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            use std::io::Read;

            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 8192];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if sender.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        Self {
            receiver,
            chunk: Vec::new(),
            offset: 0,
        }
    }
}

impl AsyncRead for StdioStdin {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();

        if this.offset >= this.chunk.len() {
            match this.receiver.poll_recv(cx) {
                Poll::Ready(Some(chunk)) => {
                    this.chunk = chunk;
                    this.offset = 0;
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }

        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }

        let available = &this.chunk[this.offset..];
        let count = available.len().min(buf.remaining());
        buf.put_slice(&available[..count]);
        this.offset += count;
        Poll::Ready(Ok(()))
    }
}
