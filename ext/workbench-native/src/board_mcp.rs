//! Process-local loopback Streamable HTTP MCP server exposing session coordination board tools.

use crate::{
    process::Cancellation,
    repo::{
        TaskWorkspace,
        board::{
            self, BoardAuthorKind, BoardCircuitBreakerError, BoardCircuitLimits, BoardPostInput,
            BoardPostKind, BoardReadQuery, BoardSleepInput, COORDINATOR_CURSOR_ID, COORDINATOR_KEY,
            MAX_POST_BODY_CHARS, MAX_READ_LIMIT, MAX_SLEEP_REASON_CHARS,
        },
    },
    state::State,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt,
    net::{SocketAddr, TcpListener as StdTcpListener},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time,
};

/// Canonical MCP server name injected into Codex and Antigravity ACP sessions.
pub(crate) const BOARD_MCP_SERVER_NAME: &str = "workbench_board";
/// Canonical tool names served by [`BoardMcpServer`] and whitelisted in ACP permissions.
pub(crate) const BOARD_MCP_TOOL_NAMES: &[&str] = &["board_read", "board_post", "board_sleep"];

const MCP_ENDPOINT_PATH: &str = "/mcp";
const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2025-06-18";
const SUPPORTED_MCP_PROTOCOL_VERSIONS: &[&str] = &[
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

const MAX_HTTP_HEAD_BYTES: usize = 16 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;
const HTTP_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(15);

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_INTERNAL_ERROR: i64 = -32603;

/// Loopback Streamable HTTP MCP endpoint and per-attempt Bearer token injected into an agent call.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct BoardMcpEndpoint {
    url: String,
    token: String,
}

impl BoardMcpEndpoint {
    /// Creates a loopback MCP endpoint pairing a URL and a Bearer token.
    pub(crate) fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            token: token.into(),
        }
    }

    /// Returns the Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp`).
    #[must_use]
    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// Returns the raw Bearer token issued for this attempt.
    #[must_use]
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    /// Returns the canonical MCP server identifier (`workbench_board`).
    #[must_use]
    pub(crate) const fn server_name(&self) -> &'static str {
        BOARD_MCP_SERVER_NAME
    }

    /// Formats the `Authorization` header value (`Bearer <token>`).
    #[must_use]
    pub(crate) fn bearer_header_value(&self) -> String {
        format!("Bearer {}", self.token)
    }
}

impl fmt::Debug for BoardMcpEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoardMcpEndpoint")
            .field("url", &self.url)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// Authenticated actor identity and permission tier bound to a board MCP Bearer token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BoardPrincipal {
    /// Session coordinator: reads, posts any kind (including `decision` and `pinned`), cannot sleep.
    Coordinator,
    /// Worker attempt bound to its task identity and one of the three [`TaskWorkspace`] tiers.
    Worker {
        task_id: String,
        task_key: String,
        attempt: String,
        workspace: TaskWorkspace,
    },
    /// Read-only observer (such as candidate review): may only call `board_read` without advancing cursors.
    Observer { actor_key: String },
}

/// Registration payload used by [`State::register_board_token`] to issue a scoped Bearer token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BoardTokenSpec {
    pub root: String,
    pub requirement: String,
    pub rev: Option<i64>,
    pub principal: BoardPrincipal,
    pub limits: BoardCircuitLimits,
}

impl BoardTokenSpec {
    /// Creates a coordinator-scoped board token spec for a session.
    #[must_use]
    pub(crate) fn coordinator(root: impl Into<String>, requirement: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            requirement: requirement.into(),
            rev: None,
            principal: BoardPrincipal::Coordinator,
            limits: BoardCircuitLimits::default(),
        }
    }

    /// Creates a worker-scoped board token spec bound to a task attempt and workspace tier.
    #[must_use]
    pub(crate) fn worker(
        root: impl Into<String>,
        requirement: impl Into<String>,
        task_id: impl Into<String>,
        task_key: impl Into<String>,
        attempt: impl Into<String>,
        workspace: TaskWorkspace,
    ) -> Self {
        Self {
            root: root.into(),
            requirement: requirement.into(),
            rev: None,
            principal: BoardPrincipal::Worker {
                task_id: task_id.into(),
                task_key: task_key.into(),
                attempt: attempt.into(),
                workspace,
            },
            limits: BoardCircuitLimits::default(),
        }
    }

    /// Creates a read-only observer board token spec for a session.
    #[must_use]
    pub(crate) fn observer(
        root: impl Into<String>,
        requirement: impl Into<String>,
        actor_key: impl Into<String>,
    ) -> Self {
        Self {
            root: root.into(),
            requirement: requirement.into(),
            rev: None,
            principal: BoardPrincipal::Observer {
                actor_key: actor_key.into(),
            },
            limits: BoardCircuitLimits::default(),
        }
    }

    /// Overrides the session revision attached to posts authored with this token.
    #[must_use]
    pub(crate) fn with_rev(mut self, rev: i64) -> Self {
        self.rev = Some(rev);
        self
    }

    /// Overrides the board circuit-breaker limits enforced for this token.
    #[must_use]
    pub(crate) fn with_limits(mut self, limits: BoardCircuitLimits) -> Self {
        self.limits = limits;
        self
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.root.trim().is_empty(), "公告板令牌缺少仓库根目录");
        ensure!(!self.requirement.trim().is_empty(), "公告板令牌缺少会话标识");
        if let Some(rev) = self.rev {
            ensure!(rev >= 0, "公告板令牌会话版本号无效");
        }
        match &self.principal {
            BoardPrincipal::Coordinator => {}
            BoardPrincipal::Worker {
                task_id,
                task_key,
                attempt,
                ..
            } => {
                ensure!(!task_id.trim().is_empty(), "worker 公告板令牌缺少 taskId");
                ensure!(!task_key.trim().is_empty(), "worker 公告板令牌缺少 taskKey");
                ensure!(!attempt.trim().is_empty(), "worker 公告板令牌缺少 attempt");
            }
            BoardPrincipal::Observer { actor_key } => {
                ensure!(!actor_key.trim().is_empty(), "只读公告板令牌缺少 actorKey");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct BoardTokenRecord {
    root: String,
    requirement: String,
    rev: Option<i64>,
    principal: BoardPrincipal,
    limits: BoardCircuitLimits,
}

impl BoardTokenRecord {
    fn from_spec(spec: BoardTokenSpec) -> Self {
        Self {
            root: spec.root,
            requirement: spec.requirement,
            rev: spec.rev,
            principal: spec.principal,
            limits: spec.limits,
        }
    }

    fn cursor_task_id(&self) -> Option<&str> {
        match &self.principal {
            BoardPrincipal::Coordinator => Some(COORDINATOR_CURSOR_ID),
            BoardPrincipal::Worker { task_id, .. } => Some(task_id.as_str()),
            BoardPrincipal::Observer { .. } => None,
        }
    }

    fn can_post(&self) -> bool {
        matches!(
            self.principal,
            BoardPrincipal::Coordinator | BoardPrincipal::Worker { .. }
        )
    }

    fn can_pin(&self) -> bool {
        matches!(self.principal, BoardPrincipal::Coordinator)
    }

    fn can_post_decision(&self) -> bool {
        matches!(self.principal, BoardPrincipal::Coordinator)
    }

    fn can_sleep(&self) -> bool {
        matches!(self.principal, BoardPrincipal::Worker { .. })
    }

    fn worker_task_id(&self) -> Option<&str> {
        match &self.principal {
            BoardPrincipal::Worker { task_id, .. } => Some(task_id.as_str()),
            BoardPrincipal::Coordinator | BoardPrincipal::Observer { .. } => None,
        }
    }

    fn author_fields(&self) -> Option<(BoardAuthorKind, Option<&str>, &str, Option<&str>)> {
        match &self.principal {
            BoardPrincipal::Coordinator => {
                Some((BoardAuthorKind::Coordinator, None, COORDINATOR_KEY, None))
            }
            BoardPrincipal::Worker {
                task_id,
                task_key,
                attempt,
                ..
            } => Some((
                BoardAuthorKind::Worker,
                Some(task_id.as_str()),
                task_key.as_str(),
                Some(attempt.as_str()),
            )),
            BoardPrincipal::Observer { .. } => None,
        }
    }

    fn initialize_instructions(&self) -> String {
        match &self.principal {
            BoardPrincipal::Coordinator => format!(
                "Session board MCP for session {} as coordinator (read/post/pin enabled).",
                self.requirement
            ),
            BoardPrincipal::Worker {
                task_key,
                workspace,
                ..
            } => {
                let ws = match workspace {
                    TaskWorkspace::Readonly => "readonly",
                    TaskWorkspace::Direct => "direct",
                    TaskWorkspace::Worktree => "worktree",
                };
                format!(
                    "Session board MCP for session {} as worker {task_key} (workspace={ws}; read/post/sleep enabled).",
                    self.requirement
                )
            }
            BoardPrincipal::Observer { actor_key } => format!(
                "Session board MCP for session {} as read-only observer {actor_key} (board_read only).",
                self.requirement
            ),
        }
    }
}

/// RAII handle that revokes an issued board MCP Bearer token as soon as the attempt ends.
#[must_use = "dropping BoardTokenGuard immediately revokes the MCP bearer token"]
pub(crate) struct BoardTokenGuard {
    server: Weak<BoardMcpServer>,
    token_hash: [u8; 32],
    revoked: bool,
}

impl BoardTokenGuard {
    /// Explicitly revokes the Bearer token ahead of scope exit.
    pub(crate) fn revoke(mut self) {
        self.revoke_inner();
    }

    fn revoke_inner(&mut self) {
        if self.revoked {
            return;
        }
        self.revoked = true;
        if let Some(server) = self.server.upgrade() {
            server.remove_token(&self.token_hash);
        }
    }
}

impl fmt::Debug for BoardTokenGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoardTokenGuard")
            .field("revoked", &self.revoked)
            .finish()
    }
}

