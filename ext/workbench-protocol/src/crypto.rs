//! End-to-end encrypted handshake and directional record cipher (`workbench/1`).

use crate::{
    AuthMode, BINARY_FLAG_DEFLATE, BINARY_JSON_TAG, BINARY_RPC_REQ_TAG, BINARY_RPC_TAG,
    CHUNK_BYTES, FRAME_BYTES, HKDF_INFO_C2H, HKDF_INFO_H2C, HKDF_INFO_SAS, MAX_DIRECT_ENDPOINTS,
    PeerCaps, STREAM_BYTES, TransportCaps, auth::parse_combined_caps, base64_decode_canonical,
    base64_encode, chunks::binary_abort_payload, compress_raw_deflate, decode_lower_hex,
    decode_text_json_frame, decompress_raw_deflate, encode_text_json, json_str_field, random_bytes,
    random_hex, record_digest, valid_id, validate_direct_ws_url, validate_relay_url,
    verification_code,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

/// Binary frame wire overhead: 16B conn + 8B seq + 16B Poly1305 tag.
const BINARY_WIRE_OVERHEAD: usize = 16 + 8 + 16;

/// Decoded application payload from a single or reassembled binary frame.
#[derive(Debug, Clone, PartialEq)]
pub enum BinaryPayload {
    /// Binary JSON object (`BINARY_JSON_TAG = 2`), decompressed when flagged.
    Json(Value),
    /// Binary RPC response (`BINARY_RPC_TAG = 1`).
    RpcResponse { id: String, payload: Vec<u8> },
    /// Binary RPC request (`BINARY_RPC_REQ_TAG = 5`).
    RpcRequest {
        id: String,
        meta: Value,
        payload: Vec<u8>,
    },
}

/// Encodes a binary RPC response plaintext `[1, id_len, id, payload]`.
///
/// # Errors
/// Returns an error if `id` is invalid or the encoded plaintext exceeds [`STREAM_BYTES`].
pub fn encode_binary_rpc_response(id: &str, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(!id.is_empty() && id.len() <= 128, "无效请求 ID");
    let total = 2usize
        .checked_add(id.len())
        .and_then(|n| n.checked_add(payload.len()))
        .ok_or_else(|| anyhow!("业务消息超过 12 MiB"))?;
    ensure!(total <= STREAM_BYTES, "业务消息超过 12 MiB");
    let mut plaintext = Vec::with_capacity(total);
    plaintext.push(BINARY_RPC_TAG);
    plaintext.push(id.len() as u8);
    plaintext.extend_from_slice(id.as_bytes());
    plaintext.extend_from_slice(payload);
    Ok(plaintext)
}

/// Encodes a binary JSON plaintext `[2, flags, payload]`, applying raw deflate when
/// `caps.deflate` is enabled, `raw.len() >= DEFLATE_THRESHOLD`, and compression shrinks it.
///
/// # Errors
/// Returns an error if `value` is not a JSON object, serialization fails, or the payload exceeds [`STREAM_BYTES`].
pub fn encode_binary_json(value: &Value, caps: TransportCaps) -> Result<Vec<u8>> {
    ensure!(value.is_object(), "业务消息格式或长度无效");
    let raw = serde_json::to_vec(value)?;
    ensure!(raw.len() <= STREAM_BYTES, "业务消息超过 12 MiB");
    let (flags, body) = if caps.deflate
        && let Some(compressed) = compress_raw_deflate(&raw)?
    {
        (BINARY_FLAG_DEFLATE, compressed)
    } else {
        (0, raw)
    };
    let total = 2usize
        .checked_add(body.len())
        .ok_or_else(|| anyhow!("业务消息超过 12 MiB"))?;
    ensure!(total <= STREAM_BYTES, "业务消息超过 12 MiB");
    let mut plaintext = Vec::with_capacity(total);
    plaintext.push(BINARY_JSON_TAG);
    plaintext.push(flags);
    plaintext.extend_from_slice(&body);
    Ok(plaintext)
}

/// Encodes a binary RPC request plaintext `[5, id_len, id, meta_len_u16_le, meta_json, raw_payload]`.
///
/// # Errors
/// Returns an error if `id` is invalid, `meta` is not a JSON object or exceeds `u16::MAX` bytes,
/// or the encoded plaintext exceeds [`STREAM_BYTES`].
pub fn encode_binary_rpc_request(id: &str, meta: &Value, payload: &[u8]) -> Result<Vec<u8>> {
    ensure!(!id.is_empty() && id.len() <= 128, "无效请求 ID");
    ensure!(meta.is_object(), "业务消息格式或长度无效");
    let meta_bytes = serde_json::to_vec(meta)?;
    let meta_len =
        u16::try_from(meta_bytes.len()).map_err(|_| anyhow!("业务消息格式或长度无效"))?;
    let total = 2usize
        .checked_add(id.len())
        .and_then(|n| n.checked_add(2))
        .and_then(|n| n.checked_add(meta_bytes.len()))
        .and_then(|n| n.checked_add(payload.len()))
        .ok_or_else(|| anyhow!("业务消息超过 12 MiB"))?;
    ensure!(total <= STREAM_BYTES, "业务消息超过 12 MiB");
    let mut plaintext = Vec::with_capacity(total);
    plaintext.push(BINARY_RPC_REQ_TAG);
    plaintext.push(id.len() as u8);
    plaintext.extend_from_slice(id.as_bytes());
    plaintext.extend_from_slice(&meta_len.to_le_bytes());
    plaintext.extend_from_slice(&meta_bytes);
    plaintext.extend_from_slice(payload);
    Ok(plaintext)
}

/// Decodes a decrypted single or reassembled binary payload (`BINARY_RPC_TAG`, `BINARY_JSON_TAG`,
/// or `BINARY_RPC_REQ_TAG`).
///
/// # Errors
/// Returns an error if the tag, header, flags, capability, decompression, or JSON format is invalid.
pub fn decode_binary_payload(plaintext: &[u8], caps: TransportCaps) -> Result<BinaryPayload> {
    match plaintext.first().copied() {
        Some(BINARY_RPC_TAG) => {
            ensure!(plaintext.len() >= 2, "未知的业务消息");
            let id_len = usize::from(plaintext[1]);
            ensure!(
                (1..=128).contains(&id_len) && plaintext.len() >= 2 + id_len,
                "无效请求 ID"
            );
            let id = std::str::from_utf8(&plaintext[2..2 + id_len])
                .map_err(|_| anyhow!("无效请求 ID"))?
                .to_owned();
            Ok(BinaryPayload::RpcResponse {
                id,
                payload: plaintext[2 + id_len..].to_vec(),
            })
        }
        Some(BINARY_JSON_TAG) => {
            ensure!(plaintext.len() >= 2, "未知的业务消息");
            let flags = plaintext[1];
            ensure!(flags & !BINARY_FLAG_DEFLATE == 0, "未知的业务消息");
            let body = &plaintext[2..];
            let value: Value = if flags & BINARY_FLAG_DEFLATE != 0 {
                ensure!(caps.deflate, "未知的业务消息");
                let decompressed = decompress_raw_deflate(body)?;
                serde_json::from_slice(&decompressed)?
            } else {
                ensure!(body.len() <= STREAM_BYTES, "业务消息超过 12 MiB");
                serde_json::from_slice(body)?
            };
            ensure!(value.is_object(), "业务消息格式或长度无效");
            Ok(BinaryPayload::Json(value))
        }
        Some(BINARY_RPC_REQ_TAG) => {
            ensure!(plaintext.len() >= 4, "未知的业务消息");
            let id_len = usize::from(plaintext[1]);
            ensure!(
                (1..=128).contains(&id_len) && plaintext.len() >= 4 + id_len,
                "无效请求 ID"
            );
            let id = std::str::from_utf8(&plaintext[2..2 + id_len])
                .map_err(|_| anyhow!("无效请求 ID"))?
                .to_owned();
            let meta_offset = 2 + id_len;
            let meta_len = usize::from(u16::from_le_bytes([
                plaintext[meta_offset],
                plaintext[meta_offset + 1],
            ]));
            let meta_start = meta_offset + 2;
            let meta_end = meta_start
                .checked_add(meta_len)
                .filter(|&end| end <= plaintext.len())
                .ok_or_else(|| anyhow!("业务消息格式或长度无效"))?;
            let meta: Value = serde_json::from_slice(&plaintext[meta_start..meta_end])?;
            ensure!(meta.is_object(), "业务消息格式或长度无效");
            Ok(BinaryPayload::RpcRequest {
                id,
                meta,
                payload: plaintext[meta_end..].to_vec(),
            })
        }
        _ => bail!("未知的业务消息"),
    }
}

fn seal_binary_wire(cipher: &mut RecordCipher, conn: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let conn_bytes = decode_lower_hex::<16>(conn)?;
    ensure!(
        plaintext
            .len()
            .checked_add(BINARY_WIRE_OVERHEAD)
            .is_some_and(|n| n <= FRAME_BYTES),
        "消息超出限制"
    );
    let record = cipher.seal_raw(plaintext)?;
    let mut wire = Vec::with_capacity(16 + record.len());
    wire.extend_from_slice(&conn_bytes);
    wire.extend_from_slice(&record);
    Ok(wire)
}

fn open_binary_wire(cipher: &mut RecordCipher, conn: &str, raw: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        raw.len() <= FRAME_BYTES && raw.len() >= 16 + 24,
        "无效的加密记录"
    );
    let conn_bytes = decode_lower_hex::<16>(conn)?;
    ensure!(raw[..16] == conn_bytes, "连接标识不匹配");
    cipher.open_raw(&raw[16..])
}

