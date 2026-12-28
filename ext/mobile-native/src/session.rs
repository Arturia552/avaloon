//! Crate-internal E2EE client and test-host sessions plus JS notice/abort bridge types.

use nsh_core::element::{JsHost, JsIn, JsOwned, PropError, TsTypes};
use nsh_core::prelude::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use workbench_protocol::{
    AuthOutcome, AuthPhase, AuthorizationState, BinaryPayload, CHUNK_BYTES, ChunkReceiver,
    ClientChannel, ClientHandshake, FRAME_BYTES, MAX_DIRECT_ENDPOINTS, OutboundScheduler,
    OutboundStream, PeerCaps, PriorityClass, TransportCaps, WireFrame, base64_encode,
    chunks::abort_message, decode_lower_hex, decode_text_json_frame, encode_binary_json,
    encode_binary_rpc_request, encode_text_json, merge_cap_names, random_hex,
    validate_direct_ws_url, validate_relay_url,
};

pub(crate) fn js_err(err: impl fmt::Display) -> JsError {
    JsError::Error(err.to_string())
}

pub(crate) fn js_err_code(code: &str, err: impl fmt::Display) -> JsError {
    JsError::Error(err.to_string()).with_code(code)
}

pub(crate) fn io_err_code(err: &std::io::Error) -> Option<&'static str> {
    match err.kind() {
        std::io::ErrorKind::NotFound => Some("ENOENT"),
        std::io::ErrorKind::PermissionDenied => Some("EACCES"),
        std::io::ErrorKind::AlreadyExists => Some("EEXIST"),
        std::io::ErrorKind::InvalidInput => Some("EINVAL"),
        std::io::ErrorKind::TimedOut => Some("ETIMEDOUT"),
        std::io::ErrorKind::WouldBlock => Some("EAGAIN"),
        std::io::ErrorKind::BrokenPipe => Some("EPIPE"),
        std::io::ErrorKind::ConnectionRefused => Some("ECONNREFUSED"),
        std::io::ErrorKind::ConnectionReset => Some("ECONNRESET"),
        _ => None,
    }
}

pub(crate) fn io_js_err(err: std::io::Error) -> JsError {
    JsError::from(err)
}

pub(crate) fn protocol_js_err(err: impl fmt::Display) -> JsError {
    let msg = err.to_string();
    let code = if msg.contains("公钥已更改") {
        "ERR_HOST_KEY_MISMATCH"
    } else if msg.contains("尚未配对")
        || msg.contains("尚未授权")
        || msg.contains("拒绝配对")
        || msg.contains("邀请已过期")
        || msg.contains("授权消息")
        || msg.contains("持钥证明")
        || msg.contains("身份签名无效")
    {
        "ERR_NOT_AUTHORIZED"
    } else if msg.contains("连接已断开") || msg.contains("已离线") {
        "ERR_SESSION_CLOSED"
    } else {
        "ERR_INVALID_ARGUMENT"
    };
    js_err_code(code, msg)
}

/// Single encrypted outbound frame carrying either a text relay envelope or a raw binary frame.
#[derive(Debug, Clone, Default)]
pub(crate) struct OutboundFrame {
    /// Serialized JSON text relay frame when text framing is used.
    pub(crate) frame: Option<String>,
    /// Raw encrypted binary relay frame when binary framing is negotiated.
    pub(crate) binary_frame: Option<Vec<u8>>,
}

impl OutboundFrame {
    fn text(frame: String) -> Self {
        Self {
            frame: Some(frame),
            binary_frame: None,
        }
    }

    fn binary(binary_frame: Vec<u8>) -> Self {
        Self {
            frame: None,
            binary_frame: Some(binary_frame),
        }
    }
}

/// Result of starting an outbound RPC message (single frame or chunked stream).
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub(crate) struct OutboundStart {
    /// Serialized JSON text frame when sent unchunked over text framing.
    pub(crate) frame: Option<String>,
    /// Raw binary frame when sent unchunked over binary framing.
    pub(crate) binary_frame: Option<Vec<u8>>,
    /// 16-byte lowercase hex stream identifier when staged for lazy chunk emission.
    pub(crate) stream: Option<String>,
    /// Total number of frames (`1` for inline payloads, `>= 2` for chunked streams).
    pub(crate) total_chunks: u32,
}

/// Notification payload delivered from a connected PC host.
#[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
#[non_exhaustive]
pub struct RemoteNotice {
    /// Unique notification identifier used for acknowledgment (`ackNotice`).
    pub id: String,
    /// Identifier of the host PC that emitted the notice.
    pub pc: String,
    /// Repository root path associated with the notice.
    pub root: String,
    /// Requirement/session identifier associated with the notice.
    pub req: String,
    /// Notification title text.
    pub title: String,
    /// Notification body text.
    pub body: String,
}

