use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use avaloon_protocol::{
    BINARY_ABORT_TAG, BINARY_CHUNK_TAG, BINARY_JSON_TAG, BINARY_RPC_REQ_TAG, BINARY_RPC_TAG,
    BinaryPayload, ClientChannel, HostChannel, STREAM_BYTES, TransportCaps, base64_encode,
    decode_text_json, decode_text_json_frame, encode_binary_rpc_response,
};

pub(super) use avaloon_protocol::{
    CHUNK_BYTES, ChunkReceiver as Receiver, FRAME_BYTES as FRAME, OutboundStream,
    encode_binary_json, encode_binary_rpc_request, encode_text_json,
    encrypt_host_binary_json_frames as binary_json_frames,
    encrypt_host_binary_rpc_frames as binary_rpc_frames, encrypt_host_text_frames as text_frames,
    random_hex,
};
pub(crate) use avaloon_protocol::{
    PriorityClass, PriorityQueue, classify_json_priority, decode_binary_payload,
};

/// Payloads strictly larger than 64 KiB are offloaded to `tokio::task::spawn_blocking`.
/// Frames at or below this threshold (heartbeats, terminal keystrokes, normal events) stay inline.
pub(crate) const LARGE_FRAME_OFFLOAD_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WireMode {
    Text,
    Binary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HostTextFormat {
    Value,
    Serialized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextDecodeScope {
    Host,
    HostBidir,
    Client,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssembledDecodePolicy {
    Inline,
    DeferLarge,
}

#[must_use]
pub(crate) const fn should_offload_bytes(len: usize) -> bool {
    len > LARGE_FRAME_OFFLOAD_BYTES
}

#[must_use]
pub(crate) fn is_large_json(value: &Value) -> bool {
    estimate_json_bytes_exceeds(value, LARGE_FRAME_OFFLOAD_BYTES)
}

fn decimal_digits_u64(mut n: u64) -> usize {
    let mut digits = 1;
    while n >= 10 {
        n /= 10;
        digits += 1;
    }
    digits
}

fn estimate_json_step<'a>(
    cur: &'a Value,
    limit: usize,
    total: &mut usize,
    depth: usize,
    overflow: &mut Vec<&'a Value>,
) -> bool {
    const INLINE_MAX_DEPTH: usize = 16;

    match cur {
        Value::Null => *total = total.saturating_add(4),
        Value::Bool(true) => *total = total.saturating_add(4),
        Value::Bool(false) => *total = total.saturating_add(5),
        Value::Number(n) => {
            let digits = if let Some(u) = n.as_u64() {
                decimal_digits_u64(u)
            } else if let Some(i) = n.as_i64() {
                1 + decimal_digits_u64(i.unsigned_abs())
            } else {
                4
            };
            *total = total.saturating_add(digits);
        }
        Value::String(s) => {
            *total = total.saturating_add(s.len()).saturating_add(2);
        }
        Value::Array(arr) => {
            if !arr.is_empty()
                && total.saturating_add(arr.len().saturating_mul(2).saturating_add(1)) > limit
            {
                return true;
            }
            *total = total
                .saturating_add(2)
                .saturating_add(arr.len().saturating_sub(1));
            if *total > limit {
                return true;
            }
            if depth < INLINE_MAX_DEPTH {
                for item in arr {
                    if estimate_json_step(item, limit, total, depth + 1, overflow) {
                        return true;
                    }
                }
            } else {
                overflow.extend(arr.iter());
            }
            return false;
        }
        Value::Object(map) => {
            if !map.is_empty()
                && total.saturating_add(map.len().saturating_mul(5).saturating_add(1)) > limit
            {
                return true;
            }
            *total = total
                .saturating_add(2)
                .saturating_add(map.len().saturating_sub(1));
            if *total > limit {
                return true;
            }
            for (k, v) in map {
                *total = total.saturating_add(k.len()).saturating_add(3);
                if *total > limit {
                    return true;
                }
                if depth < INLINE_MAX_DEPTH {
                    if estimate_json_step(v, limit, total, depth + 1, overflow) {
                        return true;
                    }
                } else {
                    overflow.push(v);
                }
            }
            return false;
        }
    }
    *total > limit
}

/// Fast lower-bound check for whether `serde_json::to_vec(value).len() > limit` without serializing.
#[must_use]
pub(crate) fn estimate_json_bytes_exceeds(value: &Value, limit: usize) -> bool {
    let mut total = 0usize;
    let mut overflow = Vec::new();
    if estimate_json_step(value, limit, &mut total, 0, &mut overflow) {
        return true;
    }
    while let Some(cur) = overflow.pop() {
        if estimate_json_step(cur, limit, &mut total, 16, &mut overflow) {
            return true;
        }
    }
    false
}

pub(crate) struct SinglePlaintext {
    pub(crate) mode: WireMode,
    pub(crate) bytes: Vec<u8>,
}

impl SinglePlaintext {
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.bytes.len()
    }

    #[must_use]
    pub(crate) fn is_large(&self) -> bool {
        should_offload_bytes(self.len())
    }
}

pub(crate) struct TrackedOutboundStream {
    stream: OutboundStream,
    remaining_bytes: usize,
    mode: WireMode,
}

impl TrackedOutboundStream {
    pub(crate) fn new(bytes: Vec<u8>, mode: WireMode) -> Result<Self> {
        let remaining_bytes = bytes.len();
        let stream = OutboundStream::new(random_hex(16)?, bytes)?;
        Ok(Self {
            stream,
            remaining_bytes,
            mode,
        })
    }

    #[must_use]
    pub(crate) fn next_chunk_is_large(&self) -> bool {
        should_offload_bytes(self.remaining_bytes.min(CHUNK_BYTES))
    }

    #[must_use]
    pub(crate) fn is_finished(&self) -> bool {
        self.stream.is_finished()
    }

    pub(super) fn next_host_frame(
        &mut self,
        ch: &mut HostChannel,
        conn: &str,
        text_format: HostTextFormat,
    ) -> Result<Option<super::room::Outbound>> {
        let consumed = self.remaining_bytes.min(CHUNK_BYTES);
        match self.mode {
            WireMode::Binary => {
                let Some(frame) = self.stream.next_host_binary_frame(ch, conn)? else {
                    return Ok(None);
                };
                self.remaining_bytes = self.remaining_bytes.saturating_sub(consumed);
                Ok(Some(super::room::Outbound::Binary(frame)))
            }
            WireMode::Text => {
                let Some(chunk) = self.stream.next_chunk() else {
                    return Ok(None);
                };
                self.remaining_bytes = self.remaining_bytes.saturating_sub(consumed);
                let chunk_bytes = serde_json::to_vec(&chunk)?;
                let value = ch.encrypt_frame(conn, &chunk_bytes)?;
                match text_format {
                    HostTextFormat::Serialized => Ok(Some(super::room::Outbound::SerializedText {
                        conn: conn.to_owned(),
                        wire: value.to_string(),
                    })),
                    HostTextFormat::Value => Ok(Some(super::room::Outbound::Text(value))),
                }
            }
        }
    }

    pub(crate) fn next_client_frame(
        &mut self,
        ch: &mut ClientChannel,
        conn: &str,
    ) -> Result<Option<Message>> {
        let consumed = self.remaining_bytes.min(CHUNK_BYTES);
        let msg = match self.mode {
            WireMode::Binary => self
                .stream
                .next_binary_frame(ch, conn)?
                .map(|b| Message::Binary(b.into())),
            WireMode::Text => self
                .stream
                .next_encrypted_frame(ch, conn)?
                .map(|t| Message::Text(t.into())),
        };
        if msg.is_some() {
            self.remaining_bytes = self.remaining_bytes.saturating_sub(consumed);
        }
        Ok(msg)
    }
}

pub(crate) enum EncodedOutbound {
    Single(SinglePlaintext),
    Stream(TrackedOutboundStream),
}

pub(crate) fn stage_plaintext_outbound(bytes: Vec<u8>, mode: WireMode) -> Result<EncodedOutbound> {
    ensure!(bytes.len() <= STREAM_BYTES, "业务消息超过 56 MiB");
    if bytes.len() <= CHUNK_BYTES {
        Ok(EncodedOutbound::Single(SinglePlaintext { mode, bytes }))
    } else {
        Ok(EncodedOutbound::Stream(TrackedOutboundStream::new(
            bytes, mode,
        )?))
    }
}

pub(crate) fn encode_json_outbound(value: &Value, caps: TransportCaps) -> Result<EncodedOutbound> {
    if caps.binary {
        let plain = encode_binary_json(value, caps)?;
        stage_plaintext_outbound(plain, WireMode::Binary)
    } else {
        let plain = encode_text_json(value, caps)?;
        stage_plaintext_outbound(plain, WireMode::Text)
    }
}

pub(crate) fn encode_host_reply_outbound(
    id: Value,
    result: Result<crate::remote_storage::Response>,
    caps: TransportCaps,
) -> Result<EncodedOutbound> {
    let encoded = match result {
        Ok(crate::remote_storage::Response::Binary(bytes)) => {
            if caps.binary
                && let Some(id_str) = id.as_str()
            {
                encode_binary_rpc_response(id_str, &bytes)
                    .and_then(|plain| stage_plaintext_outbound(plain, WireMode::Binary))
            } else {
                let reply = json!({"id": id, "result": base64_encode(&bytes)});
                encode_json_outbound(&reply, caps)
            }
        }
        Ok(crate::remote_storage::Response::Json(value)) => {
            let reply = json!({"id": id, "result": value});
            encode_json_outbound(&reply, caps)
        }
        Err(e) => {
            let reply = json!({"id": id, "error": e.to_string()});
            encode_json_outbound(&reply, caps)
        }
    };
    match encoded {
        Ok(out) => Ok(out),
        Err(e) => {
            let err = json!({"id": id, "error": e.to_string()});
            encode_json_outbound(&err, caps)
        }
    }
}

pub(crate) fn encode_client_binary_upload_outbound(
    id: &str,
    route: &str,
    meta: &Value,
    bytes: &[u8],
    caps: TransportCaps,
) -> Result<EncodedOutbound> {
    if caps.binary {
        let mut meta_obj = meta.clone();
        meta_obj["route"] = json!(route);
        let plain = encode_binary_rpc_request(id, &meta_obj, bytes)?;
        stage_plaintext_outbound(plain, WireMode::Binary)
    } else {
        let mut body = meta.clone();
        body["data"] = json!(base64_encode(bytes));
        let rpc = json!({
            "kind": "rpc",
            "id": id,
            "route": route,
            "body": body,
        });
        encode_json_outbound(&rpc, caps)
    }
}

pub(super) fn encrypt_host_single(
    ch: &mut HostChannel,
    conn: &str,
    single: &SinglePlaintext,
    text_format: HostTextFormat,
) -> Result<super::room::Outbound> {
    match single.mode {
        WireMode::Binary => Ok(super::room::Outbound::Binary(
            ch.encrypt_binary_frame(conn, &single.bytes)?,
        )),
        WireMode::Text => {
            let value = ch.encrypt_frame(conn, &single.bytes)?;
            match text_format {
                HostTextFormat::Serialized => Ok(super::room::Outbound::SerializedText {
                    conn: conn.to_owned(),
                    wire: value.to_string(),
                }),
                HostTextFormat::Value => Ok(super::room::Outbound::Text(value)),
            }
        }
    }
}

pub(crate) fn seal_client_single(
    ch: &mut ClientChannel,
    conn: &str,
    single: &SinglePlaintext,
) -> Result<Message> {
    match single.mode {
        WireMode::Binary => Ok(Message::Binary(
            ch.seal_binary_frame(conn, &single.bytes)?.into(),
        )),
        WireMode::Text => Ok(Message::Text(
            ch.seal_frame_bytes(conn, &single.bytes)?.into(),
        )),
    }
}

pub(crate) enum BinaryInboundStage1 {
    None,
    Decoded(BinaryPayload),
    NeedsDecode(Vec<u8>),
}

pub(crate) fn receive_binary_stage1(
    chunks: &mut Receiver,
    plaintext: &[u8],
    caps: TransportCaps,
    now: Instant,
    policy: AssembledDecodePolicy,
) -> Result<BinaryInboundStage1> {
    chunks.expire(now);
    match plaintext.first().copied() {
        Some(BINARY_CHUNK_TAG | BINARY_ABORT_TAG) => {
            let Some(assembled) = chunks.receive_binary_control(plaintext, now)? else {
                return Ok(BinaryInboundStage1::None);
            };
            if policy == AssembledDecodePolicy::DeferLarge && should_offload_bytes(assembled.len())
            {
                Ok(BinaryInboundStage1::NeedsDecode(assembled))
            } else {
                Ok(BinaryInboundStage1::Decoded(decode_binary_payload(
                    &assembled, caps,
                )?))
            }
        }
        Some(BINARY_RPC_TAG | BINARY_JSON_TAG | BINARY_RPC_REQ_TAG) => Ok(
            BinaryInboundStage1::Decoded(decode_binary_payload(plaintext, caps)?),
        ),
        _ => bail!("未知的业务消息"),
    }
}

pub(crate) enum TextInboundStage1 {
    None,
    Decoded(Value),
    NeedsDecode(Vec<u8>),
}

pub(crate) fn receive_text_stage1(
    chunks: &mut Receiver,
    bytes: &[u8],
    caps: TransportCaps,
    now: Instant,
    scope: TextDecodeScope,
    policy: AssembledDecodePolicy,
) -> Result<TextInboundStage1> {
    chunks.expire(now);
    let value = decode_text_json_frame(bytes, caps)?;
    match value.get("kind").and_then(Value::as_str) {
        Some("chunk" | "abort") => {
            let Some(assembled) = chunks.receive_control(&value, now)? else {
                return Ok(TextInboundStage1::None);
            };
            if policy == AssembledDecodePolicy::DeferLarge && should_offload_bytes(assembled.len())
            {
                Ok(TextInboundStage1::NeedsDecode(assembled))
            } else {
                Ok(TextInboundStage1::Decoded(decode_assembled_text(
                    &assembled, caps, scope,
                )?))
            }
        }
        _ => Ok(TextInboundStage1::Decoded(value)),
    }
}

pub(crate) fn decode_assembled_text(
    assembled: &[u8],
    caps: TransportCaps,
    scope: TextDecodeScope,
) -> Result<Value> {
    let decoded = decode_text_json(assembled, caps)?;
    if scope == TextDecodeScope::Host {
        ensure!(
            decoded.get("kind").is_none() || decoded["kind"] == "rpc",
            "分片内需要业务请求"
        );
    }
    Ok(decoded)
}
