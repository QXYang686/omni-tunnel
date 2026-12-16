use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use russh::ChannelMsg;
use russh::keys::agent::AgentIdentity;
use russh::keys::signature::Signer;
use russh::keys::ssh_encoding::Encode;
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, load_secret_key, ssh_key};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::Connection;

const MAX_AGENT_FRAME_LEN: usize = 256 * 1024;
const SSH_AGENT_FAILURE: u8 = 5;
const SSH_AGENTC_REQUEST_IDENTITIES: u8 = 11;
const SSH_AGENT_IDENTITIES_ANSWER: u8 = 12;
const SSH_AGENTC_SIGN_REQUEST: u8 = 13;
const SSH_AGENT_SIGN_RESPONSE: u8 = 14;
const SSH_AGENT_RSA_SHA2_256: u32 = 2;
const SSH_AGENT_RSA_SHA2_512: u32 = 4;
const AGENT_SETUP_COMMAND: &str = r#"ln -sfn "$SSH_AUTH_SOCK" "$HOME/.ssh/agent.sock""#;

pub struct AgentForwarder {
    private_keys: Vec<Arc<PrivateKey>>,
    use_local_agent: bool,
}

pub async fn run(
    connection: &Connection,
    identity_files: &[PathBuf],
    use_local_agent: bool,
    user: &str,
) -> Result<u8> {
    let forwarder = AgentForwarder::load(identity_files, use_local_agent)?;
    connection.set_agent_forwarder(forwarder);

    let mut channel = connection
        .handle
        .channel_open_session()
        .await
        .context("failed to open session channel")?;
    channel
        .agent_forward(true)
        .await
        .context("failed to request ssh-agent forwarding")?;
    channel
        .exec(true, AGENT_SETUP_COMMAND)
        .await
        .context("failed to request remote agent socket setup")?;
    wait_for_agent_setup(&mut channel).await?;
    drop(channel);

    connection.hold(user).await?;
    Ok(0)
}

async fn wait_for_agent_setup(channel: &mut russh::Channel<russh::client::Msg>) -> Result<()> {
    let mut errors = Vec::new();
    let mut exit_status = None;

    loop {
        match channel.wait().await {
            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => errors.extend_from_slice(&data),
            Some(ChannelMsg::ExitStatus {
                exit_status: status,
            }) => exit_status = Some(status),
            Some(ChannelMsg::Close) | None => break,
            Some(_) => {}
        }
    }

    if exit_status == Some(0) {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&errors);
    let detail = stderr.trim();
    match exit_status {
        Some(status) if detail.is_empty() => {
            bail!("failed to link remote agent socket to ~/.ssh/agent.sock (exit status {status})")
        }
        Some(status) => bail!(
            "failed to link remote agent socket to ~/.ssh/agent.sock (exit status {status}): {detail}"
        ),
        None if detail.is_empty() => {
            bail!("remote agent socket setup did not return an exit status")
        }
        None => bail!("remote agent socket setup did not return an exit status: {detail}"),
    }
}

impl AgentForwarder {
    pub fn load(identity_files: &[PathBuf], use_local_agent: bool) -> Result<Self> {
        let mut private_keys = Vec::with_capacity(identity_files.len());
        for identity_file in identity_files {
            let key = load_forwarded_key(identity_file)?;
            private_keys.push(Arc::new(key));
        }
        Ok(Self {
            private_keys,
            use_local_agent,
        })
    }

    pub async fn serve_channel(&self, channel: russh::Channel<russh::client::Msg>) -> Result<()> {
        let mut stream = channel.into_stream();
        let mut local_agent = if self.use_local_agent {
            LocalAgent::connect().await
        } else {
            None
        };

        let mut identities = Vec::new();
        for key in &self.private_keys {
            identities.push(ForwardedIdentity {
                blob: key
                    .public_key()
                    .to_bytes()
                    .context("failed to encode public key")?,
                comment: "omni-tunnel".to_owned(),
                source: IdentitySource::Private(key.clone()),
            });
        }
        if let Some(agent) = local_agent.as_mut()
            && let Some(agent_identities) = agent.identities().await
        {
            for identity in agent_identities {
                let blob = match &identity {
                    AgentIdentity::PublicKey { key, .. } => key
                        .to_bytes()
                        .context("failed to encode ssh-agent public key")?,
                    AgentIdentity::Certificate { certificate, .. } => certificate
                        .to_bytes()
                        .context("failed to encode ssh-agent certificate")?,
                };
                identities.push(ForwardedIdentity {
                    blob,
                    comment: identity.comment().to_owned(),
                    source: IdentitySource::Agent(Box::new(identity)),
                });
            }
        }

        loop {
            let Some(request) = read_frame(&mut stream)
                .await
                .context("failed to read forwarded agent request")?
            else {
                break;
            };
            let response = handle_request(&request, &identities, local_agent.as_mut()).await;
            write_frame(&mut stream, &response)
                .await
                .context("failed to write forwarded agent response")?;
        }

        Ok(())
    }
}