/// Action returned by [`ClientSession::receive_raw`] or [`ClientSession::receive_binary`].
#[derive(Clone, Default)]
pub(crate) struct IncomingAction {
    /// Action discriminant (`"noop"`, `"reply"`, `"pending"`, `"online"`, `"event"`, `"notice"`, `"terminal"`, `"stream"`, `"rpc_reply"`).
    pub(crate) kind: String,
    /// Outbound text relay frames to send immediately when `kind == "reply"`.
    pub(crate) frames: Option<Vec<String>>,
    /// Six-digit SAS verification code when `kind == "pending"`.
    pub(crate) code: Option<String>,
    /// Signature-verified host key on the handshake reply and on authorization.
    pub(crate) host_pk: Option<String>,
    /// Display name of the authorized host.
    pub(crate) pc_name: Option<String>,
    pub(crate) direct_endpoints: Option<Vec<String>>,
    pub(crate) relay_enabled: Option<bool>,
    pub(crate) relay_url: Option<String>,
    /// Relay credential, never sent to a direct endpoint.
    pub(crate) client_ticket: Option<String>,
    /// Invalidated change topic when `kind == "event"`.
    pub(crate) topic: Option<String>,
    /// Delivered remote notification payload when `kind == "notice"`.
    pub(crate) notice: Option<RemoteNotice>,
    /// Terminal event payload when `kind == "terminal"`.
    pub(crate) terminal: Option<Value>,
    /// Live chat stream event payload when `kind == "stream"`.
    pub(crate) stream: Option<Value>,
    /// Correlated RPC request identifier when `kind == "rpc_reply"`.
    pub(crate) id: Option<String>,
    /// Decoded JSON RPC result when `kind == "rpc_reply"` succeeds with JSON.
    pub(crate) result: Option<Value>,
    /// Raw binary RPC result bytes when `kind == "rpc_reply"` succeeds with binary payload.
    pub(crate) binary_result: Option<Vec<u8>>,
    /// Error message when `kind == "rpc_reply"` reports a host-side failure.
    pub(crate) error: Option<String>,
}

impl IncomingAction {
    fn noop() -> Self {
        Self {
            kind: "noop".to_owned(),
            ..Self::default()
        }
    }

    fn reply(frames: Vec<String>) -> Self {
        Self {
            kind: "reply".to_owned(),
            frames: Some(frames),
            ..Self::default()
        }
    }

    fn pending(code: Option<String>) -> Self {
        Self {
            kind: "pending".to_owned(),
            code,
            ..Self::default()
        }
    }

    fn online(
        pc: &str,
        host_pk: Option<String>,
        pc_name: Option<String>,
        msg: Value,
    ) -> Result<Self, JsError> {
        #[derive(serde::Deserialize)]
        struct Routes {
            host_pc: Option<String>,
            host_pk: Option<String>,
            direct_endpoints: Option<Vec<String>>,
            relay_enabled: Option<bool>,
            relay_url: Option<String>,
            client_ticket: Option<String>,
        }
        let invalid = || js_err_code("ERR_INVALID_ARGUMENT", "无效的授权连接信息");
        let pairing = msg["kind"] == "pair_ok";
        let routes: Routes = serde_json::from_value(msg).map_err(|_| invalid())?;
        if routes.host_pc.as_deref().is_some_and(|id| id != pc)
            || routes.host_pk.is_some() && routes.host_pk != host_pk
        {
            return Err(js_err_code("ERR_HOST_KEY_MISMATCH", "授权 PC 身份不匹配"));
        }
        if let Some(endpoints) = &routes.direct_endpoints
            && (endpoints.len() > MAX_DIRECT_ENDPOINTS
                || endpoints
                    .iter()
                    .any(|url| validate_direct_ws_url(url).is_err()))
        {
            return Err(invalid());
        }
        let client_ticket = match (
            routes.relay_enabled,
            &routes.relay_url,
            routes.client_ticket,
        ) {
            (None | Some(false), None, None) => None,
            // LAN-only pairing grants carry a direct-only ticket without a relay URL.
            (None, None, Some(ticket)) if pairing && decode_lower_hex::<32>(&ticket).is_ok() => {
                None
            }
            (None | Some(true), Some(url), Some(ticket))
                if validate_relay_url(url).is_ok() && decode_lower_hex::<32>(&ticket).is_ok() =>
            {
                Some(ticket)
            }
            _ => return Err(invalid()),
        };
        Ok(Self {
            kind: "online".to_owned(),
            host_pk,
            pc_name,
            direct_endpoints: routes.direct_endpoints,
            relay_enabled: routes.relay_enabled,
            relay_url: routes.relay_url,
            client_ticket,
            ..Self::default()
        })
    }

    fn event(topic: String) -> Self {
        Self {
            kind: "event".to_owned(),
            topic: Some(topic),
            ..Self::default()
        }
    }

    fn notice(notice: RemoteNotice) -> Self {
        Self {
            kind: "notice".to_owned(),
            notice: Some(notice),
            ..Self::default()
        }
    }

    fn terminal(event: Value) -> Self {
        Self {
            kind: "terminal".to_owned(),
            terminal: Some(event),
            ..Self::default()
        }
    }

    fn stream(event: Value) -> Self {
        Self {
            kind: "stream".to_owned(),
            stream: Some(event),
            ..Self::default()
        }
    }

    fn rpc_result(id: String, result: Value) -> Self {
        Self {
            kind: "rpc_reply".to_owned(),
            id: Some(id),
            result: Some(result),
            ..Self::default()
        }
    }

