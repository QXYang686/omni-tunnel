use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key};

use super::Connection;

/// Authenticate using an explicit private key and/or password. When neither is
/// supplied, identities from the ssh-agent at `SSH_AUTH_SOCK` are tried.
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
        if let Some(password) = password {
            let auth = connection
                .handle
                .authenticate_password(user.to_owned(), password.to_owned())
                .await
                .with_context(|| format!("password authentication failed for user {user}"))?;
            if !auth.success() {
                bail!("password authentication rejected for user {user}");
            }
        } else if agent_configured() {
            authenticate_with_agent(connection, user).await?;
        } else {
            bail!("no authentication method available");
        }
    }

    Ok(())
}

pub fn agent_configured() -> bool {
    #[cfg(unix)]
    {
        std::env::var_os("SSH_AUTH_SOCK").is_some_and(|value| !value.is_empty())
    }

    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
async fn authenticate_with_agent(connection: &mut Connection, user: &str) -> Result<()> {
    use russh::keys::agent::AgentIdentity;
    use russh::keys::agent::client::AgentClient;

    let mut agent = AgentClient::connect_env()
        .await
        .context("failed to connect to ssh-agent")?;
    let identities = agent
        .request_identities()
        .await
        .context("failed to list ssh-agent identities")?;

    if identities.is_empty() {
        bail!("ssh-agent has no identities");
    }

    let hash_alg = connection
        .handle
        .best_supported_rsa_hash()
        .await
        .context("failed to negotiate RSA signature hash")?
        .flatten();

    let mut last_error: Option<anyhow::Error> = None;
    for identity in identities {
        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => connection
                .handle
                .authenticate_publickey_with(user.to_owned(), key, hash_alg, &mut agent)
                .await
                .map_err(anyhow::Error::from),
            AgentIdentity::Certificate { certificate, .. } => connection
                .handle
                .authenticate_certificate_with(user.to_owned(), certificate, hash_alg, &mut agent)
                .await
                .map_err(anyhow::Error::from),
        };

        match result {
            Ok(auth) if auth.success() => return Ok(()),
            Ok(_) => {}
            Err(err) => {
                last_error = Some(err.context("ssh-agent authentication failed"));
            }
        }
    }

    match last_error {
        Some(err) => Err(err),
        None => bail!("ssh-agent authentication rejected for user {user}"),
    }
}

#[cfg(not(unix))]
async fn authenticate_with_agent(_connection: &mut Connection, _user: &str) -> Result<()> {
    bail!("ssh-agent authentication is not supported on this platform")
}