fn load_forwarded_key(identity_file: &Path) -> Result<PrivateKey> {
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

struct ForwardedIdentity {
    blob: Vec<u8>,
    comment: String,
    source: IdentitySource,
}

enum IdentitySource {
    Private(Arc<PrivateKey>),
    Agent(Box<AgentIdentity>),
}

async fn handle_request(
    request: &[u8],
    identities: &[ForwardedIdentity],
    local_agent: Option<&mut LocalAgent>,
) -> Vec<u8> {
    match request.first().copied() {
        Some(SSH_AGENTC_REQUEST_IDENTITIES) => identities_response(identities),
        Some(SSH_AGENTC_SIGN_REQUEST) => sign_response(request, identities, local_agent).await,
        _ => vec![SSH_AGENT_FAILURE],
    }
}

fn identities_response(identities: &[ForwardedIdentity]) -> Vec<u8> {
    let mut response = vec![SSH_AGENT_IDENTITIES_ANSWER];
    response.extend_from_slice(&(identities.len() as u32).to_be_bytes());
    for identity in identities {
        append_string(&mut response, &identity.blob);
        append_string(&mut response, identity.comment.as_bytes());
    }
    response
}

async fn sign_response(
    request: &[u8],
    identities: &[ForwardedIdentity],
    local_agent: Option<&mut LocalAgent>,
) -> Vec<u8> {
    let Some((blob, data, flags)) = parse_sign_request(request) else {
        return vec![SSH_AGENT_FAILURE];
    };
    let Some(identity) = identities
        .iter()
        .find(|identity| identity.blob.as_slice() == blob)
    else {
        return vec![SSH_AGENT_FAILURE];
    };

    let hash_alg = if flags & SSH_AGENT_RSA_SHA2_256 != 0 {
        Some(HashAlg::Sha256)
    } else if flags & SSH_AGENT_RSA_SHA2_512 != 0 {
        Some(HashAlg::Sha512)
    } else {
        None
    };

    match &identity.source {
        IdentitySource::Private(key) => {
            let key = PrivateKeyWithHashAlg::new(key.clone(), hash_alg);
            match sign_with_hash_alg(&key, data) {
                Ok(signature) => {
                    let mut response = vec![SSH_AGENT_SIGN_RESPONSE];
                    append_string(&mut response, &signature);
                    response
                }
                Err(_) => vec![SSH_AGENT_FAILURE],
            }
        }
        IdentitySource::Agent(identity) => {
            let Some(agent) = local_agent else {
                return vec![SSH_AGENT_FAILURE];
            };
            match agent.sign(identity, hash_alg, data.to_vec()).await {
                Some(signature) => {
                    // `AgentClient::sign_request` leaves the signed data in
                    // front of the encoded signature; the agent protocol only
                    // wants the encoded signature in the response.
                    let Some(signature) = signature.get(data.len()..) else {
                        return vec![SSH_AGENT_FAILURE];
                    };
                    let mut response = Vec::with_capacity(1 + signature.len());
                    response.push(SSH_AGENT_SIGN_RESPONSE);
                    response.extend_from_slice(signature);
                    response
                }
                None => vec![SSH_AGENT_FAILURE],
            }
        }
    }
}

fn sign_with_hash_alg(key: &PrivateKeyWithHashAlg, data: &[u8]) -> Result<Vec<u8>> {
    let signature = match key.key_data() {
        ssh_key::private::KeypairData::Rsa(rsa_keypair) => {
            let ssh_key::Algorithm::Rsa { hash } = key.algorithm() else {
                unreachable!();
            };
            Signer::try_sign(&(rsa_keypair, hash), data)?
        }
        keypair => Signer::try_sign(keypair, data)?,
    };
    let mut blob = Vec::new();
    signature.encode(&mut blob)?;
    Ok(blob)
}

fn parse_sign_request(request: &[u8]) -> Option<(&[u8], &[u8], u32)> {
    let mut offset = 1;
    let blob = take_string(request, &mut offset)?;
    let data = take_string(request, &mut offset)?;
    let flags_end = offset.checked_add(4)?;
    let flags = u32::from_be_bytes(request.get(offset..flags_end)?.try_into().ok()?);
    Some((blob, data, flags))
}

fn take_string<'a>(frame: &'a [u8], offset: &mut usize) -> Option<&'a [u8]> {
    let len_end = offset.checked_add(4)?;
    let len = u32::from_be_bytes(frame.get(*offset..len_end)?.try_into().ok()?) as usize;
    *offset = len_end;
    let end = offset.checked_add(len)?;
    let value = frame.get(*offset..end)?;
    *offset = end;
    Some(value)
}

fn append_string(buffer: &mut Vec<u8>, value: &[u8]) {
    buffer.extend_from_slice(&(value.len() as u32).to_be_bytes());
    buffer.extend_from_slice(value);
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }

    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_AGENT_FRAME_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "forwarded agent message too large",
        ));
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok(Some(payload))
}

async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, payload: &[u8]) -> std::io::Result<()> {
    writer
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

#[cfg(unix)]
struct LocalAgent(russh::keys::agent::client::AgentClient<tokio::net::UnixStream>);

#[cfg(not(unix))]
struct LocalAgent;

impl LocalAgent {
    #[cfg(unix)]
    async fn connect() -> Option<Self> {
        russh::keys::agent::client::AgentClient::connect_env()
            .await
            .ok()
            .map(Self)
    }

    #[cfg(not(unix))]
    async fn connect() -> Option<Self> {
        None
    }

    #[cfg(unix)]
    async fn identities(&mut self) -> Option<Vec<AgentIdentity>> {
        self.0.request_identities().await.ok()
    }

    #[cfg(not(unix))]
    async fn identities(&mut self) -> Option<Vec<AgentIdentity>> {
        None
    }

    #[cfg(unix)]
    async fn sign(
        &mut self,
        identity: &AgentIdentity,
        hash_alg: Option<HashAlg>,
        data: Vec<u8>,
    ) -> Option<Vec<u8>> {
        self.0.sign_request(identity, hash_alg, data).await.ok()
    }

    #[cfg(not(unix))]
    async fn sign(
        &mut self,
        _identity: &AgentIdentity,
        _hash_alg: Option<HashAlg>,
        _data: Vec<u8>,
    ) -> Option<Vec<u8>> {
        None
    }
}
