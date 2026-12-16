use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::ChannelMsg;
use russh::client;
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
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

        let (mut reader, writer) = channel.split();

        let (stdin_tx, mut stdin_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        std::thread::spawn(move || {
            use std::io::Read;

            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 8192];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdin_tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        let stdin_writer = tokio::spawn(async move {
            while let Some(chunk) = stdin_rx.recv().await {
                if writer.data_bytes(chunk).await.is_err() {
                    return;
                }
            }
            let _ = writer.eof().await;
        });

        let mut stdout = tokio::io::stdout();
        let mut stderr = tokio::io::stderr();
        let mut exit_status = None;
        let mut exit_signal = false;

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

        stdin_writer.abort();
        self.disconnect().await;

        if let Some(status) = exit_status {
            return Ok((status & 0xff) as u8);
        }
        if exit_signal {
            bail!("remote command terminated by a signal");
        }
        bail!("remote command did not return an exit status");
    }

    async fn disconnect(&self) {
        self.handle
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await
            .ok();
    }
}