/// Directional ChaCha20-Poly1305 record cipher bound to a 32-byte handshake transcript.
pub struct RecordCipher {
    key: ChaCha20Poly1305,
    transcript: [u8; 32],
    seq: u64,
}

impl fmt::Debug for RecordCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordCipher")
            .field("seq", &self.seq)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl Drop for RecordCipher {
    fn drop(&mut self) {
        self.transcript.zeroize();
    }
}

impl RecordCipher {
    /// Creates a record cipher from a 32-byte symmetric key and 32-byte transcript AAD.
    #[must_use]
    pub fn new(key_bytes: [u8; 32], transcript: [u8; 32]) -> Self {
        let key_bytes = Zeroizing::new(key_bytes);
        Self {
            key: ChaCha20Poly1305::new((&*key_bytes).into()),
            transcript,
            seq: 0,
        }
    }

    /// Derives a directional record cipher from an HKDF-SHA256 instance and info label.
    #[must_use]
    pub fn from_hkdf(hk: &Hkdf<Sha256>, label: &[u8], transcript: [u8; 32]) -> Self {
        let mut key_bytes = Zeroizing::new([0u8; 32]);
        hk.expand(label, &mut *key_bytes)
            .expect("32-byte HKDF output");
        Self::new(*key_bytes, transcript)
    }

    /// Returns the next expected record sequence number.
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.seq
    }

    fn current_nonce(&self) -> Result<([u8; 8], [u8; 12], u64)> {
        let next = self.seq.checked_add(1).context("会话序号已用尽")?;
        let seq_bytes = self.seq.to_le_bytes();
        let mut nonce = [0u8; 12];
        nonce[..8].copy_from_slice(&seq_bytes);
        Ok((seq_bytes, nonce, next))
    }

    /// Encrypts `plaintext` with the current sequence number into `[seq_le || ciphertext]`.
    ///
    /// # Errors
    /// Returns an error if the sequence space is exhausted or AEAD encryption fails.
    pub fn seal_raw(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let (seq_bytes, nonce, next) = self.current_nonce()?;
        let sealed = self
            .key
            .encrypt(
                &nonce.into(),
                Payload {
                    msg: plaintext,
                    aad: &self.transcript,
                },
            )
            .map_err(|_| anyhow!("加密失败"))?;
        self.seq = next;
        let mut frame = Vec::with_capacity(8 + sealed.len());
        frame.extend_from_slice(&seq_bytes);
        frame.extend_from_slice(&sealed);
        Ok(frame)
    }

    /// Encrypts `plaintext` with the current sequence number and returns canonical base64.
    ///
    /// # Errors
    /// Returns an error if the sequence space is exhausted or AEAD encryption fails.
    pub fn seal_bytes(&mut self, plaintext: &[u8]) -> Result<String> {
        Ok(base64_encode(&self.seal_raw(plaintext)?))
    }

    /// Serializes `value` as JSON and encrypts it into a canonical base64 record.
    ///
    /// # Errors
    /// Returns an error if JSON serialization or encryption fails.
    pub fn seal_json(&mut self, value: &Value) -> Result<String> {
        let bytes = serde_json::to_vec(value)?;
        self.seal_bytes(&bytes)
    }

    /// Serializes `value` as JSON (optionally raw-deflate compressed with `0x02` prefix
    /// when `caps.deflate` is enabled) and encrypts it into a canonical base64 record.
    ///
    /// # Errors
    /// Returns an error if encoding or encryption fails.
    pub fn seal_json_with_caps(&mut self, value: &Value, caps: TransportCaps) -> Result<String> {
        let bytes = encode_text_json(value, caps)?;
        self.seal_bytes(&bytes)
    }

    /// Decrypts a raw `[seq_le || ciphertext]` record, enforcing strict monotonic sequence order.
    ///
    /// # Errors
    /// Returns an error if the frame is truncated, the sequence number does not match,
    /// the sequence space is exhausted, or AEAD tag verification fails.
    pub fn open_raw(&mut self, frame: &[u8]) -> Result<Vec<u8>> {
        let (seq_bytes, nonce, next) = self.current_nonce()?;
        ensure!(
            frame.len() >= 24 && frame[..8] == seq_bytes,
            "无效的加密记录"
        );
        let plaintext = self
            .key
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: &frame[8..],
                    aad: &self.transcript,
                },
            )
            .map_err(|_| anyhow!("密文校验失败"))?;
        self.seq = next;
        Ok(plaintext)
    }

    /// Decrypts a canonical base64 record, enforcing strict monotonic sequence order.
    ///
    /// # Errors
    /// Returns an error if base64 is non-canonical, the sequence number does not match,
    /// the sequence space is exhausted, or AEAD tag verification fails.
    pub fn open_bytes(&mut self, data: &str) -> Result<Vec<u8>> {
        let frame = base64_decode_canonical(data).map_err(|_| anyhow!("无效的加密记录"))?;
        self.open_raw(&frame)
    }

    /// Decrypts a record and parses a JSON object enforcing the 256 KiB unchunked limit.
    ///
    /// # Errors
    /// Returns an error if decryption fails, JSON is not an object, or an unchunked
    /// message exceeds [`CHUNK_BYTES`].
    pub fn open_json_checked(&mut self, data: &str) -> Result<Value> {
        self.open_json_with_caps(data, TransportCaps::none())
    }

    /// Decrypts a text-frame record and parses a JSON object (`0x7b` plain or `0x02` deflated
    /// when `caps.deflate` is enabled), enforcing the 256 KiB unchunked limit.
    ///
    /// # Errors
    /// Returns an error if decryption, decompression, size, or JSON object validation fails.
    pub fn open_json_with_caps(&mut self, data: &str, caps: TransportCaps) -> Result<Value> {
        let bytes = self.open_bytes(data)?;
        decode_text_json_frame(&bytes, caps)
    }
}

