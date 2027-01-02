//! Streamable HTTP transport, Bearer token lifecycle, and JSON-RPC 2.0 routing for `board_mcp`.

use super::{BOARD_MCP_SERVER_NAME, tools};
use crate::{
    process::Cancellation,
    repo::{
        TaskWorkspace,
        board::{BoardAuthorKind, BoardCircuitLimits, COORDINATOR_CURSOR_ID, COORDINATOR_KEY},
        canvas::CanvasAuthorKind,
    },
    state::State,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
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
pub(super) const JSONRPC_INVALID_PARAMS: i64 = -32602;
pub(super) const JSONRPC_INTERNAL_ERROR: i64 = -32603;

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

    /// Returns the canonical MCP server identifier (`avaloon_board`).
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

/// Relaxed per-attempt canvas write limit for dedicated `TaskWorkspace::Canvas` workers.
pub(super) const CANVAS_WORKER_MAX_WRITES_PER_ATTEMPT: u32 = 12;

/// Authenticated actor identity and permission tier bound to a board MCP Bearer token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BoardPrincipal {
    /// Session coordinator: reads/posts any kind (including `decision` and `pinned`), reads/proposes memory, cannot sleep.
    Coordinator,
    /// Orchestration coordinator: publishes through Decision.boardPosts, can write canvases and propose memory.
    Orchestrator,
    /// Worker attempt bound to its task identity and one of the three [`TaskWorkspace`] tiers.
    Worker {
        task_id: String,
        task_key: String,
        attempt: String,
        workspace: TaskWorkspace,
    },
    /// Native direct chat session: read-only on board/memory/context recall (same as `Observer`, without advancing cursors), with read/write session canvas tools.
    NativeChat,
    /// Read-only observer (such as candidate review or verification assessment): may only call `board_read` (without advancing cursors), `memory_read`, `context_search`, `context_read`, `canvas_list`, and `canvas_read`.
    Observer { actor_key: String },
}

