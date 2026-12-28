//! Chunked stream splitting, step-based client/host framing, and strict inbound reassembly.

use crate::{
    BINARY_ABORT_TAG, BINARY_CHUNK_TAG, BINARY_JSON_TAG, BINARY_RPC_REQ_TAG, BINARY_RPC_TAG,
    CHUNK_BYTES, CHUNK_TIMEOUT_SECS, MAX_CHUNKS, STREAM_BYTES, TransportCaps,
    base64_decode_canonical, base64_encode,
    crypto::{
        BinaryPayload, ClientChannel, HostChannel, decode_binary_payload, encode_binary_json,
        encode_binary_rpc_response,
    },
    decode_lower_hex, decode_text_json, decode_text_json_frame, encode_text_json, json_str_field,
    random_hex,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Header length of a `BINARY_CHUNK_TAG` plaintext: `[tag(1), stream(16), index(2), total(2)]`.
const BINARY_CHUNK_HEADER_BYTES: usize = 1 + 16 + 2 + 2;
/// Exact plaintext length of a `BINARY_ABORT_TAG` message: `[tag(1), stream(16)]`.
const BINARY_ABORT_BYTES: usize = 1 + 16;

/// Single chunk control message carried inside an encrypted record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Chunk {
    /// Control message tag (`"chunk"`).
    pub kind: String,
    /// 16-byte lowercase hex stream identifier.
    pub stream: String,
    /// Zero-based chunk index within the stream.
    pub index: usize,
    /// Total number of chunks in the stream.
    pub total: usize,
    /// Base64-encoded chunk bytes.
    pub data: String,
}

impl Chunk {
    fn new(stream: &str, index: usize, total: usize, bytes: &[u8]) -> Self {
        Self {
            kind: "chunk".to_owned(),
            stream: stream.to_owned(),
            index,
            total,
            data: base64_encode(bytes),
        }
    }
}

fn chunk_count(stream: &str, len: usize) -> Result<([u8; 16], usize)> {
    let stream_bytes = decode_lower_hex::<16>(stream)?;
    ensure!(
        (CHUNK_BYTES + 1..=STREAM_BYTES).contains(&len),
        "无效分片长度"
    );
    Ok((stream_bytes, len.div_ceil(CHUNK_BYTES)))
}

/// Splits `bytes` (`CHUNK_BYTES < len <= STREAM_BYTES`) into 256 KiB base64 chunks.
///
/// # Errors
/// Returns an error if `stream` is not 16-byte lowercase hex or `bytes.len()` is out of range.
pub fn split_chunks(stream: &str, bytes: &[u8]) -> Result<Vec<Chunk>> {
    let (_, total) = chunk_count(stream, bytes.len())?;
    Ok(bytes
        .chunks(CHUNK_BYTES)
        .enumerate()
        .map(|(index, part)| Chunk::new(stream, index, total, part))
        .collect())
}

/// Builds a text `abort` control message for an in-flight chunked stream.
///
/// # Errors
/// Returns an error if `stream` is not 16-byte lowercase hex.
pub fn abort_message(stream: &str) -> Result<Value> {
    decode_lower_hex::<16>(stream)?;
    Ok(json!({ "kind": "abort", "stream": stream }))
}

/// Builds a binary abort plaintext `[BINARY_ABORT_TAG, stream_16B]` for an in-flight stream.
///
/// # Errors
/// Returns an error if `stream` is not 16-byte lowercase hex.
pub fn binary_abort_payload(stream: &str) -> Result<Vec<u8>> {
    let stream_bytes = decode_lower_hex::<16>(stream)?;
    let mut plaintext = Vec::with_capacity(BINARY_ABORT_BYTES);
    plaintext.push(BINARY_ABORT_TAG);
    plaintext.extend_from_slice(&stream_bytes);
    Ok(plaintext)
}

/// Staged outbound chunked stream that encrypts lazily one chunk at a time.
///
/// Encrypting lazily guarantees that aborting mid-upload uses the exact next AEAD
/// sequence number instead of skipping past pre-encrypted chunks.
#[derive(Debug)]
pub struct OutboundStream<T = Vec<u8>> {
    stream: String,
    stream_bytes: [u8; 16],
    prefix: Vec<u8>,
    bytes: T,
    next_index: usize,
    total: usize,
}

impl OutboundStream {
    /// Stages `bytes` (`CHUNK_BYTES < len <= STREAM_BYTES`) under `stream`.
    ///
    /// # Errors
    /// Returns an error if `stream` is not 16-byte lowercase hex or `bytes.len()` is out of range.
    pub fn new(stream: String, bytes: Vec<u8>) -> Result<Self> {
        Self::with_prefix(stream, Vec::new(), bytes)
    }
}

impl<T: AsRef<[u8]>> OutboundStream<T> {
    /// Stages a small RPC header and shared payload without joining them in memory.
    pub fn with_prefix(stream: String, prefix: Vec<u8>, bytes: T) -> Result<Self> {
        ensure!(prefix.len() <= CHUNK_BYTES, "无效分片头");
        let len = prefix
            .len()
            .checked_add(bytes.as_ref().len())
            .context("无效分片长度")?;
        let (stream_bytes, total) = chunk_count(&stream, len)?;
        Ok(Self {
            stream,
            stream_bytes,
            prefix,
            bytes,
            next_index: 0,
            total,
        })
    }

    /// Returns the 16-byte hex stream identifier.
    #[must_use]
    pub fn stream(&self) -> &str {
        &self.stream
    }

    /// Returns the total number of chunks in this stream.
    #[must_use]
    pub fn total(&self) -> usize {
        self.total
    }