/// Host-side in-progress handshake awaiting `hello_open` from the client.
pub struct HostOpening {
    ephemeral: StaticSecret,
    host_hash: [u8; 32],
    commit: [u8; 32],
}

impl fmt::Debug for HostOpening {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostOpening")
            .field("host_hash", &hex::encode(self.host_hash))
            .field("ephemeral", &"<redacted>")
            .finish()
    }
}

impl HostOpening {
    /// Processes a client `hello`, returning the opening state and the `hello_ack` payload.
    ///
    /// # Errors
    /// Returns an error if `pc`, `conn`, or `hello` fields are malformed.
    pub fn start(
        identity: &SigningKey,
        pc: &str,
        conn: &str,
        hello: &Value,
        secret: StaticSecret,
    ) -> Result<(Self, Value)> {
        ensure!(valid_id(pc), "无效的协议字段");
        decode_lower_hex::<16>(conn)?;
        ensure!(
            hello.get("v").and_then(Value::as_u64) == Some(1),
            "不支持的握手版本"
        );
        let mode = json_str_field(hello, "mode")?;
        let invite = json_str_field(hello, "invite")?;
        match mode {
            "pair" => {
                decode_lower_hex::<16>(invite)?;
            }
            "auth" => ensure!(invite.is_empty(), "无效握手模式"),
            _ => ensure!(false, "无效握手模式"),
        }
        let commit = json_str_field(hello, "commit")?;
        let commitment = decode_lower_hex::<32>(commit)?;
        let pk = hex::encode(identity.verifying_key().as_bytes());
        let eph = hex::encode(PublicKey::from(&secret).as_bytes());
        let h = record_digest("host", &[pc, conn, mode, invite, commit, &pk, &eph]);
        let ack = json!({
            "kind": "hello_ack",
            "host_pk": pk,
            "host_eph": eph,
            "sig": hex::encode(identity.sign(&h).to_bytes()),
        });
        Ok((
            Self {
                ephemeral: secret,
                host_hash: h,
                commit: commitment,
            },
            ack,
        ))
    }

    /// Verifies `hello_open` against the prior commitment and derives the host channel.
    ///
    /// # Errors
    /// Returns an error if any field is malformed, the commitment does not match, or
    /// the peer X25519 key is non-contributory.
    pub fn open(self, data: &Value) -> Result<HostChannel> {
        let id = json_str_field(data, "device_id")?;
        ensure!(valid_id(id), "无效设备 ID");
        let pk = json_str_field(data, "client_pk")?;
        let eph = json_str_field(data, "client_eph")?;
        let salt = json_str_field(data, "salt")?;
        let key = VerifyingKey::from_bytes(&decode_lower_hex::<32>(pk)?)?;
        let peer = PublicKey::from(decode_lower_hex::<32>(eph)?);
        decode_lower_hex::<32>(salt)?;
        ensure!(
            record_digest("commit", &[id, pk, eph, salt]) == self.commit,
            "握手承诺不匹配"
        );
        let transcript = record_digest(
            "transcript",
            &[&hex::encode(self.host_hash), id, pk, eph, salt],
        );
        let shared = self.ephemeral.diffie_hellman(&peer);
        ensure!(shared.was_contributory(), "无效的临时公钥");
        let hk = Hkdf::<Sha256>::new(Some(&transcript), shared.as_bytes());
        let mut sas = [0u8; 4];
        hk.expand(HKDF_INFO_SAS, &mut sas)
            .expect("four-byte HKDF output");
        Ok(HostChannel {
            id: id.to_owned(),
            pk: pk.to_owned(),
            key,
            transcript,
            code: verification_code(sas),
            inbound: RecordCipher::from_hkdf(&hk, HKDF_INFO_C2H, transcript),
            outbound: RecordCipher::from_hkdf(&hk, HKDF_INFO_H2C, transcript),
        })
    }
}

/// Established host-side encrypted channel for one connected client.
pub struct HostChannel {
    id: String,
    pk: String,
    key: VerifyingKey,
    transcript: [u8; 32],
    code: String,
    inbound: RecordCipher,
    outbound: RecordCipher,
}

impl fmt::Debug for HostChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostChannel")
            .field("id", &self.id)
            .field("pk", &self.pk)
            .field("code", &self.code)
            .field("inbound", &self.inbound)
            .field("outbound", &self.outbound)
            .finish()
    }
}

impl Drop for HostChannel {
    fn drop(&mut self) {
        self.transcript.zeroize();
    }
}

impl HostChannel {
    /// Returns the authenticated client device identifier.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the client's hex-encoded Ed25519 public key.
    #[must_use]
    pub fn pk(&self) -> &str {
        &self.pk
    }

    /// Returns the 32-byte handshake transcript bound to this channel.
    #[must_use]
    pub fn transcript(&self) -> &[u8; 32] {
        &self.transcript
    }

    /// Returns the 6-digit SAS verification code for this handshake.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Verifies the client's encrypted `client_proof` message and returns its device name.
    ///
    /// # Errors
    /// Returns an error if the message kind is wrong, the Ed25519 signature fails strict
    /// verification, or `device_name` is invalid.
    pub fn proof(&self, data: &Value) -> Result<String> {
        self.proof_with_caps(data).map(|(name, _)| name)
    }