    fn rpc_binary_result(id: String, result: Vec<u8>) -> Self {
        Self {
            kind: "rpc_reply".to_owned(),
            id: Some(id),
            binary_result: Some(result),
            ..Self::default()
        }
    }

    fn rpc_error(id: String, error: String) -> Self {
        Self {
            kind: "rpc_reply".to_owned(),
            id: Some(id),
            error: Some(error),
            ..Self::default()
        }
    }
}

enum StagedOutbound {
    Text(OutboundStream),
    Binary(OutboundStream<nsh_core::ImageData>),
}

fn is_valid_terminal_event(event: &Value) -> bool {
    let Some(obj) = event.as_object() else {
        return false;
    };
    let root_ok = obj
        .get("root")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let generation_ok = obj.get("generation").and_then(Value::as_u64).is_some();
    if !root_ok || !generation_ok || !obj.get("peerId").is_none_or(Value::is_string) {
        return false;
    }
    match obj.get("kind").and_then(Value::as_str) {
        Some("output") => {
            obj.get("startOffset").and_then(Value::as_u64).is_some()
                && obj.get("cursor").and_then(Value::as_u64).is_some()
                && obj.get("data").and_then(Value::as_str).is_some()
        }
        Some("state") => {
            matches!(
                obj.get("status").and_then(Value::as_str),
                Some("running" | "exited")
            ) && obj
                .get("exitCode")
                .is_some_and(|v| v.is_null() || v.as_i64().is_some())
                && obj.get("shell").and_then(Value::as_str).is_some()
                && obj.get("cols").and_then(Value::as_u64).is_some()
                && obj.get("rows").and_then(Value::as_u64).is_some()
                && obj
                    .get("activeClientId")
                    .is_some_and(|v| v.is_null() || v.is_string())
                && obj.get("interacted").is_none_or(Value::is_boolean)
        }
        Some("closed" | "resync") => true,
        _ => false,
    }
}

fn is_valid_stream_event(event: &Value) -> bool {
    let Some(obj) = event.as_object() else {
        return false;
    };
    let root_ok = obj
        .get("root")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let requirement_ok = obj
        .get("requirement")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    let analysis_ok = obj.get("analysis").and_then(Value::as_str).is_some();
    let seq_ok = obj.get("seq").and_then(Value::as_u64).is_some();
    if !root_ok
        || !requirement_ok
        || !analysis_ok
        || !seq_ok
        || !obj.get("peerId").is_none_or(Value::is_string)
    {
        return false;
    }
    match obj.get("kind").and_then(Value::as_str) {
        Some("delta") => obj.get("delta").and_then(Value::as_str).is_some(),
        Some("done") => obj
            .get("messageId")
            .is_none_or(|v| v.is_null() || v.as_i64().is_some() || v.as_u64().is_some()),
        Some("reset" | "clear") => true,
        _ => false,
    }
}

fn dispatch_client_json(mut msg: Value) -> Result<IncomingAction, JsError> {
    let obj = msg
        .as_object_mut()
        .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "未知的业务消息"))?;
    if let Some(kind) = obj.remove("kind") {
        return match kind.as_str() {
            Some("event") => match obj.remove("topic") {
                Some(Value::String(topic)) => Ok(IncomingAction::event(topic)),
                _ => Err(js_err_code("ERR_INVALID_ARGUMENT", "未知的业务消息")),
            },
            Some("notice") => {
                let mut take_str = |key: &str| match obj.remove(key) {
                    Some(Value::String(value)) => Ok(value),
                    _ => Err(js_err_code(
                        "ERR_INVALID_ARGUMENT",
                        format!("缺少字段 {key}"),
                    )),
                };
                let id = take_str("id")?;
                if id.is_empty() {
                    return Err(js_err_code("ERR_INVALID_ARGUMENT", "无效的协议字段"));
                }
                Ok(IncomingAction::notice(RemoteNotice {
                    id,
                    pc: take_str("pc")?,
                    root: take_str("root")?,
                    req: take_str("req")?,
                    title: take_str("title")?,
                    body: take_str("body")?,
                }))
            }
            Some("terminal") => {
                let event = obj
                    .remove("event")
                    .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "缺少字段 event"))?;
                if !is_valid_terminal_event(&event) {
                    return Err(js_err_code("ERR_INVALID_ARGUMENT", "无效的协议字段"));
                }
                Ok(IncomingAction::terminal(event))
            }
            Some("stream") => {
                let event = obj
                    .remove("event")
                    .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "缺少字段 event"))?;
                if !is_valid_stream_event(&event) {
                    return Err(js_err_code("ERR_INVALID_ARGUMENT", "无效的协议字段"));
                }
                Ok(IncomingAction::stream(event))
            }
            _ => Err(js_err_code("ERR_INVALID_ARGUMENT", "未知的业务消息")),
        };
    }
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "未知的业务消息"))?
        .to_owned();
    if let Some(error) = obj.get("error").and_then(Value::as_str) {
        return Ok(IncomingAction::rpc_error(id, error.to_owned()));
    }
    if let Some(result) = obj.remove("result") {
        return Ok(IncomingAction::rpc_result(id, result));
    }
    Err(js_err_code("ERR_INVALID_ARGUMENT", "未知的业务消息"))
}

enum ClientState {
    Handshaking(ClientHandshake),
    Established(ClientChannel),
    Closed,
}

