//! Native mobile remote client actor unifying multipath WS/TLS transport, E2EE, priority mux,
//! direct offline cache persistence, and one-shot pairing.

use crate::{
    cache::{CacheInner, CacheWriteOp, NativeOfflineCache, is_cacheable_op},
    connection::{
        ConnectionContext, ConnectionEvent, ConnectionEventKind, ConnectionMode, ConnectionRoutes,
        NativeConnection, now as conn_now_ms,
    },
    lan_discovery::{self, LanDiscoveredPeer},
    session::{ClientSession, IncomingAction, RemoteNotice, SessionAbortSignal, js_err, js_err_code},
};
use futures_util::{SinkExt, StreamExt};
use nsh_core::{
    access::Access,
    element::{Instance, JsHost, JsOwned, PropError, RefuseConnections, Ret, System, TsTypes},
    prelude::*,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc, oneshot},
    task::JoinHandle,
    time::{self, Instant},
};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
    tungstenite::{
        Message,
        client::IntoClientRequest,
        http::HeaderValue,
        protocol::WebSocketConfig,
    },
};
use workbench_protocol::{
    CHUNK_BYTES, DISCONNECT_SECS, FRAME_BYTES, OutboundScheduler, PAIR_TTL_SECONDS, PriorityClass,
    WireFrame, base64_encode, build_client_ws_url, build_direct_client_ws_url, decode_lower_hex,
    encode_binary_rpc_request, random_hex,
};

type WsSocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(60);
const MEDIA_RPC_TIMEOUT: Duration = Duration::from_secs(180);
const MEDIA_PREVIEW_CACHE_MAX_BYTES: u64 = 200 * 1024 * 1024;
const MEDIA_PREVIEW_CACHE_MAX_FILES: usize = 32;
const LAN_PAIR_INIT_TIMEOUT: Duration = Duration::from_secs(10);
const LAN_AUTH_TIMEOUT: Duration = Duration::from_millis(2_500);
const PAIRING_SILENCE_TIMEOUT: Duration = Duration::from_secs(DISCONNECT_SECS);
const PAIRING_TTL_TIMEOUT: Duration = Duration::from_secs(PAIR_TTL_SECONDS);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const WS_WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const WS_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_EVENT_BATCH: usize = 64;

static SHARED_TLS_CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
static SHARED_RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("workbench-mobile-io")
        .enable_all()
        .build()
        .expect("mobile shared tokio runtime")
});

/// Returns the crate-shared `rustls::ClientConfig` initialized once with `ring` and `webpki-roots`.
pub(crate) fn shared_tls_config() -> Arc<rustls::ClientConfig> {
    Arc::clone(SHARED_TLS_CONFIG.get_or_init(|| {
        #[allow(deprecated)]
        let provider = rustls::crypto::CryptoProvider::get_default()
            .cloned()
            .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
        let mut root_store = rustls::RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports default TLS versions")
            .with_root_certificates(root_store)
            .with_no_client_auth();
        Arc::new(config)
    }))
}

/// Returns a multi-thread Tokio runtime handle, preferring the `nsh-core` host multi-thread handle
/// and falling back to the single crate-wide `LazyLock<Runtime>` in tests or non-async callers.
pub(crate) fn shared_runtime_handle() -> tokio::runtime::Handle {
    if let Ok(handle) = tokio::runtime::Handle::try_current()
        && handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
    {
        return handle;
    }
    SHARED_RUNTIME.handle().clone()
}

/// Paired PC connection record exchanged across JS and Rust.
#[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
#[non_exhaustive]
pub struct RemoteBinding {
    /// Target host PC identifier.
    pub pc: String,
    /// Relay `wss://.../ws` URL, or primary direct endpoint when relay is disabled.
    pub url: String,
    /// Hex-encoded 32-byte relay client ticket (empty for direct-only bindings).
    #[prop(default)]
    pub tk: String,
    /// Verified Ed25519 public key of the host PC.
    pub host_pk: String,
    /// Display name of the host PC.
    #[prop(default)]
    pub name: String,
    /// Known direct `ws://` / `wss://` LAN endpoints for multipath handover.
    #[prop(skip_none)]
    pub direct_endpoints: Option<Vec<String>>,
}

impl RemoteBinding {
    fn has_relay(&self) -> bool {
        !self.tk.is_empty()
            && self
                .url
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("wss://"))
    }

    fn direct_addresses(&self) -> Vec<String> {
        let mut addresses = self.direct_endpoints.clone().unwrap_or_default();
        if !self.has_relay() && !self.url.is_empty() && !addresses.contains(&self.url) {
            addresses.push(self.url.clone());
        }
        addresses
    }

    fn to_connection_routes(&self) -> ConnectionRoutes {
        ConnectionRoutes {
            pc: self.pc.clone(),
            host_pk: self.host_pk.clone(),
            direct_endpoints: self.direct_addresses(),
            relay_url: self.has_relay().then(|| self.url.clone()),
        }
    }
}

/// Active transport route reported when a workspace or pairing session goes online.
#[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
#[non_exhaustive]
pub struct RemoteActiveRoute {
    /// Active transport mode (`"direct"` or `"relay"`).
    pub mode: String,
    /// Endpoint URL of the active transport.
    pub url: String,
}

impl RemoteActiveRoute {
    fn from_mode(mode: ConnectionMode, url: String) -> Self {
        Self {
            mode: match mode {
                ConnectionMode::Direct => "direct".to_owned(),
                ConnectionMode::Relay => "relay".to_owned(),
            },
            url,
        }
    }
}

/// Lifecycle, network, keep-alive, and optional binding update for a workspace client.
#[derive(Debug, Clone, Default, JsObject)]
#[non_exhaustive]
pub struct RemoteWorkspaceContext {
    /// Whether the app is currently in the active foreground state.
    pub active: bool,
    /// Whether the OS reports network connectivity.
    pub online: bool,
    /// Network interface kind (`"wifi"`, `"cellular"`, `"none"`, etc.).
    pub network_kind: String,
    /// Keep connection alive indefinitely in background (e.g., active notifications + jobs).
    #[prop(default)]
    pub keep_alive: bool,
    /// Extended 5-minute background grace window for active interactive terminals.
    #[prop(default)]
    pub terminal_keep_alive: bool,
    /// Optional external binding replacement (e.g., renewed credentials).
    #[prop(skip_none)]
    pub binding: Option<RemoteBinding>,
}

/// Initialization config for persistent workspace mode (`NativeRemoteClient.openWorkspace`).
#[derive(Debug, Clone, Default, JsObject)]
#[non_exhaustive]
pub struct WorkspaceClientConfig {
    /// Client device identifier.
    pub device_id: String,
    /// Hex-encoded 32-byte Ed25519 client identity seed.
    pub seed_hex: String,
    /// Target paired PC binding.
    pub binding: RemoteBinding,
    /// Initial lifecycle and network context snapshot.
    pub context: RemoteWorkspaceContext,
}

/// Initialization config for one-shot pairing mode (`NativeRemoteClient.openPairing`).
#[derive(Debug, Clone, Default, JsObject)]
#[non_exhaustive]
pub struct PairingClientConfig {
    /// Client device identifier.
    pub device_id: String,
    /// Hex-encoded 32-byte Ed25519 client identity seed.
    pub seed_hex: String,
    /// Pairing transport mode (`"relay"` or `"lan"`).
    pub mode: String,
    /// Target host PC identifier.
    pub pc: String,
    /// Optional fallback display name (used by LAN discovery).
    #[prop(default)]
    pub name: String,
    /// Relay `wss://.../ws` URL or LAN `ws://.../ws` endpoint.
    pub url: String,
    /// Relay client ticket (required when `mode == "relay"`).
    #[prop(default)]
    pub tk: String,
    /// One-time invite hex token (used for relay pairing).
    #[prop(default)]
    pub invite: String,
    /// 16-hex host public key fingerprint (used when `mode == "lan"`).
    #[prop(default)]
    pub pk_fingerprint: String,
    /// Optional pinned host Ed25519 public key when re-verifying a known PC.
    #[prop(skip_none)]
    pub pinned_host_pk: Option<String>,
    /// Initial foreground presence state.
    #[prop(default)]
    pub active: bool,
}

/// Discriminant for events pushed from [`NativeRemoteClient`] to JS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
pub enum RemoteEventKind {
    /// Connection status transition (`connecting` / `reconnecting` / `online` / `offline`).
    #[default]
    Status,
    /// Updated PC binding credentials or direct endpoints.
    Binding,
    /// Invalidated repository or workspace topic.
    Topic,
    /// Live terminal output/state/closed/resync event.
    Terminal,
    /// Live chat stream delta/reset/done/clear event.
    Stream,
    /// Remote notification delivered from the host PC.
    Notice,
    /// Six-digit SAS verification code during interactive pairing.
    Pending,
    /// Pairing completed with an authorized binding and route.
    Online,
    /// Fatal or user-visible error message.
    Error,
    /// App entered background (flush pending UI topic timers / caches).
    Background,
    /// App returned to foreground on an active connection.
    Resume,
}

/// Event emitted by [`NativeRemoteClient::next_events`].
#[derive(Debug, Clone, Default, JsObject)]
#[non_exhaustive]
pub struct RemoteEvent {
    /// Event category.
    pub kind: RemoteEventKind,
    /// Status value when `kind == Status` (`"connecting"`, `"reconnecting"`, `"online"`, `"offline"`).
    #[prop(skip_none)]
    pub status: Option<String>,
    /// Active route when `kind == Status` (`online`) or `kind == Online`.
    #[prop(skip_none)]
    pub route: Option<RemoteActiveRoute>,
    /// Updated or newly paired binding when `kind == Binding` or `kind == Online`.
    #[prop(skip_none)]
    pub binding: Option<RemoteBinding>,
    /// Topic name when `kind == Topic`.
    #[prop(skip_none)]
    pub topic: Option<String>,
    /// Terminal event payload when `kind == Terminal`.
    #[prop(skip_none)]
    pub terminal: Option<Value>,
    /// Live chat stream event payload when `kind == Stream`.
    #[prop(skip_none)]
    pub stream: Option<Value>,
    /// Delivered notification when `kind == Notice`.
    #[prop(skip_none)]
    pub notice: Option<RemoteNotice>,
    /// SAS code when `kind == Pending`, or structured error code when `kind == Error`.
    #[prop(skip_none)]
    pub code: Option<String>,
    /// User-facing error message when `kind == Error`.
    #[prop(skip_none)]
    pub message: Option<String>,
    /// Denied capability name when `kind == Error` and `code == "ERR_ACCESS_DENIED"`.
    #[prop(skip_none)]
    pub permission: Option<String>,
    /// Denied resource URI when `kind == Error` and `code == "ERR_ACCESS_DENIED"`.
    #[prop(skip_none)]
    pub resource: Option<String>,
    /// Whether an `online` status event replaced an already-online link (e.g. relay -> direct).
    #[prop(skip_none)]
    pub handover: Option<bool>,
}

impl RemoteEvent {
    fn status(status: &str, route: Option<RemoteActiveRoute>, handover: bool) -> Self {
        Self {
            kind: RemoteEventKind::Status,
            status: Some(status.to_owned()),
            route,
            handover: handover.then_some(true),
            ..Self::default()
        }
    }

    fn binding(binding: RemoteBinding) -> Self {
        Self {
            kind: RemoteEventKind::Binding,
            binding: Some(binding),
            ..Self::default()
        }
    }

    fn topic(topic: String) -> Self {
        Self {
            kind: RemoteEventKind::Topic,
            topic: Some(topic),
            ..Self::default()
        }
    }

    fn terminal(event: Value) -> Self {
        Self {
            kind: RemoteEventKind::Terminal,
            terminal: Some(event),
            ..Self::default()
        }
    }