impl Drop for BoardTokenGuard {
    fn drop(&mut self) {
        self.revoke_inner();
    }
}

#[derive(Default)]
struct ServerLifecycle {
    shutdown: bool,
    addr: Option<SocketAddr>,
    cancel: Option<Cancellation>,
    accept_task: Option<JoinHandle<()>>,
}

/// In-process loopback Streamable HTTP MCP server mounted on [`State`].
#[derive(Default)]
pub(crate) struct BoardMcpServer {
    lifecycle: Mutex<ServerLifecycle>,
    tokens: Mutex<HashMap<[u8; 32], Arc<BoardTokenRecord>>>,
}

impl BoardMcpServer {
    /// Creates an idle board MCP server that binds `127.0.0.1:0` on first token registration.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns the active loopback socket address if the server is currently listening.
    #[must_use]
    pub(crate) fn local_addr(&self) -> Option<SocketAddr> {
        self.lifecycle
            .lock()
            .expect("board mcp lifecycle lock poisoned")
            .addr
    }

    /// Returns the number of currently active Bearer tokens (primarily for diagnostics and tests).
    #[cfg(test)]
    pub(crate) fn active_token_count(&self) -> usize {
        self.tokens
            .lock()
            .expect("board mcp token lock poisoned")
            .len()
    }

    /// Ensures the loopback listener is running and registers a fresh random Bearer token.
    ///
    /// # Errors
    /// Returns an error if the server was shut down, token spec validation fails, listener binding
    /// fails, or secure random bytes cannot be generated.
    pub(crate) fn register_token(
        self: &Arc<Self>,
        state: &Arc<State>,
        spec: BoardTokenSpec,
    ) -> Result<(BoardMcpEndpoint, BoardTokenGuard)> {
        spec.validate()?;
        let addr = self.ensure_started(state)?;
        let raw_bytes = workbench_protocol::random_bytes::<32>()
            .context("生成公告板 MCP 随机令牌失败")?;
        let token = hex::encode(raw_bytes);
        let token_hash = hash_token(&token);
        let record = Arc::new(BoardTokenRecord::from_spec(spec));

        {
            let lifecycle = self
                .lifecycle
                .lock()
                .expect("board mcp lifecycle lock poisoned");
            ensure!(!lifecycle.shutdown, "公告板 MCP 服务已关闭");
            let mut tokens = self.tokens.lock().expect("board mcp token lock poisoned");
            tokens.insert(token_hash, record);
        }

        let endpoint = BoardMcpEndpoint::new(format!("http://{addr}{MCP_ENDPOINT_PATH}"), token);
        let guard = BoardTokenGuard {
            server: Arc::downgrade(self),
            token_hash,
            revoked: false,
        };
        Ok((endpoint, guard))
    }

    fn ensure_started(self: &Arc<Self>, state: &Arc<State>) -> Result<SocketAddr> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .expect("board mcp lifecycle lock poisoned");
        ensure!(!lifecycle.shutdown, "公告板 MCP 服务已关闭");
        if let Some(addr) = lifecycle.addr {
            return Ok(addr);
        }
        let std_listener =
            StdTcpListener::bind("127.0.0.1:0").context("绑定公告板 MCP 本地监听端口失败")?;
        std_listener
            .set_nonblocking(true)
            .context("设置公告板 MCP 非阻塞监听失败")?;
        let addr = std_listener
            .local_addr()
            .context("读取公告板 MCP 监听地址失败")?;
        let rt = crate::process::runtime()?;
        let tokio_listener = {
            let _enter = rt.enter();
            TcpListener::from_std(std_listener).context("注册公告板 MCP 异步监听器失败")?
        };
        let cancel = Cancellation::default();
        let server_weak = Arc::downgrade(self);
        let state_weak = Arc::downgrade(state);
        let loop_cancel = cancel.clone();
        let handle = rt.spawn(async move {
            run_accept_loop(tokio_listener, server_weak, state_weak, loop_cancel).await;
        });
        lifecycle.addr = Some(addr);
        lifecycle.cancel = Some(cancel);
        lifecycle.accept_task = Some(handle);
        Ok(addr)
    }

    fn authenticate(&self, raw_token: &str) -> Option<Arc<BoardTokenRecord>> {
        let hash = hash_token(raw_token);
        self.tokens
            .lock()
            .expect("board mcp token lock poisoned")
            .get(&hash)
            .cloned()
    }

    fn remove_token(&self, token_hash: &[u8; 32]) {
        self.tokens
            .lock()
            .expect("board mcp token lock poisoned")
            .remove(token_hash);
    }

    /// Stops accepting new connections, cancels in-flight handlers, and revokes all active tokens.
    pub(crate) fn shutdown(&self) {
        let (cancel, accept_task) = {
            let mut lifecycle = self
                .lifecycle
                .lock()
                .expect("board mcp lifecycle lock poisoned");
            lifecycle.shutdown = true;
            lifecycle.addr = None;
            (lifecycle.cancel.take(), lifecycle.accept_task.take())
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        if let Some(handle) = accept_task {
            handle.abort();
        }
        self.tokens
            .lock()
            .expect("board mcp token lock poisoned")
            .clear();
    }
}

impl Drop for BoardMcpServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn hash_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