    /// Returns whether all chunks have already been emitted.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.next_index >= self.total
    }

    /// Returns the number of chunks already emitted from this stream.
    #[must_use]
    pub fn emitted_chunks(&self) -> usize {
        self.next_index
    }

    fn next_parts(&mut self) -> Option<(usize, &[u8], &[u8])> {
        if self.next_index >= self.total {
            return None;
        }
        let index = self.next_index;
        let start = index * CHUNK_BYTES;
        self.next_index += 1;
        let bytes = self.bytes.as_ref();
        let prefix = if index == 0 {
            self.prefix.as_slice()
        } else {
            &[]
        };
        let offset = start.saturating_sub(self.prefix.len());
        let end = (offset + CHUNK_BYTES - prefix.len()).min(bytes.len());
        Some((index, prefix, &bytes[offset..end]))
    }

    /// Emits the next plaintext [`Chunk`] and advances the cursor.
    pub fn next_chunk(&mut self) -> Option<Chunk> {
        let stream = self.stream.clone();
        let total = self.total;
        let (index, prefix, part) = self.next_parts()?;
        let joined;
        let data = if prefix.is_empty() {
            part
        } else {
            joined = [prefix, part].concat();
            &joined
        };
        Some(Chunk::new(&stream, index, total, data))
    }

    /// Emits the next binary chunk plaintext `[3, stream_16B, index_u16_le, total_u16_le, chunk_bytes]`.
    pub fn next_binary_chunk(&mut self) -> Option<Vec<u8>> {
        let stream_bytes = self.stream_bytes;
        let total = self.total;
        let (index, prefix, part) = self.next_parts()?;
        let mut plaintext =
            Vec::with_capacity(BINARY_CHUNK_HEADER_BYTES + prefix.len() + part.len());
        plaintext.push(BINARY_CHUNK_TAG);
        plaintext.extend_from_slice(&stream_bytes);
        plaintext.extend_from_slice(&(index as u16).to_le_bytes());
        plaintext.extend_from_slice(&(total as u16).to_le_bytes());
        plaintext.extend_from_slice(prefix);
        plaintext.extend_from_slice(part);
        Some(plaintext)
    }

    /// Encrypts the next text chunk into a wire `frame` JSON string using a client channel.
    ///
    /// # Errors
    /// Returns an error if encryption fails or the encoded wire frame exceeds `FRAME_BYTES`.
    pub fn next_encrypted_frame(
        &mut self,
        channel: &mut ClientChannel,
        conn: &str,
    ) -> Result<Option<String>> {
        let Some(chunk) = self.next_chunk() else {
            return Ok(None);
        };
        Ok(Some(
            channel.seal_frame_bytes(conn, &serde_json::to_vec(&chunk)?)?,
        ))
    }

    fn next_client_text_frame(
        &mut self,
        channel: &mut ClientChannel,
        conn: &str,
    ) -> Result<Option<Value>> {
        let Some(chunk) = self.next_chunk() else {
            return Ok(None);
        };
        Ok(Some(
            channel.seal_frame_value(conn, &serde_json::to_vec(&chunk)?)?,
        ))
    }

    /// Encrypts the next text chunk into a relay `frame` JSON value using a host channel.
    ///
    /// # Errors
    /// Returns an error if serialization or encryption fails.
    pub fn next_host_text_frame(
        &mut self,
        channel: &mut HostChannel,
        conn: &str,
    ) -> Result<Option<Value>> {
        let Some(chunk) = self.next_chunk() else {
            return Ok(None);
        };
        Ok(Some(
            channel.encrypt_frame(conn, &serde_json::to_vec(&chunk)?)?,
        ))
    }

    /// Encrypts the next binary chunk into a wire binary frame using a client channel.
    ///
    /// # Errors
    /// Returns an error if encryption fails or the wire frame exceeds `FRAME_BYTES`.
    pub fn next_binary_frame(
        &mut self,
        channel: &mut ClientChannel,
        conn: &str,
    ) -> Result<Option<Vec<u8>>> {
        let Some(chunk) = self.next_binary_chunk() else {
            return Ok(None);
        };
        Ok(Some(channel.seal_binary_frame(conn, &chunk)?))
    }

    /// Encrypts the next binary chunk into a wire binary frame using a host channel.
    ///
    /// # Errors
    /// Returns an error if encryption fails or the wire frame exceeds `FRAME_BYTES`.
    pub fn next_host_binary_frame(
        &mut self,
        channel: &mut HostChannel,
        conn: &str,
    ) -> Result<Option<Vec<u8>>> {
        let Some(chunk) = self.next_binary_chunk() else {
            return Ok(None);
        };
        Ok(Some(channel.encrypt_binary_frame(conn, &chunk)?))
    }
}

#[derive(Debug)]
struct ActiveStream {
    id: [u8; 16],
    total: usize,
    bytes: Vec<u8>,
    expires: Instant,
}

/// Stateful reassembler for one authenticated inbound direction.
#[derive(Debug, Default)]
pub struct ChunkReceiver(Option<ActiveStream>);

impl ChunkReceiver {
    /// Creates an empty receiver with no active stream.
    #[must_use]
    pub fn new() -> Self {
        Self(None)
    }

    /// Discards any in-progress stream immediately.
    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// Discards the active stream if its 30-second deadline has passed at `now`.
    pub fn expire(&mut self, now: Instant) {
        if self.0.as_ref().is_some_and(|s| s.expires <= now) {
            self.0 = None;
        }
    }

    fn abort_stream(&mut self, id: [u8; 16]) {
        if self.0.as_ref().is_some_and(|s| s.id == id) {
            self.0 = None;
        }
    }

    fn push_chunk(
        &mut self,
        id: [u8; 16],
        index: usize,
        total: usize,
        raw: &[u8],
        now: Instant,
    ) -> Result<Option<Vec<u8>>> {
        ensure!((2..=MAX_CHUNKS).contains(&total), "无效分片总数");
        if let Some(stream) = &self.0 {
            ensure!(
                stream.id == id
                    && stream.total == total
                    && index == stream.bytes.len() / CHUNK_BYTES
                    && index < total,
                "无效分片顺序"
            );
        } else {
            ensure!(index == 0, "无效分片顺序");
        }
        let last = index + 1 == total;
        ensure!(
            (1..=CHUNK_BYTES).contains(&raw.len()) && (last || raw.len() == CHUNK_BYTES),
            "无效分片大小"
        );
        let stream = self.0.get_or_insert_with(|| ActiveStream {
            id,
            total,
            bytes: Vec::with_capacity(CHUNK_BYTES.saturating_mul(total.min(4))),
            expires: now + Duration::from_secs(CHUNK_TIMEOUT_SECS),
        });
        stream.expires = now + Duration::from_secs(CHUNK_TIMEOUT_SECS);
        stream.bytes.extend_from_slice(raw);
        if !last {
            return Ok(None);
        }
        let stream = self.0.take().expect("active stream exists on final chunk");
        Ok(Some(stream.bytes))
    }

