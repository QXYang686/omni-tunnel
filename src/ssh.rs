use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::client;
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};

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

/// Connect, authenticate with a private key and/or password, then keep the
/// connection open without opening any channels until Ctrl-C or the server
/// closes it.
pub async fn connect_and_hold(
    host: &str,
    port: u16,
    user: &str,
    identity_file: Option<&Path>,
    password: Option<&str>,
) -> Result<()> {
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

    eprintln!("connected to {user}@{host}:{port} (press Ctrl-C to exit)");

    loop {
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                result.context("failed to listen for Ctrl-C")?;
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                if handle.is_closed() {
                    bail!("connection closed by {host}:{port}");
                }
            }
        }
    }

    handle
        .disconnect(russh::Disconnect::ByApplication, "", "en")
        .await
        .ok();

    Ok(())
}