async fn run_accept_loop(
    listener: TcpListener,
    server: Weak<BoardMcpServer>,
    state: Weak<State>,
    cancel: Cancellation,
) {
    loop {
        let accepted = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = listener.accept() => res,
        };
        let (stream, peer) = match accepted {
            Ok(pair) => pair,
            Err(err) => {
                if cancel.is_cancelled() {
                    break;
                }
                log::debug!("board MCP accept error: {err}");
                time::sleep(Duration::from_millis(20)).await;
                continue;
            }
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let Some(server_arc) = server.upgrade() else {
            break;
        };
        if state.strong_count() == 0 {
            break;
        }
        let state_weak = state.clone();
        let conn_cancel = cancel.clone();
        tokio::spawn(async move {
            let _ = handle_connection(stream, server_arc, state_weak, conn_cancel).await;
        });
    }
}

struct HttpRequestHead {
    method: String,
    path: String,
    http_11: bool,
    connection_close: bool,
    expect_continue: bool,
    content_length: Option<usize>,
    chunked: bool,
    content_type: Option<String>,
    authorization: Option<String>,
    origin: Option<String>,
}

enum HttpHeadError {
    Eof,
    Cancelled,
    Respond { status: u16, reason: &'static str },
}

async fn handle_connection(
    mut stream: TcpStream,
    server: Arc<BoardMcpServer>,
    state: Weak<State>,
    cancel: Cancellation,
) -> Result<()> {
    let mut buf = Vec::with_capacity(4096);
    let mut first_request = true;
    loop {
        let timeout_limit = if first_request {
            HTTP_IO_TIMEOUT
        } else {
            HTTP_IDLE_TIMEOUT
        };
        first_request = false;
        let head = match read_http_head(&mut stream, &mut buf, timeout_limit, &cancel).await {
            Ok(head) => head,
            Err(HttpHeadError::Eof | HttpHeadError::Cancelled) => return Ok(()),
            Err(HttpHeadError::Respond { status, reason }) => {
                let _ = write_response(&mut stream, status, reason, &[], b"", true).await;
                return Ok(());
            }
        };

        if let Some(origin) = head.origin.as_deref()
            && !is_loopback_origin(origin)
        {
            let _ = write_json_response(
                &mut stream,
                403,
                "Forbidden",
                &[],
                &json!({"error": "forbidden_origin"}),
                true,
            )
            .await;
            return Ok(());
        }

        if head.expect_continue && head.http_11 {
            let _ = time::timeout(HTTP_IO_TIMEOUT, async {
                stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
                stream.flush().await
            })
            .await;
        }

        let body = match read_http_body(&mut stream, &mut buf, &head, &cancel).await {
            Ok(body) => body,
            Err(HttpHeadError::Eof | HttpHeadError::Cancelled) => return Ok(()),
            Err(HttpHeadError::Respond { status, reason }) => {
                let _ = write_response(&mut stream, status, reason, &[], b"", true).await;
                return Ok(());
            }
        };

        let close_after = !head.http_11 || head.connection_close;
        if head.path != MCP_ENDPOINT_PATH {
            write_json_response(
                &mut stream,
                404,
                "Not Found",
                &[],
                &json!({"error": "not_found"}),
                close_after,
            )
            .await?;
            if close_after {
                return Ok(());
            }
            continue;
        }

        if !matches!(head.method.as_str(), "POST" | "GET" | "DELETE") {
            write_response(
                &mut stream,
                405,
                "Method Not Allowed",
                &[("Allow", "POST, DELETE")],
                b"",
                close_after,
            )
            .await?;
            if close_after {
                return Ok(());
            }
            continue;
        }

        let Some(record) = head
            .authorization
            .as_deref()
            .and_then(parse_bearer_token)
            .and_then(|token| server.authenticate(token))
        else {
            write_json_response(
                &mut stream,
                401,
                "Unauthorized",
                &[("WWW-Authenticate", r#"Bearer realm="workbench_board""#)],
                &json!({"error": "unauthorized"}),
                close_after,
            )
            .await?;
            if close_after {
                return Ok(());
            }
            continue;
        };

        match head.method.as_str() {
            "GET" => {
                // Streamable HTTP servers that do not expose an SSE stream MUST reply 405.
                write_response(
                    &mut stream,
                    405,
                    "Method Not Allowed",
                    &[("Allow", "POST, DELETE")],
                    b"",
                    close_after,
                )
                .await?;
            }
            "DELETE" => {
                write_response(&mut stream, 204, "No Content", &[], b"", close_after).await?;
            }
            "POST" => {
                if !is_json_content_type(head.content_type.as_deref()) {
                    write_json_response(
                        &mut stream,
                        415,
                        "Unsupported Media Type",
                        &[],
                        &json!({"error": "content_type_must_be_application_json"}),
                        close_after,
                    )
                    .await?;
                } else {
                    let Some(st) = state.upgrade() else {
                        write_json_response(
                            &mut stream,
                            503,
                            "Service Unavailable",
                            &[],
                            &json!({"error": "server_shutting_down"}),
                            true,
                        )
                        .await?;
                        return Ok(());
                    };
                    let outcome = handle_mcp_post(&st, &record, &body).await;
                    drop(st);
                    match outcome {
                        McpHttpReply::Accepted => {
                            write_response(&mut stream, 202, "Accepted", &[], b"", close_after)
                                .await?;
                        }
                        McpHttpReply::Json {
                            status,
                            reason,
                            payload,
                        } => {
                            write_json_response(
                                &mut stream,
                                status,
                                reason,
                                &[],
                                &payload,
                                close_after,
                            )
                            .await?;
                        }
                    }
                }
            }
            _ => unreachable!(),
        }

        if close_after {
            return Ok(());
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn read_more(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    limit: Duration,
    cancel: &Cancellation,
) -> std::result::Result<usize, HttpHeadError> {
    let mut tmp = [0u8; 4096];
    let read = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(HttpHeadError::Cancelled),
        res = time::timeout(limit, stream.read(&mut tmp)) => match res {
            Ok(Ok(n)) => n,
            Ok(Err(_)) | Err(_) => return Err(HttpHeadError::Eof),
        },
    };
    if read == 0 {
        return Err(HttpHeadError::Eof);
    }
    buf.extend_from_slice(&tmp[..read]);
    Ok(read)
}

async fn read_http_head(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    limit: Duration,
    cancel: &Cancellation,
) -> std::result::Result<HttpRequestHead, HttpHeadError> {
    loop {
        if let Some(pos) = find_header_end(buf) {
            let head_bytes = buf[..pos].to_vec();
            buf.drain(..pos + 4);
            return parse_http_head(&head_bytes);
        }
        if buf.len() > MAX_HTTP_HEAD_BYTES {
            return Err(HttpHeadError::Respond {
                status: 431,
                reason: "Request Header Fields Too Large",
            });
        }
        read_more(stream, buf, limit, cancel).await?;
    }
}

fn parse_http_head(head_bytes: &[u8]) -> std::result::Result<HttpRequestHead, HttpHeadError> {
    let bad_request = || HttpHeadError::Respond {
        status: 400,
        reason: "Bad Request",
    };
    let text = std::str::from_utf8(head_bytes).map_err(|_| bad_request())?;
    let mut lines = text.split("\r\n");
    let first_line = lines.next().ok_or_else(bad_request)?;
    let mut parts = first_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad_request());
    };
    if method.is_empty()
        || !method.bytes().all(|b| b.is_ascii_uppercase())
        || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
        || !target.starts_with('/')
        || target.starts_with("//")
        || target.contains('#')
        || target.bytes().any(|b| b <= 0x20 || b == 0x7f)
    {
        return Err(bad_request());
    }
    let path = target.split_once('?').map_or(target, |(p, _)| p).to_owned();
    let http_11 = version == "HTTP/1.1";

    let mut connection_close = false;
    let mut expect_continue = false;
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    let mut content_type: Option<String> = None;
    let mut authorization: Option<String> = None;
    let mut origin: Option<String> = None;

    for line in lines {
        let Some((raw_name, raw_value)) = line.split_once(':') else {
            return Err(bad_request());
        };
        let name = raw_name.trim().to_ascii_lowercase();
        let value = raw_value.trim();
        if name.is_empty() {
            return Err(bad_request());
        }
        match name.as_str() {
            "connection" => {
                if value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("close"))
                {
                    connection_close = true;
                }
            }
            "expect" => {
                if value.eq_ignore_ascii_case("100-continue") {
                    expect_continue = true;
                }
            }
            "content-length" => {
                let parsed: usize = value.parse().map_err(|_| bad_request())?;
                if content_length.is_some_and(|prev| prev != parsed) {
                    return Err(bad_request());
                }
                content_length = Some(parsed);
            }
            "transfer-encoding" => {
                let tokens: Vec<&str> = value
                    .split(',')
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .collect();
                if tokens.len() == 1 && tokens[0].eq_ignore_ascii_case("chunked") {
                    chunked = true;
                } else {
                    return Err(HttpHeadError::Respond {
                        status: 501,
                        reason: "Not Implemented",
                    });
                }
            }
            "content-type" => {
                content_type = Some(value.to_owned());
            }
            "authorization" => {
                if authorization.is_some() {
                    return Err(bad_request());
                }
                authorization = Some(value.to_owned());
            }
            "origin" => {
                origin = Some(value.to_owned());
            }
            _ => {}
        }
    }

    if chunked && content_length.is_some() {
        return Err(bad_request());
    }

    Ok(HttpRequestHead {
        method: method.to_owned(),
        path,
        http_11,
        connection_close,
        expect_continue,
        content_length,
        chunked,
        content_type,
        authorization,
        origin,
    })
}

async fn read_http_body(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    head: &HttpRequestHead,
    cancel: &Cancellation,
) -> std::result::Result<Vec<u8>, HttpHeadError> {
    if head.chunked {
        return read_chunked_body(stream, buf, cancel).await;
    }
    let Some(len) = head.content_length else {
        return Ok(Vec::new());
    };
    if len > MAX_HTTP_BODY_BYTES {
        return Err(HttpHeadError::Respond {
            status: 413,
            reason: "Payload Too Large",
        });
    }
    while buf.len() < len {
        read_more(stream, buf, HTTP_IO_TIMEOUT, cancel).await?;
    }
    let body = buf[..len].to_vec();
    buf.drain(..len);
    Ok(body)
}

async fn read_chunked_body(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    cancel: &Cancellation,
) -> std::result::Result<Vec<u8>, HttpHeadError> {
    let bad_request = || HttpHeadError::Respond {
        status: 400,
        reason: "Bad Request",
    };
    let mut out = Vec::new();
    loop {
        let line_end = loop {
            if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
                break pos;
            }
            if buf.len() > MAX_HTTP_HEAD_BYTES {
                return Err(bad_request());
            }
            read_more(stream, buf, HTTP_IO_TIMEOUT, cancel).await?;
        };
        let size_line = std::str::from_utf8(&buf[..line_end]).map_err(|_| bad_request())?;
        let hex_size = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex_size, 16).map_err(|_| bad_request())?;
        buf.drain(..line_end + 2);

        if chunk_size == 0 {
            // Drain optional trailing headers terminated by CRLF (or immediate CRLF).
            loop {
                if buf.starts_with(b"\r\n") {
                    buf.drain(..2);
                    return Ok(out);
                }
                if let Some(pos) = find_header_end(buf) {
                    buf.drain(..pos + 4);
                    return Ok(out);
                }
                if buf.len() > MAX_HTTP_HEAD_BYTES {
                    return Err(bad_request());
                }
                read_more(stream, buf, HTTP_IO_TIMEOUT, cancel).await?;
            }
        }

        if out.len().saturating_add(chunk_size) > MAX_HTTP_BODY_BYTES {
            return Err(HttpHeadError::Respond {
                status: 413,
                reason: "Payload Too Large",
            });
        }
        let needed = chunk_size + 2;
        while buf.len() < needed {
            read_more(stream, buf, HTTP_IO_TIMEOUT, cancel).await?;
        }
        if &buf[chunk_size..chunk_size + 2] != b"\r\n" {
            return Err(bad_request());
        }
        out.extend_from_slice(&buf[..chunk_size]);
        buf.drain(..needed);
    }
}

