use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use russh::ChannelMsg;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::ssh::Connection;

const CHUNK_SIZE: usize = 32 * 1024;
const MAX_PACKET_SIZE: usize = 16 * 1024 * 1024;

const SFTP_INIT: u8 = 1;
const SFTP_VERSION: u8 = 2;
const SFTP_OPEN: u8 = 3;
const SFTP_CLOSE: u8 = 4;
const SFTP_READ: u8 = 5;
const SFTP_WRITE: u8 = 6;
const SFTP_FSTAT: u8 = 8;
const SFTP_FSETSTAT: u8 = 10;
const SFTP_STATUS: u8 = 101;
const SFTP_HANDLE: u8 = 102;
const SFTP_DATA: u8 = 103;
const SFTP_ATTRS: u8 = 105;

const SFTP_FX_OK: u32 = 0;
const SFTP_FX_EOF: u32 = 1;

const PFLAG_READ: u32 = 0x00000001;
const PFLAG_WRITE: u32 = 0x00000002;
const PFLAG_CREAT: u32 = 0x00000008;
const PFLAG_TRUNC: u32 = 0x00000010;

const ATTR_SIZE: u32 = 0x00000001;
const ATTR_UIDGID: u32 = 0x00000002;
const ATTR_PERMISSIONS: u32 = 0x00000004;
const ATTR_ACMODTIME: u32 = 0x00000008;
const ATTR_EXTENDED: u32 = 0x80000000;

#[derive(Clone, Debug, Default)]
struct Attrs {
    permissions: Option<u32>,
    atime: Option<u32>,
    mtime: Option<u32>,
}