    /// Processes an already-parsed text `chunk` or `abort` control message.
    ///
    /// Returns `Ok(Some(bytes))` once the final chunk completes the stream.
    ///
    /// # Errors
    /// Returns an error if the message kind, stream ID, sequence index, total count,
    /// canonical base64 encoding, or decoded chunk size is invalid.
    pub fn receive_control(&mut self, value: &Value, now: Instant) -> Result<Option<Vec<u8>>> {
        self.expire(now);
        match value.get("kind").and_then(Value::as_str) {
            Some("abort") => {
                let id = decode_lower_hex::<16>(json_str_field(value, "stream")?)?;
                self.abort_stream(id);
                return Ok(None);
            }
            Some("chunk") => {}
            _ => bail!("无效分片消息"),
        }
        let id = decode_lower_hex::<16>(json_str_field(value, "stream")?)?;
        let total = value
            .get("total")
            .and_then(Value::as_u64)
            .filter(|n| (2..=MAX_CHUNKS as u64).contains(n))
            .context("无效分片总数")? as usize;
        let index = value
            .get("index")
            .and_then(Value::as_u64)
            .context("缺少分片序号")?;
        let index = usize::try_from(index).map_err(|_| anyhow::anyhow!("无效分片顺序"))?;
        let encoded = json_str_field(value, "data")?;
        ensure!(encoded.len() <= 4 * CHUNK_BYTES.div_ceil(3), "分片过大");
        let raw = base64_decode_canonical(encoded).map_err(|_| anyhow::anyhow!("无效分片数据"))?;
        self.push_chunk(id, index, total, &raw, now)
    }

    /// Processes a decrypted binary `BINARY_CHUNK_TAG` (3) or `BINARY_ABORT_TAG` (4) control payload.
    ///
    /// Returns `Ok(Some(assembled))` once the final chunk completes the stream.
    ///
    /// # Errors
    /// Returns an error if the tag, header, stream ID, sequence index, total count,
    /// or chunk size is invalid.
    pub fn receive_binary_control(
        &mut self,
        plaintext: &[u8],
        now: Instant,
    ) -> Result<Option<Vec<u8>>> {
        self.expire(now);
        match plaintext.first().copied() {
            Some(BINARY_ABORT_TAG) => {
                ensure!(plaintext.len() == BINARY_ABORT_BYTES, "无效分片消息");
                let id: [u8; 16] = plaintext[1..17]
                    .try_into()
                    .expect("16-byte stream id slice");
                self.abort_stream(id);
                Ok(None)
            }
            Some(BINARY_CHUNK_TAG) => {
                ensure!(plaintext.len() > BINARY_CHUNK_HEADER_BYTES, "无效分片大小");
                let id: [u8; 16] = plaintext[1..17]
                    .try_into()
                    .expect("16-byte stream id slice");
                let index = usize::from(u16::from_le_bytes([plaintext[17], plaintext[18]]));
                let total = usize::from(u16::from_le_bytes([plaintext[19], plaintext[20]]));
                self.push_chunk(
                    id,
                    index,
                    total,
                    &plaintext[BINARY_CHUNK_HEADER_BYTES..],
                    now,
                )
            }
            _ => bail!("无效分片消息"),
        }
    }

    /// Processes any decrypted binary frame plaintext (`1..=5`), reassembling chunked streams
    /// and dispatching complete payloads by inner tag (`1`, `2`, or `5`).
    ///
    /// # Errors
    /// Returns an error if chunk framing, abort framing, nested chunk tags, decompression,
    /// or binary payload decoding fails.
    pub fn receive_binary(
        &mut self,
        plaintext: &[u8],
        caps: TransportCaps,
        now: Instant,
    ) -> Result<Option<BinaryPayload>> {
        self.expire(now);
        match plaintext.first().copied() {
            Some(BINARY_CHUNK_TAG | BINARY_ABORT_TAG) => {
                let Some(assembled) = self.receive_binary_control(plaintext, now)? else {
                    return Ok(None);
                };
                Ok(Some(decode_binary_payload(&assembled, caps)?))
            }
            Some(BINARY_RPC_TAG | BINARY_JSON_TAG | BINARY_RPC_REQ_TAG) => {
                Ok(Some(decode_binary_payload(plaintext, caps)?))
            }
            _ => bail!("未知的业务消息"),
        }
    }

    /// Processes raw decrypted text-frame bytes (plain `0x7b` or deflated `0x02` when enabled),
    /// transparently reassembling chunked streams.
    ///
    /// # Errors
    /// Returns an error if framing, decompression, chunk validation, or JSON parsing fails.
    pub fn receive_text_frame(
        &mut self,
        bytes: &[u8],
        caps: TransportCaps,
        now: Instant,
    ) -> Result<Option<Value>> {
        self.expire(now);
        let value = decode_text_json_frame(bytes, caps)?;
        match value.get("kind").and_then(Value::as_str) {
            Some("chunk" | "abort") => {
                let Some(assembled) = self.receive_control(&value, now)? else {
                    return Ok(None);
                };
                Ok(Some(decode_text_json(&assembled, caps)?))
            }
            _ => Ok(Some(value)),
        }
    }

    /// Processes raw decrypted text-frame bytes on the host side with capability-aware decompression,
    /// enforcing that chunked payloads are RPC requests.
    ///
    /// # Errors
    /// Returns an error if framing, decompression, chunk validation, or host RPC validation fails.
    pub fn receive_host_text(
        &mut self,
        bytes: &[u8],
        caps: TransportCaps,
        now: Instant,
    ) -> Result<Option<Value>> {
        self.expire(now);
        let value = decode_text_json_frame(bytes, caps)?;
        match value.get("kind").and_then(Value::as_str) {
            Some("chunk" | "abort") => {
                let Some(assembled) = self.receive_control(&value, now)? else {
                    return Ok(None);
                };
                let rpc = decode_text_json(&assembled, caps)?;
                ensure!(
                    rpc.get("kind").is_none() || rpc["kind"] == "rpc",
                    "分片内需要业务请求"
                );
                Ok(Some(rpc))
            }
            _ => Ok(Some(value)),
        }
    }

    /// Processes raw decrypted legacy text-frame bytes on the host side, reassembling chunked RPC payloads.
    ///
    /// # Errors
    /// Returns an error if JSON parsing fails, an unchunked message exceeds [`CHUNK_BYTES`],
    /// chunk validation fails, or an assembled chunked message is not an RPC request.
    pub fn receive_host_wire(&mut self, bytes: &[u8], now: Instant) -> Result<Option<Value>> {
        self.receive_host_text(bytes, TransportCaps::none(), now)
    }
}

/// Serializes and encrypts a host reply into one or more legacy text relay `frame` envelopes.
///
/// # Errors
/// Returns an error if serialization fails, the message exceeds [`STREAM_BYTES`], or
/// encryption fails.
pub fn encrypt_host_frames(
    channel: &mut HostChannel,
    conn: &str,
    message: &Value,
) -> Result<Vec<Value>> {
    encrypt_host_text_frames(channel, conn, message, TransportCaps::none())
}