fn parse_bearer_token(header: &str) -> Option<&str> {
    let (scheme, rest) = header.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = rest.trim();
    if token.is_empty() || token.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    Some(token)
}

fn is_json_content_type(header: Option<&str>) -> bool {
    let Some(header) = header else {
        return false;
    };
    let media_type = header.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/json")
}

fn is_loopback_origin(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

async fn write_json_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &'static str,
    extra_headers: &[(&str, &str)],
    payload: &Value,
    close: bool,
) -> Result<()> {
    let bytes = serde_json::to_vec(payload)?;
    let mut headers = Vec::with_capacity(extra_headers.len() + 1);
    headers.push(("Content-Type", "application/json"));
    headers.extend_from_slice(extra_headers);
    write_response(stream, status, reason, &headers, &bytes, close).await
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &'static str,
    headers: &[(&str, &str)],
    body: &[u8],
    close: bool,
) -> Result<()> {
    let connection = if close { "close" } else { "keep-alive" };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: {connection}\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    time::timeout(HTTP_IO_TIMEOUT, async {
        stream.write_all(head.as_bytes()).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        stream.flush().await?;
        if close {
            let _ = stream.shutdown().await;
        }
        Ok::<(), std::io::Error>(())
    })
    .await
    .context("写入公告板 MCP HTTP 响应超时")??;
    Ok(())
}

enum McpHttpReply {
    Accepted,
    Json {
        status: u16,
        reason: &'static str,
        payload: Value,
    },
}

fn jsonrpc_ok(id: Value, result: Value) -> McpHttpReply {
    McpHttpReply::Json {
        status: 200,
        reason: "OK",
        payload: json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
    }
}

fn jsonrpc_err(status: u16, reason: &'static str, id: Value, code: i64, message: impl Into<String>) -> McpHttpReply {
    McpHttpReply::Json {
        status,
        reason,
        payload: json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message.into(),
            },
        }),
    }
}

fn tool_ok(payload: Value) -> Result<Value> {
    let text = serde_json::to_string(&payload)?;
    Ok(json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": payload,
        "isError": false,
    }))
}

fn tool_err(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true,
    })
}

async fn handle_mcp_post(
    st: &Arc<State>,
    record: &Arc<BoardTokenRecord>,
    body: &[u8],
) -> McpHttpReply {
    let message: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(err) => {
            return jsonrpc_err(
                400,
                "Bad Request",
                Value::Null,
                JSONRPC_PARSE_ERROR,
                format!("Parse error: {err}"),
            );
        }
    };
    let Some(obj) = message.as_object() else {
        return jsonrpc_err(
            400,
            "Bad Request",
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: JSON-RPC payload must be an object",
        );
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return jsonrpc_err(
            400,
            "Bad Request",
            obj.get("id").cloned().unwrap_or(Value::Null),
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
        );
    }

    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // Client-to-server JSON-RPC response without a method is acknowledged with 202 Accepted.
        if obj.contains_key("result") || obj.contains_key("error") {
            return McpHttpReply::Accepted;
        }
        return jsonrpc_err(
            400,
            "Bad Request",
            obj.get("id").cloned().unwrap_or(Value::Null),
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: missing method",
        );
    };

    let Some(id) = obj.get("id").cloned() else {
        // JSON-RPC notifications (`notifications/initialized`, `notifications/cancelled`, etc.).
        return McpHttpReply::Accepted;
    };
    if !matches!(id, Value::String(_) | Value::Number(_) | Value::Null) {
        return jsonrpc_err(
            400,
            "Bad Request",
            Value::Null,
            JSONRPC_INVALID_REQUEST,
            "Invalid Request: invalid id type",
        );
    }

    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
    match method {
        "initialize" => handle_initialize(id, &params, record),
        "ping" => jsonrpc_ok(id, json!({})),
        "tools/list" => jsonrpc_ok(id, json!({ "tools": tool_definitions(record) })),
        "tools/call" => handle_tools_call(st, record, id, params).await,
        _ => jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        ),
    }
}