    /// Verifies the client's encrypted `client_proof` message and returns `(device_name, caps)`.
    ///
    /// # Errors
    /// Returns an error if the message kind is wrong, the Ed25519 signature fails strict
    /// verification, or `device_name` is invalid.
    pub fn proof_with_caps(&self, data: &Value) -> Result<(String, TransportCaps)> {
        ensure!(data["kind"] == "client_proof", "需要持钥证明");
        self.key.verify_strict(
            &self.transcript,
            &Signature::from_bytes(&decode_lower_hex::<64>(json_str_field(data, "sig")?)?),
        )?;
        let name = json_str_field(data, "device_name")?;
        ensure!(
            !name.is_empty() && name.len() <= 512 && !name.chars().any(char::is_control),
            "无效的设备名称"
        );
        Ok((name.to_owned(), TransportCaps::from_json(data)))
    }

    /// Verifies `client_proof` and returns `(device_name, transport_caps, peer_caps)` for v1+v2 sessions.
    ///
    /// # Errors
    /// Returns an error if the message kind, Ed25519 signature, or `device_name` is invalid.
    pub fn proof_with_peer_caps(&self, data: &Value) -> Result<(String, TransportCaps, PeerCaps)> {
        let (name, _) = self.proof_with_caps(data)?;
        let (transport_caps, peer_caps) = parse_combined_caps(data);
        Ok((name, transport_caps, peer_caps))
    }

    /// Encrypts `bytes` into a relay `frame` envelope JSON value for `conn`.
    ///
    /// # Errors
    /// Returns an error if encryption fails.
    pub fn encrypt_frame(&mut self, conn: &str, bytes: &[u8]) -> Result<Value> {
        Ok(json!({
            "kind": "frame",
            "conn": conn,
            "data": self.outbound.seal_bytes(bytes)?,
        }))
    }

    /// Encodes a JSON object for text transport (with optional deflate) and encrypts a single relay `frame`.
    ///
    /// # Errors
    /// Returns an error if encoding fails, the encoded payload exceeds [`CHUNK_BYTES`], or encryption fails.
    pub fn encrypt_json_frame(
        &mut self,
        conn: &str,
        value: &Value,
        caps: TransportCaps,
    ) -> Result<Value> {
        let bytes = encode_text_json(value, caps)?;
        ensure!(bytes.len() <= CHUNK_BYTES, "业务消息需要分片");
        self.encrypt_frame(conn, &bytes)
    }

    /// Encrypts raw binary plaintext into `[conn_16B || seq_8B_le || AEAD(plaintext)]`.
    ///
    /// # Errors
    /// Returns an error if `conn` is invalid, the wire frame exceeds [`FRAME_BYTES`], or encryption fails.
    pub fn encrypt_binary_frame(&mut self, conn: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal_binary_wire(&mut self.outbound, conn, plaintext)
    }

    /// Encrypts a binary RPC result into a raw relay binary frame `[conn_bytes || seq_le || AEAD]`.
    ///
    /// # Errors
    /// Returns an error if `conn` or `id` is invalid, encryption fails, or the wire frame exceeds [`FRAME_BYTES`].
    pub fn encrypt_binary_rpc(&mut self, conn: &str, id: &str, payload: &[u8]) -> Result<Vec<u8>> {
        let plaintext = encode_binary_rpc_response(id, payload)?;
        seal_binary_wire(&mut self.outbound, conn, &plaintext)
    }

    /// Encrypts a binary JSON record (`BINARY_JSON_TAG = 2`, optionally raw-deflate compressed).
    ///
    /// # Errors
    /// Returns an error if encoding fails, the wire frame exceeds [`FRAME_BYTES`], or encryption fails.
    pub fn encrypt_binary_json(
        &mut self,
        conn: &str,
        value: &Value,
        caps: TransportCaps,
    ) -> Result<Vec<u8>> {
        let plaintext = encode_binary_json(value, caps)?;
        seal_binary_wire(&mut self.outbound, conn, &plaintext)
    }

    /// Encrypts a binary RPC request record (`BINARY_RPC_REQ_TAG = 5`).
    ///
    /// # Errors
    /// Returns an error if encoding fails, the wire frame exceeds [`FRAME_BYTES`], or encryption fails.
    pub fn encrypt_binary_rpc_req(
        &mut self,
        conn: &str,
        id: &str,
        meta: &Value,
        payload: &[u8],
    ) -> Result<Vec<u8>> {
        let plaintext = encode_binary_rpc_request(id, meta, payload)?;
        seal_binary_wire(&mut self.outbound, conn, &plaintext)
    }

    /// Encrypts a binary stream abort record (`BINARY_ABORT_TAG = 4`).
    ///
    /// # Errors
    /// Returns an error if `conn` or `stream` is invalid or encryption fails.
    pub fn encrypt_binary_abort(&mut self, conn: &str, stream: &str) -> Result<Vec<u8>> {
        let plaintext = binary_abort_payload(stream)?;
        seal_binary_wire(&mut self.outbound, conn, &plaintext)
    }

    /// Decrypts the `data` field of an inbound client `frame` envelope.
    ///
    /// # Errors
    /// Returns an error if framing, sequence number, or authentication tag is invalid.
    pub fn decrypt(&mut self, data: &str) -> Result<Vec<u8>> {
        self.inbound.open_bytes(data)
    }

    /// Decrypts and decodes an inbound client text `frame` JSON object with capability-aware decompression.
    ///
    /// # Errors
    /// Returns an error if decryption, decompression, size, or JSON object validation fails.
    pub fn decrypt_json(&mut self, data: &str, caps: TransportCaps) -> Result<Value> {
        self.inbound.open_json_with_caps(data, caps)
    }

    /// Decrypts a raw inbound binary frame `[conn_16B || seq_8B_le || AEAD(plaintext)]` into plaintext.
    ///
    /// # Errors
    /// Returns an error if connection prefix, framing, sequence number, or AEAD tag is invalid.
    pub fn open_binary_frame(&mut self, conn: &str, raw: &[u8]) -> Result<Vec<u8>> {
        open_binary_wire(&mut self.inbound, conn, raw)
    }

    /// Decrypts and decodes a single inbound binary frame (`BINARY_RPC_TAG`, `BINARY_JSON_TAG`,
    /// or `BINARY_RPC_REQ_TAG`).
    ///
    /// # Errors
    /// Returns an error if decryption or binary payload decoding fails.
    pub fn open_binary_payload(
        &mut self,
        conn: &str,
        raw: &[u8],
        caps: TransportCaps,
    ) -> Result<BinaryPayload> {
        let plaintext = self.open_binary_frame(conn, raw)?;
        decode_binary_payload(&plaintext, caps)
    }
}

/// Client-side in-progress handshake awaiting `hello_ack` from the host.
pub struct ClientHandshake {
    seed: Zeroizing<[u8; 32]>,
    ephemeral: StaticSecret,
    pc: String,
    conn: String,
    mode: AuthMode,
    invite: String,
    commit: String,
    pinned_host_pk: Option<String>,
    device_id: String,
    client_pk: String,
    client_eph: String,
    salt: String,
    hello: Value,
}

impl fmt::Debug for ClientHandshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientHandshake")
            .field("pc", &self.pc)
            .field("conn", &self.conn)
            .field("mode", &self.mode)
            .field("device_id", &self.device_id)
            .field("seed", &"<redacted>")
            .finish()
    }
}