/// Encodes and encrypts a host JSON reply into one or more text relay `frame` envelopes,
/// applying `0x02` raw deflate before chunking when `caps.deflate` is enabled.
///
/// # Errors
/// Returns an error if encoding fails, the message exceeds [`STREAM_BYTES`], or encryption fails.
pub fn encrypt_host_text_frames(
    channel: &mut HostChannel,
    conn: &str,
    message: &Value,
    caps: TransportCaps,
) -> Result<Vec<Value>> {
    let bytes = encode_text_json(message, caps)?;
    if bytes.len() <= CHUNK_BYTES {
        return Ok(vec![channel.encrypt_frame(conn, &bytes)?]);
    }
    let mut stream = OutboundStream::new(random_hex(16)?, bytes)?;
    let mut frames = Vec::with_capacity(stream.total());
    while let Some(frame) = stream.next_host_text_frame(channel, conn)? {
        frames.push(frame);
    }
    Ok(frames)
}

/// Encrypts a host binary payload (`BINARY_RPC_TAG`, `BINARY_JSON_TAG`, or `BINARY_RPC_REQ_TAG`)
/// into a single binary frame if `<= CHUNK_BYTES` or a sequence of `BINARY_CHUNK_TAG` frames.
///
/// # Errors
/// Returns an error if `plaintext` exceeds [`STREAM_BYTES`] or encryption fails.
pub fn encrypt_host_binary_frames(
    channel: &mut HostChannel,
    conn: &str,
    plaintext: &[u8],
) -> Result<Vec<Vec<u8>>> {
    ensure!(plaintext.len() <= STREAM_BYTES, "业务消息超过 56 MiB");
    if plaintext.len() <= CHUNK_BYTES {
        return Ok(vec![channel.encrypt_binary_frame(conn, plaintext)?]);
    }
    let mut stream = OutboundStream::new(random_hex(16)?, plaintext.to_vec())?;
    let mut frames = Vec::with_capacity(stream.total());
    while let Some(frame) = stream.next_host_binary_frame(channel, conn)? {
        frames.push(frame);
    }
    Ok(frames)
}

/// Encodes a host JSON message as `BINARY_JSON_TAG` (with optional raw deflate) and encrypts
/// it into one or more binary frames.
///
/// # Errors
/// Returns an error if encoding fails, the message exceeds [`STREAM_BYTES`], or encryption fails.
pub fn encrypt_host_binary_json_frames(
    channel: &mut HostChannel,
    conn: &str,
    message: &Value,
    caps: TransportCaps,
) -> Result<Vec<Vec<u8>>> {
    let plaintext = encode_binary_json(message, caps)?;
    encrypt_host_binary_frames(channel, conn, &plaintext)
}

/// Encodes a host binary RPC response (`BINARY_RPC_TAG`) and encrypts it into one or more binary frames.
///
/// # Errors
/// Returns an error if encoding fails, the message exceeds [`STREAM_BYTES`], or encryption fails.
pub fn encrypt_host_binary_rpc_frames(
    channel: &mut HostChannel,
    conn: &str,
    id: &str,
    payload: &[u8],
) -> Result<Vec<Vec<u8>>> {
    let plaintext = encode_binary_rpc_response(id, payload)?;
    encrypt_host_binary_frames(channel, conn, &plaintext)
}

/// Encodes a client JSON message for text transport (with optional raw deflate) and encrypts
/// it into one or more serialized relay `frame` strings.
///
/// # Errors
/// Returns an error if encoding fails, the message exceeds [`STREAM_BYTES`], or encryption fails.
pub fn seal_client_text_frames(
    channel: &mut ClientChannel,
    conn: &str,
    message: &Value,
    caps: TransportCaps,
) -> Result<Vec<String>> {
    let bytes = encode_text_json(message, caps)?;
    if bytes.len() <= CHUNK_BYTES {
        return Ok(vec![channel.seal_frame_bytes(conn, &bytes)?]);
    }
    let mut stream = OutboundStream::new(random_hex(16)?, bytes)?;
    let mut frames = Vec::with_capacity(stream.total());
    while let Some(frame) = stream.next_encrypted_frame(channel, conn)? {
        frames.push(frame);
    }
    Ok(frames)
}

/// Encrypts a client binary payload into a single binary frame if `<= CHUNK_BYTES`
/// or a sequence of `BINARY_CHUNK_TAG` frames.
///
/// # Errors
/// Returns an error if `plaintext` exceeds [`STREAM_BYTES`] or encryption fails.
pub fn seal_client_binary_frames(
    channel: &mut ClientChannel,
    conn: &str,
    plaintext: &[u8],
) -> Result<Vec<Vec<u8>>> {
    ensure!(plaintext.len() <= STREAM_BYTES, "业务消息超过 56 MiB");
    if plaintext.len() <= CHUNK_BYTES {
        return Ok(vec![channel.seal_binary_frame(conn, plaintext)?]);
    }
    let mut stream = OutboundStream::new(random_hex(16)?, plaintext.to_vec())?;
    let mut frames = Vec::with_capacity(stream.total());
    while let Some(frame) = stream.next_binary_frame(channel, conn)? {
        frames.push(frame);
    }
    Ok(frames)
}

/// Three-tier outbound scheduling priority preventing head-of-line blocking on a shared link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PriorityClass {
    /// Real-time control (`ping`/`pong`, `stop*` cancel, stream `abort`, `presence`, `path_switch`).
    P0Control,
    /// Interactive RPC requests/replies, workspace events, terminal streams, and session notices.
    P1Interactive,
    /// Bulk chunked transfers (`git bundle`, attachments, cold-start repository snapshots).
    P2Bulk,
}

/// Classifies a plaintext JSON protocol message into its [`PriorityClass`].
#[must_use]
pub fn classify_json_priority(value: &Value) -> PriorityClass {
    match value.get("kind").and_then(Value::as_str) {
        Some("ping" | "pong" | "abort" | "presence" | "path_switch" | "notice_ack") => {
            return PriorityClass::P0Control;
        }
        Some("terminal" | "stream") => return PriorityClass::P1Interactive,
        Some("chunk") => return PriorityClass::P2Bulk,
        _ => {}
    }
    if let Some(route) = value.get("route").and_then(Value::as_str)
        && (route == "/terminal" || route.starts_with("/terminal/"))
    {
        return PriorityClass::P1Interactive;
    }
    let action = value.get("action").and_then(Value::as_str).or_else(|| {
        value
            .get("body")
            .and_then(|b| b.get("action"))
            .and_then(Value::as_str)
    });
    if matches!(
        action,
        Some("stop" | "stop-analysis" | "stop-candidate" | "stop-task" | "pause" | "cancel")
    ) {
        return PriorityClass::P0Control;
    }
    PriorityClass::P1Interactive
}