impl ClientState {
    fn authorized_channel(
        &mut self,
        auth: &AuthorizationState,
    ) -> Result<&mut ClientChannel, JsError> {
        match self {
            Self::Established(channel) if auth.phase() == AuthPhase::Online => Ok(channel),
            _ => Err(js_err_code("ERR_NOT_AUTHORIZED", "PC 尚未授权")),
        }
    }
}

struct ClientSessionInner {
    pc: String,
    conn: String,
    state: ClientState,
    auth: AuthorizationState,
    caps: TransportCaps,
    host_pk: Option<String>,
    sas_code: Option<String>,
    chunks: ChunkReceiver,
    outbound: BTreeMap<String, StagedOutbound>,
}

impl ClientSessionInner {
    fn authorized(&self) -> bool {
        matches!(self.state, ClientState::Established(_)) && self.auth.phase() == AuthPhase::Online
    }

    fn seal_control_json(&mut self, msg: &Value) -> Result<OutboundFrame, JsError> {
        let channel = self.state.authorized_channel(&self.auth)?;
        if self.caps.binary {
            let wire = channel
                .seal_binary_json(&self.conn, msg, self.caps)
                .map_err(js_err)?;
            Ok(OutboundFrame::binary(wire))
        } else {
            let wire = channel
                .seal_frame_json(&self.conn, msg, self.caps)
                .map_err(js_err)?;
            Ok(OutboundFrame::text(wire))
        }
    }

    fn seal_presence(&mut self, active: bool) -> Result<OutboundFrame, JsError> {
        let msg = json!({ "kind": "presence", "active": active });
        self.seal_control_json(&msg)
    }