fn handle_initialize(id: Value, params: &Value, record: &BoardTokenRecord) -> McpHttpReply {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_MCP_PROTOCOL_VERSION);
    let negotiated = if SUPPORTED_MCP_PROTOCOL_VERSIONS.contains(&requested) {
        requested
    } else {
        DEFAULT_MCP_PROTOCOL_VERSION
    };
    jsonrpc_ok(
        id,
        json!({
            "protocolVersion": negotiated,
            "capabilities": {
                "tools": { "listChanged": false }
            },
            "serverInfo": {
                "name": BOARD_MCP_SERVER_NAME,
                "version": env!("CARGO_PKG_VERSION"),
            },
            "instructions": record.initialize_instructions(),
        }),
    )
}

fn tool_definitions(record: &BoardTokenRecord) -> Vec<Value> {
    let mut read_props = serde_json::Map::new();
    read_props.insert(
        "afterId".into(),
        json!({
            "type": "integer",
            "minimum": 0,
            "description": "Only return posts with id strictly greater than afterId. Defaults to caller's read cursor."
        }),
    );
    if record.cursor_task_id().is_some() {
        read_props.insert(
            "advanceCursor".into(),
            json!({
                "type": "boolean",
                "description": "Advance caller's read cursor monotonically. Defaults to true for unfiltered incremental reads."
            }),
        );
    }
    read_props.insert(
        "kinds".into(),
        json!({
            "type": "array",
            "items": {
                "type": "string",
                "enum": ["contract", "decision", "question", "answer", "request", "handoff", "blocker", "status", "notice"]
            },
            "description": "Optional filter by post kinds."
        }),
    );
    read_props.insert(
        "authorKey".into(),
        json!({ "type": "string", "description": "Optional exact author key filter." }),
    );
    read_props.insert(
        "mention".into(),
        json!({ "type": "string", "description": "Optional mentioned actor key filter." }),
    );
    read_props.insert(
        "replyTo".into(),
        json!({ "type": "integer", "minimum": 1, "description": "Optional parent post ID filter." }),
    );
    read_props.insert(
        "pinnedOnly".into(),
        json!({ "type": "boolean", "description": "Restrict results to pinned posts." }),
    );
    read_props.insert(
        "includeSuperseded".into(),
        json!({ "type": "boolean", "description": "Include posts superseded by newer posts." }),
    );
    read_props.insert(
        "limit".into(),
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": MAX_READ_LIMIT,
            "description": "Maximum number of posts to return."
        }),
    );

    let mut tools = vec![json!({
        "name": "board_read",
        "description": "Read posts from the current session's coordination board with optional cursor pagination and filters.",
        "inputSchema": {
            "type": "object",
            "properties": Value::Object(read_props),
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    })];

    if record.can_post() {
        let kinds = if record.can_post_decision() {
            json!(["contract", "decision", "question", "answer", "request", "handoff", "blocker", "status", "notice"])
        } else {
            json!(["contract", "question", "answer", "request", "handoff", "blocker", "status", "notice"])
        };
        let mut post_props = serde_json::Map::new();
        post_props.insert(
            "kind".into(),
            json!({
                "type": "string",
                "enum": kinds,
                "description": "Semantic category of the board post."
            }),
        );
        post_props.insert(
            "body".into(),
            json!({
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_POST_BODY_CHARS,
                "description": "Post content."
            }),
        );
        post_props.insert(
            "mentions".into(),
            json!({
                "type": "array",
                "items": { "type": "string" },
                "description": "Actor keys to notify (e.g. coordinator or sibling task keys)."
            }),
        );
        post_props.insert(
            "replyTo".into(),
            json!({ "type": "integer", "minimum": 1, "description": "Optional post ID this post replies to." }),
        );
        post_props.insert(
            "supersedes".into(),
            json!({ "type": "integer", "minimum": 1, "description": "Optional older post ID superseded by this post." }),
        );
        if record.can_pin() {
            post_props.insert(
                "pinned".into(),
                json!({ "type": "boolean", "description": "Pin this post in the session board context (coordinator only)." }),
            );
        }
        tools.push(json!({
            "name": "board_post",
            "description": "Publish a post to the current session's coordination board. Author identity is bound by the active token.",
            "inputSchema": {
                "type": "object",
                "properties": Value::Object(post_props),
                "required": ["kind", "body"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        }));
    }

    if record.can_sleep() {
        tools.push(json!({
            "name": "board_sleep",
            "description": "Register a watermark-guarded sleep intent while waiting for board updates or replies. Aborts and returns new posts if relevant posts already arrived.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "afterPostId": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Last post ID observed before sleeping. Defaults to caller's read cursor."
                    },
                    "reason": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_SLEEP_REASON_CHARS,
                        "description": "Concise explanation of what this worker is waiting for."
                    },
                    "waitFor": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional actor keys whose posts should wake this worker."
                    }
                },
                "required": ["reason"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }));
    }

    tools
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoardReadToolArgs {
    #[serde(alias = "after_id")]
    after_id: Option<i64>,
    #[serde(alias = "advance_cursor")]
    advance_cursor: Option<bool>,
    #[serde(default)]
    kinds: Vec<BoardPostKind>,
    #[serde(alias = "author_key")]
    author_key: Option<String>,
    mention: Option<String>,
    #[serde(alias = "reply_to")]
    reply_to: Option<i64>,
    #[serde(default, alias = "pinned_only")]
    pinned_only: bool,
    #[serde(default, alias = "include_superseded")]
    include_superseded: bool,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoardPostToolArgs {
    kind: BoardPostKind,
    body: String,
    #[serde(default)]
    mentions: Vec<String>,
    #[serde(alias = "reply_to")]
    reply_to: Option<i64>,
    supersedes: Option<i64>,
    #[serde(default)]
    pinned: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoardSleepToolArgs {
    #[serde(alias = "after_post_id")]
    after_post_id: Option<i64>,
    reason: String,
    #[serde(default, alias = "wait_for")]
    wait_for: Vec<String>,
}

async fn handle_tools_call(
    st: &Arc<State>,
    record: &Arc<BoardTokenRecord>,
    id: Value,
    params: Value,
) -> McpHttpReply {
    let Some(obj) = params.as_object() else {
        return jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: expected object",
        );
    };
    let Some(name) = obj.get("name").and_then(Value::as_str) else {
        return jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: missing tool name",
        );
    };
    let arguments = match obj.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(value @ Value::Object(_)) => value.clone(),
        Some(_) => {
            return jsonrpc_err(
                200,
                "OK",
                id,
                JSONRPC_INVALID_PARAMS,
                "Invalid params: arguments must be an object",
            );
        }
    };
    if !BOARD_MCP_TOOL_NAMES.contains(&name) {
        return jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INVALID_PARAMS,
            format!("Unknown tool: {name}"),
        );
    }

    let st = Arc::clone(st);
    let record = Arc::clone(record);
    let tool_name = name.to_owned();
    let result = tokio::task::spawn_blocking(move || match tool_name.as_str() {
        "board_read" => exec_board_read(&st, &record, arguments),
        "board_post" => exec_board_post(&st, &record, arguments),
        "board_sleep" => exec_board_sleep(&st, &record, arguments),
        _ => unreachable!(),
    })
    .await;

    match result {
        Ok(Ok(value)) => jsonrpc_ok(id, value),
        Ok(Err(err)) => jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INTERNAL_ERROR,
            format!("Internal error: {err}"),
        ),
        Err(join_err) => jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INTERNAL_ERROR,
            format!("Tool task panicked: {join_err}"),
        ),
    }
}