    fn stream(event: Value) -> Self {
        Self {
            kind: RemoteEventKind::Stream,
            stream: Some(event),
            ..Self::default()
        }
    }

    fn notice(notice: RemoteNotice) -> Self {
        Self {
            kind: RemoteEventKind::Notice,
            notice: Some(notice),
            ..Self::default()
        }
    }

    fn pending(code: String) -> Self {
        Self {
            kind: RemoteEventKind::Pending,
            code: Some(code),
            ..Self::default()
        }
    }

    fn online(binding: RemoteBinding, route: RemoteActiveRoute) -> Self {
        Self {
            kind: RemoteEventKind::Online,
            binding: Some(binding),
            route: Some(route),
            ..Self::default()
        }
    }

    fn error(
        code: Option<String>,
        message: String,
        permission: Option<String>,
        resource: Option<String>,
    ) -> Self {
        Self {
            kind: RemoteEventKind::Error,
            code: code.filter(|s| !s.is_empty()),
            message: Some(message),
            permission,
            resource,
            ..Self::default()
        }
    }

    fn background() -> Self {
        Self {
            kind: RemoteEventKind::Background,
            ..Self::default()
        }
    }

    fn resume() -> Self {
        Self {
            kind: RemoteEventKind::Resume,
            ..Self::default()
        }
    }
}

/// RPC response crossing to JS without copying binary preview payloads onto the JS heap.
#[derive(Debug)]
pub enum RpcReplyValue {
    /// Decoded JSON RPC result.
    Json(Value),
    /// Native `ImageData`-backed image preview delivered as `{ mime, blob }` (zero JS-heap copy).
    ImagePreview {
        mime: String,
        data: nsh_core::ImageData,
    },
    /// Raw binary payload for non-preview binary RPC responses.
    Binary(Vec<u8>),
}

impl Ret for RpcReplyValue {
    fn ts_type(_types: &mut TsTypes) -> String {
        "unknown".into()
    }

    fn into_js<'a>(self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        match self {
            Self::Json(value) => value.to_js(host),
            Self::Binary(bytes) => bytes.to_js(host),
            Self::ImagePreview { mime, data } => {
                let obj = JsOwned::new(host, host.new_object()?);
                let mime_val = JsOwned::new(host, host.new_string(&mime)?);
                host.set_field(obj.get().raw(), "mime", mime_val.into_raw())?;
                match host.new_blob(&data, &mime) {
                    Ok(blob_raw) => {
                        let blob = JsOwned::new(host, blob_raw);
                        host.set_field(obj.get().raw(), "blob", blob.into_raw())?;
                    }
                    Err(_) => {
                        let data_url = format!("data:{mime};base64,{}", base64_encode(&data));
                        let url_val = JsOwned::new(host, host.new_string(&data_url)?);
                        host.set_field(obj.get().raw(), "dataUrl", url_val.into_raw())?;
                    }
                }
                Ok(obj)
            }
        }
    }
}

fn rpc_timeout_for(route: &str, payload_bytes: usize) -> Duration {
    if route == "/attachments/media"
        || route == "/attachments/upload"
        || payload_bytes > crate::MAX_ATTACHMENT_BYTES
    {
        MEDIA_RPC_TIMEOUT
    } else {
        DEFAULT_RPC_TIMEOUT
    }
}

fn media_path_to_file_url(path: &Path) -> Result<String, JsError> {
    let resolved = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .map_err(|e| js_err(format!("解析媒体缓存路径失败: {e}")))?;
    #[cfg(windows)]
    let normalized = {
        let raw = resolved.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\")
            && !stripped.starts_with(r"UNC\")
        {
            PathBuf::from(stripped)
        } else {
            resolved
        }
    };
    #[cfg(not(windows))]
    let normalized = resolved;
    url::Url::from_file_path(&normalized)
        .map(String::from)
        .map_err(|()| js_err("无法构造媒体文件 URL"))
}

fn prune_media_preview_cache(cache_dir: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    let keep_name = keep.file_name().map(std::ffi::OsStr::to_os_string);
    let mut keep_bytes = fs::metadata(keep).map_or(0, |meta| meta.len());
    let mut keep_seen = false;
    let mut candidates: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() || file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(".tmp") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if keep_name.as_ref().is_some_and(|k| k == &name) {
            keep_bytes = meta.len();
            keep_seen = true;
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        candidates.push((entry.path(), meta.len(), modified));
    }
    candidates.sort_by_key(|(_, _, modified)| *modified);
    let mut total_bytes = keep_bytes
        .saturating_add(candidates.iter().map(|(_, len, _)| *len).sum::<u64>());
    let mut total_files = usize::from(keep_seen).saturating_add(candidates.len());
    for (path, len, _) in candidates {
        if total_bytes <= MEDIA_PREVIEW_CACHE_MAX_BYTES
            && total_files <= MEDIA_PREVIEW_CACHE_MAX_FILES
        {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
            total_files = total_files.saturating_sub(1);
        }
    }
}

fn persist_binary_media_preview(cache_dir: &Path, payload: &[u8]) -> Result<Value, JsError> {
    if payload.len() < 2 {
        return Err(js_err_code("ERR_INVALID_ARGUMENT", "媒体数据无效"));
    }
    let mime_len = usize::from(payload[0]);
    if mime_len == 0 || 1 + mime_len > payload.len() {
        return Err(js_err_code("ERR_INVALID_ARGUMENT", "媒体数据无效"));
    }
    let mime = std::str::from_utf8(&payload[1..1 + mime_len])
        .map_err(|_| js_err_code("ERR_INVALID_ARGUMENT", "媒体数据无效"))?;
    let ext = crate::media_ext_for_mime(mime)
        .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "文件不是音视频"))?;
    let raw_bytes = &payload[1 + mime_len..];
    if raw_bytes.is_empty() || raw_bytes.len() > crate::MAX_MEDIA_ATTACHMENT_BYTES {
        return Err(js_err_code("ERR_INVALID_ARGUMENT", "媒体附件大小无效"));
    }
    let full_hex = workbench_protocol::sha256_hex(raw_bytes);
    let key = &full_hex[..32];
    fs::create_dir_all(cache_dir)
        .map_err(|e| js_err_code("ERR_STORAGE_UNAVAILABLE", format!("创建媒体缓存目录失败: {e}")))?;
    let target = cache_dir.join(format!("{key}.{ext}"));
    let expected_len = u64::try_from(raw_bytes.len())
        .map_err(|_| js_err_code("ERR_INVALID_ARGUMENT", "媒体附件大小无效"))?;
    let already_cached = fs::symlink_metadata(&target).is_ok_and(|meta| {
        !meta.file_type().is_symlink() && meta.is_file() && meta.len() == expected_len
    });
    if already_cached {
        if let Ok(file) = fs::OpenOptions::new().write(true).open(&target) {
            let _ = file.set_modified(SystemTime::now());
        }
    } else {
        let mut temp = tempfile::NamedTempFile::new_in(cache_dir).map_err(|e| {
            js_err_code("ERR_STORAGE_UNAVAILABLE", format!("写入媒体缓存失败: {e}"))
        })?;
        temp.write_all(raw_bytes).map_err(|e| {
            js_err_code("ERR_STORAGE_UNAVAILABLE", format!("写入媒体缓存失败: {e}"))
        })?;
        match temp.persist_noclobber(&target) {
            Ok(_) => {}
            Err(err) if err.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(js_err_code(
                    "ERR_STORAGE_UNAVAILABLE",
                    format!("保存媒体缓存失败: {}", err.error),
                ));
            }
        }
    }
    prune_media_preview_cache(cache_dir, &target);
    let url = media_path_to_file_url(&target)?;
    let bytes = i64::try_from(raw_bytes.len())
        .map_err(|_| js_err_code("ERR_INVALID_ARGUMENT", "媒体附件大小无效"))?;
    Ok(json!({
        "mime": mime,
        "bytes": bytes,
        "url": url,
    }))
}

fn parse_binary_image_preview(payload: Vec<u8>) -> Result<RpcReplyValue, JsError> {
    if payload.len() < 2 {
        return Err(js_err_code("ERR_INVALID_ARGUMENT", "图片数据无效"));
    }
    let mime_len = usize::from(payload[0]);
    if mime_len == 0 || 1 + mime_len > payload.len() {
        return Err(js_err_code("ERR_INVALID_ARGUMENT", "图片数据无效"));
    }
    let mime = std::str::from_utf8(&payload[1..1 + mime_len])
        .map_err(|_| js_err_code("ERR_INVALID_ARGUMENT", "图片数据无效"))?;
    if !mime.starts_with("image/") {
        return Err(js_err_code("ERR_INVALID_ARGUMENT", "文件不是图片"));
    }
    let mime = mime.to_owned();
    let image_bytes = payload[1 + mime_len..].to_vec();
    Ok(RpcReplyValue::ImagePreview {
        mime,
        data: nsh_core::ImageData::new(image_bytes),
    })
}

fn abort_error() -> JsError {
    js_err_code("ABORT_ERR", "请求已取消").with("name", "AbortError")
}

fn rejected_error(message: String) -> JsError {
    js_err_code("ERR_REQUEST_REJECTED", message)
}

fn access_denied_error(url: &str) -> JsError {
    JsError::access_denied(
        format!("a WebSocket to `{url}` is not granted"),
        "network",
        url,
    )
}

#[derive(Debug, Clone)]
struct LinkFailure {
    code: String,
    message: String,
    permission: Option<String>,
    resource: Option<String>,
}

impl LinkFailure {
    fn from_js_err(err: JsError) -> Self {
        let code = err.code().unwrap_or("").to_owned();
        let message = err.message().to_owned();
        Self {
            code,
            message,
            permission: None,
            resource: None,
        }
    }

    fn access_denied(url: &str) -> Self {
        let err = access_denied_error(url);
        Self {
            code: "ERR_ACCESS_DENIED".to_owned(),
            message: err.message().to_owned(),
            permission: Some("network".to_owned()),
            resource: Some(url.to_owned()),
        }
    }
}

#[derive(Clone)]
struct DialPolicy {
    access: Arc<Access>,
    refuse_connections: Option<RefuseConnections>,
}

impl DialPolicy {
    fn from_system(sys: &System) -> Self {
        Self {
            access: sys.access.clone(),
            refuse_connections: sys.refuse_connections.clone(),
        }
    }

    fn check(&self, ws_url: &str) -> Result<(), LinkFailure> {
        if !self.access.allows_websocket(ws_url) {
            return Err(LinkFailure::access_denied(ws_url));
        }
        if let Some(refuse) = &self.refuse_connections {
            return Err(LinkFailure::from_js_err(refuse(ws_url)));
        }
        Ok(())
    }
}

async fn dial_ws(
    policy: &DialPolicy,
    mode: ConnectionMode,
    ws_url: &str,
    ticket: &str,
) -> Result<WsSocket, LinkFailure> {
    policy.check(ws_url)?;

    let mut request = ws_url
        .into_client_request()
        .map_err(|e| LinkFailure::from_js_err(js_err_code("ERR_INVALID_ARGUMENT", e)))?;
    if mode == ConnectionMode::Relay {
        let header = HeaderValue::from_str(&format!("Bearer {ticket}"))
            .map_err(|e| LinkFailure::from_js_err(js_err_code("ERR_INVALID_ARGUMENT", e)))?;
        request.headers_mut().insert("Authorization", header);
    }

    let ws_config = WebSocketConfig::default()
        .max_frame_size(Some(FRAME_BYTES))
        .max_message_size(Some(FRAME_BYTES));

    let connector = if ws_url.starts_with("wss://") {
        Connector::Rustls(shared_tls_config())
    } else {
        Connector::Plain
    };

    let (socket, _) = time::timeout(
        WS_CONNECT_TIMEOUT,
        connect_async_tls_with_config(request, Some(ws_config), true, Some(connector)),
    )
    .await
    .map_err(|_| LinkFailure::from_js_err(js_err_code("ETIMEDOUT", "连接超时")))?
    .map_err(|e| LinkFailure::from_js_err(js_err(format!("连接失败: {e}"))))?;
    Ok(socket)
}