impl Attrs {
    fn is_empty(&self) -> bool {
        self.permissions.is_none() && self.atime.is_none() && self.mtime.is_none()
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PutOptions {
    pub preserve: bool,
    pub mode: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GetOptions {
    pub preserve: bool,
    pub mode: Option<u32>,
}

pub struct SftpClient {
    channel: russh::Channel<russh::client::Msg>,
    read_buffer: Vec<u8>,
    stderr: Vec<u8>,
    next_id: u32,
}

impl SftpClient {
    #[tracing::instrument(skip_all, name = "sftp_connect", level = "debug")]
    pub async fn connect(connection: &Connection) -> Result<Self> {
        let channel = connection
            .open_session_channel()
            .await
            .context("failed to open SFTP session channel")?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .context("failed to request SFTP subsystem")?;

        let mut client = Self {
            channel,
            read_buffer: Vec::new(),
            stderr: Vec::new(),
            next_id: 0,
        };
        let version = 3u32.to_be_bytes();
        client.send_packet(SFTP_INIT, &version).await?;
        let (packet_type, payload) = client.read_packet().await?;
        if packet_type != SFTP_VERSION {
            bail!("expected SFTP VERSION packet, got type {packet_type}");
        }
        let mut decoder = Decoder::new(&payload);
        let version = decoder.u32()?;
        if version != 3 {
            bail!("unsupported SFTP protocol version {version}; expected 3");
        }
        tracing::debug!(version, "SFTP subsystem ready");
        Ok(client)
    }

    #[tracing::instrument(skip_all, name = "sftp_close", level = "debug")]
    pub async fn close(self) -> Result<()> {
        tracing::debug!("closing SFTP subsystem");
        let _ = self.channel.eof().await;
        self.channel
            .close()
            .await
            .context("failed to close SFTP channel")
    }

    async fn send_packet(&self, packet_type: u8, payload: &[u8]) -> Result<()> {
        let length = u32::try_from(1 + payload.len()).context("SFTP packet is too large")?;
        let mut packet = Vec::with_capacity(4 + 1 + payload.len());
        packet.extend_from_slice(&length.to_be_bytes());
        packet.push(packet_type);
        packet.extend_from_slice(payload);
        self.channel
            .data_bytes(packet)
            .await
            .context("failed to write SFTP packet")
    }

    async fn read_packet(&mut self) -> Result<(u8, Vec<u8>)> {
        loop {
            if self.read_buffer.len() >= 4 {
                let length = u32::from_be_bytes([
                    self.read_buffer[0],
                    self.read_buffer[1],
                    self.read_buffer[2],
                    self.read_buffer[3],
                ]) as usize;
                if length == 0 {
                    bail!("invalid empty SFTP packet");
                }
                if length > MAX_PACKET_SIZE {
                    bail!("SFTP packet is too large: {length} bytes");
                }
                if self.read_buffer.len() >= 4 + length {
                    let rest = self.read_buffer.split_off(4 + length);
                    let packet = std::mem::replace(&mut self.read_buffer, rest);
                    if packet.len() < 5 {
                        bail!("invalid SFTP packet");
                    }
                    let packet_type = packet[4];
                    return Ok((packet_type, packet[5..].to_vec()));
                }
            }

            match self.channel.wait().await {
                Some(ChannelMsg::Data { data }) => self.read_buffer.extend_from_slice(&data),
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    self.stderr.extend_from_slice(&data);
                }
                Some(ChannelMsg::Success) => {}
                Some(ChannelMsg::Failure) => {
                    bail!("remote SSH server rejected the sftp subsystem request");
                }
                Some(ChannelMsg::Close) | None => {
                    let detail = String::from_utf8_lossy(&self.stderr);
                    let detail = detail.trim();
                    if detail.is_empty() {
                        bail!("SFTP channel closed unexpectedly");
                    }
                    bail!("SFTP channel closed: {detail}");
                }
                Some(_) => {}
            }
        }
    }

    async fn roundtrip(&mut self, packet_type: u8, body: &[u8]) -> Result<(u8, Vec<u8>)> {
        let request_id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let mut payload = Vec::with_capacity(4 + body.len());
        payload.extend_from_slice(&request_id.to_be_bytes());
        payload.extend_from_slice(body);
        self.send_packet(packet_type, &payload).await?;

        let (response_type, response_payload) = self.read_packet().await?;
        if response_payload.len() < 4 {
            bail!("invalid SFTP response for request {request_id}");
        }
        let response_id = u32::from_be_bytes([
            response_payload[0],
            response_payload[1],
            response_payload[2],
            response_payload[3],
        ]);
        if response_id != request_id {
            bail!("unexpected SFTP response id {response_id}, expected {request_id}");
        }
        Ok((response_type, response_payload[4..].to_vec()))
    }

    async fn open(&mut self, path: &str, pflags: u32, attrs: Option<&Attrs>) -> Result<Vec<u8>> {
        tracing::debug!(path, pflags, "opening remote SFTP file");
        let mut body = Vec::new();
        put_string(&mut body, path.as_bytes());
        body.extend_from_slice(&pflags.to_be_bytes());
        encode_attrs(&mut body, attrs);
        let (packet_type, payload) = self.roundtrip(SFTP_OPEN, &body).await?;
        match packet_type {
            SFTP_HANDLE => {
                let mut decoder = Decoder::new(&payload);
                Ok(decoder.string()?.to_vec())
            }
            SFTP_STATUS => {
                let status = parse_status(&payload)?;
                Err(status_error(&format!("open '{path}'"), status))
            }
            other => bail!("unexpected SFTP response type {other} while opening '{path}'"),
        }
    }

    async fn close_handle(&mut self, handle: &[u8]) -> Result<()> {
        let mut body = Vec::new();
        put_string(&mut body, handle);
        let (packet_type, payload) = self.roundtrip(SFTP_CLOSE, &body).await?;
        expect_ok("close remote file", packet_type, &payload)
    }

    async fn read(&mut self, handle: &[u8], offset: u64, length: u32) -> Result<Option<Vec<u8>>> {
        let mut body = Vec::new();
        put_string(&mut body, handle);
        body.extend_from_slice(&offset.to_be_bytes());
        body.extend_from_slice(&length.to_be_bytes());
        let (packet_type, payload) = self.roundtrip(SFTP_READ, &body).await?;
        match packet_type {
            SFTP_DATA => {
                let mut decoder = Decoder::new(&payload);
                Ok(Some(decoder.string()?.to_vec()))
            }
            SFTP_STATUS => {
                let status = parse_status(&payload)?;
                if status.code == SFTP_FX_EOF {
                    Ok(None)
                } else {
                    Err(status_error("read remote file", status))
                }
            }
            other => bail!("unexpected SFTP response type {other} while reading remote file"),
        }
    }

    async fn write(&mut self, handle: &[u8], offset: u64, data: &[u8]) -> Result<()> {
        let mut body = Vec::new();
        put_string(&mut body, handle);
        body.extend_from_slice(&offset.to_be_bytes());
        put_string(&mut body, data);
        let (packet_type, payload) = self.roundtrip(SFTP_WRITE, &body).await?;
        expect_ok("write remote file", packet_type, &payload)
    }

    async fn fstat(&mut self, handle: &[u8]) -> Result<Attrs> {
        let mut body = Vec::new();
        put_string(&mut body, handle);
        let (packet_type, payload) = self.roundtrip(SFTP_FSTAT, &body).await?;
        match packet_type {
            SFTP_ATTRS => {
                let mut decoder = Decoder::new(&payload);
                decode_attrs(&mut decoder)
            }
            SFTP_STATUS => {
                let status = parse_status(&payload)?;
                Err(status_error("stat remote file", status))
            }
            other => bail!("unexpected SFTP response type {other} while stating remote file"),
        }
    }

    async fn fsetstat(&mut self, handle: &[u8], attrs: &Attrs) -> Result<()> {
        let mut body = Vec::new();
        put_string(&mut body, handle);
        encode_attrs(&mut body, Some(attrs));
        let (packet_type, payload) = self.roundtrip(SFTP_FSETSTAT, &body).await?;
        expect_ok("set remote file attributes", packet_type, &payload)
    }
}

#[tracing::instrument(
    skip_all,
    name = "sftp_put",
    fields(local = %local_path.display(), remote = remote_path),
    level = "debug"
)]
pub async fn put_file(
    client: &mut SftpClient,
    local_path: &Path,
    remote_path: &str,
    options: PutOptions,
) -> Result<()> {
    if options.preserve && options.mode.is_some() {
        bail!("--preserve and --mode cannot be used together");
    }
    let metadata = tokio::fs::metadata(local_path)
        .await
        .with_context(|| format!("failed to read metadata for {}", local_path.display()))?;
    if !metadata.is_file() {
        bail!("{} is not a regular file", local_path.display());
    }
    let started = std::time::Instant::now();
    tracing::info!(
        local = %local_path.display(),
        remote = remote_path,
        bytes = metadata.len(),
        preserve = options.preserve,
        mode = ?options.mode,
        "uploading file over SFTP"
    );

    let mut desired = Attrs::default();
    if options.preserve {
        desired.permissions = local_permissions(&metadata);
        let (atime, mtime) = local_times(&metadata)?;
        desired.atime = Some(atime);
        desired.mtime = Some(mtime);
    }
    if let Some(mode) = options.mode {
        desired.permissions = Some(mode & 0o777);
    }

    let mut file = tokio::fs::File::open(local_path)
        .await
        .with_context(|| format!("failed to open {}", local_path.display()))?;
    let handle = client
        .open(
            remote_path,
            PFLAG_WRITE | PFLAG_CREAT | PFLAG_TRUNC,
            if desired.is_empty() {
                None
            } else {
                Some(&desired)
            },
        )
        .await?;

    let mut buffer = vec![0u8; CHUNK_SIZE];
    let mut offset = 0u64;
    loop {
        let count = file
            .read(&mut buffer)
            .await
            .with_context(|| format!("failed to read {}", local_path.display()))?;
        if count == 0 {
            break;
        }
        client.write(&handle, offset, &buffer[..count]).await?;
        tracing::trace!(offset, bytes = count, "SFTP write chunk");
        offset = offset
            .checked_add(count as u64)
            .context("local file is too large")?;
    }

    if !desired.is_empty() {
        client.fsetstat(&handle, &desired).await?;
    }
    client.close_handle(&handle).await?;
    tracing::info!(
        local = %local_path.display(),
        remote = remote_path,
        bytes = offset,
        elapsed_ms = started.elapsed().as_millis(),
        "file uploaded over SFTP"
    );
    Ok(())
}