/// Classifies a binary record plaintext (`BINARY_*_TAG`) into its [`PriorityClass`].
#[must_use]
pub fn classify_binary_priority(plaintext: &[u8]) -> PriorityClass {
    match plaintext.first().copied() {
        Some(BINARY_ABORT_TAG) => PriorityClass::P0Control,
        Some(BINARY_CHUNK_TAG) => PriorityClass::P2Bulk,
        Some(BINARY_JSON_TAG)
            if plaintext.len() >= 2 && plaintext[1] == 0 && plaintext.len() <= 2048 =>
        {
            serde_json::from_slice::<Value>(&plaintext[2..])
                .map(|v| classify_json_priority(&v))
                .unwrap_or(PriorityClass::P1Interactive)
        }
        Some(BINARY_RPC_REQ_TAG) if plaintext.len() >= 4 => {
            let id_len = usize::from(plaintext[1]);
            let meta_offset = 2 + id_len;
            if plaintext.len() >= meta_offset + 2 {
                let meta_len = usize::from(u16::from_le_bytes([
                    plaintext[meta_offset],
                    plaintext[meta_offset + 1],
                ]));
                let start = meta_offset + 2;
                if meta_len <= 2048
                    && let Some(slice) = plaintext.get(start..start.saturating_add(meta_len))
                    && let Ok(meta) = serde_json::from_slice::<Value>(slice)
                {
                    return classify_json_priority(&meta);
                }
            }
            PriorityClass::P1Interactive
        }
        _ => PriorityClass::P1Interactive,
    }
}

/// Strict three-tier FIFO priority queue (`P0Control` > `P1Interactive` > `P2Bulk`).
#[derive(Debug, Clone)]
pub struct PriorityQueue<T> {
    p0: VecDeque<T>,
    p1: VecDeque<T>,
    p2: VecDeque<T>,
}

impl<T> Default for PriorityQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PriorityQueue<T> {
    /// Creates an empty three-tier priority queue.
    #[must_use]
    pub fn new() -> Self {
        Self {
            p0: VecDeque::new(),
            p1: VecDeque::new(),
            p2: VecDeque::new(),
        }
    }

    /// Enqueues `item` at the tail of `priority`.
    pub fn push(&mut self, priority: PriorityClass, item: T) {
        match priority {
            PriorityClass::P0Control => self.p0.push_back(item),
            PriorityClass::P1Interactive => self.p1.push_back(item),
            PriorityClass::P2Bulk => self.p2.push_back(item),
        }
    }

    /// Re-queues `item` at the head of `priority` when a non-blocking send encounters backpressure.
    pub fn push_front(&mut self, priority: PriorityClass, item: T) {
        match priority {
            PriorityClass::P0Control => self.p0.push_front(item),
            PriorityClass::P1Interactive => self.p1.push_front(item),
            PriorityClass::P2Bulk => self.p2.push_front(item),
        }
    }

    /// Enqueues a real-time control item (`P0Control`).
    pub fn push_p0(&mut self, item: T) {
        self.p0.push_back(item);
    }

    /// Enqueues an interactive RPC/event item (`P1Interactive`).
    pub fn push_p1(&mut self, item: T) {
        self.p1.push_back(item);
    }

    /// Enqueues a bulk chunk/transfer item (`P2Bulk`).
    pub fn push_p2(&mut self, item: T) {
        self.p2.push_back(item);
    }

    /// Pops the highest-priority queued item (`P0Control`, then `P1Interactive`, then `P2Bulk`).
    pub fn pop(&mut self) -> Option<T> {
        self.pop_with_priority().map(|(_, item)| item)
    }

    /// Alias for [`Self::pop`] returning the next highest-priority item.
    pub fn pop_next(&mut self) -> Option<T> {
        self.pop()
    }

    /// Pops the highest-priority item together with its [`PriorityClass`].
    pub fn pop_with_priority(&mut self) -> Option<(PriorityClass, T)> {
        if let Some(item) = self.p0.pop_front() {
            return Some((PriorityClass::P0Control, item));
        }
        if let Some(item) = self.p1.pop_front() {
            return Some((PriorityClass::P1Interactive, item));
        }
        self.p2
            .pop_front()
            .map(|item| (PriorityClass::P2Bulk, item))
    }

    /// Peeks at the next item that [`Self::pop`] would return without removing it.
    #[must_use]
    pub fn peek(&self) -> Option<(PriorityClass, &T)> {
        if let Some(item) = self.p0.front() {
            return Some((PriorityClass::P0Control, item));
        }
        if let Some(item) = self.p1.front() {
            return Some((PriorityClass::P1Interactive, item));
        }
        self.p2.front().map(|item| (PriorityClass::P2Bulk, item))
    }

    /// Returns the total number of queued items across all three priority tiers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.p0.len() + self.p1.len() + self.p2.len()
    }

    /// Returns the number of queued non-control (`P1Interactive` + `P2Bulk`) items.
    #[must_use]
    pub fn non_control_len(&self) -> usize {
        self.p1.len() + self.p2.len()
    }

    /// Returns the number of queued items in `priority`.
    #[must_use]
    pub fn len_for(&self, priority: PriorityClass) -> usize {
        match priority {
            PriorityClass::P0Control => self.p0.len(),
            PriorityClass::P1Interactive => self.p1.len(),
            PriorityClass::P2Bulk => self.p2.len(),
        }
    }

    /// Returns `true` when all three tiers are empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.p0.is_empty() && self.p1.is_empty() && self.p2.is_empty()
    }

    /// Retains only items satisfying `predicate(priority, &item)`.
    pub fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(PriorityClass, &T) -> bool,
    {
        self.p0
            .retain(|item| predicate(PriorityClass::P0Control, item));
        self.p1
            .retain(|item| predicate(PriorityClass::P1Interactive, item));
        self.p2
            .retain(|item| predicate(PriorityClass::P2Bulk, item));
    }

    /// Drops all queued items across every priority tier.
    pub fn clear(&mut self) {
        self.p0.clear();
        self.p1.clear();
        self.p2.clear();
    }
}