fn merge_authorized_binding(
    pc: &str,
    fallback_name: &str,
    existing: Option<&RemoteBinding>,
    mode: ConnectionMode,
    dial_url: &str,
    dial_tk: &str,
    action: &IncomingAction,
) -> Result<RemoteBinding, JsError> {
    let direct = mode == ConnectionMode::Direct;
    let host_pk = action
        .host_pk
        .clone()
        .ok_or_else(|| js_err_code("ERR_INVALID_ARGUMENT", "缺少主机公钥"))?;
    let base_endpoints = action
        .direct_endpoints
        .clone()
        .or_else(|| existing.and_then(|b| b.direct_endpoints.clone()));
    let direct_endpoints = if direct {
        let mut seen = HashSet::new();
        let mut merged = Vec::new();
        if !dial_url.is_empty() && seen.insert(dial_url.to_owned()) {
            merged.push(dial_url.to_owned());
        }
        if let Some(list) = base_endpoints {
            for ep in list {
                if seen.insert(ep.clone()) {
                    merged.push(ep);
                }
            }
        }
        Some(merged)
    } else {
        base_endpoints
    };

    let mut saved_url = existing
        .filter(|b| b.has_relay())
        .map_or_else(|| dial_url.to_owned(), |b| b.url.clone());
    let mut saved_tk = existing
        .filter(|b| b.has_relay())
        .map_or_else(|| dial_tk.to_owned(), |b| b.tk.clone());

    if action.relay_enabled == Some(false) {
        saved_url = direct_endpoints
            .as_ref()
            .and_then(|eps| eps.first())
            .cloned()
            .unwrap_or_default();
        saved_tk.clear();
    } else if let (Some(relay_url), Some(client_ticket)) =
        (&action.relay_url, &action.client_ticket)
    {
        saved_url = relay_url.clone();
        saved_tk = client_ticket.clone();
    }

    let name = action.pc_name.clone().unwrap_or_else(|| {
        if !fallback_name.is_empty() {
            fallback_name.to_owned()
        } else {
            pc.to_owned()
        }
    });

    Ok(RemoteBinding {
        pc: pc.to_owned(),
        url: saved_url,
        tk: saved_tk,
        host_pk,
        name,
        direct_endpoints,
    })
}

enum CacheJob {
    Remember {
        op: CacheWriteOp,
        reply: oneshot::Sender<Result<RpcReplyValue, JsError>>,
        value: Value,
    },
    ForgetDiff {
        params: Value,
        reply: oneshot::Sender<Result<RpcReplyValue, JsError>>,
        error: JsError,
    },
}

fn spawn_cache_writer(
    rt: &tokio::runtime::Handle,
    cache: Arc<AsyncMutex<CacheInner>>,
    event_tx: mpsc::UnboundedSender<RemoteEvent>,
    link_ev_tx: mpsc::UnboundedSender<LinkEvent>,
) -> mpsc::UnboundedSender<CacheJob> {
    let (tx, mut rx) = mpsc::unbounded_channel::<CacheJob>();
    rt.spawn(async move {
        while let Some(first) = rx.recv().await {
            match first {
                CacheJob::Remember { op, reply, value } => {
                    let mut ops = vec![op];
                    let mut replies = vec![(reply, value)];
                    let mut deferred_forget = None;
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            CacheJob::Remember { op, reply, value } => {
                                ops.push(op);
                                replies.push((reply, value));
                            }
                            CacheJob::ForgetDiff {
                                params,
                                reply,
                                error,
                            } => {
                                deferred_forget = Some((params, reply, error));
                                break;
                            }
                        }
                    }
                    if let Err(err) = NativeOfflineCache::remember_batch_direct(&cache, ops).await {
                        let msg = err.to_string();
                        if !msg.contains("离线缓存已清理") && !msg.contains("离线缓存已释放") {
                            let _ = event_tx.send(RemoteEvent::error(
                                None,
                                "手机空间不足，离线内容未保存".to_owned(),
                                None,
                                None,
                            ));
                        }
                    }
                    let completed = replies.len();
                    for (reply, value) in replies {
                        let _ = reply.send(Ok(RpcReplyValue::Json(value)));
                    }
                    let _ = link_ev_tx.send(LinkEvent::CacheWriteDone { count: completed });
                    if let Some((params, reply, error)) = deferred_forget {
                        let _ = NativeOfflineCache::forget_diff_direct(&cache, params).await;
                        let _ = reply.send(Err(error));
                        let _ = link_ev_tx.send(LinkEvent::CacheWriteDone { count: 1 });
                    }
                }
                CacheJob::ForgetDiff {
                    params,
                    reply,
                    error,
                } => {
                    let _ = NativeOfflineCache::forget_diff_direct(&cache, params).await;
                    let _ = reply.send(Err(error));
                    let _ = link_ev_tx.send(LinkEvent::CacheWriteDone { count: 1 });
                }
            }
        }
    });
    tx
}

enum ActorCmd {
    UpdateContext(RemoteWorkspaceContext),
    Request {
        id: String,
        route: String,
        body: Value,
        reply: oneshot::Sender<Result<RpcReplyValue, JsError>>,
    },
    UploadBinary {
        id: String,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
        reply: oneshot::Sender<Result<RpcReplyValue, JsError>>,
    },
    UploadFile {
        id: String,
        name: String,
        mime: String,
        bytes: nsh_core::ImageData,
        reply: oneshot::Sender<Result<Option<Value>, JsError>>,
    },
    CancelRpc {
        id: String,
    },
    AckNotice {
        id: String,
        handled: bool,
    },
    SetExternalBusy(bool),
    Close,
}

enum LinkCmd {
    Ping,
    Presence(bool),
    NoticeAck {
        id: String,
        handled: bool,
    },
    SendRpc {
        id: String,
        route: String,
        body: Value,
    },
    SendBinaryRpc {
        id: String,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
    },
    SendFileUpload {
        id: String,
        name: String,
        mime: String,
        bytes: nsh_core::ImageData,
    },
    CancelRpc {
        id: String,
    },
    Close,
}

enum LinkEvent {
    Discovered {
        generation: u32,
        peers: Vec<LanDiscoveredPeer>,
    },
    Opened {
        generation: u32,
        allow: oneshot::Sender<bool>,
    },
    Received {
        generation: u32,
    },
    Pending {
        generation: u32,
    },
    Authorized {
        generation: u32,
        binding: RemoteBinding,
        binary: bool,
    },
    Topic {
        generation: u32,
        topic: String,
    },
    Terminal {
        generation: u32,
        event: Value,
    },
    Stream {
        generation: u32,
        event: Value,
    },
    Notice {
        generation: u32,
        notice: RemoteNotice,
    },
    RpcReply {
        generation: u32,
        id: String,
        result: Option<Value>,
        binary_result: Option<Vec<u8>>,
        error: Option<String>,
    },
    FileUploadUnavailable {
        generation: u32,
        id: String,
    },
    UploadAbortedLocally {
        generation: u32,
        id: String,
    },
    CacheWriteDone {
        count: usize,
    },
    Failed {
        generation: u32,
        failure: LinkFailure,
    },
}

struct LinkHandle {
    cmd_tx: mpsc::UnboundedSender<LinkCmd>,
    task: JoinHandle<()>,
    record: Option<RemoteBinding>,
    binary: bool,
}

enum RpcReplySlot {
    General(oneshot::Sender<Result<RpcReplyValue, JsError>>),
    FileUpload(oneshot::Sender<Result<Option<Value>, JsError>>),
    AbortedUpload,
    InternalCancel,
}

impl RpcReplySlot {
    fn reject(self, err: JsError) {
        match self {
            Self::General(tx) => {
                let _ = tx.send(Err(err));
            }
            Self::FileUpload(tx) => {
                let _ = tx.send(Err(err));
            }
            Self::AbortedUpload | Self::InternalCancel => {}
        }
    }
}

struct InFlightRpc {
    route: String,
    params: Value,
    slot: RpcReplySlot,
    deadline: Instant,
}

struct WorkspaceActor {
    rt: tokio::runtime::Handle,
    policy: DialPolicy,
    media_cache_dir: PathBuf,
    device_id: String,
    seed_hex: String,
    binding: RemoteBinding,
    conn_sm: NativeConnection,
    cache_tx: Option<mpsc::UnboundedSender<CacheJob>>,
    event_tx: mpsc::UnboundedSender<RemoteEvent>,
    cmd_rx: mpsc::UnboundedReceiver<ActorCmd>,
    link_ev_tx: mpsc::UnboundedSender<LinkEvent>,
    link_ev_rx: mpsc::UnboundedReceiver<LinkEvent>,
    links: HashMap<u32, LinkHandle>,
    discovery_tasks: HashMap<u32, JoinHandle<()>>,
    active_gen: Option<u32>,
    in_flight: HashMap<String, InFlightRpc>,
    pending_cache_writes: usize,
    external_busy: bool,
    last_reported_busy: bool,
    last_failure_detail: HashMap<u32, (Option<String>, Option<String>)>,
    closed: bool,
}

impl WorkspaceActor {
    fn new(
        rt: tokio::runtime::Handle,
        policy: DialPolicy,
        media_cache_dir: PathBuf,
        config: WorkspaceClientConfig,
        cache: Option<Arc<AsyncMutex<CacheInner>>>,
        event_tx: mpsc::UnboundedSender<RemoteEvent>,
        cmd_rx: mpsc::UnboundedReceiver<ActorCmd>,
    ) -> Self {
        let conn_sm = NativeConnection::new(config.binding.to_connection_routes());
        let (link_ev_tx, link_ev_rx) = mpsc::unbounded_channel();
        let cache_tx = cache.map(|c| {
            spawn_cache_writer(&rt, c, event_tx.clone(), link_ev_tx.clone())
        });
        let mut actor = Self {
            rt,
            policy,
            media_cache_dir,
            device_id: config.device_id,
            seed_hex: config.seed_hex,
            binding: config.binding,
            conn_sm,
            cache_tx,
            event_tx,
            cmd_rx,
            link_ev_tx,
            link_ev_rx,
            links: HashMap::new(),
            discovery_tasks: HashMap::new(),
            active_gen: None,
            in_flight: HashMap::new(),
            pending_cache_writes: 0,
            external_busy: false,
            last_reported_busy: false,
            last_failure_detail: HashMap::new(),
            closed: false,
        };
        let initial_events = actor.conn_sm.update(ConnectionContext {
            active: config.context.active,
            online: config.context.online,
            network_kind: config.context.network_kind,
            keep_alive: config.context.keep_alive,
            terminal_keep_alive: config.context.terminal_keep_alive,
            routes: None,
        });
        actor.apply_conn_events(initial_events);
        actor
    }

    async fn run(mut self) {
        while !self.closed {
            let next_deadline = self.next_wake_instant();
            tokio::select! {
                cmd = self.cmd_rx.recv() => match cmd {
                    Some(cmd) => self.handle_cmd(cmd),
                    None => self.shutdown(),
                },
                ev = self.link_ev_rx.recv() => {
                    if let Some(ev) = ev {
                        self.handle_link_event(ev);
                    }
                }
                _ = sleep_until_opt(next_deadline) => {
                    let events = self.conn_sm.tick();
                    self.apply_conn_events(events);
                    self.expire_timed_out_rpcs();
                }
            }
        }
        self.cleanup_all();
    }