    fn seal_notice_ack(&mut self, id: String, handled: bool) -> Result<OutboundFrame, JsError> {
        if id.is_empty() {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "无效的协议字段"));
        }
        let msg = json!({ "kind": "notice_ack", "id": id, "handled": handled });
        self.seal_control_json(&msg)
    }

    fn begin_rpc(
        &mut self,
        id: String,
        route: String,
        body: Value,
    ) -> Result<OutboundStart, JsError> {
        let mut payload = json!({ "id": id, "route": route });
        payload["body"] = body;
        if self.caps.binary {
            let plaintext = encode_binary_json(&payload, self.caps).map_err(protocol_js_err)?;
            return self.stage_or_seal_binary(plaintext);
        }
        let bytes = encode_text_json(&payload, self.caps).map_err(protocol_js_err)?;
        self.stage_or_seal_text(bytes)
    }

    fn begin_binary_rpc(
        &mut self,
        id: String,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
    ) -> Result<OutboundStart, JsError> {
        let mut meta_obj = match meta {
            Value::Object(map) => map,
            Value::Null => serde_json::Map::new(),
            _ => {
                return Err(js_err_code(
                    "ERR_INVALID_ARGUMENT",
                    "业务消息格式或长度无效",
                ));
            }
        };
        if self.caps.binary {
            meta_obj.insert("route".to_owned(), Value::String(route));
            let plaintext = encode_binary_rpc_request(&id, &Value::Object(meta_obj), &bytes)
                .map_err(protocol_js_err)?;
            return self.stage_or_seal_binary(plaintext);
        }
        meta_obj.remove("route");
        meta_obj.insert("data".to_owned(), Value::String(base64_encode(&bytes)));
        self.begin_rpc(id, route, Value::Object(meta_obj))
    }

    fn begin_file_upload(
        &mut self,
        id: String,
        name: String,
        mime: String,
        source: crate::PickedBlob,
    ) -> Result<Option<OutboundStart>, JsError> {
        let Some(bytes) = source.bytes else {
            return Ok(None);
        };
        if !self.caps.binary {
            return Ok(None);
        }
        self.state.authorized_channel(&self.auth)?;
        if bytes.len() > crate::max_attachment_bytes_for(&name, &mime) {
            return Err(js_err_code(
                "ERR_INVALID_ARGUMENT",
                crate::attachment_size_limit_error(&name, &mime),
            ));
        }
        let meta = json!({ "route": "/attachments/upload", "name": name, "mime": mime });
        let mut header = encode_binary_rpc_request(&id, &meta, &[]).map_err(protocol_js_err)?;
        if header.len() + bytes.len() <= CHUNK_BYTES {
            header.extend_from_slice(&bytes);
            return self.stage_or_seal_binary(header).map(Some);
        }
        self.stage_binary_stream(header, bytes).map(Some)
    }

    fn next_chunk_frame(&mut self, stream: String) -> Result<Option<OutboundFrame>, JsError> {
        let channel = self.state.authorized_channel(&self.auth)?;
        let Some(staged) = self.outbound.get_mut(&stream) else {
            return Ok(None);
        };
        let (frame, finished) = match staged {
            StagedOutbound::Binary(s) => (
                s.next_binary_frame(channel, &self.conn)
                    .map_err(js_err)?
                    .map(OutboundFrame::binary),
                s.is_finished(),
            ),
            StagedOutbound::Text(s) => (
                s.next_encrypted_frame(channel, &self.conn)
                    .map_err(js_err)?
                    .map(OutboundFrame::text),
                s.is_finished(),
            ),
        };
        if finished {
            self.outbound.remove(&stream);
        }
        Ok(frame)
    }

    fn abort_outbound(&mut self, stream: String) -> Result<OutboundFrame, JsError> {
        let staged = self.outbound.remove(&stream);
        let channel = self.state.authorized_channel(&self.auth)?;
        let use_binary = staged.map_or(self.caps.binary, |s| !matches!(s, StagedOutbound::Text(_)));
        if use_binary {
            let wire = channel
                .seal_binary_abort(&self.conn, &stream)
                .map_err(js_err)?;
            Ok(OutboundFrame::binary(wire))
        } else {
            let msg = abort_message(&stream).map_err(js_err)?;
            let wire = channel.seal_frame_wire(&self.conn, &msg).map_err(js_err)?;
            Ok(OutboundFrame::text(wire))
        }
    }

    fn receive_raw(&mut self, raw: String) -> Result<IncomingAction, JsError> {
        if matches!(self.state, ClientState::Closed) {
            return Err(js_err_code("ERR_SESSION_CLOSED", "连接已断开"));
        }
        if raw.len() > FRAME_BYTES {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "中继消息无效"));
        }
        let env: Value = serde_json::from_str(&raw).map_err(protocol_js_err)?;
        if !env.is_object() {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "中继消息无效"));
        }
        let kind = env.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "pong" {
            return Ok(IncomingAction::noop());
        }
        if kind == "ping" {
            let wire =
                json!({ "kind": "pong", "ts": env.get("ts").cloned().unwrap_or(Value::Null) })
                    .to_string();
            if wire.len() > FRAME_BYTES {
                return Err(js_err_code("ERR_INVALID_ARGUMENT", "消息超出限制"));
            }
            return Ok(IncomingAction::reply(vec![wire]));
        }
        if env.get("conn").and_then(Value::as_str) != Some(self.conn.as_str()) {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "连接标识不匹配"));
        }
        if kind == "peer_state" {
            if env.get("online").and_then(Value::as_bool) == Some(true) {
                return Ok(IncomingAction::noop());
            }
            return Err(js_err_code("ERR_SESSION_CLOSED", "PC 已离线"));
        }
        if kind == "handshake" && matches!(self.state, ClientState::Handshaking(_)) {
            let prev = std::mem::replace(&mut self.state, ClientState::Closed);
            let ClientState::Handshaking(handshake) = prev else {
                unreachable!();
            };
            let data = env
                .get("data")
                .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "无效的握手响应"))?;
            let mut established = handshake.accept_ack(data).map_err(protocol_js_err)?;
            let open_wire =
                json!({ "kind": "handshake", "conn": self.conn, "data": established.open() })
                    .to_string();
            if open_wire.len() > FRAME_BYTES {
                return Err(js_err_code("ERR_INVALID_ARGUMENT", "消息超出限制"));
            }
            let mut peer_caps = PeerCaps::none();
            peer_caps.mux = true;
            let proof = json!({
                "kind": "client_proof",
                "sig": established.client_sig(),
                "device_name": "Avalonz 手机",
                "caps": merge_cap_names(TransportCaps::all(), peer_caps),
            });
            let proof_wire = established
                .channel_mut()
                .seal_frame_wire(&self.conn, &proof)
                .map_err(protocol_js_err)?;
            self.host_pk = Some(established.host_pk().to_owned());
            self.sas_code = Some(established.code().to_owned());
            self.state = ClientState::Established(established.into_channel());
            let mut reply = IncomingAction::reply(vec![open_wire, proof_wire]);
            reply.host_pk = self.host_pk.clone();
            return Ok(reply);
        }
        if kind != "frame" {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "握手顺序无效"));
        }
        let ClientState::Established(channel) = &mut self.state else {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "握手顺序无效"));
        };
        let data = env
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "无效的加密记录"))?;
        let raw_bytes = channel.open_bytes(data).map_err(protocol_js_err)?;

        if self.auth.phase() != AuthPhase::Online {
            let msg = decode_text_json_frame(&raw_bytes, TransportCaps::none())
                .map_err(protocol_js_err)?;
            return match self.auth.accept(&msg).map_err(protocol_js_err)? {
                AuthOutcome::Pending => Ok(IncomingAction::pending(self.sas_code.clone())),
                AuthOutcome::Online { pc_name, caps } => {
                    let action =
                        IncomingAction::online(&self.pc, self.host_pk.clone(), pc_name, msg)
                            .inspect_err(|_| self.close())?;
                    self.caps = caps;
                    Ok(action)
                }
            };
        }

        let Some(msg) = self
            .chunks
            .receive_text_frame(&raw_bytes, self.caps, Instant::now())
            .map_err(protocol_js_err)?
        else {
            return Ok(IncomingAction::noop());
        };
        dispatch_client_json(msg)
    }

    fn receive_binary(&mut self, raw: Vec<u8>) -> Result<IncomingAction, JsError> {
        let channel = self.state.authorized_channel(&self.auth)?;
        let plaintext = channel
            .open_binary_frame(&self.conn, &raw)
            .map_err(protocol_js_err)?;
        let Some(payload) = self
            .chunks
            .receive_binary(&plaintext, self.caps, Instant::now())
            .map_err(protocol_js_err)?
        else {
            return Ok(IncomingAction::noop());
        };
        match payload {
            BinaryPayload::RpcResponse { id, payload } => {
                Ok(IncomingAction::rpc_binary_result(id, payload))
            }
            BinaryPayload::Json(msg) => dispatch_client_json(msg),
            BinaryPayload::RpcRequest { .. } => {
                Err(js_err_code("ERR_INVALID_ARGUMENT", "未知的业务消息"))
            }
        }
    }

    fn close(&mut self) {
        self.state = ClientState::Closed;
        self.caps = TransportCaps::none();
        self.chunks.clear();
        self.outbound.clear();
    }

    fn stage_or_seal_binary(&mut self, plaintext: Vec<u8>) -> Result<OutboundStart, JsError> {
        let channel = self.state.authorized_channel(&self.auth)?;
        if plaintext.len() <= CHUNK_BYTES {
            let wire = channel
                .seal_binary_frame(&self.conn, &plaintext)
                .map_err(js_err)?;
            return Ok(OutboundStart {
                frame: None,
                binary_frame: Some(wire),
                stream: None,
                total_chunks: 1,
            });
        }
        self.stage_binary_stream(Vec::new(), plaintext.into())
    }

    fn stage_binary_stream(
        &mut self,
        header: Vec<u8>,
        bytes: nsh_core::ImageData,
    ) -> Result<OutboundStart, JsError> {
        let stream_id = random_hex(16).map_err(js_err)?;
        let outbound =
            OutboundStream::with_prefix(stream_id.clone(), header, bytes).map_err(js_err)?;
        let total_chunks = outbound.total() as u32;
        self.outbound
            .insert(stream_id.clone(), StagedOutbound::Binary(outbound));
        Ok(OutboundStart {
            frame: None,
            binary_frame: None,
            stream: Some(stream_id),
            total_chunks,
        })
    }

    fn stage_or_seal_text(&mut self, bytes: Vec<u8>) -> Result<OutboundStart, JsError> {
        let channel = self.state.authorized_channel(&self.auth)?;
        if bytes.len() <= CHUNK_BYTES {
            let frame = channel
                .seal_frame_bytes(&self.conn, &bytes)
                .map_err(js_err)?;
            return Ok(OutboundStart {
                frame: Some(frame),
                binary_frame: None,
                stream: None,
                total_chunks: 1,
            });
        }
        let stream_id = random_hex(16).map_err(js_err)?;
        let outbound = OutboundStream::new(stream_id.clone(), bytes).map_err(js_err)?;
        let total_chunks = outbound.total() as u32;
        self.outbound
            .insert(stream_id.clone(), StagedOutbound::Text(outbound));
        Ok(OutboundStart {
            frame: None,
            binary_frame: None,
            stream: Some(stream_id),
            total_chunks,
        })
    }
}