/// Encrypted wire frame emitted by [`OutboundScheduler`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireFrame {
    /// Relay/direct text envelope (`{"kind": "frame", "conn": ..., "data": ...}`).
    Text(Value),
    /// Relay/direct binary frame (`[conn_16B || seq_8B_le || ciphertext]`).
    Binary(Vec<u8>),
}

#[derive(Debug)]
enum SinglePlaintext {
    Text(Vec<u8>),
    Binary(Vec<u8>),
}

trait FrameChannel {
    fn seal_single(&mut self, conn: &str, single: SinglePlaintext) -> Result<WireFrame>;
    fn next_text(&mut self, conn: &str, stream: &mut OutboundStream) -> Result<Option<Value>>;
    fn next_binary(&mut self, conn: &str, stream: &mut OutboundStream) -> Result<Option<Vec<u8>>>;
}

impl FrameChannel for HostChannel {
    fn seal_single(&mut self, conn: &str, single: SinglePlaintext) -> Result<WireFrame> {
        match single {
            SinglePlaintext::Text(bytes) => Ok(WireFrame::Text(self.encrypt_frame(conn, &bytes)?)),
            SinglePlaintext::Binary(bytes) => {
                Ok(WireFrame::Binary(self.encrypt_binary_frame(conn, &bytes)?))
            }
        }
    }

    fn next_text(&mut self, conn: &str, stream: &mut OutboundStream) -> Result<Option<Value>> {
        stream.next_host_text_frame(self, conn)
    }

    fn next_binary(&mut self, conn: &str, stream: &mut OutboundStream) -> Result<Option<Vec<u8>>> {
        stream.next_host_binary_frame(self, conn)
    }
}

impl FrameChannel for ClientChannel {
    fn seal_single(&mut self, conn: &str, single: SinglePlaintext) -> Result<WireFrame> {
        match single {
            SinglePlaintext::Text(bytes) => {
                Ok(WireFrame::Text(self.seal_frame_value(conn, &bytes)?))
            }
            SinglePlaintext::Binary(bytes) => {
                Ok(WireFrame::Binary(self.seal_binary_frame(conn, &bytes)?))
            }
        }
    }

    fn next_text(&mut self, conn: &str, stream: &mut OutboundStream) -> Result<Option<Value>> {
        stream.next_client_text_frame(self, conn)
    }

    fn next_binary(&mut self, conn: &str, stream: &mut OutboundStream) -> Result<Option<Vec<u8>>> {
        stream.next_binary_frame(self, conn)
    }
}

#[derive(Debug)]
enum BulkItem {
    Single(SinglePlaintext),
    TextStream(OutboundStream),
    BinaryStream(OutboundStream),
}

impl BulkItem {
    fn stream_id(&self) -> Option<&str> {
        match self {
            Self::Single(_) => None,
            Self::TextStream(s) | Self::BinaryStream(s) => Some(s.stream()),
        }
    }

    fn has_emitted_chunks(&self) -> bool {
        match self {
            Self::Single(_) => false,
            Self::TextStream(s) | Self::BinaryStream(s) => {
                s.emitted_chunks() > 0 && !s.is_finished()
            }
        }
    }
}

/// Lazy-encryption three-tier outbound scheduler that yields after every single `P2Bulk` chunk
/// so `P0Control` and `P1Interactive` frames preempt bulk transfers without breaking AEAD `seq` order.
#[derive(Debug, Default)]
pub struct OutboundScheduler {
    p0: VecDeque<SinglePlaintext>,
    p1: VecDeque<SinglePlaintext>,
    p2: VecDeque<BulkItem>,
}