    fn next_wake_instant(&self) -> Option<Instant> {
        let conn_deadline = self.conn_sm.deadline().map(|at_ms| {
            let delay = at_ms.saturating_sub(conn_now_ms());
            Instant::now() + Duration::from_millis(delay)
        });
        let rpc_deadline = self.in_flight.values().map(|r| r.deadline).min();
        match (conn_deadline, rpc_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn is_busy(&self) -> bool {
        self.external_busy || !self.in_flight.is_empty() || self.pending_cache_writes > 0
    }

    fn sync_busy(&mut self) {
        let Some(active_gen) = self.active_gen else {
            self.last_reported_busy = false;
            return;
        };
        let next = self.is_busy();
        if next == self.last_reported_busy {
            return;
        }
        self.last_reported_busy = next;
        let events = self.conn_sm.set_busy(active_gen, next);
        self.apply_conn_events(events);
    }

    fn fail_all_in_flight(&mut self, message: &str) {
        for (_, rpc) in self.in_flight.drain() {
            rpc.slot.reject(js_err_code("ERR_SESSION_CLOSED", message));
        }
        self.last_reported_busy = false;
    }

    fn expire_timed_out_rpcs(&mut self) {
        let now = Instant::now();
        let expired: Vec<String> = self
            .in_flight
            .iter()
            .filter(|(_, rpc)| rpc.deadline <= now)
            .map(|(id, _)| id.clone())
            .collect();
        if expired.is_empty() {
            return;
        }
        for id in expired {
            if let Some(active_gen) = self.active_gen
                && let Some(link) = self.links.get(&active_gen)
            {
                let _ = link.cmd_tx.send(LinkCmd::CancelRpc { id: id.clone() });
            }
            if let Some(rpc) = self.in_flight.remove(&id) {
                rpc.slot.reject(js_err(
                    "PC 响应超时，请确认 PC 在线且网络正常后重试",
                ));
            }
        }
        self.sync_busy();
    }

    fn handle_cmd(&mut self, cmd: ActorCmd) {
        match cmd {
            ActorCmd::UpdateContext(ctx) => {
                let routes = if let Some(next_binding) = ctx.binding {
                    self.binding = next_binding;
                    Some(self.binding.to_connection_routes())
                } else {
                    None
                };
                let events = self.conn_sm.update(ConnectionContext {
                    active: ctx.active,
                    online: ctx.online,
                    network_kind: ctx.network_kind,
                    keep_alive: ctx.keep_alive,
                    terminal_keep_alive: ctx.terminal_keep_alive,
                    routes,
                });
                self.apply_conn_events(events);
            }
            ActorCmd::Request {
                id,
                route,
                body,
                reply,
            } => {
                let Some(active_gen) = self.active_gen else {
                    let _ = reply.send(Err(js_err_code("ERR_OFFLINE_UNCACHED", "离线只读")));
                    return;
                };
                let Some(link) = self.links.get(&active_gen) else {
                    let _ = reply.send(Err(js_err_code("ERR_OFFLINE_UNCACHED", "离线只读")));
                    return;
                };
                let params = body.clone();
                if link
                    .cmd_tx
                    .send(LinkCmd::SendRpc {
                        id: id.clone(),
                        route: route.clone(),
                        body,
                    })
                    .is_err()
                {
                    let _ = reply.send(Err(js_err_code("ERR_SESSION_CLOSED", "连接已断开")));
                    return;
                }
                let timeout = rpc_timeout_for(&route, 0);
                self.in_flight.insert(
                    id,
                    InFlightRpc {
                        route,
                        params,
                        slot: RpcReplySlot::General(reply),
                        deadline: Instant::now() + timeout,
                    },
                );
                self.sync_busy();
            }
            ActorCmd::UploadBinary {
                id,
                route,
                meta,
                bytes,
                reply,
            } => {
                let Some(active_gen) = self.active_gen else {
                    let _ = reply.send(Err(js_err_code("ERR_OFFLINE_UNCACHED", "离线只读")));
                    return;
                };
                let Some(link) = self.links.get(&active_gen) else {
                    let _ = reply.send(Err(js_err_code("ERR_OFFLINE_UNCACHED", "离线只读")));
                    return;
                };
                if route == "/attachments/upload" {
                    let name = meta.get("name").and_then(Value::as_str).unwrap_or("");
                    let mime = meta.get("mime").and_then(Value::as_str).unwrap_or("");
                    if bytes.len() > crate::max_attachment_bytes_for(name, mime) {
                        let _ = reply.send(Err(js_err_code(
                            "ERR_INVALID_ARGUMENT",
                            crate::attachment_size_limit_error(name, mime),
                        )));
                        return;
                    }
                }
                let timeout = rpc_timeout_for(&route, bytes.len());
                if link
                    .cmd_tx
                    .send(LinkCmd::SendBinaryRpc {
                        id: id.clone(),
                        route: route.clone(),
                        meta,
                        bytes,
                    })
                    .is_err()
                {
                    let _ = reply.send(Err(js_err_code("ERR_SESSION_CLOSED", "连接已断开")));
                    return;
                }
                self.in_flight.insert(
                    id,
                    InFlightRpc {
                        route,
                        params: Value::Null,
                        slot: RpcReplySlot::General(reply),
                        deadline: Instant::now() + timeout,
                    },
                );
                self.sync_busy();
            }
            ActorCmd::UploadFile {
                id,
                name,
                mime,
                bytes,
                reply,
            } => {
                let Some(active_gen) = self.active_gen else {
                    let _ = reply.send(Ok(None));
                    return;
                };
                let Some(link) = self.links.get(&active_gen) else {
                    let _ = reply.send(Ok(None));
                    return;
                };
                if !link.binary {
                    let _ = reply.send(Ok(None));
                    return;
                }
                if bytes.len() > crate::max_attachment_bytes_for(&name, &mime) {
                    let _ = reply.send(Err(js_err_code(
                        "ERR_INVALID_ARGUMENT",
                        crate::attachment_size_limit_error(&name, &mime),
                    )));
                    return;
                }
                let timeout = rpc_timeout_for("/attachments/upload", bytes.len());
                if link
                    .cmd_tx
                    .send(LinkCmd::SendFileUpload {
                        id: id.clone(),
                        name,
                        mime,
                        bytes,
                    })
                    .is_err()
                {
                    let _ = reply.send(Err(js_err_code("ERR_SESSION_CLOSED", "连接已断开")));
                    return;
                }
                self.in_flight.insert(
                    id,
                    InFlightRpc {
                        route: "/attachments/upload".to_owned(),
                        params: Value::Null,
                        slot: RpcReplySlot::FileUpload(reply),
                        deadline: Instant::now() + timeout,
                    },
                );
                self.sync_busy();
            }
            ActorCmd::CancelRpc { id } => {
                if let Some(active_gen) = self.active_gen
                    && let Some(link) = self.links.get(&active_gen)
                {
                    let _ = link.cmd_tx.send(LinkCmd::CancelRpc { id: id.clone() });
                }
                if let Some(mut rpc) = self.in_flight.remove(&id) {
                    if rpc.route == "/attachments/upload" {
                        // Keep the slot tracked until either UploadAbortedLocally clears it
                        // or the late host reply returns a staged handle that we cancel cleanly.
                        rpc.slot = RpcReplySlot::AbortedUpload;
                        self.in_flight.insert(id, rpc);
                    }
                    self.sync_busy();
                }
            }
            ActorCmd::AckNotice { id, handled } => {
                if !id.is_empty()
                    && let Some(active_gen) = self.active_gen
                    && let Some(link) = self.links.get(&active_gen)
                {
                    let _ = link.cmd_tx.send(LinkCmd::NoticeAck { id, handled });
                }
            }
            ActorCmd::SetExternalBusy(busy) => {
                self.external_busy = busy;
                self.sync_busy();
            }
            ActorCmd::Close => self.shutdown(),
        }
    }

    fn handle_link_event(&mut self, event: LinkEvent) {
        if self.closed {
            return;
        }
        match event {
            LinkEvent::Discovered { generation, peers } => {
                self.discovery_tasks.remove(&generation);
                let events = self.conn_sm.discovered(generation, peers);
                self.apply_conn_events(events);
            }
            LinkEvent::Opened { generation, allow } => {
                let ok = self.conn_sm.opened(generation);
                let _ = allow.send(ok);
            }
            LinkEvent::Received { generation } => {
                self.conn_sm.received(generation);
            }
            LinkEvent::Pending { generation } => {
                let events = self.conn_sm.pending(generation);
                self.apply_conn_events(events);
            }
            LinkEvent::Authorized {
                generation,
                binding,
                binary,
            } => {
                let routes = binding.to_connection_routes();
                if let Some(link) = self.links.get_mut(&generation) {
                    link.record = Some(binding);
                    link.binary = binary;
                }
                let events = self.conn_sm.authorized(generation, routes);
                self.apply_conn_events(events);
            }
            LinkEvent::Topic { generation, topic } => {
                if self.active_gen == Some(generation) {
                    let _ = self.event_tx.send(RemoteEvent::topic(topic));
                }
            }
            LinkEvent::Terminal { generation, event } => {
                if self.active_gen == Some(generation) {
                    let _ = self.event_tx.send(RemoteEvent::terminal(event));
                }
            }
            LinkEvent::Stream { generation, event } => {
                if self.active_gen == Some(generation) {
                    let _ = self.event_tx.send(RemoteEvent::stream(event));
                }
            }
            LinkEvent::Notice { generation, notice } => {
                if self.active_gen != Some(generation) {
                    return;
                }
                if notice.pc != self.binding.pc {
                    if let Some(link) = self.links.get(&generation) {
                        let _ = link.cmd_tx.send(LinkCmd::NoticeAck {
                            id: notice.id,
                            handled: false,
                        });
                    }
                    return;
                }
                let _ = self.event_tx.send(RemoteEvent::notice(notice));
            }
            LinkEvent::RpcReply {
                generation,
                id,
                result,
                binary_result,
                error,
            } => {
                if self.active_gen != Some(generation) {
                    return;
                }
                let Some(rpc) = self.in_flight.remove(&id) else {
                    return;
                };
                self.complete_rpc_reply(generation, rpc, result, binary_result, error);
                self.sync_busy();
            }
            LinkEvent::FileUploadUnavailable { generation, id } => {
                if self.active_gen != Some(generation) {
                    return;
                }
                if let Some(rpc) = self.in_flight.remove(&id) {
                    if let RpcReplySlot::FileUpload(tx) = rpc.slot {
                        let _ = tx.send(Ok(None));
                    }
                    self.sync_busy();
                }
            }
            LinkEvent::UploadAbortedLocally { generation, id } => {
                if self.active_gen != Some(generation) {
                    return;
                }
                if self
                    .in_flight
                    .get(&id)
                    .is_some_and(|rpc| matches!(rpc.slot, RpcReplySlot::AbortedUpload))
                {
                    self.in_flight.remove(&id);
                    self.sync_busy();
                }
            }
            LinkEvent::CacheWriteDone { count } => {
                self.pending_cache_writes = self.pending_cache_writes.saturating_sub(count);
                self.sync_busy();
            }
            LinkEvent::Failed {
                generation,
                failure,
            } => {
                if !self.links.contains_key(&generation) {
                    return;
                }
                if failure.permission.is_some() || failure.resource.is_some() {
                    self.last_failure_detail
                        .insert(generation, (failure.permission, failure.resource));
                }
                let events = self
                    .conn_sm
                    .failed(generation, failure.code, failure.message);
                self.apply_conn_events(events);
            }
        }
    }

    fn complete_rpc_reply(
        &mut self,
        generation: u32,
        rpc: InFlightRpc,
        result: Option<Value>,
        binary_result: Option<Vec<u8>>,
        error: Option<String>,
    ) {
        match rpc.slot {
            RpcReplySlot::InternalCancel => {}
            RpcReplySlot::AbortedUpload => {
                if error.is_none()
                    && let Some(handle) = result
                        .as_ref()
                        .and_then(|v| v.get("handle"))
                        .and_then(Value::as_str)
                    && let Some(link) = self.links.get(&generation)
                    && let Ok(cancel_id) = random_hex(16)
                {
                    let body = json!({ "handle": handle });
                    if link
                        .cmd_tx
                        .send(LinkCmd::SendRpc {
                            id: cancel_id.clone(),
                            route: "/attachments/cancel".to_owned(),
                            body: body.clone(),
                        })
                        .is_ok()
                    {
                        self.in_flight.insert(
                            cancel_id,
                            InFlightRpc {
                                route: "/attachments/cancel".to_owned(),
                                params: body,
                                slot: RpcReplySlot::InternalCancel,
                                deadline: Instant::now() + DEFAULT_RPC_TIMEOUT,
                            },
                        );
                    }
                }
            }
            RpcReplySlot::FileUpload(tx) => {
                if let Some(msg) = error {
                    let _ = tx.send(Err(rejected_error(msg)));
                } else {
                    let _ = tx.send(Ok(result));
                }
            }
            RpcReplySlot::General(tx) => {
                if let Some(msg) = error {
                    let err = rejected_error(msg);
                    let is_diff = rpc.route == "/coordinator"
                        && rpc.params.get("action").and_then(Value::as_str) == Some("diff");
                    if is_diff && let Some(cache_tx) = &self.cache_tx {
                        match cache_tx.send(CacheJob::ForgetDiff {
                            params: rpc.params,
                            reply: tx,
                            error: err,
                        }) {
                            Ok(()) => {
                                self.pending_cache_writes += 1;
                            }
                            Err(send_err) => {
                                if let CacheJob::ForgetDiff { reply, error, .. } = send_err.0 {
                                    let _ = reply.send(Err(error));
                                }
                            }
                        }
                        return;
                    }
                    let _ = tx.send(Err(err));
                    return;
                }
                if let Some(bytes) = binary_result {
                    if rpc.route == "/attachments/preview" {
                        let _ = tx.send(parse_binary_image_preview(bytes));
                    } else if rpc.route == "/attachments/media" {
                        let cache_dir = self.media_cache_dir.clone();
                        let rt = self.rt.clone();
                        rt.spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                persist_binary_media_preview(&cache_dir, &bytes)
                            })
                            .await
                            .map_err(|e| js_err(format!("写入媒体缓存失败: {e}")))
                            .and_then(|inner| inner)
                            .map(RpcReplyValue::Json);
                            let _ = tx.send(res);
                        });
                    } else {
                        let _ = tx.send(Ok(RpcReplyValue::Binary(bytes)));
                    }
                    return;
                }
                let value = result.unwrap_or(Value::Null);
                if let Some(cache_tx) = &self.cache_tx
                    && is_cacheable_op(&rpc.route, &rpc.params, &value)
                {
                    let op = CacheWriteOp {
                        route: rpc.route,
                        params: rpc.params,
                        value: value.clone(),
                    };
                    match cache_tx.send(CacheJob::Remember {
                        op,
                        reply: tx,
                        value,
                    }) {
                        Ok(()) => {
                            self.pending_cache_writes += 1;
                        }
                        Err(send_err) => {
                            if let CacheJob::Remember { reply, value, .. } = send_err.0 {
                                let _ = reply.send(Ok(RpcReplyValue::Json(value)));
                            }
                        }
                    }
                    return;
                }
                let _ = tx.send(Ok(RpcReplyValue::Json(value)));
            }
        }
    }

    fn apply_conn_events(&mut self, events: Vec<ConnectionEvent>) {
        let mut clear_failure_details = false;
        let mut handover_pending = false;
        let mut iter = events.into_iter();
        while let Some(event) = iter.next() {
            if self.closed && event.kind != ConnectionEventKind::Close {
                continue;
            }
            let generation = event.generation;
            match event.kind {
                ConnectionEventKind::Discover => self.spawn_discovery(generation),
                ConnectionEventKind::Dial => {
                    if let (Some(mode), Some(url)) = (event.mode, event.url) {
                        self.spawn_link(generation, mode, url);
                    }
                }
                ConnectionEventKind::Close => {
                    if let Some(link) = self.links.remove(&generation) {
                        let _ = link.cmd_tx.send(LinkCmd::Close);
                        link.task.abort();
                    }
                    if self.active_gen == Some(generation) {
                        self.active_gen = None;
                        let switching = !self.closed
                            && iter
                                .as_slice()
                                .iter()
                                .take_while(|ev| ev.kind != ConnectionEventKind::Offline)
                                .any(|ev| {
                                    ev.kind == ConnectionEventKind::Online
                                        && ev.mode.is_some()
                                        && ev.url.is_some()
                                });
                        if switching {
                            handover_pending = true;
                            self.fail_all_in_flight("连接已切换");
                        } else {
                            self.fail_all_in_flight("连接已断开");
                        }
                    }
                }
                ConnectionEventKind::Ping => {
                    if let Some(link) = self.links.get(&generation) {
                        let _ = link.cmd_tx.send(LinkCmd::Ping);
                    }
                }
                ConnectionEventKind::Presence => {
                    if let Some(active) = event.active
                        && let Some(link) = self.links.get(&generation)
                    {
                        let _ = link.cmd_tx.send(LinkCmd::Presence(active));
                    }
                }
                ConnectionEventKind::Connecting => {
                    let _ = self
                        .event_tx
                        .send(RemoteEvent::status("connecting", None, false));
                }
                ConnectionEventKind::Reconnecting => {
                    let _ = self
                        .event_tx
                        .send(RemoteEvent::status("reconnecting", None, false));
                }
                ConnectionEventKind::Online => {
                    let Some(mode) = event.mode else {
                        continue;
                    };
                    let Some(url) = event.url else {
                        continue;
                    };
                    let handover =
                        self.active_gen.is_some() || std::mem::take(&mut handover_pending);
                    if self.active_gen.is_some() {
                        self.fail_all_in_flight("连接已切换");
                    }
                    self.active_gen = Some(generation);
                    if let Some(record) = self.links.get(&generation).and_then(|l| l.record.clone())
                    {
                        self.binding = record.clone();
                        let _ = self.event_tx.send(RemoteEvent::binding(record));
                    }
                    self.last_reported_busy = false;
                    self.sync_busy();
                    clear_failure_details = true;
                    let _ = self.event_tx.send(RemoteEvent::status(
                        "online",
                        Some(RemoteActiveRoute::from_mode(mode, url)),
                        handover,
                    ));
                }
                ConnectionEventKind::Offline => {
                    handover_pending = false;
                    self.active_gen = None;
                    self.fail_all_in_flight("连接已断开");
                    clear_failure_details = true;
                    let _ = self
                        .event_tx
                        .send(RemoteEvent::status("offline", None, false));
                }
                ConnectionEventKind::Error => {
                    let (permission, resource) = self
                        .last_failure_detail
                        .remove(&generation)
                        .unwrap_or((None, None));
                    let _ = self.event_tx.send(RemoteEvent::error(
                        event.code,
                        event.message.unwrap_or_default(),
                        permission,
                        resource,
                    ));
                }
                ConnectionEventKind::Background => {
                    let _ = self.event_tx.send(RemoteEvent::background());
                }
                ConnectionEventKind::Resume => {
                    let _ = self.event_tx.send(RemoteEvent::resume());
                }
            }
        }
        if clear_failure_details {
            self.last_failure_detail.clear();
        }
    }

    fn spawn_discovery(&mut self, generation: u32) {
        let link_ev_tx = self.link_ev_tx.clone();
        let handle = self.rt.spawn_blocking(move || {
            let peers = lan_discovery::discover().unwrap_or_default();
            let _ = link_ev_tx.send(LinkEvent::Discovered { generation, peers });
        });
        self.discovery_tasks.insert(generation, handle);
    }

    fn spawn_link(&mut self, generation: u32, mode: ConnectionMode, url: String) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let params = WorkspaceLinkParams {
            generation,
            mode,
            url,
            policy: self.policy.clone(),
            device_id: self.device_id.clone(),
            seed_hex: self.seed_hex.clone(),
            binding: self.binding.clone(),
            cmd_rx,
            event_tx: self.link_ev_tx.clone(),
        };
        let task = self.rt.spawn(run_workspace_link(params));
        self.links.insert(
            generation,
            LinkHandle {
                cmd_tx,
                task,
                record: None,
                binary: false,
            },
        );
    }

    fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        let events = self.conn_sm.close();
        self.apply_conn_events(events);
        self.cleanup_all();
    }

    fn cleanup_all(&mut self) {
        for (_, link) in self.links.drain() {
            let _ = link.cmd_tx.send(LinkCmd::Close);
            link.task.abort();
        }
        for (_, task) in self.discovery_tasks.drain() {
            task.abort();
        }
        self.active_gen = None;
        self.cache_tx = None;
        self.pending_cache_writes = 0;
        self.last_failure_detail.clear();
        self.fail_all_in_flight("连接已断开");
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn run_workspace_writer<S, E>(
    mut ws_sink: S,
    mut write_rx: mpsc::Receiver<Message>,
    write_done_tx: mpsc::Sender<Result<(), JsError>>,
    write_timeout: Duration,
    close_timeout: Duration,
) where
    S: futures_util::Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    let mut write_failed = false;
    while let Some(msg) = write_rx.recv().await {
        let res = match time::timeout(write_timeout, ws_sink.send(msg)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(js_err(format!("写入连接失败: {e}"))),
            Err(_) => Err(js_err_code("ETIMEDOUT", "写入连接超时")),
        };
        let failed = res.is_err();
        if failed {
            write_failed = true;
        }
        if write_done_tx.send(res).await.is_err() || failed {
            break;
        }
    }
    if !write_failed {
        let _ = time::timeout(close_timeout, ws_sink.close()).await;
    }
}