#[derive(Debug, Clone)]
struct SessionSnapshot {
    closed: bool,
    authorized: bool,
    caps: TransportCaps,
    host_pk: Option<String>,
    sas_code: Option<String>,
}

impl SessionSnapshot {
    fn initial() -> Self {
        Self {
            closed: false,
            authorized: false,
            caps: TransportCaps::none(),
            host_pk: None,
            sas_code: None,
        }
    }
}

struct ClientSessionShared {
    inner: Arc<AsyncMutex<ClientSessionInner>>,
    snapshot: StdMutex<SessionSnapshot>,
    expire_pending: AtomicBool,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ClientSessionShared>();
};

impl ClientSessionShared {
    fn new(inner: ClientSessionInner) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(AsyncMutex::new(inner)),
            snapshot: StdMutex::new(SessionSnapshot::initial()),
            expire_pending: AtomicBool::new(false),
        })
    }

    fn with_snapshot<R>(&self, f: impl FnOnce(&SessionSnapshot) -> R) -> R {
        let snap = self
            .snapshot
            .lock()
            .expect("session snapshot lock poisoned");
        f(&snap)
    }

    fn is_closed(&self) -> bool {
        self.with_snapshot(|snap| snap.closed)
    }

    fn mark_closed(&self) {
        {
            let mut snap = self
                .snapshot
                .lock()
                .expect("session snapshot lock poisoned");
            snap.closed = true;
            snap.authorized = false;
            snap.caps = TransportCaps::none();
        }
        if let Ok(mut guard) = self.inner.try_lock() {
            guard.close();
        }
    }

    fn finalize_if_closed(&self) {
        if self.is_closed()
            && let Ok(mut guard) = self.inner.try_lock()
        {
            guard.close();
        }
    }

    fn apply_pending_expire(&self, inner: &mut ClientSessionInner) {
        if self.expire_pending.swap(false, Ordering::AcqRel) {
            inner.chunks.expire(Instant::now());
        }
    }

    fn expire_chunks(&self) {
        self.expire_pending.store(true, Ordering::Release);
        if let Ok(mut guard) = self.inner.try_lock() {
            self.apply_pending_expire(&mut guard);
        }
    }

    fn run_locked<T>(
        &self,
        inner: &mut ClientSessionInner,
        op: impl FnOnce(&mut ClientSessionInner) -> Result<T, JsError>,
    ) -> Result<T, JsError> {
        let was_closed = self.is_closed();
        if was_closed {
            inner.close();
        }
        self.apply_pending_expire(inner);
        let result = op(inner);
        self.apply_pending_expire(inner);
        let closed_now = {
            let mut snap = self
                .snapshot
                .lock()
                .expect("session snapshot lock poisoned");
            if snap.closed {
                true
            } else {
                snap.closed = matches!(inner.state, ClientState::Closed);
                snap.authorized = inner.authorized();
                snap.caps = inner.caps;
                if snap.host_pk != inner.host_pk {
                    snap.host_pk = inner.host_pk.clone();
                }
                if snap.sas_code != inner.sas_code {
                    snap.sas_code = inner.sas_code.clone();
                }
                false
            }
        };
        if closed_now {
            inner.close();
            if !was_closed {
                return Err(js_err_code("ERR_SESSION_CLOSED", "连接已断开"));
            }
        }
        result
    }

    fn run_sync<T>(
        &self,
        op: impl FnOnce(&mut ClientSessionInner) -> Result<T, JsError>,
    ) -> Result<T, JsError> {
        let mut guard = self
            .inner
            .try_lock()
            .map_err(|_| js_err_code("ERR_BUSY", "会话正忙，请使用异步方法"))?;
        let result = self.run_locked(&mut guard, op);
        drop(guard);
        self.finalize_if_closed();
        result
    }
}