impl OutboundScheduler {
    /// Creates an empty outbound frame scheduler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when all tiers have no pending frames or in-flight streams.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.p0.is_empty() && self.p1.is_empty() && self.p2.is_empty()
    }

    /// Returns the number of queued single items plus active/queued bulk entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.p0.len() + self.p1.len() + self.p2.len()
    }

    fn enqueue_single(&mut self, priority: PriorityClass, single: SinglePlaintext) {
        match priority {
            PriorityClass::P0Control => self.p0.push_back(single),
            PriorityClass::P1Interactive => self.p1.push_back(single),
            PriorityClass::P2Bulk => self.p2.push_back(BulkItem::Single(single)),
        }
    }

    /// Encodes a JSON message according to `caps` (`BINARY_JSON_TAG` when `caps.binary`, text otherwise)
    /// and schedules it at `priority`, automatically demoting multi-chunk (`> CHUNK_BYTES`) payloads to
    /// `P2Bulk` chunked streams so they yield after each chunk.
    ///
    /// Returns `Ok(Some(stream_id))` when staged as a multi-chunk `P2Bulk` stream, or `Ok(None)` for unchunked items.
    ///
    /// # Errors
    /// Returns an error if `message` is not a JSON object, exceeds [`STREAM_BYTES`], or CSPRNG fails.
    pub fn push_json(
        &mut self,
        priority: PriorityClass,
        message: &Value,
        caps: TransportCaps,
    ) -> Result<Option<String>> {
        if caps.binary {
            let plaintext = encode_binary_json(message, caps)?;
            self.push_binary_payload(priority, plaintext)
        } else {
            let bytes = encode_text_json(message, caps)?;
            if bytes.len() <= CHUNK_BYTES {
                self.enqueue_single(priority, SinglePlaintext::Text(bytes));
                return Ok(None);
            }
            let stream_id = random_hex(16)?;
            let stream = OutboundStream::new(stream_id.clone(), bytes)?;
            self.p2.push_back(BulkItem::TextStream(stream));
            Ok(Some(stream_id))
        }
    }

    /// Auto-classifies `message` via [`classify_json_priority`] and schedules it.
    ///
    /// # Errors
    /// Returns an error if encoding fails or `message` exceeds [`STREAM_BYTES`].
    pub fn push_auto_json(
        &mut self,
        message: &Value,
        caps: TransportCaps,
    ) -> Result<(PriorityClass, Option<String>)> {
        let classified = classify_json_priority(message);
        let stream_id = self.push_json(classified, message, caps)?;
        let effective = if stream_id.is_some() {
            PriorityClass::P2Bulk
        } else {
            classified
        };
        Ok((effective, stream_id))
    }

    /// Schedules an already-encoded binary record (`BINARY_RPC_TAG`, `BINARY_JSON_TAG`, or `BINARY_RPC_REQ_TAG`),
    /// staging payloads `> CHUNK_BYTES` as chunk-yielding `P2Bulk` streams.
    ///
    /// # Errors
    /// Returns an error if `plaintext` exceeds [`STREAM_BYTES`] or CSPRNG fails.
    pub fn push_binary_payload(
        &mut self,
        priority: PriorityClass,
        plaintext: Vec<u8>,
    ) -> Result<Option<String>> {
        ensure!(plaintext.len() <= STREAM_BYTES, "业务消息超过 56 MiB");
        if plaintext.len() <= CHUNK_BYTES {
            self.enqueue_single(priority, SinglePlaintext::Binary(plaintext));
            return Ok(None);
        }
        let stream_id = random_hex(16)?;
        let stream = OutboundStream::new(stream_id.clone(), plaintext)?;
        self.p2.push_back(BulkItem::BinaryStream(stream));
        Ok(Some(stream_id))
    }

    /// Stages an explicit [`OutboundStream`] in `P2Bulk`.
    pub fn push_text_stream(&mut self, stream: OutboundStream) {
        self.p2.push_back(BulkItem::TextStream(stream));
    }

    /// Stages an explicit binary [`OutboundStream`] in `P2Bulk`.
    pub fn push_binary_stream(&mut self, stream: OutboundStream) {
        self.p2.push_back(BulkItem::BinaryStream(stream));
    }

    /// Cancels a queued or partially emitted `P2Bulk` stream by `stream` ID.
    ///
    /// If at least one chunk was already emitted on the wire, automatically enqueues a `P0Control`
    /// `abort` frame matching the stream's wire mode so the peer [`ChunkReceiver`] resets immediately.
    ///
    /// # Errors
    /// Returns an error if `stream` is not 16-byte lowercase hex.
    pub fn abort_stream(&mut self, stream: &str) -> Result<bool> {
        let stream_bytes = decode_lower_hex::<16>(stream)?;
        let mut removed = false;
        let mut abort_single = None;
        self.p2.retain(|item| {
            if item.stream_id() != Some(stream) {
                return true;
            }
            removed = true;
            if item.has_emitted_chunks() {
                abort_single = Some(match item {
                    BulkItem::BinaryStream(_) => {
                        let mut p = Vec::with_capacity(BINARY_ABORT_BYTES);
                        p.push(BINARY_ABORT_TAG);
                        p.extend_from_slice(&stream_bytes);
                        SinglePlaintext::Binary(p)
                    }
                    BulkItem::TextStream(_) => SinglePlaintext::Text(
                        serde_json::to_vec(&json!({ "kind": "abort", "stream": stream }))
                            .expect("static abort JSON"),
                    ),
                    BulkItem::Single(_) => unreachable!(),
                });
            }
            false
        });
        if let Some(abort_frame) = abort_single {
            self.p0.push_back(abort_frame);
        }
        Ok(removed)
    }

    fn next_frame<C: FrameChannel>(
        &mut self,
        channel: &mut C,
        conn: &str,
    ) -> Result<Option<(PriorityClass, WireFrame)>> {
        if let Some(item) = self.p0.pop_front() {
            return Ok(Some((
                PriorityClass::P0Control,
                channel.seal_single(conn, item)?,
            )));
        }
        if let Some(item) = self.p1.pop_front() {
            return Ok(Some((
                PriorityClass::P1Interactive,
                channel.seal_single(conn, item)?,
            )));
        }
        while let Some(front) = self.p2.front_mut() {
            match front {
                BulkItem::Single(_) => {
                    let Some(BulkItem::Single(single)) = self.p2.pop_front() else {
                        unreachable!();
                    };
                    return Ok(Some((
                        PriorityClass::P2Bulk,
                        channel.seal_single(conn, single)?,
                    )));
                }
                BulkItem::TextStream(stream) => {
                    if let Some(frame) = channel.next_text(conn, stream)? {
                        if stream.is_finished() {
                            self.p2.pop_front();
                        }
                        return Ok(Some((PriorityClass::P2Bulk, WireFrame::Text(frame))));
                    }
                    self.p2.pop_front();
                }
                BulkItem::BinaryStream(stream) => {
                    if let Some(frame) = channel.next_binary(conn, stream)? {
                        if stream.is_finished() {
                            self.p2.pop_front();
                        }
                        return Ok(Some((PriorityClass::P2Bulk, WireFrame::Binary(frame))));
                    }
                    self.p2.pop_front();
                }
            }
        }
        Ok(None)
    }

    /// Encrypts and pops the next highest-priority frame for a [`HostChannel`], yielding after
    /// a single chunk when draining `P2Bulk`.
    ///
    /// # Errors
    /// Returns an error if encryption fails or a frame exceeds [`crate::FRAME_BYTES`].
    pub fn next_host_frame(
        &mut self,
        channel: &mut HostChannel,
        conn: &str,
    ) -> Result<Option<(PriorityClass, WireFrame)>> {
        self.next_frame(channel, conn)
    }

    /// Encrypts and pops the next highest-priority frame for a [`ClientChannel`], yielding after
    /// a single chunk when draining `P2Bulk`.
    ///
    /// # Errors
    /// Returns an error if encryption fails or a frame exceeds [`crate::FRAME_BYTES`].
    pub fn next_client_frame(
        &mut self,
        channel: &mut ClientChannel,
        conn: &str,
    ) -> Result<Option<(PriorityClass, WireFrame)>> {
        self.next_frame(channel, conn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientHandshake, HostOpening, SigningKey, StaticSecret, vector};

    fn established_pair() -> Result<(HostChannel, ClientChannel)> {
        let host_key = SigningKey::from_bytes(&decode_lower_hex::<32>(vector::HOST_SEED)?);
        let client = ClientHandshake::start_with_entropy(
            vector::DEVICE_ID,
            vector::CLIENT_SEED,
            vector::PC,
            vector::CONN,
            vector::INVITE,
            None,
            [4u8; 32],
            vector::SALT,
        )?;
        let (opening, ack) = HostOpening::start(
            &host_key,
            vector::PC,
            vector::CONN,
            client.hello(),
            StaticSecret::from(decode_lower_hex::<32>(vector::HOST_X25519_PRIVATE)?),
        )?;
        let est = client.accept_ack(&ack)?;
        let host = opening.open(est.open())?;
        Ok((host, est.into_channel()))
    }

    #[test]
    fn terminal_frames_and_routes_classify_as_p1_interactive_without_preempting_p0() -> Result<()> {
        let term_output = json!({
            "kind": "terminal",
            "event": {
                "kind": "output",
                "root": "/repo/app",
                "generation": 1,
                "startOffset": 0,
                "cursor": 5,
                "data": "hello",
            }
        });
        assert_eq!(
            classify_json_priority(&term_output),
            PriorityClass::P1Interactive
        );
        assert_eq!(
            classify_json_priority(&json!({
                "kind": "terminal",
                "action": "stop",
                "event": {"kind": "closed", "root": "/repo/app", "generation": 1},
            })),
            PriorityClass::P1Interactive
        );

        for route in [
            "/terminal/attach",
            "/terminal/detach",
            "/terminal/input",
            "/terminal/resize",
            "/terminal/restart",
            "/terminal/close",
        ] {
            let rpc = json!({
                "id": "term-1",
                "route": route,
                "body": {"root": "/repo/app", "action": "stop"},
            });
            assert_eq!(
                classify_json_priority(&rpc),
                PriorityClass::P1Interactive,
                "route {route} must be P1Interactive"
            );
            let bin = encode_binary_json(&rpc, TransportCaps::all())?;
            assert_eq!(
                classify_binary_priority(&bin),
                PriorityClass::P1Interactive,
                "binary route {route} must be P1Interactive"
            );
        }

        let term_bin = encode_binary_json(&term_output, TransportCaps::all())?;
        assert_eq!(
            classify_binary_priority(&term_bin),
            PriorityClass::P1Interactive
        );

        for p0 in [
            json!({"kind": "ping", "ts": 1}),
            json!({"kind": "pong", "ts": 1}),
            json!({"kind": "abort", "stream": vector::CONN}),
            json!({"kind": "presence", "active": true}),
            json!({"kind": "path_switch", "generation": 1}),
            json!({"kind": "notice_ack", "id": "n1", "handled": true}),
        ] {
            assert_eq!(classify_json_priority(&p0), PriorityClass::P0Control);
        }
        assert_eq!(
            classify_json_priority(&json!({
                "kind": "chunk",
                "stream": vector::CONN,
                "index": 0,
                "total": 2,
                "data": "AA==",
            })),
            PriorityClass::P2Bulk
        );

        // Verify OutboundScheduler ordering: P0Control > terminal (P1Interactive) > P2Bulk chunks.
        let (mut host, mut client) = established_pair()?;
        let caps = TransportCaps {
            binary: true,
            deflate: false,
            notice: true,
        };
        let mut host_sched = OutboundScheduler::new();
        let bulk_payload = vec![b'B'; CHUNK_BYTES + 1024];
        let bulk_stream = host_sched.push_binary_payload(PriorityClass::P2Bulk, bulk_payload)?;
        assert!(bulk_stream.is_some());

        // Emit first bulk chunk, then enqueue terminal + heartbeat frames.
        let (prio0, frame0) = host_sched
            .next_host_frame(&mut host, vector::CONN)?
            .expect("first bulk chunk");
        assert_eq!(prio0, PriorityClass::P2Bulk);
        let WireFrame::Binary(bytes0) = frame0 else {
            panic!("expected binary frame");
        };
        assert_eq!(
            client.open_binary_frame(vector::CONN, &bytes0)?[0],
            BINARY_CHUNK_TAG
        );

        let (term_prio, term_stream) = host_sched.push_auto_json(&term_output, caps)?;
        assert_eq!(term_prio, PriorityClass::P1Interactive);
        assert!(term_stream.is_none());

        let ping_msg = json!({"kind": "ping", "ts": 77});
        let (ping_prio, ping_stream) = host_sched.push_auto_json(&ping_msg, caps)?;
        assert_eq!(ping_prio, PriorityClass::P0Control);
        assert!(ping_stream.is_none());

        let (prio1, frame1) = host_sched
            .next_host_frame(&mut host, vector::CONN)?
            .expect("p0 frame");
        assert_eq!(prio1, PriorityClass::P0Control);
        let WireFrame::Binary(bytes1) = frame1 else {
            panic!("expected binary frame");
        };
        assert_eq!(
            client.open_binary_payload(vector::CONN, &bytes1, caps)?,
            BinaryPayload::Json(ping_msg)
        );

        let (prio2, frame2) = host_sched
            .next_host_frame(&mut host, vector::CONN)?
            .expect("p1 terminal frame");
        assert_eq!(prio2, PriorityClass::P1Interactive);
        let WireFrame::Binary(bytes2) = frame2 else {
            panic!("expected binary frame");
        };
        assert_eq!(
            client.open_binary_payload(vector::CONN, &bytes2, caps)?,
            BinaryPayload::Json(term_output)
        );

        let (prio3, _) = host_sched
            .next_host_frame(&mut host, vector::CONN)?
            .expect("remaining bulk chunk");
        assert_eq!(prio3, PriorityClass::P2Bulk);

        // Client side: /terminal/input preempts P2Bulk without preempting P0Control.
        let mut client_sched = OutboundScheduler::new();
        assert!(
            client_sched
                .push_binary_payload(PriorityClass::P2Bulk, vec![b'C'; CHUNK_BYTES + 256])?
                .is_some()
        );
        let (c_prio0, _) = client_sched
            .next_client_frame(&mut client, vector::CONN)?
            .expect("client bulk chunk 0");
        assert_eq!(c_prio0, PriorityClass::P2Bulk);

        let input_rpc = json!({
            "id": "in-1",
            "route": "/terminal/input",
            "body": {"root": "/repo/app", "clientId": "c1", "data": "ls\r"},
        });
        let (in_prio, in_stream) = client_sched.push_auto_json(&input_rpc, caps)?;
        assert_eq!(in_prio, PriorityClass::P1Interactive);
        assert!(in_stream.is_none());

        let presence_msg = json!({"kind": "presence", "active": true});
        let (pres_prio, _) = client_sched.push_auto_json(&presence_msg, caps)?;
        assert_eq!(pres_prio, PriorityClass::P0Control);

        let (c_prio1, _) = client_sched
            .next_client_frame(&mut client, vector::CONN)?
            .expect("client p0 presence");
        assert_eq!(c_prio1, PriorityClass::P0Control);

        let (c_prio2, _) = client_sched
            .next_client_frame(&mut client, vector::CONN)?
            .expect("client p1 terminal input");
        assert_eq!(c_prio2, PriorityClass::P1Interactive);

        let (c_prio3, _) = client_sched
            .next_client_frame(&mut client, vector::CONN)?
            .expect("client remaining bulk chunk");
        assert_eq!(c_prio3, PriorityClass::P2Bulk);

        Ok(())
    }
}