type AuthorFields<'a> = (BoardAuthorKind, Option<&'a str>, &'a str, Option<&'a str>);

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

    /// Creates a coordinator token without direct board posting privileges.
    #[must_use]
    pub(crate) fn orchestrator(root: impl Into<String>, requirement: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            requirement: requirement.into(),
            rev: None,
            principal: BoardPrincipal::Orchestrator,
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

    /// Creates a native direct-chat board token spec with read-only board/memory/recall access and read/write session canvas tools.
    #[must_use]
    pub(crate) fn native_chat(root: impl Into<String>, requirement: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            requirement: requirement.into(),
            rev: None,
            principal: BoardPrincipal::NativeChat,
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
            BoardPrincipal::Coordinator
            | BoardPrincipal::Orchestrator
            | BoardPrincipal::NativeChat => {}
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

    pub(super) fn cursor_task_id(&self) -> Option<&str> {
        match &self.principal {
            BoardPrincipal::Coordinator | BoardPrincipal::Orchestrator => {
                Some(COORDINATOR_CURSOR_ID)
            }
            BoardPrincipal::Worker { task_id, .. } => Some(task_id.as_str()),
            BoardPrincipal::NativeChat | BoardPrincipal::Observer { .. } => None,
        }
    }

    pub(super) fn is_canvas_worker(&self) -> bool {
        matches!(
            self.principal,
            BoardPrincipal::Worker {
                workspace: TaskWorkspace::Canvas,
                ..
            }
        )
    }

    pub(super) fn can_pin(&self) -> bool {
        matches!(self.principal, BoardPrincipal::Coordinator)
    }

    pub(super) fn can_post_decision(&self) -> bool {
        matches!(self.principal, BoardPrincipal::Coordinator)
    }

    pub(super) fn can_sleep(&self) -> bool {
        self.worker_task_id().is_some() && !self.is_canvas_worker()
    }

    pub(super) fn can_access_memory(&self) -> bool {
        !self.is_canvas_worker()
    }

    pub(super) fn can_access_context_recall(&self) -> bool {
        !self.is_canvas_worker()
    }

    pub(super) fn max_canvas_writes(&self) -> u32 {
        if self.is_canvas_worker() {
            CANVAS_WORKER_MAX_WRITES_PER_ATTEMPT
        } else {
            avaloon_canvas::CANVAS_MAX_WRITES_PER_TURN as u32
        }
    }

    pub(super) fn canvas_author(&self) -> Option<(CanvasAuthorKind, &str, Option<&str>)> {
        match &self.principal {
            BoardPrincipal::Coordinator | BoardPrincipal::Orchestrator => {
                Some((CanvasAuthorKind::Coordinator, COORDINATOR_KEY, None))
            }
            BoardPrincipal::Worker {
                task_key, attempt, ..
            } => Some((
                CanvasAuthorKind::Worker,
                task_key.as_str(),
                Some(attempt.as_str()),
            )),
            BoardPrincipal::NativeChat => Some((CanvasAuthorKind::Native, "native", None)),
            BoardPrincipal::Observer { .. } => None,
        }
    }

    pub(super) fn canvas_write_key(&self, token_hash: [u8; 32]) -> CanvasWriteKey {
        match &self.principal {
            BoardPrincipal::Worker {
                task_id, attempt, ..
            } => CanvasWriteKey::WorkerAttempt {
                requirement: self.requirement.clone(),
                task_id: task_id.clone(),
                attempt: attempt.clone(),
            },
            _ => CanvasWriteKey::Token(token_hash),
        }
    }

    pub(super) fn worker_task_id(&self) -> Option<&str> {
        match &self.principal {
            BoardPrincipal::Worker { task_id, .. } => Some(task_id.as_str()),
            BoardPrincipal::Coordinator
            | BoardPrincipal::Orchestrator
            | BoardPrincipal::NativeChat
            | BoardPrincipal::Observer { .. } => None,
        }
    }

    pub(super) fn post_author(&self) -> Option<AuthorFields<'_>> {
        match &self.principal {
            BoardPrincipal::Coordinator => {
                Some((BoardAuthorKind::Coordinator, None, COORDINATOR_KEY, None))
            }
            _ => self.worker_author(),
        }
    }

    pub(super) fn memory_author(&self) -> Option<AuthorFields<'_>> {
        if self.is_canvas_worker() {
            return None;
        }
        match &self.principal {
            BoardPrincipal::Coordinator | BoardPrincipal::Orchestrator => {
                Some((BoardAuthorKind::Coordinator, None, COORDINATOR_KEY, None))
            }
            _ => self.worker_author(),
        }
    }

    fn worker_author(&self) -> Option<AuthorFields<'_>> {
        match &self.principal {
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
            _ => None,
        }
    }

    fn initialize_instructions(&self) -> String {
        match &self.principal {
            BoardPrincipal::Coordinator => format!(
                "Session board MCP for session {} as coordinator (board_read, board_post with pin, memory_read, memory_propose, context_search, context_read, canvas_list, canvas_read, canvas_upsert, canvas_patch).",
                self.requirement
            ),
            BoardPrincipal::Orchestrator => format!(
                "Session board MCP for session {} as orchestration coordinator (board_read with cursor tracking, memory_read, memory_propose, context_search, context_read, canvas_list, canvas_read, canvas_upsert, canvas_patch). Publish posts only through Decision.boardPosts.",
                self.requirement
            ),
            BoardPrincipal::Worker {
                task_key,
                workspace: TaskWorkspace::Canvas,
                ..
            } => format!(
                "Session board MCP for session {} as canvas worker {task_key} (workspace=canvas; board_read, board_post, canvas_list, canvas_read, canvas_upsert, canvas_patch; max {} canvas writes per attempt).",
                self.requirement,
                self.max_canvas_writes()
            ),
            BoardPrincipal::Worker {
                task_key,
                workspace,
                ..
            } => {
                let ws = workspace.as_str();
                format!(
                    "Session board MCP for session {} as worker {task_key} (workspace={ws}; board_read, board_post, board_sleep, memory_read, memory_propose, context_search, context_read, canvas_list, canvas_read, canvas_upsert, canvas_patch).",
                    self.requirement
                )
            }
            BoardPrincipal::NativeChat => format!(
                "Session board MCP for session {} as native chat (read-only board_read, memory_read, context_search, context_read; read-write canvas_list, canvas_read, canvas_upsert, canvas_patch).",
                self.requirement
            ),
            BoardPrincipal::Observer { actor_key } => format!(
                "Session board MCP for session {} as read-only observer {actor_key} (board_read, memory_read, context_search, context_read, canvas_list, and canvas_read only).",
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

type WorkerAttemptKey = (String, String, String);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum CanvasWriteKey {
    WorkerAttempt {
        requirement: String,
        task_id: String,
        attempt: String,
    },
    Token([u8; 32]),
}

/// In-process loopback Streamable HTTP MCP server mounted on [`State`].
#[derive(Default)]
pub(crate) struct BoardMcpServer {
    lifecycle: Mutex<ServerLifecycle>,
    tokens: Mutex<HashMap<[u8; 32], Arc<BoardTokenSpec>>>,
    worker_memory_proposals: Mutex<HashMap<WorkerAttemptKey, HashSet<String>>>,
    canvas_writes: Mutex<HashMap<CanvasWriteKey, u32>>,
    token_canvas_writes: Mutex<HashMap<[u8; 32], Vec<String>>>,
}

impl BoardMcpServer {
    /// Creates an idle board MCP server that binds `127.0.0.1:0` on first token registration.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Returns the active loopback socket address if the server is currently listening.
    #[cfg(test)]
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
        let raw_bytes = avaloon_protocol::random_bytes::<32>()
            .context("生成公告板 MCP 随机令牌失败")?;
        let token = hex::encode(raw_bytes);
        let token_hash = hash_token(&token);
        let record = Arc::new(spec);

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

    fn authenticate(&self, raw_token: &str) -> Option<([u8; 32], Arc<BoardTokenSpec>)> {
        let hash = hash_token(raw_token);
        let record = self
            .tokens
            .lock()
            .expect("board mcp token lock poisoned")
            .get(&hash)
            .cloned()?;
        Some((hash, record))
    }

    fn remove_token(&self, token_hash: &[u8; 32]) {
        self.tokens
            .lock()
            .expect("board mcp token lock poisoned")
            .remove(token_hash);
        self.canvas_writes
            .lock()
            .expect("board mcp canvas write lock poisoned")
            .remove(&CanvasWriteKey::Token(*token_hash));
        self.token_canvas_writes
            .lock()
            .expect("board mcp canvas write ids lock poisoned")
            .remove(token_hash);
    }

    pub(super) fn try_reserve_canvas_write(
        &self,
        key: &CanvasWriteKey,
        limit: u32,
    ) -> std::result::Result<u32, u32> {
        let mut guard = self
            .canvas_writes
            .lock()
            .expect("board mcp canvas write lock poisoned");
        let count = guard.entry(key.clone()).or_insert(0);
        if *count >= limit {
            return Err(*count);
        }
        *count = count.saturating_add(1);
        Ok(*count)
    }

    pub(super) fn release_canvas_write(&self, key: &CanvasWriteKey) {
        let mut guard = self
            .canvas_writes
            .lock()
            .expect("board mcp canvas write lock poisoned");
        if let Some(count) = guard.get_mut(key) {
            if *count <= 1 {
                guard.remove(key);
            } else {
                *count -= 1;
            }
        }
    }

    pub(super) fn record_canvas_write_id(&self, key: &CanvasWriteKey, canvas_id: &str) {
        let CanvasWriteKey::Token(token_hash) = *key else {
            return;
        };
        let id = canvas_id.trim();
        if id.is_empty() {
            return;
        }
        let mut guard = self
            .token_canvas_writes
            .lock()
            .expect("board mcp canvas write ids lock poisoned");
        let ids = guard.entry(token_hash).or_default();
        if !ids.iter().any(|existing| existing == id) {
            ids.push(id.to_owned());
        }
    }

    pub(crate) fn take_canvas_writes_for_token(&self, raw_token: &str) -> Vec<String> {
        self.token_canvas_writes
            .lock()
            .expect("board mcp canvas write ids lock poisoned")
            .remove(&hash_token(raw_token))
            .unwrap_or_default()
    }

    pub(crate) fn reset_canvas_writes_for_token(&self, raw_token: &str) {
        let hash = hash_token(raw_token);
        self.canvas_writes
            .lock()
            .expect("board mcp canvas write lock poisoned")
            .remove(&CanvasWriteKey::Token(hash));
        self.token_canvas_writes
            .lock()
            .expect("board mcp canvas write ids lock poisoned")
            .remove(&hash);
    }

    pub(super) fn worker_memory_proposal_count(
        &self,
        requirement: &str,
        task_id: &str,
        attempt: &str,
    ) -> u32 {
        let key = (
            requirement.to_owned(),
            task_id.to_owned(),
            attempt.to_owned(),
        );
        let guard = self
            .worker_memory_proposals
            .lock()
            .expect("board mcp memory proposal lock poisoned");
        let count = guard.get(&key).map_or(0, HashSet::len);
        u32::try_from(count).unwrap_or(u32::MAX)
    }

    pub(super) fn record_worker_memory_proposal(
        &self,
        requirement: &str,
        task_id: &str,
        attempt: &str,
        memory_id: &str,
    ) -> u32 {
        let key = (
            requirement.to_owned(),
            task_id.to_owned(),
            attempt.to_owned(),
        );
        let mut guard = self
            .worker_memory_proposals
            .lock()
            .expect("board mcp memory proposal lock poisoned");
        let entry = guard.entry(key).or_default();
        entry.insert(memory_id.to_owned());
        u32::try_from(entry.len()).unwrap_or(u32::MAX)
    }

    pub(super) fn remove_worker_memory_proposal(
        &self,
        requirement: &str,
        task_id: &str,
        attempt: &str,
        memory_id: &str,
    ) {
        let key = (
            requirement.to_owned(),
            task_id.to_owned(),
            attempt.to_owned(),
        );
        let mut guard = self
            .worker_memory_proposals
            .lock()
            .expect("board mcp memory proposal lock poisoned");
        if let Some(set) = guard.get_mut(&key) {
            set.remove(memory_id);
            if set.is_empty() {
                guard.remove(&key);
            }
        }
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
        self.worker_memory_proposals
            .lock()
            .expect("board mcp memory proposal lock poisoned")
            .clear();
        self.canvas_writes
            .lock()
            .expect("board mcp canvas write lock poisoned")
            .clear();
        self.token_canvas_writes
            .lock()
            .expect("board mcp canvas write ids lock poisoned")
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

        let Some((token_hash, record)) = head
            .authorization
            .as_deref()
            .and_then(parse_bearer_token)
            .and_then(|token| server.authenticate(token))
        else {
            write_json_response(
                &mut stream,
                401,
                "Unauthorized",
                &[("WWW-Authenticate", r#"Bearer realm="avaloon_board""#)],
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
                    let outcome = handle_mcp_post(&st, &record, token_hash, &body).await;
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

pub(super) fn find_header_end(buf: &[u8]) -> Option<usize> {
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

pub(super) enum McpHttpReply {
    Accepted,
    Json {
        status: u16,
        reason: &'static str,
        payload: Value,
    },
}

pub(super) fn jsonrpc_ok(id: Value, result: Value) -> McpHttpReply {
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

pub(super) fn jsonrpc_err(
    status: u16,
    reason: &'static str,
    id: Value,
    code: i64,
    message: impl Into<String>,
) -> McpHttpReply {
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

async fn handle_mcp_post(
    st: &Arc<State>,
    record: &Arc<BoardTokenSpec>,
    token_hash: [u8; 32],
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
        "tools/list" => jsonrpc_ok(id, json!({ "tools": tools::tool_definitions(record) })),
        "tools/call" => tools::handle_tools_call(st, record, token_hash, id, params).await,
        _ => jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        ),
    }
}

fn handle_initialize(id: Value, params: &Value, record: &BoardTokenSpec) -> McpHttpReply {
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