/// JS cancellation signal scoped to one native remote operation.
#[derive(Default)]
pub struct SessionAbortSignal(pub(crate) watch::Sender<bool>);

impl SessionAbortSignal {
    pub(crate) fn subscribe(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }

    pub(crate) fn is_aborted(&self) -> bool {
        *self.0.borrow()
    }
}

impl JsValue for SessionAbortSignal {
    fn ts_type(_: &mut TsTypes) -> String {
        "AbortSignal".into()
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        let aborted = bool::from_js(value.field("aborted")?.get())?;
        let signal = watch::Sender::new(aborted);
        if !aborted {
            let host = value.host();
            let sender = signal.clone();
            let listener = JsOwned::new(
                host,
                host.new_function(Box::new(move || {
                    sender.send_replace(true);
                }))?,
            );
            let event = JsOwned::new(host, host.new_string("abort")?);
            let options = json!({ "once": true }).to_js(host)?;
            value.invoke(
                "addEventListener",
                &[event.get(), listener.get(), options.get()],
            )?;
        }
        Ok(Self(signal))
    }

    fn to_js<'a>(&self, _: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        Err(PropError("AbortSignal is input only".into()))
    }
}

/// Stateful client-side `workbench/1` E2EE session handling handshake, auth, and chunking.
pub(crate) struct ClientSession {
    conn: String,
    hello_wire: String,
    shared: Arc<ClientSessionShared>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ClientSession>();
};

#[allow(dead_code)]
impl ClientSession {
    /// Creates a new client session with OS-random connection ID, ephemeral key, and salt.
    pub(crate) fn new(
        device_id: String,
        seed_hex: String,
        pc: String,
        invite: String,
        pinned_host_pk: Option<String>,
    ) -> Result<Self, JsError> {
        let conn = random_hex(16).map_err(js_err)?;
        let handshake = ClientHandshake::start(
            &device_id,
            &seed_hex,
            &pc,
            &conn,
            &invite,
            pinned_host_pk.as_deref(),
        )
        .map_err(protocol_js_err)?;
        Self::from_handshake(pc, handshake)
    }

    /// Connection identifier bound to this session.
    pub(crate) fn conn(&self) -> String {
        self.conn.clone()
    }

    /// Whether the PC host has authorized this session for business RPC traffic.
    pub(crate) fn authorized(&self) -> bool {
        self.shared.with_snapshot(|snap| snap.authorized)
    }

    /// Negotiated transport capabilities once authorized.
    pub(crate) fn caps(&self) -> TransportCaps {
        self.shared.with_snapshot(|snap| snap.caps)
    }

    /// Whether bidirectional binary framing was negotiated with the PC host.
    pub(crate) fn binary(&self) -> bool {
        self.shared.with_snapshot(|snap| snap.caps.binary)
    }

    /// Whether pre-encryption raw deflate compression was negotiated with the PC host.
    pub(crate) fn deflate(&self) -> bool {
        self.shared.with_snapshot(|snap| snap.caps.deflate)
    }

    /// Whether encrypted session notice delivery was negotiated with the PC host.
    pub(crate) fn notice(&self) -> bool {
        self.shared.with_snapshot(|snap| snap.caps.notice)
    }

    /// Verified Ed25519 public key of the connected PC host once handshake completes.
    pub(crate) fn host_pk(&self) -> Option<String> {
        self.shared.with_snapshot(|snap| snap.host_pk.clone())
    }

    /// Six-digit SAS verification code once handshake completes.
    pub(crate) fn sas_code(&self) -> Option<String> {
        self.shared.with_snapshot(|snap| snap.sas_code.clone())
    }

    /// Returns the serialized `handshake` relay envelope containing the client `hello`.
    pub(crate) fn hello_envelope(&self) -> Result<String, JsError> {
        if self.shared.is_closed() {
            return Err(js_err_code("ERR_SESSION_CLOSED", "连接已断开"));
        }
        Ok(self.hello_wire.clone())
    }

