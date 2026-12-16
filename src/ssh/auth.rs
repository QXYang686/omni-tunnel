use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key};

use super::Connection;

/// Authenticate using a private key and/or password. When both are supplied,
/// public-key authentication is tried first.
pub async fn authenticate(
    connection: &mut Connection,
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

    let mut authenticated = false;

    if let Some(key) = key {
        let rsa_hash = connection
            .handle
            .best_supported_rsa_hash()
            .await
            .context("failed to negotiate RSA signature hash")?;
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash.flatten());

        let auth = connection
            .handle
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
        let auth = connection
            .handle
            .authenticate_password(user.to_owned(), password.to_owned())
            .await
            .with_context(|| format!("password authentication failed for user {user}"))?;
        if !auth.success() {
            bail!("password authentication rejected for user {user}");
        }
    }

    Ok(())
}