struct WorkspaceLinkParams {
    generation: u32,
    mode: ConnectionMode,
    url: String,
    policy: DialPolicy,
    device_id: String,
    seed_hex: String,
    binding: RemoteBinding,
    cmd_rx: mpsc::UnboundedReceiver<LinkCmd>,
    event_tx: mpsc::UnboundedSender<LinkEvent>,
}

async fn run_workspace_link(mut params: WorkspaceLinkParams) {
    let generation = params.generation;
    let mode = params.mode;
    let dial_url = params.url.clone();
    let dial_tk = if mode == ConnectionMode::Relay {
        params.binding.tk.clone()
    } else {
        String::new()
    };

    let mut session = match ClientSession::new(
        params.device_id.clone(),
        params.seed_hex.clone(),
        params.binding.pc.clone(),
        String::new(),
        Some(params.binding.host_pk.clone()),
    ) {
        Ok(session) => session,
        Err(err) => {
            let _ = params.event_tx.send(LinkEvent::Failed {
                generation,
                failure: LinkFailure::from_js_err(err),
            });
            return;
        }
    };

    let ws_url = match mode {
        ConnectionMode::Direct => {
            match build_direct_client_ws_url(&dial_url, &params.binding.pc, &session.conn()) {
                Ok(url) => format!("{url}&auth=1"),
                Err(err) => {
                    let _ = params.event_tx.send(LinkEvent::Failed {
                        generation,
                        failure: LinkFailure::from_js_err(js_err_code("ERR_INVALID_ARGUMENT", err)),
                    });
                    return;
                }
            }
        }
        ConnectionMode::Relay => {
            match build_client_ws_url(&dial_url, &params.binding.pc, &session.conn()) {
                Ok(url) => url,
                Err(err) => {
                    let _ = params.event_tx.send(LinkEvent::Failed {
                        generation,
                        failure: LinkFailure::from_js_err(js_err_code("ERR_INVALID_ARGUMENT", err)),
                    });
                    return;
                }
            }
        }
    };

    let socket = match dial_ws(&params.policy, mode, &ws_url, &dial_tk).await {
        Ok(socket) => socket,
        Err(failure) => {
            let _ = params.event_tx.send(LinkEvent::Failed {
                generation,
                failure,
            });
            return;
        }
    };

    let write_timeout = WS_WRITE_TIMEOUT;
    let close_timeout = WS_CLOSE_TIMEOUT;
    let (allow_tx, allow_rx) = oneshot::channel();
    if params
        .event_tx
        .send(LinkEvent::Opened {
            generation,
            allow: allow_tx,
        })
        .is_err()
        || !allow_rx.await.unwrap_or(false)
    {
        let mut socket = socket;
        let _ = time::timeout(close_timeout, socket.close(None)).await;
        return;
    }

    let hello = match session.hello_envelope() {
        Ok(hello) => hello,
        Err(err) => {
            let _ = params.event_tx.send(LinkEvent::Failed {
                generation,
                failure: LinkFailure::from_js_err(err),
            });
            return;
        }
    };

    let (ws_sink, mut ws_read) = socket.split();
    let (write_tx, write_rx) = mpsc::channel::<Message>(1);
    let (write_done_tx, mut write_done_rx) = mpsc::channel::<Result<(), JsError>>(1);
    let writer_task = tokio::spawn(async move {
        run_workspace_writer(
            ws_sink,
            write_rx,
            write_done_tx,
            write_timeout,
            close_timeout,
        )
        .await;
    });
    let _writer_guard = AbortOnDrop(writer_task);

    let mut raw_outbound: VecDeque<Message> = VecDeque::new();
    raw_outbound.push_back(Message::Text(hello.into()));
    let mut scheduler = OutboundScheduler::new();
    let mut rpc_streams: HashMap<String, String> = HashMap::new();
    let mut write_busy = false;
    let mut failure: Option<LinkFailure> = None;

    loop {
        if !write_busy {
            // Drain all pending commands first so P0Control / P1Interactive frames preempt P2Bulk chunks.
            let mut should_close = false;
            while let Ok(cmd) = params.cmd_rx.try_recv() {
                if handle_link_cmd(
                    generation,
                    cmd,
                    &mut session,
                    &mut scheduler,
                    &mut raw_outbound,
                    &mut rpc_streams,
                    &params.event_tx,
                ) {
                    should_close = true;
                    break;
                }
            }
            if should_close {
                break;
            }

            let next_msg = if let Some(msg) = raw_outbound.pop_front() {
                Some(msg)
            } else if session.authorized() {
                match session.next_scheduled_frame(&mut scheduler) {
                    Ok(Some((_, wire))) => Some(wire_to_ws_message(wire)),
                    Ok(None) => None,
                    Err(err) => {
                        failure = Some(LinkFailure::from_js_err(err));
                        break;
                    }
                }
            } else {
                None
            };

            if let Some(msg) = next_msg {
                if write_tx.send(msg).await.is_err() {
                    failure = Some(LinkFailure::from_js_err(js_err_code(
                        "ERR_SESSION_CLOSED",
                        "连接已断开",
                    )));
                    break;
                }
                write_busy = true;
                continue;
            }
        }

        tokio::select! {
            biased;
            done = write_done_rx.recv(), if write_busy => {
                write_busy = false;
                match done {
                    Some(Ok(())) => {}
                    Some(Err(err)) => {
                        failure = Some(LinkFailure::from_js_err(err));
                        break;
                    }
                    None => {
                        failure = Some(LinkFailure::from_js_err(js_err_code(
                            "ERR_SESSION_CLOSED",
                            "连接已断开",
                        )));
                        break;
                    }
                }
            }
            cmd = params.cmd_rx.recv() => match cmd {
                Some(cmd) => {
                    if handle_link_cmd(
                        generation,
                        cmd,
                        &mut session,
                        &mut scheduler,
                        &mut raw_outbound,
                        &mut rpc_streams,
                        &params.event_tx,
                    ) {
                        break;
                    }
                }
                None => break,
            },
            incoming = ws_read.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    let action = match session.receive_raw(text.to_string()) {
                        Ok(action) => action,
                        Err(err) => {
                            failure = Some(LinkFailure::from_js_err(err));
                            break;
                        }
                    };
                    if let Err(err) = dispatch_workspace_action(
                        generation,
                        mode,
                        &dial_url,
                        &dial_tk,
                        &params.binding,
                        &session,
                        action,
                        &mut raw_outbound,
                        &mut rpc_streams,
                        &params.event_tx,
                    ) {
                        failure = Some(LinkFailure::from_js_err(err));
                        break;
                    }
                }
                Some(Ok(Message::Binary(bytes))) => {
                    let action = match session.receive_binary(bytes.to_vec()) {
                        Ok(action) => action,
                        Err(err) => {
                            failure = Some(LinkFailure::from_js_err(err));
                            break;
                        }
                    };
                    if let Err(err) = dispatch_workspace_action(
                        generation,
                        mode,
                        &dial_url,
                        &dial_tk,
                        &params.binding,
                        &session,
                        action,
                        &mut raw_outbound,
                        &mut rpc_streams,
                        &params.event_tx,
                    ) {
                        failure = Some(LinkFailure::from_js_err(err));
                        break;
                    }
                }
                Some(Ok(Message::Ping(payload))) => {
                    raw_outbound.push_back(Message::Pong(payload));
                }
                Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | None => {
                    failure = Some(LinkFailure::from_js_err(js_err_code(
                        "ERR_SESSION_CLOSED",
                        "连接已断开",
                    )));
                    break;
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => {
                    failure = Some(LinkFailure::from_js_err(js_err(format!("连接中断: {err}"))));
                    break;
                }
            }
        }
    }

    session.close();
    drop(write_tx);
    drop(_writer_guard);
    if let Some(failure) = failure {
        let _ = params.event_tx.send(LinkEvent::Failed {
            generation,
            failure,
        });
    }
}