    /// Releases an incomplete inbound stream once its deadline has passed.
    pub(crate) fn expire_chunks(&mut self) {
        self.shared.expire_chunks();
    }

    /// Returns a serialized relay `ping` envelope for timestamp `ts`.
    pub(crate) fn ping_envelope(&self, ts: f64) -> String {
        let ts_val = if ts.is_finite() && ts.fract() == 0.0 && ts >= 0.0 && ts <= u64::MAX as f64 {
            json!(ts as u64)
        } else {
            json!(ts)
        };
        json!({ "kind": "ping", "ts": ts_val }).to_string()
    }

    /// Pops and encrypts the next highest-priority frame from `scheduler` in strict AEAD order.
    pub(crate) fn next_scheduled_frame(
        &mut self,
        scheduler: &mut OutboundScheduler,
    ) -> Result<Option<(PriorityClass, WireFrame)>, JsError> {
        self.shared.run_sync(|inner| {
            let channel = inner.state.authorized_channel(&inner.auth)?;
            scheduler
                .next_client_frame(channel, &inner.conn)
                .map_err(protocol_js_err)
        })
    }

    /// Encrypts a `presence` heartbeat control frame using negotiated transport capabilities.
    pub(crate) fn seal_presence(&mut self, active: bool) -> Result<OutboundFrame, JsError> {
        self.shared.run_sync(|inner| inner.seal_presence(active))
    }

    /// Encrypts a `notice_ack` receipt control frame using negotiated transport capabilities.
    pub(crate) fn seal_notice_ack(
        &mut self,
        id: String,
        handled: bool,
    ) -> Result<OutboundFrame, JsError> {
        self.shared
            .run_sync(|inner| inner.seal_notice_ack(id, handled))
    }

    /// Starts sending an RPC request, encrypting inline if `<= 256 KiB` or staging chunks lazily.
    pub(crate) fn begin_rpc(
        &mut self,
        id: String,
        route: String,
        body: Value,
    ) -> Result<OutboundStart, JsError> {
        self.shared
            .run_sync(|inner| inner.begin_rpc(id, route, body))
    }

    /// Starts sending a binary RPC request, using `BINARY_RPC_REQ_TAG` + binary chunks when `binary`
    /// is negotiated, or falling back to JSON Base64 otherwise.
    pub(crate) fn begin_binary_rpc(
        &mut self,
        id: String,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
    ) -> Result<OutboundStart, JsError> {
        self.shared
            .run_sync(|inner| inner.begin_binary_rpc(id, route, meta, bytes))
    }

    /// Starts an upload from the picker's shared native bytes. A missing blob uses the caller's fallback.
    pub(crate) fn begin_file_upload(
        &mut self,
        id: String,
        name: String,
        mime: String,
        source: crate::PickedBlob,
    ) -> Result<Option<OutboundStart>, JsError> {
        self.shared
            .run_sync(|inner| inner.begin_file_upload(id, name, mime, source))
    }

    /// Encrypts the next 256 KiB chunk of `stream` with the current outbound sequence number.
    pub(crate) fn next_chunk_frame(
        &mut self,
        stream: String,
    ) -> Result<Option<OutboundFrame>, JsError> {
        self.shared.run_sync(|inner| inner.next_chunk_frame(stream))
    }

    /// Aborts a staged outbound chunk stream and encrypts the matching `abort` control frame.
    pub(crate) fn abort_outbound(&mut self, stream: String) -> Result<OutboundFrame, JsError> {
        self.shared.run_sync(|inner| inner.abort_outbound(stream))
    }

    /// Processes a raw text frame received from the relay WebSocket.
    pub(crate) fn receive_raw(&mut self, raw: String) -> Result<IncomingAction, JsError> {
        self.shared.run_sync(|inner| inner.receive_raw(raw))
    }

    /// Processes a raw binary frame received from the relay WebSocket.
    pub(crate) fn receive_binary(&mut self, raw: Vec<u8>) -> Result<IncomingAction, JsError> {
        self.shared.run_sync(|inner| inner.receive_binary(raw))
    }

    /// Drops and zeroizes active cryptographic keys and clears buffered streams.
    pub(crate) fn close(&mut self) {
        self.shared.mark_closed();
    }

    fn from_handshake(pc: String, handshake: ClientHandshake) -> Result<Self, JsError> {
        let conn = handshake.conn().to_owned();
        let hello_wire =
            json!({ "kind": "handshake", "conn": conn, "data": handshake.hello() }).to_string();
        if hello_wire.len() > FRAME_BYTES {
            return Err(js_err_code("ERR_INVALID_ARGUMENT", "消息超出限制"));
        }
        let mode = handshake.mode();
        let inner = ClientSessionInner {
            pc,
            conn: conn.clone(),
            state: ClientState::Handshaking(handshake),
            auth: AuthorizationState::new(mode),
            caps: TransportCaps::none(),
            host_pk: None,
            sas_code: None,
            chunks: ChunkReceiver::new(),
            outbound: BTreeMap::new(),
        };
        Ok(Self {
            conn,
            hello_wire,
            shared: ClientSessionShared::new(inner),
        })
    }
}