fn exec_board_read(st: &Arc<State>, record: &BoardTokenRecord, arguments: Value) -> Result<Value> {
    let args: BoardReadToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("board_read 参数无效: {err}"))),
    };
    let cursor_task_id = record.cursor_task_id();
    let has_filter = !args.kinds.is_empty()
        || args.author_key.is_some()
        || args.mention.is_some()
        || args.reply_to.is_some()
        || args.pinned_only;
    let advance_cursor = match (args.advance_cursor, cursor_task_id) {
        (Some(true), None) => {
            return Ok(tool_err("只读观察者令牌不能推进公告板读游标"));
        }
        (Some(flag), _) => flag,
        (None, Some(_)) => !has_filter && args.after_id.is_none(),
        (None, None) => false,
    };
    let query = BoardReadQuery {
        after_id: args.after_id,
        cursor_task_id: cursor_task_id.map(str::to_owned),
        advance_cursor,
        kinds: args.kinds,
        author_key: args.author_key,
        mention: args.mention,
        reply_to: args.reply_to,
        pinned_only: args.pinned_only,
        include_superseded: args.include_superseded,
        limit: args.limit,
    };
    let read_result = if advance_cursor {
        st.write_silent(|db| board::read_posts(db, &record.requirement, &query))
    } else {
        st.read_snapshot(|db| board::read_posts(db, &record.requirement, &query))
    };
    match read_result {
        Ok(res) => tool_ok(serde_json::to_value(res)?),
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_board_post(st: &Arc<State>, record: &BoardTokenRecord, arguments: Value) -> Result<Value> {
    if !record.can_post() {
        return Ok(tool_err("当前令牌无公告板发帖权限"));
    }
    let args: BoardPostToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("board_post 参数无效: {err}"))),
    };
    if args.pinned && !record.can_pin() {
        return Ok(tool_err("仅协调员可以置顶公告板帖子"));
    }
    if args.kind == BoardPostKind::Decision && !record.can_post_decision() {
        return Ok(tool_err("仅协调员可以发布 decision 类型帖子"));
    }
    let Some((author_kind, author_task_id, author_key, author_attempt)) = record.author_fields()
    else {
        return Ok(tool_err("当前令牌无公告板发帖权限"));
    };
    let input = BoardPostInput {
        requirement: record.requirement.clone(),
        rev: record.rev,
        author_kind,
        author_task_id: author_task_id.map(str::to_owned),
        author_key: author_key.to_owned(),
        author_attempt: author_attempt.map(str::to_owned),
        kind: args.kind,
        body: args.body,
        mentions: args.mentions,
        reply_to: args.reply_to,
        supersedes: args.supersedes,
        pinned: args.pinned,
    };
    match board::publish_post(st, &record.root, &input, &record.limits) {
        Ok(post) => tool_ok(json!({ "post": post })),
        Err(err) => {
            if let Some(breaker) = err.downcast_ref::<BoardCircuitBreakerError>() {
                Ok(tool_err(breaker.to_string()))
            } else {
                Ok(tool_err(err.to_string()))
            }
        }
    }
}