impl ClientHandshake {
    /// Starts a client handshake using OS-random ephemeral key and salt.
    ///
    /// # Errors
    /// Returns an error if any input field is invalid, `invite` is empty without a pinned
    /// host key, or the OS CSPRNG fails.
    pub fn start(
        device_id: &str,
        seed_hex: &str,
        pc: &str,
        conn: &str,
        invite: &str,
        pinned_host_pk: Option<&str>,
    ) -> Result<Self> {
        let ephemeral = Zeroizing::new(random_bytes::<32>()?);
        let salt = random_hex(32)?;
        Self::start_with_entropy(
            device_id,
            seed_hex,
            pc,
            conn,
            invite,
            pinned_host_pk,
            *ephemeral,
            &salt,
        )
    }

    /// Starts a client handshake with caller-supplied ephemeral entropy and salt (for tests).
    ///
    /// # Errors
    /// Returns an error if any input field is malformed or `invite` is empty without a
    /// pinned host public key.
    pub fn start_with_entropy(
        device_id: &str,
        seed_hex: &str,
        pc: &str,
        conn: &str,
        invite: &str,
        pinned_host_pk: Option<&str>,
        ephemeral: [u8; 32],
        salt_hex: &str,
    ) -> Result<Self> {
        ensure!(valid_id(device_id), "无效设备 ID");
        ensure!(valid_id(pc), "无效的协议字段");
        decode_lower_hex::<16>(conn)?;
        let mode = if invite.is_empty() {
            ensure!(pinned_host_pk.is_some(), "此 PC 尚未配对");
            AuthMode::Auth
        } else {
            decode_lower_hex::<16>(invite)?;
            AuthMode::Pair
        };
        if let Some(pin) = pinned_host_pk {
            decode_lower_hex::<32>(pin)?;
        }
        let seed = Zeroizing::new(decode_lower_hex::<32>(seed_hex)?);
        decode_lower_hex::<32>(salt_hex)?;
        let signing = SigningKey::from_bytes(&seed);
        let client_pk = hex::encode(signing.verifying_key().as_bytes());
        let ephemeral_bytes = Zeroizing::new(ephemeral);
        let ephemeral_secret = StaticSecret::from(*ephemeral_bytes);
        let client_eph = hex::encode(PublicKey::from(&ephemeral_secret).as_bytes());
        let commit = hex::encode(record_digest(
            "commit",
            &[device_id, &client_pk, &client_eph, salt_hex],
        ));
        let hello = json!({
            "kind": "hello",
            "v": 1,
            "mode": mode.as_str(),
            "invite": invite,
            "commit": commit,
        });
        Ok(Self {
            seed,
            ephemeral: ephemeral_secret,
            pc: pc.to_owned(),
            conn: conn.to_owned(),
            mode,
            invite: invite.to_owned(),
            commit,
            pinned_host_pk: pinned_host_pk.map(str::to_owned),
            device_id: device_id.to_owned(),
            client_pk,
            client_eph,
            salt: salt_hex.to_owned(),
            hello,
        })
    }

    /// Returns the `hello` payload JSON value.
    #[must_use]
    pub fn hello(&self) -> &Value {
        &self.hello
    }

    /// Returns the connection identifier bound to this handshake.
    #[must_use]
    pub fn conn(&self) -> &str {
        &self.conn
    }

    /// Authorization mode selected for this handshake.
    #[must_use]
    pub fn mode(&self) -> AuthMode {
        self.mode
    }

    /// Verifies `hello_ack`, derives directional session keys, and signs the transcript.
    ///
    /// Consuming `self` enforces that a handshake can only be completed once.
    ///
    /// # Errors
    /// Returns an error if the ack is malformed, the pinned host key changed, the host
    /// Ed25519 signature fails strict verification, or the host X25519 key is non-contributory.
    pub fn accept_ack(self, ack: &Value) -> Result<ClientEstablished> {
        ensure!(
            ack.get("kind").and_then(Value::as_str) == Some("hello_ack"),
            "无效的握手响应"
        );
        let sig_hex = json_str_field(ack, "sig").map_err(|_| anyhow!("无效的握手响应"))?;
        let sig_bytes = decode_lower_hex::<64>(sig_hex).map_err(|_| anyhow!("无效的握手响应"))?;
        let host_pk = json_str_field(ack, "host_pk").map_err(|_| anyhow!("无效的握手响应"))?;
        let host_eph = json_str_field(ack, "host_eph").map_err(|_| anyhow!("无效的握手响应"))?;
        let host_pk_bytes = decode_lower_hex::<32>(host_pk)?;
        let host_eph_bytes = decode_lower_hex::<32>(host_eph)?;
        if let Some(pinned) = &self.pinned_host_pk {
            ensure!(pinned == host_pk, "PC 身份公钥已更改");
        }
        let h = record_digest(
            "host",
            &[
                &self.pc,
                &self.conn,
                self.mode.as_str(),
                &self.invite,
                &self.commit,
                host_pk,
                host_eph,
            ],
        );
        let verifying =
            VerifyingKey::from_bytes(&host_pk_bytes).map_err(|_| anyhow!("PC 身份签名无效"))?;
        verifying
            .verify_strict(&h, &Signature::from_bytes(&sig_bytes))
            .map_err(|_| anyhow!("PC 身份签名无效"))?;
        let transcript = record_digest(
            "transcript",
            &[
                &hex::encode(h),
                &self.device_id,
                &self.client_pk,
                &self.client_eph,
                &self.salt,
            ],
        );
        let shared = self
            .ephemeral
            .diffie_hellman(&PublicKey::from(host_eph_bytes));
        ensure!(shared.was_contributory(), "无效的临时公钥");
        let hk = Hkdf::<Sha256>::new(Some(&transcript), shared.as_bytes());
        let mut sas = [0u8; 4];
        hk.expand(HKDF_INFO_SAS, &mut sas)
            .expect("four-byte HKDF output");
        let signing = SigningKey::from_bytes(&self.seed);
        let client_sig = hex::encode(signing.sign(&transcript).to_bytes());
        let outbound = RecordCipher::from_hkdf(&hk, HKDF_INFO_C2H, transcript);
        let inbound = RecordCipher::from_hkdf(&hk, HKDF_INFO_H2C, transcript);
        Ok(ClientEstablished {
            open: json!({
                "kind": "hello_open",
                "device_id": self.device_id,
                "client_pk": self.client_pk,
                "client_eph": self.client_eph,
                "salt": self.salt,
            }),
            client_sig,
            code: verification_code(sas),
            host_pk: host_pk.to_owned(),
            transcript,
            channel: ClientChannel {
                outbound,
                inbound,
                transcript,
            },
        })
    }
}

/// Output of a completed client handshake, ready to send `hello_open` and `client_proof`.
pub struct ClientEstablished {
    open: Value,
    client_sig: String,
    code: String,
    host_pk: String,
    transcript: [u8; 32],
    channel: ClientChannel,
}