#[tracing::instrument(
    skip_all,
    name = "sftp_get",
    fields(remote = remote_path, local = %local_path.display()),
    level = "debug"
)]
pub async fn get_file(
    client: &mut SftpClient,
    remote_path: &str,
    local_path: &Path,
    options: GetOptions,
) -> Result<()> {
    if options.preserve && options.mode.is_some() {
        bail!("--preserve and --mode cannot be used together");
    }
    let started = std::time::Instant::now();
    tracing::info!(
        remote = remote_path,
        local = %local_path.display(),
        preserve = options.preserve,
        mode = ?options.mode,
        "downloading file over SFTP"
    );

    let handle = client.open(remote_path, PFLAG_READ, None).await?;
    let remote_attrs = if options.preserve {
        let attrs = client.fstat(&handle).await?;
        let permissions = attrs
            .permissions
            .context("remote SFTP server did not provide permission bits")?;
        let atime = attrs
            .atime
            .context("remote SFTP server did not provide an access time")?;
        let mtime = attrs
            .mtime
            .context("remote SFTP server did not provide a modification time")?;
        Some((permissions & 0o777, atime, mtime))
    } else {
        None
    };

    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(local_path)
        .await
        .with_context(|| format!("failed to open {}", local_path.display()))?;

    let mut offset = 0u64;
    loop {
        match client.read(&handle, offset, CHUNK_SIZE as u32).await? {
            Some(data) if data.is_empty() => break,
            Some(data) => {
                file.write_all(&data)
                    .await
                    .with_context(|| format!("failed to write {}", local_path.display()))?;
                tracing::trace!(offset, bytes = data.len(), "SFTP read chunk");
                offset = offset
                    .checked_add(data.len() as u64)
                    .context("remote file is too large")?;
            }
            None => break,
        }
    }
    file.flush()
        .await
        .with_context(|| format!("failed to flush {}", local_path.display()))?;
    client.close_handle(&handle).await?;

    let std_file = file.into_std().await;
    if let Some(mode) = options.mode {
        apply_local_mode(&std_file, mode & 0o777)?;
    }
    if let Some((mode, atime, mtime)) = remote_attrs {
        apply_local_mode(&std_file, mode)?;
        let times = std::fs::FileTimes::new()
            .set_accessed(sftp_timestamp_to_system_time(atime))
            .set_modified(sftp_timestamp_to_system_time(mtime));
        std_file
            .set_times(times)
            .with_context(|| format!("failed to set timestamps on {}", local_path.display()))?;
    }
    tracing::info!(
        remote = remote_path,
        local = %local_path.display(),
        bytes = offset,
        elapsed_ms = started.elapsed().as_millis(),
        "file downloaded over SFTP"
    );
    Ok(())
}