fn exec_board_sleep(st: &Arc<State>, record: &BoardTokenRecord, arguments: Value) -> Result<Value> {
    let Some(task_id) = record.worker_task_id() else {
        return Ok(tool_err("仅 worker 任务可以调用 board_sleep"));
    };
    let args: BoardSleepToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("board_sleep 参数无效: {err}"))),
    };
    let input = BoardSleepInput {
        requirement: record.requirement.clone(),
        task_id: task_id.to_owned(),
        after_post_id: args.after_post_id,
        reason: args.reason,
        wait_for: args.wait_for,
    };
    match board::submit_sleep_intent(st, &record.root, &input) {
        Ok(outcome) => tool_ok(serde_json::to_value(outcome)?),
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_sync<T: Sync>() {}
    assert_send::<BoardMcpEndpoint>();
    assert_sync::<BoardMcpEndpoint>();
    assert_send::<BoardTokenGuard>();
    assert_sync::<BoardTokenGuard>();
    assert_send::<BoardTokenSpec>();
    assert_sync::<BoardTokenSpec>();
    assert_send::<BoardPrincipal>();
    assert_sync::<BoardPrincipal>();
    assert_send::<BoardMcpServer>();
    assert_sync::<BoardMcpServer>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::board::{BoardEvent, BoardEventHook};
    use rusqlite::params;

    fn setup_board_state() -> Result<(tempfile::TempDir, Arc<State>)> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo', 'mcp test', 'running', 3, 'main', 'base1')",
                [],
            )?;
            for (id, key, ws, attempt) in [
                ("t-ro", "audit", "readonly", "att-ro"),
                ("t-direct", "patch", "direct", "att-direct"),
                ("t-wt", "impl", "worktree", "att-wt"),
            ] {
                let def = json!({
                    "key": key,
                    "title": key,
                    "delivery": format!("deliver {key}"),
                    "dependsOn": [],
                    "paths": [],
                    "reusePaths": [],
                    "reuseAttempt": null,
                    "workspace": ws
                })
                .to_string();
                db.execute(
                    "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, current_attempt)
                     VALUES(?1, 's1', ?2, ?3, 0, 'running', 1, ?4)",
                    params![id, key, def, attempt],
                )?;
            }
            Ok(())
        })?;
        Ok((dir, st))
    }

    async fn raw_http(addr: SocketAddr, request: &str) -> Result<(u16, String, String)> {
        let mut stream = TcpStream::connect(addr).await?;
        stream.write_all(request.as_bytes()).await?;
        stream.flush().await?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await?;
        let text = String::from_utf8(raw)?;
        let (head, body) = text
            .split_once("\r\n\r\n")
            .context("missing HTTP header terminator")?;
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .context("invalid HTTP status line")?;
        Ok((status, head.to_owned(), body.to_owned()))
    }

    async fn mcp_post(
        endpoint: &BoardMcpEndpoint,
        token_override: Option<&str>,
        payload: &Value,
    ) -> Result<(u16, Value)> {
        let url = url::Url::parse(endpoint.url())?;
        let addr = SocketAddr::new(
            url.host_str().context("host")?.parse()?,
            url.port().context("port")?,
        );
        let body = serde_json::to_string(payload)?;
        let auth = match token_override {
            Some("") => String::new(),
            Some(tok) => format!("Authorization: Bearer {tok}\r\n"),
            None => format!("Authorization: {}\r\n", endpoint.bearer_header_value()),
        };
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            url.path(),
            body.len()
        );
        let (status, _head, resp_body) = raw_http(addr, &req).await?;
        let parsed = if resp_body.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&resp_body)?
        };
        Ok((status, parsed))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mcp_auth_raii_revocation_and_http_guards() -> Result<()> {
        let (_dir, st) = setup_board_state()?;
        let (endpoint, guard) = st.register_board_token(BoardTokenSpec::worker(
            "/repo",
            "s1",
            "t-wt",
            "impl",
            "att-wt",
            TaskWorkspace::Worktree,
        ))?;
        assert!(endpoint.url().starts_with("http://127.0.0.1:"));
        assert!(endpoint.url().ends_with("/mcp"));
        assert_eq!(endpoint.token().len(), 64);
        assert!(format!("{endpoint:?}").contains("[REDACTED]"));
        assert!(!format!("{endpoint:?}").contains(endpoint.token()));
        assert_eq!(st.board_mcp.active_token_count(), 1);

        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1.0"}
            }
        });

        // Missing or wrong bearer token -> 401.
        let (status, _) = mcp_post(&endpoint, Some(""), &init_req).await?;
        assert_eq!(status, 401);
        let (status, _) = mcp_post(&endpoint, Some("wrong-token"), &init_req).await?;
        assert_eq!(status, 401);

        // Non-loopback Origin -> 403.
        let addr = st.board_mcp_addr().expect("listening");
        let (status, _, _) = raw_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                endpoint.bearer_header_value()
            ),
        )
        .await?;
        assert_eq!(status, 403);

        // GET /mcp with valid auth -> 405 Method Not Allowed per Streamable HTTP spec.
        let (status, head, _) = raw_http(
            addr,
            &format!(
                "GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
                endpoint.bearer_header_value()
            ),
        )
        .await?;
        assert_eq!(status, 405);
        assert!(head.contains("Allow: POST, DELETE"));

        // Valid initialize + notifications/initialized -> 200 / 202.
        let (status, body) = mcp_post(&endpoint, None, &init_req).await?;
        assert_eq!(status, 200);
        assert_eq!(body["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(body["result"]["serverInfo"]["name"], "workbench_board");

        let (status, body) = mcp_post(
            &endpoint,
            None,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await?;
        assert_eq!(status, 202);
        assert!(body.is_null());

        // Chunked transfer encoding works cleanly.
        let chunk_payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        }))?;
        let chunked_req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            endpoint.bearer_header_value(),
            chunk_payload.len(),
            chunk_payload
        );
        let (status, _, resp) = raw_http(addr, &chunked_req).await?;
        assert_eq!(status, 200);
        let ping_json: Value = serde_json::from_str(&resp)?;
        assert_eq!(ping_json["result"], json!({}));

        // Explicit revoke immediately invalidates the token before Drop.
        let (ep_rev, guard_rev) = st.register_board_token(
            BoardTokenSpec::coordinator("/repo", "s1").with_rev(7),
        )?;
        assert_eq!(st.board_mcp.active_token_count(), 2);
        let (status, post_rev) = mcp_post(
            &ep_rev,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {"kind": "notice", "body": "explicit rev"}
                }
            }),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(post_rev["result"]["structuredContent"]["post"]["rev"], 7);
        guard_rev.revoke();
        assert_eq!(st.board_mcp.active_token_count(), 1);
        let (status, _) = mcp_post(&ep_rev, None, &init_req).await?;
        assert_eq!(status, 401);

        // Dropping BoardTokenGuard immediately revokes the token.
        drop(guard);
        assert_eq!(st.board_mcp.active_token_count(), 0);
        let (status, _) = mcp_post(&endpoint, None, &init_req).await?;
        assert_eq!(status, 401);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mcp_tools_roundtrip_permissions_three_workspaces_and_hooks() -> Result<()> {
        struct CaptureHook(Mutex<Vec<BoardEvent>>);
        impl BoardEventHook for CaptureHook {
            fn on_board_event(&self, _st: &Arc<State>, event: BoardEvent) {
                self.0.lock().expect("hook lock").push(event);
            }
        }

        let (_dir, st) = setup_board_state()?;
        let hook = Arc::new(CaptureHook(Mutex::default()));
        st.set_board_event_hook(hook.clone());

        let (coord_ep, _coord_guard) =
            st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
        let (ro_ep, _ro_guard) = st.register_board_token(BoardTokenSpec::worker(
            "/repo",
            "s1",
            "t-ro",
            "audit",
            "att-ro",
            TaskWorkspace::Readonly,
        ))?;
        let (direct_ep, _direct_guard) = st.register_board_token(BoardTokenSpec::worker(
            "/repo",
            "s1",
            "t-direct",
            "patch",
            "att-direct",
            TaskWorkspace::Direct,
        ))?;
        let (wt_ep, _wt_guard) = st.register_board_token(BoardTokenSpec::worker(
            "/repo",
            "s1",
            "t-wt",
            "impl",
            "att-wt",
            TaskWorkspace::Worktree,
        ))?;
        let (obs_ep, _obs_guard) =
            st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

        // All tokens share the single loopback server address.
        assert_eq!(coord_ep.url(), ro_ep.url());
        assert_eq!(ro_ep.url(), direct_ep.url());
        assert_eq!(direct_ep.url(), wt_ep.url());

        // tools/list reflects role capabilities.
        let (_, coord_tools) = mcp_post(
            &coord_ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await?;
        let coord_names: Vec<&str> = coord_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(coord_names, vec!["board_read", "board_post"]);

        let (_, obs_tools) = mcp_post(
            &obs_ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await?;
        let obs_names: Vec<&str> = obs_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(obs_names, vec!["board_read"]);

        for worker_ep in [&ro_ep, &direct_ep, &wt_ep] {
            let (_, worker_tools) = mcp_post(
                worker_ep,
                None,
                &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            )
            .await?;
            let names: Vec<&str> = worker_tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|t| t["name"].as_str())
                .collect();
            assert_eq!(names, vec!["board_read", "board_post", "board_sleep"]);
        }

        // Coordinator posts a pinned decision; cannot call board_sleep.
        let (_, post_res) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {
                        "kind": "decision",
                        "body": "API v2 frozen",
                        "mentions": ["@audit", "impl"],
                        "pinned": true
                    }
                }
            }),
        )
        .await?;
        assert_eq!(post_res["result"]["isError"], false);
        let p1_id = post_res["result"]["structuredContent"]["post"]["id"]
            .as_i64()
            .unwrap();
        assert_eq!(
            post_res["result"]["structuredContent"]["post"]["authorKey"],
            "coordinator"
        );
        assert_eq!(
            post_res["result"]["structuredContent"]["post"]["pinned"],
            true
        );

        let (_, coord_sleep_res) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "board_sleep",
                    "arguments": { "reason": "not allowed" }
                }
            }),
        )
        .await?;
        assert_eq!(coord_sleep_res["result"]["isError"], true);

        // Observer can read (without advancing cursor) but cannot post or sleep.
        let (_, obs_read) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "board_read", "arguments": {} }
            }),
        )
        .await?;
        assert_eq!(obs_read["result"]["isError"], false);
        assert_eq!(
            obs_read["result"]["structuredContent"]["posts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let (_, obs_post) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": { "kind": "status", "body": "denied" }
                }
            }),
        )
        .await?;
        assert_eq!(obs_post["result"]["isError"], true);

        // Workers across all three workspace tiers cannot pin, post decision, or spoof identity fields.
        for (ep, expected_key, expected_attempt) in [
            (&ro_ep, "audit", "att-ro"),
            (&direct_ep, "patch", "att-direct"),
            (&wt_ep, "impl", "att-wt"),
        ] {
            let (_, deny_pin) = mcp_post(
                ep,
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 10,
                    "method": "tools/call",
                    "params": {
                        "name": "board_post",
                        "arguments": { "kind": "status", "body": "try pin", "pinned": true }
                    }
                }),
            )
            .await?;
            assert_eq!(deny_pin["result"]["isError"], true);

            let (_, deny_decision) = mcp_post(
                ep,
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 11,
                    "method": "tools/call",
                    "params": {
                        "name": "board_post",
                        "arguments": { "kind": "decision", "body": "try decision" }
                    }
                }),
            )
            .await?;
            assert_eq!(deny_decision["result"]["isError"], true);

            let (_, deny_spoof) = mcp_post(
                ep,
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 12,
                    "method": "tools/call",
                    "params": {
                        "name": "board_post",
                        "arguments": { "kind": "status", "body": "spoof", "authorKey": "coordinator" }
                    }
                }),
            )
            .await?;
            assert_eq!(deny_spoof["result"]["isError"], true);

            // Legitimate worker post binds identity from token.
            let (_, ok_post) = mcp_post(
                ep,
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 13,
                    "method": "tools/call",
                    "params": {
                        "name": "board_post",
                        "arguments": {
                            "kind": "handoff",
                            "body": format!("handoff from {expected_key}"),
                            "replyTo": p1_id
                        }
                    }
                }),
            )
            .await?;
            assert_eq!(ok_post["result"]["isError"], false);
            assert_eq!(
                ok_post["result"]["structuredContent"]["post"]["authorKey"],
                expected_key
            );
            assert_eq!(
                ok_post["result"]["structuredContent"]["post"]["authorAttempt"],
                expected_attempt
            );
        }

        // Worktree worker reads incrementally (advances cursor) and calls board_sleep.
        let (_, wt_read) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 20,
                "method": "tools/call",
                "params": { "name": "board_read", "arguments": {} }
            }),
        )
        .await?;
        assert_eq!(wt_read["result"]["isError"], false);
        let latest_id = wt_read["result"]["structuredContent"]["latestPostId"]
            .as_i64()
            .unwrap();
        assert_eq!(
            wt_read["result"]["structuredContent"]["cursorPostId"],
            json!(latest_id)
        );

        // Sleep with stale watermark (0) aborts with missed posts.
        let (_, abort_sleep) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 21,
                "method": "tools/call",
                "params": {
                    "name": "board_sleep",
                    "arguments": {
                        "afterPostId": 0,
                        "reason": "waiting for contract",
                        "waitFor": ["coordinator"]
                    }
                }
            }),
        )
        .await?;
        assert_eq!(abort_sleep["result"]["isError"], false);
        assert_eq!(
            abort_sleep["result"]["structuredContent"]["status"],
            "abortedNewPosts"
        );

        // Sleep using current cursor succeeds.
        let (_, ok_sleep) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 22,
                "method": "tools/call",
                "params": {
                    "name": "board_sleep",
                    "arguments": {
                        "reason": "waiting for audit reply",
                        "waitFor": ["audit"]
                    }
                }
            }),
        )
        .await?;
        assert_eq!(ok_sleep["result"]["isError"], false);
        assert_eq!(ok_sleep["result"]["structuredContent"]["status"], "sleeping");
        assert_eq!(
            ok_sleep["result"]["structuredContent"]["cursor"]["sleepAfterPostId"],
            json!(latest_id)
        );

        // Verify post & sleep events reached the mounted BoardEventHook.
        let events = hook.0.lock().expect("hook lock").clone();
        assert!(events.iter().any(|e| matches!(e, BoardEvent::PostCreated { .. })));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BoardEvent::SleepIntentAborted { .. }))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BoardEvent::SleepIntentRecorded { .. }))
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mcp_keep_alive_and_post_circuit_breaker_emit_hook_event() -> Result<()> {
        struct CaptureHook(Mutex<Vec<BoardEvent>>);
        impl BoardEventHook for CaptureHook {
            fn on_board_event(&self, _st: &Arc<State>, event: BoardEvent) {
                self.0.lock().expect("hook lock").push(event);
            }
        }

        let (_dir, st) = setup_board_state()?;
        let hook = Arc::new(CaptureHook(Mutex::default()));
        st.set_board_event_hook(hook.clone());

        let (ep, _guard) = st.register_board_token(
            BoardTokenSpec::worker(
                "/repo",
                "s1",
                "t-wt",
                "impl",
                "att-wt",
                TaskWorkspace::Worktree,
            )
            .with_limits(BoardCircuitLimits {
                max_posts_per_task: 1,
                ..Default::default()
            }),
        )?;

        // Send initialize + notifications/initialized + two board_post calls on one keep-alive socket.
        let addr = st.board_mcp_addr().expect("bound addr");
        let auth = ep.bearer_header_value();
        let reqs = [
            (
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {"protocolVersion": "2025-06-18"}
                }),
                false,
            ),
            (
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                false,
            ),
            (
                json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "board_post",
                        "arguments": {"kind": "status", "body": "first post"}
                    }
                }),
                false,
            ),
            (
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "board_post",
                        "arguments": {"kind": "status", "body": "trips breaker"}
                    }
                }),
                true,
            ),
        ];

        let mut stream = TcpStream::connect(addr).await?;
        let mut responses = Vec::new();
        let mut read_buf = Vec::new();
        for (payload, close) in reqs {
            let body = serde_json::to_string(&payload)?;
            let conn = if close { "close" } else { "keep-alive" };
            let raw = format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {conn}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(raw.as_bytes()).await?;
            stream.flush().await?;

            // Read one complete HTTP response from the persistent connection.
            let head_end = loop {
                if let Some(pos) = find_header_end(&read_buf) {
                    break pos;
                }
                let mut tmp = [0u8; 4096];
                let n = stream.read(&mut tmp).await?;
                assert!(n > 0, "unexpected EOF waiting for HTTP response head");
                read_buf.extend_from_slice(&tmp[..n]);
            };
            let head = String::from_utf8(read_buf[..head_end].to_vec())?;
            read_buf.drain(..head_end + 4);
            let status: u16 = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
                .unwrap();
            let content_len: usize = head
                .lines()
                .skip(1)
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while read_buf.len() < content_len {
                let mut tmp = [0u8; 4096];
                let n = stream.read(&mut tmp).await?;
                assert!(n > 0, "unexpected EOF waiting for HTTP response body");
                read_buf.extend_from_slice(&tmp[..n]);
            }
            let resp_body = read_buf[..content_len].to_vec();
            read_buf.drain(..content_len);
            let parsed = if resp_body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&resp_body)?
            };
            responses.push((status, parsed));
        }

        assert_eq!(responses[0].0, 200);
        assert_eq!(responses[1].0, 202);
        assert_eq!(responses[2].0, 200);
        assert_eq!(responses[2].1["result"]["isError"], false);
        assert_eq!(responses[3].0, 200);
        assert_eq!(responses[3].1["result"]["isError"], true);
        assert!(
            responses[3].1["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("熔断")
        );

        let events = hook.0.lock().expect("hook lock").clone();
        assert!(events.iter().any(|e| matches!(e, BoardEvent::PostCreated { .. })));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BoardEvent::CircuitBreakerTripped { .. }))
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_and_state_drop_reclaim_listener_and_revoke_tokens() -> Result<()> {
        let (_dir, st) = setup_board_state()?;
        let (ep, _guard) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
        let addr = st.board_mcp_addr().expect("bound addr");

        crate::bridge::shutdown_state(&st);
        assert_eq!(st.board_mcp_addr(), None);
        assert_eq!(st.board_mcp.active_token_count(), 0);
        assert!(
            st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))
                .is_err()
        );
        // Listener closes asynchronously on abort/cancel.
        let mut closed = false;
        for _ in 0..40 {
            if TcpStream::connect(addr).await.is_err() {
                closed = true;
                break;
            }
            time::sleep(Duration::from_millis(25)).await;
        }
        assert!(closed, "listener should close after shutdown_state: {}", ep.url());

        // Separate state reclaimed automatically via State::drop without holding Arc cycle.
        let (_dir2, st2) = setup_board_state()?;
        let (_ep2, _guard2) =
            st2.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
        let addr2 = st2.board_mcp_addr().expect("bound addr2");
        let weak = Arc::downgrade(&st2);
        drop(st2);
        assert!(weak.upgrade().is_none(), "board MCP must not hold strong Arc<State>");
        let mut closed2 = false;
        for _ in 0..40 {
            if TcpStream::connect(addr2).await.is_err() {
                closed2 = true;
                break;
            }
            time::sleep(Duration::from_millis(25)).await;
        }
        assert!(closed2, "listener should close on State::drop");
        Ok(())
    }
}