impl ClientEstablished {
    /// Returns the `hello_open` handshake payload to send to the host.
    #[must_use]
    pub fn open(&self) -> &Value {
        &self.open
    }

    /// Returns the hex-encoded Ed25519 signature over the handshake transcript.
    #[must_use]
    pub fn client_sig(&self) -> &str {
        &self.client_sig
    }

    /// Returns the 6-digit SAS verification code for this handshake.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Returns the verified hex-encoded Ed25519 public key of the host.
    #[must_use]
    pub fn host_pk(&self) -> &str {
        &self.host_pk
    }

    /// Returns the 32-byte handshake transcript digest.
    #[must_use]
    pub fn transcript(&self) -> &[u8; 32] {
        &self.transcript
    }

    /// Returns a shared reference to the established encrypted channel.
    #[must_use]
    pub fn channel(&self) -> &ClientChannel {
        &self.channel
    }

    /// Returns a mutable reference to the established encrypted channel.
    #[must_use]
    pub fn channel_mut(&mut self) -> &mut ClientChannel {
        &mut self.channel
    }

    /// Consumes this handshake output and returns the established encrypted channel.
    #[must_use]
    pub fn into_channel(self) -> ClientChannel {
        self.channel
    }
}

impl fmt::Debug for ClientEstablished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientEstablished")
            .field("code", &self.code)
            .field("host_pk", &self.host_pk)
            .field("channel", &self.channel)
            .finish()
    }
}

/// Established client-side encrypted channel for one relay connection.
pub struct ClientChannel {
    outbound: RecordCipher,
    inbound: RecordCipher,
    transcript: [u8; 32],
}

impl fmt::Debug for ClientChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientChannel")
            .field("outbound", &self.outbound)
            .field("inbound", &self.inbound)
            .finish()
    }
}

impl Drop for ClientChannel {
    fn drop(&mut self) {
        self.transcript.zeroize();
    }
}

impl ClientChannel {
    /// Returns the 32-byte handshake transcript bound to this channel.
    #[must_use]
    pub fn transcript(&self) -> &[u8; 32] {
        &self.transcript
    }

    /// Encrypts raw bytes into a canonical base64 record using the client-to-host key.
    ///
    /// # Errors
    /// Returns an error if encryption or sequence progression fails.
    pub fn seal_bytes(&mut self, plaintext: &[u8]) -> Result<String> {
        self.outbound.seal_bytes(plaintext)
    }

    /// Serializes `value` as JSON and encrypts it into a canonical base64 record.
    ///
    /// # Errors
    /// Returns an error if serialization or encryption fails.
    pub fn seal_json(&mut self, value: &Value) -> Result<String> {
        self.outbound.seal_json(value)
    }

    /// Encrypts `value` and wraps it into a serialized relay `frame` envelope string.
    ///
    /// # Errors
    /// Returns an error if encryption fails or the resulting wire frame exceeds [`FRAME_BYTES`].
    pub fn seal_frame_wire(&mut self, conn: &str, value: &Value) -> Result<String> {
        self.seal_frame_bytes(conn, &serde_json::to_vec(value)?)
    }

    /// Encodes `value` for text transport (with optional deflate) and wraps it in a relay `frame` string.
    ///
    /// # Errors
    /// Returns an error if encoding fails, payload exceeds [`CHUNK_BYTES`], or wire frame exceeds [`FRAME_BYTES`].
    pub fn seal_frame_json(
        &mut self,
        conn: &str,
        value: &Value,
        caps: TransportCaps,
    ) -> Result<String> {
        let bytes = encode_text_json(value, caps)?;
        ensure!(bytes.len() <= CHUNK_BYTES, "业务消息需要分片");
        self.seal_frame_bytes(conn, &bytes)
    }

    /// Encrypts serialized plaintext and wraps it in a size-checked relay frame.
    ///
    /// # Errors
    /// Returns an error if encryption fails or the envelope exceeds the frame limit.
    pub fn seal_frame_bytes(&mut self, conn: &str, bytes: &[u8]) -> Result<String> {
        let data = self.seal_bytes(bytes)?;
        let wire = json!({ "kind": "frame", "conn": conn, "data": data }).to_string();
        ensure!(wire.len() <= FRAME_BYTES, "消息超出限制");
        Ok(wire)
    }

    /// Encrypts serialized plaintext and wraps it in a size-checked relay `frame` JSON object.
    ///
    /// # Errors
    /// Returns an error if encryption fails or the serialized envelope exceeds [`FRAME_BYTES`].
    pub fn seal_frame_value(&mut self, conn: &str, bytes: &[u8]) -> Result<Value> {
        const ENVELOPE_OVERHEAD: usize = r#"{"conn":"","data":"","kind":"frame"}"#.len();
        let data = self.seal_bytes(bytes)?;
        let frame = json!({ "kind": "frame", "conn": conn, "data": data });
        let wire_len = if conn
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
        {
            ENVELOPE_OVERHEAD + conn.len() + data.len()
        } else {
            frame.to_string().len()
        };
        ensure!(wire_len <= FRAME_BYTES, "消息超出限制");
        Ok(frame)
    }

    /// Encrypts raw binary plaintext into `[conn_16B || seq_8B_le || AEAD(plaintext)]`.
    ///
    /// # Errors
    /// Returns an error if `conn` is invalid, the wire frame exceeds [`FRAME_BYTES`], or encryption fails.
    pub fn seal_binary_frame(&mut self, conn: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
        seal_binary_wire(&mut self.outbound, conn, plaintext)
    }

    /// Encrypts a binary RPC response (`BINARY_RPC_TAG = 1`).
    ///
    /// # Errors
    /// Returns an error if encoding fails, the wire frame exceeds [`FRAME_BYTES`], or encryption fails.
    pub fn seal_binary_rpc(&mut self, conn: &str, id: &str, payload: &[u8]) -> Result<Vec<u8>> {
        let plaintext = encode_binary_rpc_response(id, payload)?;
        seal_binary_wire(&mut self.outbound, conn, &plaintext)
    }

    /// Encrypts a binary JSON record (`BINARY_JSON_TAG = 2`, optionally raw-deflate compressed).
    ///
    /// # Errors
    /// Returns an error if encoding fails, the wire frame exceeds [`FRAME_BYTES`], or encryption fails.
    pub fn seal_binary_json(
        &mut self,
        conn: &str,
        value: &Value,
        caps: TransportCaps,
    ) -> Result<Vec<u8>> {
        let plaintext = encode_binary_json(value, caps)?;
        seal_binary_wire(&mut self.outbound, conn, &plaintext)
    }

    /// Encrypts a binary RPC request record (`BINARY_RPC_REQ_TAG = 5`).
    ///
    /// # Errors
    /// Returns an error if encoding fails, the wire frame exceeds [`FRAME_BYTES`], or encryption fails.
    pub fn seal_binary_rpc_req(
        &mut self,
        conn: &str,
        id: &str,
        meta: &Value,
        payload: &[u8],
    ) -> Result<Vec<u8>> {
        let plaintext = encode_binary_rpc_request(id, meta, payload)?;
        seal_binary_wire(&mut self.outbound, conn, &plaintext)
    }