fn local_permissions(metadata: &std::fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(metadata.permissions().mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

fn local_times(metadata: &std::fs::Metadata) -> Result<(u32, u32)> {
    let atime = metadata
        .accessed()
        .context("local filesystem does not provide an access time")?;
    let mtime = metadata
        .modified()
        .context("local filesystem does not provide a modification time")?;
    Ok((
        system_time_to_sftp_timestamp(atime)?,
        system_time_to_sftp_timestamp(mtime)?,
    ))
}

fn system_time_to_sftp_timestamp(time: SystemTime) -> Result<u32> {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .context("timestamp is before the Unix epoch")?
        .as_secs();
    u32::try_from(seconds).context("timestamp is outside the SFTP v3 range")
}

fn sftp_timestamp_to_system_time(seconds: u32) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(u64::from(seconds))
}

#[cfg(unix)]
fn apply_local_mode(file: &std::fs::File, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(std::fs::Permissions::from_mode(mode & 0o777))
        .context("failed to set local file permissions")
}

#[cfg(not(unix))]
fn apply_local_mode(_file: &std::fs::File, _mode: u32) -> Result<()> {
    Ok(())
}

struct Status {
    code: u32,
    message: String,
}

fn parse_status(payload: &[u8]) -> Result<Status> {
    let mut decoder = Decoder::new(payload);
    let code = decoder.u32()?;
    let message = if !decoder.is_empty() {
        String::from_utf8_lossy(decoder.string()?).trim().to_owned()
    } else {
        String::new()
    };
    Ok(Status { code, message })
}

fn status_error(operation: &str, status: Status) -> anyhow::Error {
    let name = match status.code {
        0 => "OK",
        1 => "EOF",
        2 => "no such file",
        3 => "permission denied",
        4 => "failure",
        5 => "bad message",
        6 => "no connection",
        7 => "connection lost",
        8 => "operation unsupported",
        _ => "unknown error",
    };
    if status.message.is_empty() {
        anyhow!("SFTP {operation} failed: {name} (code {})", status.code)
    } else {
        anyhow!(
            "SFTP {operation} failed: {name} (code {}): {}",
            status.code,
            status.message
        )
    }
}

fn expect_ok(operation: &str, packet_type: u8, payload: &[u8]) -> Result<()> {
    if packet_type != SFTP_STATUS {
        bail!("unexpected SFTP response type {packet_type} while trying to {operation}");
    }
    let status = parse_status(payload)?;
    if status.code == SFTP_FX_OK {
        Ok(())
    } else {
        Err(status_error(operation, status))
    }
}

fn encode_attrs(out: &mut Vec<u8>, attrs: Option<&Attrs>) {
    let mut flags = 0u32;
    if let Some(attrs) = attrs {
        if attrs.permissions.is_some() {
            flags |= ATTR_PERMISSIONS;
        }
        if attrs.atime.is_some() && attrs.mtime.is_some() {
            flags |= ATTR_ACMODTIME;
        }
    }
    out.extend_from_slice(&flags.to_be_bytes());
    if let Some(attrs) = attrs {
        if let Some(permissions) = attrs.permissions {
            out.extend_from_slice(&permissions.to_be_bytes());
        }
        if let (Some(atime), Some(mtime)) = (attrs.atime, attrs.mtime) {
            out.extend_from_slice(&atime.to_be_bytes());
            out.extend_from_slice(&mtime.to_be_bytes());
        }
    }
}

fn decode_attrs(decoder: &mut Decoder) -> Result<Attrs> {
    let flags = decoder.u32()?;
    let known = ATTR_SIZE | ATTR_UIDGID | ATTR_PERMISSIONS | ATTR_ACMODTIME | ATTR_EXTENDED;
    if flags & !known != 0 {
        bail!("unsupported SFTP attribute flags {flags:#x}");
    }
    if flags & ATTR_SIZE != 0 {
        decoder.u64()?;
    }
    if flags & ATTR_UIDGID != 0 {
        decoder.u32()?;
        decoder.u32()?;
    }
    let permissions = if flags & ATTR_PERMISSIONS != 0 {
        Some(decoder.u32()?)
    } else {
        None
    };
    let (atime, mtime) = if flags & ATTR_ACMODTIME != 0 {
        (Some(decoder.u32()?), Some(decoder.u32()?))
    } else {
        (None, None)
    };
    if flags & ATTR_EXTENDED != 0 {
        let count = decoder.u32()?;
        for _ in 0..count {
            decoder.string()?;
            decoder.string()?;
        }
    }
    Ok(Attrs {
        permissions,
        atime,
        mtime,
    })
}

fn put_string(out: &mut Vec<u8>, value: &[u8]) {
    let length = u32::try_from(value.len()).expect("SFTP string exceeds u32 length");
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(value);
}

struct Decoder<'a> {
    data: &'a [u8],
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8]> {
        if self.data.len() < length {
            bail!("truncated SFTP packet");
        }
        let (head, tail) = self.data.split_at(length);
        self.data = tail;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?;
        Ok(u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn string(&mut self) -> Result<&'a [u8]> {
        let length = usize::try_from(self.u32()?).context("SFTP string is too long")?;
        self.take(length)
    }
}