fn wire_to_ws_message(wire: WireFrame) -> Message {
    match wire {
        WireFrame::Text(val) => Message::Text(val.to_string().into()),
        WireFrame::Binary(bytes) => Message::Binary(bytes.into()),
    }
}

/// Returns `true` when the link task should shut down.
fn handle_link_cmd(
    generation: u32,
    cmd: LinkCmd,
    session: &mut ClientSession,
    scheduler: &mut OutboundScheduler,
    raw_outbound: &mut VecDeque<Message>,
    rpc_streams: &mut HashMap<String, String>,
    event_tx: &mpsc::UnboundedSender<LinkEvent>,
) -> bool {
    match cmd {
        LinkCmd::Close => return true,
        LinkCmd::Ping => {
            session.expire_chunks();
            raw_outbound.push_back(Message::Text(
                session.ping_envelope(conn_now_ms() as f64).into(),
            ));
        }
        LinkCmd::Presence(active) => {
            if session.authorized() {
                let msg = json!({ "kind": "presence", "active": active });
                let _ = scheduler.push_json(PriorityClass::P0Control, &msg, session.caps());
            }
        }
        LinkCmd::NoticeAck { id, handled } => {
            if session.authorized() && !id.is_empty() {
                let msg = json!({ "kind": "notice_ack", "id": id, "handled": handled });
                let _ = scheduler.push_json(PriorityClass::P0Control, &msg, session.caps());
            }
        }
        LinkCmd::SendRpc { id, route, body } => {
            if !session.authorized() {
                return false;
            }
            let mut payload = json!({ "id": id, "route": route });
            payload["body"] = body;
            match scheduler.push_auto_json(&payload, session.caps()) {
                Ok((_, Some(stream_id))) => {
                    rpc_streams.insert(id, stream_id);
                }
                Ok((_, None)) => {}
                Err(err) => {
                    let _ = event_tx.send(LinkEvent::RpcReply {
                        generation,
                        id,
                        result: None,
                        binary_result: None,
                        error: Some(err.to_string()),
                    });
                }
            }
        }
        LinkCmd::SendBinaryRpc {
            id,
            route,
            meta,
            bytes,
        } => {
            if !session.authorized() {
                return false;
            }
            let caps = session.caps();
            let mut meta_obj = match meta {
                Value::Object(map) => map,
                Value::Null => serde_json::Map::new(),
                _ => {
                    let _ = event_tx.send(LinkEvent::RpcReply {
                        generation,
                        id,
                        result: None,
                        binary_result: None,
                        error: Some("业务消息格式或长度无效".to_owned()),
                    });
                    return false;
                }
            };
            let staged = if caps.binary {
                meta_obj.insert("route".to_owned(), Value::String(route));
                encode_binary_rpc_request(&id, &Value::Object(meta_obj), &bytes).and_then(
                    |plaintext| {
                        let prio = if plaintext.len() <= CHUNK_BYTES {
                            PriorityClass::P1Interactive
                        } else {
                            PriorityClass::P2Bulk
                        };
                        scheduler.push_binary_payload(prio, plaintext)
                    },
                )
            } else {
                meta_obj.remove("route");
                meta_obj.insert("data".to_owned(), Value::String(base64_encode(&bytes)));
                let payload = json!({ "id": id, "route": route, "body": Value::Object(meta_obj) });
                scheduler
                    .push_auto_json(&payload, caps)
                    .map(|(_, stream_id)| stream_id)
            };
            match staged {
                Ok(Some(stream_id)) => {
                    rpc_streams.insert(id, stream_id);
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = event_tx.send(LinkEvent::RpcReply {
                        generation,
                        id,
                        result: None,
                        binary_result: None,
                        error: Some(err.to_string()),
                    });
                }
            }
        }
        LinkCmd::SendFileUpload {
            id,
            name,
            mime,
            bytes,
        } => {
            let caps = session.caps();
            if !session.authorized() || !caps.binary {
                let _ = event_tx.send(LinkEvent::FileUploadUnavailable { generation, id });
                return false;
            }
            let meta = json!({ "route": "/attachments/upload", "name": name, "mime": mime });
            let staged = encode_binary_rpc_request(&id, &meta, &[]).and_then(|mut plaintext| {
                plaintext.extend_from_slice(&bytes);
                let prio = if plaintext.len() <= CHUNK_BYTES {
                    PriorityClass::P1Interactive
                } else {
                    PriorityClass::P2Bulk
                };
                scheduler.push_binary_payload(prio, plaintext)
            });
            match staged {
                Ok(Some(stream_id)) => {
                    rpc_streams.insert(id, stream_id);
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = event_tx.send(LinkEvent::RpcReply {
                        generation,
                        id,
                        result: None,
                        binary_result: None,
                        error: Some(err.to_string()),
                    });
                }
            }
        }
        LinkCmd::CancelRpc { id } => {
            if let Some(stream_id) = rpc_streams.remove(&id)
                && scheduler.abort_stream(&stream_id).unwrap_or(false)
            {
                let _ = event_tx.send(LinkEvent::UploadAbortedLocally { generation, id });
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn dispatch_workspace_action(
    generation: u32,
    mode: ConnectionMode,
    dial_url: &str,
    dial_tk: &str,
    existing_binding: &RemoteBinding,
    session: &ClientSession,
    action: IncomingAction,
    raw_outbound: &mut VecDeque<Message>,
    rpc_streams: &mut HashMap<String, String>,
    event_tx: &mpsc::UnboundedSender<LinkEvent>,
) -> Result<(), JsError> {
    let _ = event_tx.send(LinkEvent::Received { generation });
    match action.kind.as_str() {
        "noop" => {}
        "reply" => {
            if let Some(frames) = action.frames {
                for wire in frames {
                    raw_outbound.push_back(Message::Text(wire.into()));
                }
            }
        }
        "pending" => {
            let _ = event_tx.send(LinkEvent::Pending { generation });
        }
        "online" => {
            let binding = merge_authorized_binding(
                &existing_binding.pc,
                &existing_binding.name,
                Some(existing_binding),
                mode,
                dial_url,
                dial_tk,
                &action,
            )?;
            let _ = event_tx.send(LinkEvent::Authorized {
                generation,
                binding,
                binary: session.binary(),
            });
        }
        "event" => {
            if let Some(topic) = action.topic {
                let _ = event_tx.send(LinkEvent::Topic { generation, topic });
            }
        }
        "terminal" => {
            if let Some(event) = action.terminal {
                let _ = event_tx.send(LinkEvent::Terminal { generation, event });
            }
        }
        "stream" => {
            if let Some(event) = action.stream {
                let _ = event_tx.send(LinkEvent::Stream { generation, event });
            }
        }
        "notice" => {
            if let Some(notice) = action.notice {
                let _ = event_tx.send(LinkEvent::Notice { generation, notice });
            }
        }
        "rpc_reply" => {
            if let Some(id) = action.id {
                rpc_streams.remove(&id);
                let _ = event_tx.send(LinkEvent::RpcReply {
                    generation,
                    id,
                    result: action.result,
                    binary_result: action.binary_result,
                    error: action.error,
                });
            }
        }
        _ => {}
    }
    Ok(())
}

async fn run_pairing_actor(
    policy: DialPolicy,
    config: PairingClientConfig,
    event_tx: mpsc::UnboundedSender<RemoteEvent>,
    mut cmd_rx: mpsc::UnboundedReceiver<ActorCmd>,
) {
    let lan = config.mode == "lan";
    let mode = if lan {
        ConnectionMode::Direct
    } else {
        ConnectionMode::Relay
    };
    let pinned = config.pinned_host_pk.clone().filter(|s| !s.is_empty());

    if lan {
        let fp_ok = decode_lower_hex::<8>(&config.pk_fingerprint).is_ok()
            && pinned
                .as_deref()
                .is_none_or(|pin| pin.starts_with(&config.pk_fingerprint));
        if !fp_ok {
            let _ = event_tx.send(RemoteEvent::error(
                Some("ERR_HOST_KEY_MISMATCH".to_owned()),
                "局域网 PC 身份公钥不匹配".to_owned(),
                None,
                None,
            ));
            return;
        }
    }

    let invite = if lan && pinned.is_none() {
        match random_hex(16) {
            Ok(inv) => inv,
            Err(err) => {
                let _ = event_tx.send(RemoteEvent::error(None, err.to_string(), None, None));
                return;
            }
        }
    } else if !lan {
        config.invite.clone()
    } else {
        String::new()
    };
    let pairing = !invite.is_empty();

    let mut session = match ClientSession::new(
        config.device_id.clone(),
        config.seed_hex.clone(),
        config.pc.clone(),
        invite,
        pinned,
    ) {
        Ok(session) => session,
        Err(err) => {
            let _ = event_tx.send(RemoteEvent::error(
                err.code().map(str::to_owned),
                err.message().to_owned(),
                None,
                None,
            ));
            return;
        }
    };

    let ws_url = if lan {
        match build_direct_client_ws_url(&config.url, &config.pc, &session.conn()) {
            Ok(url) => format!("{url}{}", if pairing { "&pair=1" } else { "&auth=1" }),
            Err(err) => {
                let _ = event_tx.send(RemoteEvent::error(
                    Some("ERR_INVALID_ARGUMENT".to_owned()),
                    err.to_string(),
                    None,
                    None,
                ));
                return;
            }
        }
    } else {
        match build_client_ws_url(&config.url, &config.pc, &session.conn()) {
            Ok(url) => url,
            Err(err) => {
                let _ = event_tx.send(RemoteEvent::error(
                    Some("ERR_INVALID_ARGUMENT".to_owned()),
                    err.to_string(),
                    None,
                    None,
                ));
                return;
            }
        }
    };

    let mut hard_deadline = Instant::now()
        + if lan {
            if pairing {
                LAN_PAIR_INIT_TIMEOUT
            } else {
                LAN_AUTH_TIMEOUT
            }
        } else {
            PAIRING_TTL_TIMEOUT
        };
    let mut silence_deadline = pairing.then(|| Instant::now() + PAIRING_SILENCE_TIMEOUT);

    let dial_tk = if lan { "" } else { config.tk.as_str() };
    let dial_result = tokio::select! {
        biased;
        cmd = recv_close(&mut cmd_rx) => {
            if cmd {
                session.close();
                return;
            }
            unreachable!()
        }
        _ = time::sleep_until(min_deadline(hard_deadline, silence_deadline)) => {
            let _ = event_tx.send(RemoteEvent::error(
                Some("ERR_SESSION_CLOSED".to_owned()),
                "连接已断开".to_owned(),
                None,
                None,
            ));
            session.close();
            return;
        }
        res = dial_ws(&policy, mode, &ws_url, dial_tk) => res,
    };

    let mut socket = match dial_result {
        Ok(socket) => socket,
        Err(failure) => {
            let _ = event_tx.send(RemoteEvent::error(
                Some(failure.code),
                failure.message,
                failure.permission,
                failure.resource,
            ));
            session.close();
            return;
        }
    };

    let write_timeout = WS_WRITE_TIMEOUT;
    let close_timeout = WS_CLOSE_TIMEOUT;
    let hello = match session.hello_envelope() {
        Ok(hello) => hello,
        Err(err) => {
            let _ = event_tx.send(RemoteEvent::error(
                err.code().map(str::to_owned),
                err.message().to_owned(),
                None,
                None,
            ));
            session.close();
            close_pairing_socket(&mut socket, &mut cmd_rx, close_timeout).await;
            return;
        }
    };
    let hello_deadline =
        (Instant::now() + write_timeout).min(min_deadline(hard_deadline, silence_deadline));
    match send_pairing_message(
        &mut socket,
        &mut cmd_rx,
        Message::Text(hello.into()),
        hello_deadline,
    )
    .await
    {
        PairingSendOutcome::Sent => {}
        PairingSendOutcome::Closed => {
            session.close();
            return;
        }
        PairingSendOutcome::Failed(message) => {
            let _ = event_tx.send(RemoteEvent::error(
                Some("ERR_SESSION_CLOSED".to_owned()),
                message,
                None,
                None,
            ));
            session.close();
            return;
        }
    }

    let mut explicit_close = false;
    let mut skip_close = false;
    'pairing: loop {
        let wake_at = min_deadline(hard_deadline, silence_deadline);
        tokio::select! {
            biased;
            cmd = recv_close(&mut cmd_rx) => {
                if cmd {
                    explicit_close = true;
                    break;
                }
            }
            _ = time::sleep_until(wake_at) => {
                let _ = event_tx.send(RemoteEvent::error(
                    Some("ERR_SESSION_CLOSED".to_owned()),
                    "连接已断开".to_owned(),
                    None,
                    None,
                ));
                break;
            }
            incoming = socket.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    let action = match session.receive_raw(text.to_string()) {
                        Ok(action) => action,
                        Err(err) => {
                            let _ = event_tx.send(RemoteEvent::error(
                                err.code().map(str::to_owned),
                                err.message().to_owned(),
                                None,
                                None,
                            ));
                            break;
                        }
                    };
                    if lan
                        && action.kind == "reply"
                        && !action
                            .host_pk
                            .as_deref()
                            .or(session.host_pk().as_deref())
                            .is_some_and(|pk| pk.starts_with(&config.pk_fingerprint))
                    {
                        let _ = event_tx.send(RemoteEvent::error(
                            Some("ERR_HOST_KEY_MISMATCH".to_owned()),
                            "局域网 PC 身份公钥不匹配".to_owned(),
                            None,
                            None,
                        ));
                        break;
                    }
                    if pairing && action.kind != "online" {
                        silence_deadline = Some(Instant::now() + PAIRING_SILENCE_TIMEOUT);
                    }
                    match action.kind.as_str() {
                        "noop" => {}
                        "reply" => {
                            if let Some(frames) = action.frames {
                                for wire in frames {
                                    let send_deadline = (Instant::now() + write_timeout)
                                        .min(min_deadline(hard_deadline, silence_deadline));
                                    match send_pairing_message(
                                        &mut socket,
                                        &mut cmd_rx,
                                        Message::Text(wire.into()),
                                        send_deadline,
                                    )
                                    .await
                                    {
                                        PairingSendOutcome::Sent => {}
                                        PairingSendOutcome::Closed => {
                                            explicit_close = true;
                                            break 'pairing;
                                        }
                                        PairingSendOutcome::Failed(message) => {
                                            let _ = event_tx.send(RemoteEvent::error(
                                                Some("ERR_SESSION_CLOSED".to_owned()),
                                                message,
                                                None,
                                                None,
                                            ));
                                            skip_close = true;
                                            break 'pairing;
                                        }
                                    }
                                }
                            }
                        }
                        "pending" => {
                            if lan && pairing {
                                hard_deadline = Instant::now() + PAIRING_TTL_TIMEOUT;
                            }
                            if let Some(code) = action.code {
                                let _ = event_tx.send(RemoteEvent::pending(code));
                            }
                        }
                        "online" => {
                            if let Ok(frame) = session.seal_presence(config.active) {
                                let msg = if let Some(bin) = frame.binary_frame {
                                    Some(Message::Binary(bin.into()))
                                } else {
                                    frame.frame.map(|t| Message::Text(t.into()))
                                };
                                if let Some(msg) = msg {
                                    match send_pairing_message(
                                        &mut socket,
                                        &mut cmd_rx,
                                        msg,
                                        Instant::now() + write_timeout,
                                    )
                                    .await
                                    {
                                        PairingSendOutcome::Sent => {}
                                        PairingSendOutcome::Closed => {
                                            explicit_close = true;
                                            break;
                                        }
                                        PairingSendOutcome::Failed(_) => {
                                            skip_close = true;
                                        }
                                    }
                                }
                            }
                            let fallback_name = if !config.name.is_empty() {
                                config.name.as_str()
                            } else {
                                config.pc.as_str()
                            };
                            match merge_authorized_binding(
                                &config.pc,
                                fallback_name,
                                None,
                                mode,
                                &config.url,
                                dial_tk,
                                &action,
                            ) {
                                Ok(binding) => {
                                    let route = RemoteActiveRoute::from_mode(mode, config.url.clone());
                                    let _ = event_tx.send(RemoteEvent::online(binding, route));
                                }
                                Err(err) => {
                                    let _ = event_tx.send(RemoteEvent::error(
                                        err.code().map(str::to_owned),
                                        err.message().to_owned(),
                                        None,
                                        None,
                                    ));
                                }
                            }
                            break;
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Ping(payload))) => {
                    let send_deadline = (Instant::now() + write_timeout)
                        .min(min_deadline(hard_deadline, silence_deadline));
                    match send_pairing_message(
                        &mut socket,
                        &mut cmd_rx,
                        Message::Pong(payload),
                        send_deadline,
                    )
                    .await
                    {
                        PairingSendOutcome::Sent => {}
                        PairingSendOutcome::Closed => {
                            explicit_close = true;
                            break;
                        }
                        PairingSendOutcome::Failed(message) => {
                            let _ = event_tx.send(RemoteEvent::error(
                                Some("ERR_SESSION_CLOSED".to_owned()),
                                message,
                                None,
                                None,
                            ));
                            skip_close = true;
                            break;
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | None => {
                    if pairing {
                        let msg = if lan {
                            "局域网配对已中断，请重试"
                        } else {
                            "配对已中断，请在 PC 上重新生成二维码或短码后再试"
                        };
                        let _ = event_tx.send(RemoteEvent::error(
                            Some("ERR_SESSION_CLOSED".to_owned()),
                            msg.to_owned(),
                            None,
                            None,
                        ));
                    } else {
                        let _ = event_tx.send(RemoteEvent::error(
                            Some("ERR_SESSION_CLOSED".to_owned()),
                            "连接已断开".to_owned(),
                            None,
                            None,
                        ));
                    }
                    skip_close = true;
                    break;
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => {
                    let _ = event_tx.send(RemoteEvent::error(
                        Some("ERR_SESSION_CLOSED".to_owned()),
                        format!("连接中断: {err}"),
                        None,
                        None,
                    ));
                    skip_close = true;
                    break;
                }
            }
        }
    }

    session.close();
    if !explicit_close && !skip_close {
        close_pairing_socket(&mut socket, &mut cmd_rx, close_timeout).await;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum PairingSendOutcome {
    Sent,
    Closed,
    Failed(String),
}

async fn send_pairing_message<S, E>(
    sink: &mut S,
    cmd_rx: &mut mpsc::UnboundedReceiver<ActorCmd>,
    msg: Message,
    deadline: Instant,
) -> PairingSendOutcome
where
    S: futures_util::Sink<Message, Error = E> + Unpin,
    E: std::fmt::Display,
{
    tokio::select! {
        biased;
        _ = recv_close(cmd_rx) => PairingSendOutcome::Closed,
        res = time::timeout_at(deadline, sink.send(msg)) => match res {
            Ok(Ok(())) => PairingSendOutcome::Sent,
            Ok(Err(err)) => PairingSendOutcome::Failed(format!("连接中断: {err}")),
            Err(_) => PairingSendOutcome::Failed("写入连接超时".to_owned()),
        },
    }
}

async fn close_pairing_socket<S, E>(
    sink: &mut S,
    cmd_rx: &mut mpsc::UnboundedReceiver<ActorCmd>,
    timeout: Duration,
) where
    S: futures_util::Sink<Message, Error = E> + Unpin,
{
    tokio::select! {
        biased;
        _ = recv_close(cmd_rx) => {}
        _ = time::timeout(timeout, sink.close()) => {}
    }
}

async fn recv_close(cmd_rx: &mut mpsc::UnboundedReceiver<ActorCmd>) -> bool {
    loop {
        match cmd_rx.recv().await {
            Some(ActorCmd::Close) | None => return true,
            Some(_) => {}
        }
    }
}

fn min_deadline(hard: Instant, silence: Option<Instant>) -> Instant {
    match silence {
        Some(s) => hard.min(s),
        None => hard,
    }
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(at) => time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

struct ClientHandle {
    cmd_tx: mpsc::UnboundedSender<ActorCmd>,
    event_rx: Arc<AsyncMutex<mpsc::UnboundedReceiver<RemoteEvent>>>,
    closed: AtomicBool,
}

impl ClientHandle {
    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.cmd_tx.send(ActorCmd::Close);
        }
    }
}

/// Native mobile remote client managing multipath WebSocket + E2EE + priority mux + offline cache.
#[class]
pub struct NativeRemoteClient {
    handle: Arc<ClientHandle>,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<NativeRemoteClient>();
};

impl Drop for NativeRemoteClient {
    fn drop(&mut self) {
        self.handle.close();
    }
}

impl NativeRemoteClient {
    fn open_workspace_internal(
        sys: System,
        config: WorkspaceClientConfig,
        cache: Option<Arc<AsyncMutex<CacheInner>>>,
    ) -> Self {
        let rt = shared_runtime_handle();
        let policy = DialPolicy::from_system(&sys);
        let media_cache_dir = crate::resolve_media_preview_cache_dir(&sys);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let actor = WorkspaceActor::new(
            rt.clone(),
            policy,
            media_cache_dir,
            config,
            cache,
            event_tx,
            cmd_rx,
        );
        rt.spawn(actor.run());
        Self {
            handle: Arc::new(ClientHandle {
                cmd_tx,
                event_rx: Arc::new(AsyncMutex::new(event_rx)),
                closed: AtomicBool::new(false),
            }),
        }
    }

    fn open_pairing_internal(
        sys: System,
        config: PairingClientConfig,
    ) -> Self {
        let rt = shared_runtime_handle();
        let policy = DialPolicy::from_system(&sys);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        rt.spawn(run_pairing_actor(policy, config, event_tx, cmd_rx));
        Self {
            handle: Arc::new(ClientHandle {
                cmd_tx,
                event_rx: Arc::new(AsyncMutex::new(event_rx)),
                closed: AtomicBool::new(false),
            }),
        }
    }

    fn clone_handle(this: &Instance<Self>) -> Result<Arc<ClientHandle>, JsError> {
        if this.is_disposed() {
            return Err(js_err_code("ERR_SESSION_CLOSED", "连接已断开"));
        }
        Ok(this.with(|client| Arc::clone(&client.handle)))
    }

    async fn next_events_handle(handle: Arc<ClientHandle>) -> Vec<RemoteEvent> {
        let mut rx = handle.event_rx.lock().await;
        let Some(first) = rx.recv().await else {
            return Vec::new();
        };
        let mut batch = Vec::with_capacity(4);
        batch.push(first);
        while batch.len() < MAX_EVENT_BATCH {
            match rx.try_recv() {
                Ok(ev) => batch.push(ev),
                Err(_) => break,
            }
        }
        batch
    }

    async fn request_handle(
        handle: Arc<ClientHandle>,
        route: String,
        body: Value,
        signal: Option<SessionAbortSignal>,
    ) -> Result<RpcReplyValue, JsError> {
        if signal.as_ref().is_some_and(SessionAbortSignal::is_aborted) {
            return Err(abort_error());
        }
        let id = random_hex(16).map_err(js_err)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        handle
            .cmd_tx
            .send(ActorCmd::Request {
                id: id.clone(),
                route,
                body,
                reply: reply_tx,
            })
            .map_err(|_| js_err_code("ERR_SESSION_CLOSED", "连接已断开"))?;
        await_rpc_reply(&handle, id, reply_rx, signal).await
    }

    async fn upload_binary_handle(
        handle: Arc<ClientHandle>,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
        signal: Option<SessionAbortSignal>,
    ) -> Result<Value, JsError> {
        if signal.as_ref().is_some_and(SessionAbortSignal::is_aborted) {
            return Err(abort_error());
        }
        let id = random_hex(16).map_err(js_err)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        handle
            .cmd_tx
            .send(ActorCmd::UploadBinary {
                id: id.clone(),
                route,
                meta,
                bytes,
                reply: reply_tx,
            })
            .map_err(|_| js_err_code("ERR_SESSION_CLOSED", "连接已断开"))?;
        match await_rpc_reply(&handle, id, reply_rx, signal).await? {
            RpcReplyValue::Json(v) => Ok(v),
            _ => Ok(Value::Null),
        }
    }

    async fn upload_file_handle(
        handle: Arc<ClientHandle>,
        name: String,
        mime: String,
        source: crate::PickedBlob,
        signal: Option<SessionAbortSignal>,
    ) -> Result<Option<Value>, JsError> {
        if signal.as_ref().is_some_and(SessionAbortSignal::is_aborted) {
            return Err(abort_error());
        }
        let Some(bytes) = source.bytes else {
            return Ok(None);
        };
        let id = random_hex(16).map_err(js_err)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        handle
            .cmd_tx
            .send(ActorCmd::UploadFile {
                id: id.clone(),
                name,
                mime,
                bytes,
                reply: reply_tx,
            })
            .map_err(|_| js_err_code("ERR_SESSION_CLOSED", "连接已断开"))?;
        await_rpc_reply(&handle, id, reply_rx, signal).await
    }
}

async fn await_rpc_reply<T>(
    handle: &ClientHandle,
    id: String,
    reply_rx: oneshot::Receiver<Result<T, JsError>>,
    signal: Option<SessionAbortSignal>,
) -> Result<T, JsError> {
    let Some(signal) = signal else {
        return reply_rx
            .await
            .map_err(|_| js_err_code("ERR_SESSION_CLOSED", "连接已断开"))?;
    };
    let mut abort = signal.subscribe();
    if *abort.borrow() {
        let _ = handle.cmd_tx.send(ActorCmd::CancelRpc { id });
        return Err(abort_error());
    }
    tokio::select! {
        biased;
        _ = abort.changed() => {
            let _ = handle.cmd_tx.send(ActorCmd::CancelRpc { id });
            Err(abort_error())
        }
        res = reply_rx => res.map_err(|_| js_err_code("ERR_SESSION_CLOSED", "连接已断开"))?,
    }
}

#[class]
impl NativeRemoteClient {
    /// Opens a persistent multipath workspace client bound to an optional [`NativeOfflineCache`].
    pub async fn open_workspace(
        sys: System,
        config: WorkspaceClientConfig,
        cache: Option<Instance<NativeOfflineCache>>,
    ) -> Result<Self, JsError> {
        let cache_inner = cache
            .as_ref()
            .map(NativeOfflineCache::clone_inner)
            .transpose()?;
        Ok(Self::open_workspace_internal(sys, config, cache_inner))
    }

    /// Starts a one-shot pairing client for QR/deep-link/short-code relay or LAN pairing.
    pub async fn open_pairing(
        sys: System,
        config: PairingClientConfig,
    ) -> Result<Self, JsError> {
        Ok(Self::open_pairing_internal(sys, config))
    }

    /// Supplies updated lifecycle, network, keep-alive, or replaced binding state.
    pub fn update_context(&self, context: RemoteWorkspaceContext) {
        if !self.handle.closed.load(Ordering::Acquire) {
            let _ = self.handle.cmd_tx.send(ActorCmd::UpdateContext(context));
        }
    }

    /// Awaits the next committed batch of events from the native actor (empty when closed).
    pub async fn next_events(this: Instance<Self>) -> Vec<RemoteEvent> {
        let Ok(handle) = Self::clone_handle(&this) else {
            return Vec::new();
        };
        Self::next_events_handle(handle).await
    }

    /// Executes an encrypted RPC request, directly persisting cacheable replies in Rust and
    /// returning native `ImageData`-backed preview blobs for binary `/attachments/preview`.
    pub async fn request(
        this: Instance<Self>,
        route: String,
        body: Value,
        signal: Option<SessionAbortSignal>,
    ) -> Result<RpcReplyValue, JsError> {
        let handle = Self::clone_handle(&this)?;
        Self::request_handle(handle, route, body, signal).await
    }

    /// Uploads a binary RPC payload using negotiated binary chunks (`P2Bulk`) or JSON base64 fallback.
    pub async fn upload_binary(
        this: Instance<Self>,
        route: String,
        meta: Value,
        bytes: Vec<u8>,
        signal: Option<SessionAbortSignal>,
    ) -> Result<Value, JsError> {
        let handle = Self::clone_handle(&this)?;
        Self::upload_binary_handle(handle, route, meta, bytes, signal).await
    }

    /// Uploads a picker blob directly from its shared native `ImageData` bytes (`null` if unavailable).
    pub async fn upload_file(
        this: Instance<Self>,
        name: String,
        mime: String,
        source: crate::PickedBlob,
        signal: Option<SessionAbortSignal>,
    ) -> Result<Option<Value>, JsError> {
        let handle = Self::clone_handle(&this)?;
        Self::upload_file_handle(handle, name, mime, source, signal).await
    }

    /// Sends a `P0Control` `notice_ack` receipt back to the host PC.
    pub fn ack_notice(&self, id: String, handled: bool) {
        if !self.handle.closed.load(Ordering::Acquire) {
            let _ = self
                .handle
                .cmd_tx
                .send(ActorCmd::AckNotice { id, handled });
        }
    }

    /// Marks external JS-level work (e.g. multi-file picker transfers) busy so direct handover waits.
    pub fn set_external_busy(&self, busy: bool) {
        if !self.handle.closed.load(Ordering::Acquire) {
            let _ = self.handle.cmd_tx.send(ActorCmd::SetExternalBusy(busy));
        }
    }

    /// Closes all active connections, rejects pending RPCs, and ends the event stream.
    pub fn close(&self) {
        self.handle.close();
    }
}
