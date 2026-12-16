use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::client;
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use tokio::io::AsyncWriteExt;

struct Client;

impl client::Handler for Client {
    type Error = russh::Error;

    // Host key verification is intentionally out of scope for this version.
    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

pub struct Connection {
    handle: client::Handle<Client>,
    host: String,
    port: u16,
    user: String,
}

impl Connection {
    pub async fn connect(
        host: &str,
        port: u16,
        user: &str,
        identity_file: Option<&Path>,
        password: Option<&str>,
    ) -> Result<Self> {
        let key = match identity_file {
            Some(identity_file) => match load_secret_key(identity_file, None) {
                Ok(key) => Some(key),
                Err(russh::keys::Error::KeyIsEncrypted) => bail!(
                    "private key {} is encrypted; passphrase-protected keys are not supported",
                    identity_file.display()
                ),
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("failed to load private key {}", identity_file.display())
                    });
                }
            },
            None => None,
        };

        let config = Arc::new(client::Config::default());
        let mut handle = client::connect(config, (host, port), Client)
            .await
            .with_context(|| format!("failed to connect to {host}:{port}"))?;

        let mut authenticated = false;

        if let Some(key) = key {
            let rsa_hash = handle
                .best_supported_rsa_hash()
                .await
                .context("failed to negotiate RSA signature hash")?;
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash.flatten());

            let auth = handle
                .authenticate_publickey(user.to_owned(), key)
                .await
                .with_context(|| format!("public key authentication failed for user {user}"))?;
            if auth.success() {
                authenticated = true;
            } else if password.is_none() {
                bail!("public key authentication rejected for user {user}");
            }
        }

        if !authenticated {
            let password = password.context("no authentication method available")?;
            let auth = handle
                .authenticate_password(user.to_owned(), password.to_owned())
                .await
                .with_context(|| format!("password authentication failed for user {user}"))?;
            if !auth.success() {
                bail!("password authentication rejected for user {user}");
            }
        }

        Ok(Self {
            handle,
            host: host.to_owned(),
            port,
            user: user.to_owned(),
        })
    }

    /// Keep the connection open without opening any channels until Ctrl-C or
    /// the server closes it.
    pub async fn hold(&self) -> Result<()> {
        eprintln!(
            "connected to {}@{}:{} (press Ctrl-C to exit)",
            self.user, self.host, self.port
        );

        loop {
            tokio::select! {
                result = tokio::signal::ctrl_c() => {
                    result.context("failed to listen for Ctrl-C")?;
                    break;
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if self.handle.is_closed() {
                        bail!("connection closed by {}:{}", self.host, self.port);
                    }
                }
            }
        }

        self.disconnect().await;
        Ok(())
    }

    /// Run a command through an SSH exec request and return its exit code.
    pub async fn exec(&self, command: &str) -> Result<u8> {
        let channel = self
            .handle
            .channel_open_session()
            .await
            .context("failed to open session channel")?;
        channel
            .exec(true, command.to_owned())
            .await
            .context("failed to request remote command")?;

        let (reader, writer) = channel.split();
        let result = run_channel(reader, writer, false).await;
        self.disconnect().await;
        result
    }

    /// Start an interactive shell, using a PTY when available, and return its
    /// exit code.
    pub async fn shell(&self) -> Result<u8> {
        let channel = self
            .handle
            .channel_open_session()
            .await
            .context("failed to open session channel")?;

        let (cols, rows) = terminal_size();
        let term = std::env::var("TERM").unwrap_or_else(|_| "xterm".to_owned());
        channel
            .request_pty(true, &term, cols, rows, 0, 0, &[])
            .await
            .context("failed to request PTY")?;
        channel
            .request_shell(true)
            .await
            .context("failed to request shell")?;

        let (reader, writer) = channel.split();
        let raw = RawTerminal::enable()?;
        let result = run_channel(reader, writer, true).await;
        drop(raw);
        self.disconnect().await;
        result
    }

    async fn disconnect(&self) {
        self.handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await
            .ok();
    }
}

enum WriterEvent {
    Data(Vec<u8>),
    Eof,
    Resize { cols: u32, rows: u32 },
}

async fn run_channel<S>(
    mut reader: ChannelReadHalf,
    writer: ChannelWriteHalf<S>,
    send_resizes: bool,
) -> Result<u8>
where
    S: From<(russh::ChannelId, ChannelMsg)> + Send + Sync + 'static,
{
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel::<WriterEvent>();

    let stdin_tx = events_tx.clone();
    std::thread::spawn(move || {
        use std::io::Read;

        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if stdin_tx.send(WriterEvent::Data(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = stdin_tx.send(WriterEvent::Eof);
    });

    let resize_task = if send_resizes {
        spawn_resize_listener(events_tx.clone())
    } else {
        None
    };
    drop(events_tx);

    let writer_task = tokio::spawn(async move {
        while let Some(event) = events_rx.recv().await {
            match event {
                WriterEvent::Data(chunk) => {
                    if writer.data_bytes(chunk).await.is_err() {
                        return;
                    }
                }
                WriterEvent::Eof => {
                    if writer.eof().await.is_err() {
                        return;
                    }
                }
                WriterEvent::Resize { cols, rows } => {
                    if writer.window_change(cols, rows, 0, 0).await.is_err() {
                        return;
                    }
                }
            }
        }
    });

    let mut stdout = tokio::io::stdout();
    let mut stderr = tokio::io::stderr();
    let mut exit_status = None;
    let mut exit_signal = false;

    let pump_result: Result<()> = async {
        while let Some(msg) = reader.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    stdout
                        .write_all(&data)
                        .await
                        .context("failed to write remote stdout")?;
                    stdout.flush().await.context("failed to flush stdout")?;
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => {
                    stderr
                        .write_all(&data)
                        .await
                        .context("failed to write remote stderr")?;
                    stderr.flush().await.context("failed to flush stderr")?;
                }
                ChannelMsg::ExitStatus {
                    exit_status: status,
                } => {
                    exit_status = Some(status);
                }
                ChannelMsg::ExitSignal { .. } => {
                    exit_signal = true;
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok(())
    }
    .await;

    writer_task.abort();
    if let Some(task) = resize_task {
        task.abort();
    }
    pump_result?;

    if let Some(status) = exit_status {
        return Ok((status & 0xff) as u8);
    }
    if exit_signal {
        bail!("remote session terminated by a signal");
    }
    bail!("remote session did not return an exit status");
}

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
fn spawn_resize_listener(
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
fn spawn_resize_listener(
    _events: tokio::sync::mpsc::UnboundedSender<WriterEvent>,
) -> Option<tokio::task::JoinHandle<()>> {
    None
}

#[cfg(unix)]
struct RawTerminal {
    original: libc::termios,
}

#[cfg(unix)]
impl RawTerminal {
    fn enable() -> Result<Option<Self>> {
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
struct RawTerminal;

#[cfg(not(unix))]
impl RawTerminal {
    fn enable() -> Result<Option<Self>> {
        Ok(None)
    }
}