    /// Encrypts a binary stream abort record (`BINARY_ABORT_TAG = 4`).
    ///
    /// # Errors
    /// Returns an error if `conn` or `stream` is invalid or encryption fails.
    pub fn seal_binary_abort(&mut self, conn: &str, stream: &str) -> Result<Vec<u8>> {
        let plaintext = binary_abort_payload(stream)?;
        seal_binary_wire(&mut self.outbound, conn, &plaintext)
    }

    /// Decrypts a canonical base64 record using the host-to-client key.
    ///
    /// # Errors
    /// Returns an error if framing, sequence number, or AEAD authentication fails.
    pub fn open_bytes(&mut self, data: &str) -> Result<Vec<u8>> {
        self.inbound.open_bytes(data)
    }

    /// Decrypts a record and validates that it is a JSON object within unchunked bounds.
    ///
    /// # Errors
    /// Returns an error if decryption fails or the payload violates size/object rules.
    pub fn open_json(&mut self, data: &str) -> Result<Value> {
        self.inbound.open_json_checked(data)
    }

    /// Decrypts a text-frame record with capability-aware decompression (`0x02` when `caps.deflate` is enabled).
    ///
    /// # Errors
    /// Returns an error if decryption, decompression, size, or JSON object validation fails.
    pub fn open_json_with_caps(&mut self, data: &str, caps: TransportCaps) -> Result<Value> {
        self.inbound.open_json_with_caps(data, caps)
    }

    /// Decrypts a raw binary relay frame `[conn_16B || seq_8B_le || AEAD(plaintext)]` into plaintext.
    ///
    /// # Errors
    /// Returns an error if the connection prefix mismatches, framing is invalid, or decryption fails.
    pub fn open_binary_frame(&mut self, conn: &str, raw: &[u8]) -> Result<Vec<u8>> {
        open_binary_wire(&mut self.inbound, conn, raw)
    }

    /// Decrypts and decodes a single binary relay frame (`BINARY_RPC_TAG`, `BINARY_JSON_TAG`,
    /// or `BINARY_RPC_REQ_TAG`).
    ///
    /// # Errors
    /// Returns an error if decryption or binary payload decoding fails.
    pub fn open_binary_payload(
        &mut self,
        conn: &str,
        raw: &[u8],
        caps: TransportCaps,
    ) -> Result<BinaryPayload> {
        let plaintext = self.open_binary_frame(conn, raw)?;
        decode_binary_payload(&plaintext, caps)
    }

    /// Decrypts a raw binary relay frame `[conn_bytes || seq_le || AEAD]` into `(rpc_id, payload)`.
    ///
    /// # Errors
    /// Returns an error if the connection prefix mismatches, decryption fails, or the binary header is invalid.
    pub fn open_binary_rpc(&mut self, conn: &str, raw: &[u8]) -> Result<(String, Vec<u8>)> {
        let plaintext = self.open_binary_frame(conn, raw)?;
        match decode_binary_payload(&plaintext, TransportCaps::none())? {
            BinaryPayload::RpcResponse { id, payload } => Ok((id, payload)),
            _ => bail!("未知的业务消息"),
        }
    }
}

/// Default maximum validity window for a signed [`PeerIntroduction`] in seconds (10 minutes).
pub const PEER_INTRO_MAX_AGE_SECS: u64 = 600;
/// Default maximum validity window for a signed [`PeerIntroduction`] in milliseconds (10 minutes).
pub const PEER_INTRO_MAX_AGE_MS: u64 = 600_000;

fn validate_peer_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && name.len() <= 512 && !name.chars().any(char::is_control),
        "无效的设备名称"
    );
    Ok(())
}

fn validate_peer_routes(
    relay_url: &str,
    client_ticket: &str,
    direct_endpoints: &[String],
) -> Result<()> {
    ensure!(
        direct_endpoints.len() <= MAX_DIRECT_ENDPOINTS,
        "直连候选地址数量超出上限"
    );
    for endpoint in direct_endpoints {
        validate_direct_ws_url(endpoint)?;
    }
    if !relay_url.is_empty() {
        validate_relay_url(relay_url)?;
        decode_lower_hex::<32>(client_ticket)?;
    } else {
        ensure!(!direct_endpoints.is_empty(), "至少需要中继地址或直连地址");
        if !client_ticket.is_empty() {
            decode_lower_hex::<32>(client_ticket)?;
        }
    }
    Ok(())
}

/// Bidirectional owner-peer credentials returned in `pair_ok` when pairing an `owner_pc`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MutualGrantPayload {
    /// Host PC identifier.
    pub host_pc: String,
    /// Human-readable host display name.
    pub host_name: String,
    /// Hex-encoded Ed25519 public key of the host.
    pub host_pk: String,
    /// Relay WebSocket URL (empty when direct-only).
    pub relay_url: String,
    /// Hex-encoded 32-byte relay client ticket.
    pub client_ticket: String,
    /// Direct WebSocket endpoints advertised by the host.
    pub direct_endpoints: Vec<String>,
}

impl MutualGrantPayload {
    /// Validates `host_pc`, `host_name`, Ed25519 `host_pk`, `relay_url`, `client_ticket`, and `direct_endpoints`.
    ///
    /// # Errors
    /// Returns an error if any field is malformed or neither a valid relay URL nor a valid direct endpoint is present.
    pub fn validate(&self) -> Result<()> {
        ensure!(valid_id(&self.host_pc), "无效的协议字段");
        validate_peer_name(&self.host_name)?;
        VerifyingKey::from_bytes(&decode_lower_hex::<32>(&self.host_pk)?)
            .map_err(|_| anyhow!("无效的宿主公钥"))?;
        validate_peer_routes(&self.relay_url, &self.client_ticket, &self.direct_endpoints)
    }

    /// Validates `self` and additionally verifies `host_pk` matches `expected_host_pk`.
    ///
    /// # Errors
    /// Returns an error if validation fails or `host_pk != expected_host_pk`.
    pub fn validate_against_host(&self, expected_host_pk: &str) -> Result<()> {
        self.validate()?;
        ensure!(self.host_pk == expected_host_pk, "PC 身份公钥已更改");
        Ok(())
    }
}

/// Ed25519-signed introduction card enabling mutual trust onboarding across 3+ owner PCs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PeerIntroduction {
    /// Identifier of the already-trusted PC issuing this introduction.
    pub introducer_pc: String,
    /// Identifier of the peer PC being introduced.
    pub peer_pc: String,
    /// Display name of the peer PC being introduced.
    pub peer_name: String,
    /// Hex-encoded Ed25519 public key of the peer PC.
    pub peer_pk: String,
    /// Relay WebSocket URL for the peer PC (empty when direct-only).
    pub relay_url: String,
    /// Hex-encoded 32-byte relay client ticket for the peer PC.
    pub client_ticket: String,
    /// Direct WebSocket endpoints advertised for the peer PC.
    pub direct_endpoints: Vec<String>,
    /// Unix timestamp (seconds or milliseconds) when this introduction was signed.
    pub issued_at: u64,
    /// Hex-encoded Ed25519 signature produced by the introducer PC.
    pub signature: String,
}

