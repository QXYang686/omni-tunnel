use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key};

#[cfg(any(unix, windows))]
use russh::keys::agent::client::{AgentClient, AgentStream};

use super::Connection;
use super::agent::LocalAgentConfig;

/// Authenticate using explicit private keys and/or a password. When neither is
/// supplied, identities from the platform's ssh-agent are tried:
/// `SSH_AUTH_SOCK` on Unix, and the OpenSSH named pipe (or `SSH_AUTH_SOCK` when
/// set) on Windows.
#[tracing::instrument(
    skip(connection, identity_files, password),
    fields(
        identity_files = identity_files.len(),
        password = password.is_some()
    ),
    level = "debug"
)]
pub async fn authenticate(
    connection: &Connection,
    user: &str,
    identity_files: &[PathBuf],
    password: Option<&str>,
    local_agent: &LocalAgentConfig,
) -> Result<()> {
    let mut authenticated = false;
    let mut method = None;
    let mut attempts = 0u32;

    for identity_file in identity_files {
        attempts = attempts.saturating_add(1);
        tracing::debug!(
            identity_file = %identity_file.display(),
            attempt = attempts,
            "trying private key identity"
        );
        let key = load_private_key(identity_file)?;
        let mut handle = connection.handle.lock().await;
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
            method = Some("publickey");
            tracing::debug!(
                user,
                method = "publickey",
                "public key authentication succeeded"
            );
            authenticated = true;
            break;
        }
    }

    if !authenticated {
        if let Some(password) = password {
            attempts = attempts.saturating_add(1);
            tracing::debug!(user, attempt = attempts, "trying password authentication");
            let mut handle = connection.handle.lock().await;
            let auth = handle
                .authenticate_password(user.to_owned(), password.to_owned())
                .await
                .with_context(|| format!("password authentication failed for user {user}"))?;
            if !auth.success() {
                bail!("password authentication rejected for user {user}");
            }
            method = Some("password");
        } else if !identity_files.is_empty() {
            bail!("public key authentication rejected for user {user}");
        } else if agent_available(local_agent) {
            attempts = attempts.saturating_add(1);
            tracing::debug!(user, attempt = attempts, "trying ssh-agent authentication");
            authenticate_with_agent(connection, user, local_agent).await?;
            method = Some("ssh-agent");
        } else {
            bail!("no authentication method available");
        }
    }

    tracing::info!(
        user,
        method = method.unwrap_or("unknown"),
        attempts,
        "SSH authentication succeeded"
    );
    Ok(())
}

fn load_private_key(identity_file: &Path) -> Result<russh::keys::PrivateKey> {
    match load_secret_key(identity_file, None) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::KeyIsEncrypted) => bail!(
            "private key {} is encrypted; passphrase-protected keys are not supported",
            identity_file.display()
        ),
        Err(err) => Err(err)
            .with_context(|| format!("failed to load private key {}", identity_file.display())),
    }
}

pub fn agent_configured() -> bool {
    #[cfg(unix)]
    {
        std::env::var_os("SSH_AUTH_SOCK").is_some_and(|value| !value.is_empty())
    }

    #[cfg(windows)]
    {
        // Windows always has the OpenSSH named-pipe endpoint to try. If the
        // agent is not running, the connection attempt reports a precise error.
        true
    }

    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// Whether an ssh-agent may be used for authentication with the given
/// configuration. An explicit socket/pipe path is always considered available;
/// connection attempts report a precise error if it cannot be reached.
pub fn agent_available(config: &LocalAgentConfig) -> bool {
    match config {
        LocalAgentConfig::Disabled => false,
        LocalAgentConfig::Path(_) => true,
        LocalAgentConfig::Default => agent_configured(),
    }
}

#[cfg(unix)]
async fn connect_agent(
    local_agent: &LocalAgentConfig,
) -> Result<AgentClient<Box<dyn AgentStream + Send + Unpin>>> {
    let client = match local_agent {
        LocalAgentConfig::Path(path) => AgentClient::connect_uds(path)
            .await
            .with_context(|| format!("failed to connect to ssh-agent at {path}"))?,
        LocalAgentConfig::Default => AgentClient::connect_env()
            .await
            .context("failed to connect to ssh-agent")?,
        LocalAgentConfig::Disabled => bail!("ssh-agent authentication is disabled"),
    };
    Ok(client.dynamic())
}

#[cfg(windows)]
async fn connect_agent(
    local_agent: &LocalAgentConfig,
) -> Result<AgentClient<Box<dyn AgentStream + Send + Unpin>>> {
    let path = match local_agent {
        LocalAgentConfig::Path(path) => std::ffi::OsString::from(path),
        LocalAgentConfig::Default => super::agent::default_endpoint(),
        LocalAgentConfig::Disabled => bail!("ssh-agent authentication is disabled"),
    };
    let client = AgentClient::connect_named_pipe(&path)
        .await
        .with_context(|| {
            format!(
                "failed to connect to ssh-agent at {}",
                path.to_string_lossy()
            )
        })?;
    Ok(client.dynamic())
}

#[cfg(any(unix, windows))]
#[tracing::instrument(skip_all, fields(user = %user), level = "debug")]
async fn authenticate_with_agent(
    connection: &Connection,
    user: &str,
    local_agent: &LocalAgentConfig,
) -> Result<()> {
    use russh::keys::agent::AgentIdentity;

    let mut agent = connect_agent(local_agent).await?;
    let identities = agent
        .request_identities()
        .await
        .context("failed to list ssh-agent identities")?;

    if identities.is_empty() {
        bail!("ssh-agent has no identities");
    }
    tracing::debug!(
        user,
        identities = identities.len(),
        "loaded ssh-agent identities"
    );

    let mut handle = connection.handle.lock().await;
    let hash_alg = handle
        .best_supported_rsa_hash()
        .await
        .context("failed to negotiate RSA signature hash")?
        .flatten();

    let mut last_error: Option<anyhow::Error> = None;
    for identity in identities {
        let result = match identity {
            AgentIdentity::PublicKey { key, .. } => handle
                .authenticate_publickey_with(user.to_owned(), key, hash_alg, &mut agent)
                .await
                .map_err(anyhow::Error::from),
            AgentIdentity::Certificate { certificate, .. } => handle
                .authenticate_certificate_with(user.to_owned(), certificate, hash_alg, &mut agent)
                .await
                .map_err(anyhow::Error::from),
        };

        match result {
            Ok(auth) if auth.success() => {
                tracing::debug!(user, "ssh-agent authentication succeeded");
                return Ok(());
            }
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

#[cfg(not(any(unix, windows)))]
async fn authenticate_with_agent(
    _connection: &Connection,
    _user: &str,
    _local_agent: &LocalAgentConfig,
) -> Result<()> {
    bail!("ssh-agent authentication is not supported on this platform")
}