fn hash_len_prefixed(hasher: &mut Sha256, field: &str) {
    let bytes = field.as_bytes();
    let len = u32::try_from(bytes.len()).expect("validated protocol field fits in u32");
    hasher.update(len.to_le_bytes());
    hasher.update(bytes);
}

fn peer_introduction_digest(introducer_pk: &[u8; 32], intro: &PeerIntroduction) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"workbench/2/peer-introduction\0");
    hasher.update(introducer_pk);
    hash_len_prefixed(&mut hasher, &intro.introducer_pc);
    hash_len_prefixed(&mut hasher, &intro.peer_pc);
    hash_len_prefixed(&mut hasher, &intro.peer_name);
    hash_len_prefixed(&mut hasher, &intro.peer_pk);
    hash_len_prefixed(&mut hasher, &intro.relay_url);
    hash_len_prefixed(&mut hasher, &intro.client_ticket);
    let endpoint_count =
        u32::try_from(intro.direct_endpoints.len()).expect("validated endpoint count fits in u32");
    hasher.update(endpoint_count.to_le_bytes());
    for endpoint in &intro.direct_endpoints {
        hash_len_prefixed(&mut hasher, endpoint);
    }
    hasher.update(intro.issued_at.to_le_bytes());
    hasher.finalize().into()
}

fn validate_peer_introduction_unsigned(
    intro: &PeerIntroduction,
    introducer_pk_hex: &str,
) -> Result<()> {
    ensure!(
        valid_id(&intro.introducer_pc) && valid_id(&intro.peer_pc),
        "无效的协议字段"
    );
    ensure!(
        intro.introducer_pc != intro.peer_pc,
        "引荐节点与目标节点不能相同"
    );
    validate_peer_name(&intro.peer_name)?;
    VerifyingKey::from_bytes(&decode_lower_hex::<32>(&intro.peer_pk)?)
        .map_err(|_| anyhow!("无效的对端公钥"))?;
    ensure!(
        intro.peer_pk != introducer_pk_hex,
        "引荐节点与目标节点公钥不能相同"
    );
    ensure!(intro.issued_at > 0, "节点引荐时间无效");
    validate_peer_routes(
        &intro.relay_url,
        &intro.client_ticket,
        &intro.direct_endpoints,
    )
}

impl PeerIntroduction {
    /// Signs this introduction card with `signing_key` and returns the signed [`PeerIntroduction`].
    ///
    /// # Errors
    /// Returns an error if any field in `self` is invalid.
    pub fn sign(self, signing_key: &SigningKey) -> Result<Self> {
        sign_peer_introduction(signing_key, self)
    }

    /// Verifies this introduction card's fields, expiry window, and Ed25519 signature against `introducer_pk_hex`.
    ///
    /// # Errors
    /// Returns an error if any field is malformed, `issued_at` is outside the valid window, or strict Ed25519 verification fails.
    pub fn verify(&self, introducer_pk_hex: &str, now: u64, max_age: u64) -> Result<()> {
        verify_peer_introduction(introducer_pk_hex, self, now, max_age)
    }
}

/// Validates `intro` and populates `intro.signature` using `signing_key` over a domain-separated digest.
///
/// # Errors
/// Returns an error if any field of `intro` fails validation.
pub fn sign_peer_introduction(
    signing_key: &SigningKey,
    mut intro: PeerIntroduction,
) -> Result<PeerIntroduction> {
    let introducer_pk_bytes = signing_key.verifying_key().to_bytes();
    let introducer_pk_hex = hex::encode(introducer_pk_bytes);
    validate_peer_introduction_unsigned(&intro, &introducer_pk_hex)?;
    let digest = peer_introduction_digest(&introducer_pk_bytes, &intro);
    intro.signature = hex::encode(signing_key.sign(&digest).to_bytes());
    Ok(intro)
}

/// Verifies an Ed25519-signed [`PeerIntroduction`] against `introducer_pk_hex` and freshness window `[issued_at, issued_at + max_age]`.
///
/// `now` and `max_age` use the same timestamp unit as `intro.issued_at` (seconds or milliseconds).
///
/// # Errors
/// Returns an error if `introducer_pk_hex` or any `intro` field is malformed, `max_age == 0`,
/// `intro.issued_at > now`, `now > intro.issued_at + max_age`, or strict Ed25519 signature verification fails.
pub fn verify_peer_introduction(
    introducer_pk_hex: &str,
    intro: &PeerIntroduction,
    now: u64,
    max_age: u64,
) -> Result<()> {
    ensure!(max_age > 0, "无效的引荐有效期");
    let introducer_pk_bytes = decode_lower_hex::<32>(introducer_pk_hex)?;
    let verifying = VerifyingKey::from_bytes(&introducer_pk_bytes)
        .map_err(|_| anyhow!("无效的引荐节点公钥"))?;
    validate_peer_introduction_unsigned(intro, introducer_pk_hex)?;
    ensure!(intro.issued_at <= now, "节点引荐时间无效");
    ensure!(
        now <= intro.issued_at.saturating_add(max_age),
        "节点引荐已过期"
    );
    let sig_bytes =
        decode_lower_hex::<64>(&intro.signature).map_err(|_| anyhow!("节点引荐签名无效"))?;
    let digest = peer_introduction_digest(&introducer_pk_bytes, intro);
    verifying
        .verify_strict(&digest, &Signature::from_bytes(&sig_bytes))
        .map_err(|_| anyhow!("节点引荐签名无效"))?;
    Ok(())
}

/// Signs a domain-separated [`record_digest`] with `signing_key` and returns lowercase 64-byte hex.
#[must_use]
pub fn sign_record_digest(signing_key: &SigningKey, label: &str, fields: &[&str]) -> String {
    let digest = record_digest(label, fields);
    hex::encode(signing_key.sign(&digest).to_bytes())
}

/// Verifies a lowercase 64-byte hex Ed25519 signature over a domain-separated [`record_digest`].
///
/// # Errors
/// Returns an error if `public_key_hex` or `signature_hex` is malformed or strict verification fails.
pub fn verify_record_digest(
    public_key_hex: &str,
    label: &str,
    fields: &[&str],
    signature_hex: &str,
) -> Result<()> {
    let pk_bytes = decode_lower_hex::<32>(public_key_hex)?;
    let sig_bytes = decode_lower_hex::<64>(signature_hex)?;
    let verifying = VerifyingKey::from_bytes(&pk_bytes).map_err(|_| anyhow!("无效的公钥"))?;
    let digest = record_digest(label, fields);
    verifying
        .verify_strict(&digest, &Signature::from_bytes(&sig_bytes))
        .map_err(|_| anyhow!("签名验证失败"))
}
