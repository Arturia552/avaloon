use super::super::{
    Cancellation, FRAME_LIMIT, IdleLifecycleDecision, JsonRpcReadError, LifecycleAction,
    ProcessTree, parse_jsonrpc_response, read_jsonrpc_frame, runtime, watch_lifecycle, write_frame,
};
pub use super::super::{LifecyclePolicy, RpcError};
use super::{AntigravityCapabilities, agent_capabilities, supports_session_capability};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque, hash_map::Entry},
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, BufReader},
    process::{ChildStderr, ChildStdin, ChildStdout},
    sync::{Notify, mpsc, oneshot, watch},
    time::{Instant, timeout},
};

const IO_TIMEOUT: Duration = Duration::from_secs(15);
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(20);
const CHILD_EXIT_WAIT: Duration = Duration::from_millis(200);
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);
const STDERR_TAIL_BYTES: usize = 32 * 1024;
const MAX_REVERSE_REQUESTS: usize = 128;
const EVENT_CAPACITY: usize = 512;
const OUTBOUND_CAPACITY: usize = 128;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Config {
    pub program: OsString,
    pub cwd: PathBuf,
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, Option<OsString>>,
}

impl Config {
    pub fn from_command(cwd: &Path, cmd: Command) -> Self {
        let env: BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.map(OsString::from)))
            .collect();
        Self {
            program: cmd.get_program().to_owned(),
            cwd: cwd.to_owned(),
            args: cmd.get_args().map(OsString::from).collect(),
            env,
        }
    }

    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        if !self.cwd.as_os_str().is_empty() {
            cmd.current_dir(&self.cwd);
        }
        cmd.args(&self.args).args(["acp", "--process-per-session"]);
        for (key, value) in &self.env {
            if let Some(value) = value {
                cmd.env(key, value);
            } else {
                cmd.env_remove(key);
            }
        }
        cmd
    }
}

#[derive(Debug, Clone)]
pub enum Error {
    NotInstalled,
    Startup(String),
    Protocol(String),
    Rpc(RpcError),
    Disconnected(String),
    Timeout,
    OutcomeUnknown { method: String, cause: Box<Error> },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => f.write_str("未安装 Antigravity CLI"),
            Self::Startup(reason) => write!(f, "启动 Antigravity ACP 失败: {reason}"),
            Self::Protocol(reason) => write!(f, "Antigravity ACP 协议错误: {reason}"),
            Self::Rpc(err) => {
                write!(f, "Antigravity ACP RPC 错误 {}: {}", err.code, err.message)
            }
            Self::Disconnected(reason) => write!(f, "Antigravity ACP 断开连接: {reason}"),
            Self::Timeout => f.write_str("Antigravity ACP 超时"),
            Self::OutcomeUnknown { method, cause } => {
                write!(f, "Antigravity {method} 执行结果未知: {cause}")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::OutcomeUnknown { cause, .. } => Some(cause.as_ref()),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerCapabilities {
    pub antigravity: AntigravityCapabilities,
    pub close: bool,
    pub resume: bool,
    pub fork: bool,
    pub load: bool,
}

impl ServerCapabilities {
    pub fn from_initialize(hello: &Value) -> Self {
        let load = agent_capabilities(hello)
            .and_then(|caps| caps.get("loadSession").or_else(|| caps.get("load_session")))
            .and_then(Value::as_bool)
            == Some(true)
            || supports_session_capability(hello, "load");
        Self {
            antigravity: AntigravityCapabilities::from_initialize(hello),
            close: supports_session_capability(hello, "close"),
            resume: supports_session_capability(hello, "resume"),
            fork: supports_session_capability(hello, "fork"),
            load,
        }
    }

    pub const fn refresh_method(&self) -> Option<&'static str> {
        if self.load {
            Some("session/load")
        } else if self.resume {
            Some("session/resume")
        } else {
            None
        }
    }

    pub const fn restore_method(&self) -> &'static str {
        if self.resume {
            "session/resume"
        } else {
            "session/load"
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Update(Value),
    PermissionCancelled(Value),
}

#[derive(Debug)]
struct QueuedEvent {
    session_id: Option<String>,
    event: SessionEvent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Route {
    Opening,
    Session(String),
}

enum CoalesceOutcome {
    Merged,
    LimitReached,
    NotCompatible,
}

fn is_coalescable_text_chunk(update: &Value) -> bool {
    matches!(
        update["sessionUpdate"].as_str(),
        Some("agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk")
    ) && update["content"]["type"] == "text"
        && update["content"]["text"].is_string()
}

fn try_coalesce(last: &mut QueuedEvent, next: &QueuedEvent) -> CoalesceOutcome {
    if last.session_id != next.session_id {
        return CoalesceOutcome::NotCompatible;
    }
    let (SessionEvent::Update(last_update), SessionEvent::Update(next_update)) =
        (&mut last.event, &next.event)
    else {
        return CoalesceOutcome::NotCompatible;
    };
    if !is_coalescable_text_chunk(last_update) || !is_coalescable_text_chunk(next_update) {
        return CoalesceOutcome::NotCompatible;
    }
    if last_update["sessionUpdate"] != next_update["sessionUpdate"] {
        return CoalesceOutcome::NotCompatible;
    }
    if next_update.get("messageId").is_some()
        && last_update.get("messageId") != next_update.get("messageId")
    {
        return CoalesceOutcome::NotCompatible;
    }
    let Some(delta) = next_update["content"]["text"].as_str() else {
        return CoalesceOutcome::NotCompatible;
    };
    let Some(Value::String(text)) = last_update
        .get_mut("content")
        .and_then(|content| content.get_mut("text"))
    else {
        return CoalesceOutcome::NotCompatible;
    };
    if text.len() + delta.len() > FRAME_LIMIT {
        return CoalesceOutcome::LimitReached;
    }
    text.push_str(delta);
    CoalesceOutcome::Merged
}

struct Subscriber {
    id: u64,
    route: Route,
    queue: Arc<Mutex<VecDeque<QueuedEvent>>>,
    wake: mpsc::Sender<()>,
}

impl Subscriber {
    fn send(&self, event: QueuedEvent) {
        let mut queue = self.queue.lock().expect("acp event queue lock poisoned");
        if queue.len() >= EVENT_CAPACITY
            && matches!(&event.event, SessionEvent::Update(update) if is_coalescable_text_chunk(update))
            && let Some(last) = queue.back_mut()
        {
            match try_coalesce(last, &event) {
                CoalesceOutcome::Merged | CoalesceOutcome::LimitReached => return,
                CoalesceOutcome::NotCompatible => {}
            }
        }
        // Keep critical events and chunk boundaries in order. A full wake channel already signals the reader.
        queue.push_back(event);
        if queue.len() == 1 {
            let _ = self.wake.try_send(());
        }
    }
}

pub struct Subscription {
    client: Client,
    id: u64,
    queue: Arc<Mutex<VecDeque<QueuedEvent>>>,
    ready: mpsc::Receiver<()>,
}

impl Subscription {
    pub fn bind_session(&mut self, session_id: &str) {
        let mut registry = self
            .client
            .0
            .registry
            .lock()
            .expect("acp server lock poisoned");
        if let Some(subscriber) = registry
            .subscribers
            .iter_mut()
            .find(|subscriber| subscriber.id == self.id)
        {
            subscriber.route = Route::Session(session_id.to_owned());
        }
        // Filter buffered notifications under the registry lock so reader dispatch cannot interleave.
        let mut queue = self.queue.lock().expect("acp event queue lock poisoned");
        queue.retain(|item| item.session_id.as_deref() == Some(session_id));
        if queue.is_empty() {
            let _ = self.ready.try_recv();
        }
    }

    pub fn drain_buffered(&mut self) -> Vec<SessionEvent> {
        let mut queue = self.queue.lock().expect("acp event queue lock poisoned");
        let drained = queue.drain(..).map(|item| item.event).collect();
        let _ = self.ready.try_recv();
        drained
    }

    pub async fn recv(&mut self) -> Option<SessionEvent> {
        loop {
            if let Some(item) = self
                .queue
                .lock()
                .expect("acp event queue lock poisoned")
                .pop_front()
            {
                return Some(item.event);
            }
            self.ready.recv().await?;
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.ready.close();
        let notify = {
            let mut registry = self
                .client
                .0
                .registry
                .lock()
                .expect("acp server lock poisoned");
            let before = registry.subscribers.len();
            registry
                .subscribers
                .retain(|subscriber| subscriber.id != self.id && !subscriber.wake.is_closed());
            if registry.subscribers.len() != before {
                registry.last_active_at = Instant::now();
                registry.is_idle()
            } else {
                false
            }
        };
        if notify {
            self.client.0.lifecycle_notify.notify_one();
        }
    }
}

#[derive(Default)]
struct StderrTail {
    bytes: VecDeque<u8>,
}

impl StderrTail {
    fn push(&mut self, chunk: &[u8]) {
        if chunk.len() >= STDERR_TAIL_BYTES {
            self.bytes.clear();
            self.bytes.extend(&chunk[chunk.len() - STDERR_TAIL_BYTES..]);
            return;
        }
        let overflow = (self.bytes.len() + chunk.len()).saturating_sub(STDERR_TAIL_BYTES);
        if overflow > 0 {
            self.bytes.drain(..overflow);
        }
        self.bytes.extend(chunk);
    }

    fn text(&self) -> String {
        let (first, second) = self.bytes.as_slices();
        let mut buf = Vec::with_capacity(self.bytes.len());
        buf.extend_from_slice(first);
        buf.extend_from_slice(second);
        let start = buf
            .iter()
            .take(3)
            .take_while(|&&b| (b & 0b1100_0000) == 0b1000_0000)
            .count();
        String::from_utf8_lossy(&buf[start..]).trim().to_owned()
    }
}

#[derive(Clone)]
enum Status {
    Starting,
    Ready,
    Closed(Error),
}

struct Pending {
    method: String,
    writing: bool,
    reply: oneshot::Sender<Result<Value, Error>>,
}

impl Pending {
    fn fail(self, cause: Error) {
        let error = if self.writing && self.method != "initialize" {
            Error::OutcomeUnknown {
                method: self.method,
                cause: Box::new(cause),
            }
        } else {
            cause
        };
        let _ = self.reply.send(Err(error));
    }
}

struct Registry {
    next_id: u64,
    next_subscriber_id: u64,
    pending: HashMap<u64, Pending>,
    subscribers: Vec<Subscriber>,
    last_active_at: Instant,
    active_sessions: usize,
    total_sessions: usize,
    draining: bool,
}

impl Registry {
    fn new(now: Instant) -> Self {
        Self {
            next_id: 0,
            next_subscriber_id: 0,
            pending: HashMap::new(),
            subscribers: Vec::new(),
            last_active_at: now,
            active_sessions: 0,
            total_sessions: 0,
            draining: false,
        }
    }

    fn is_idle(&self) -> bool {
        self.active_sessions == 0 && self.pending.is_empty() && self.subscribers.is_empty()
    }
}

#[derive(Debug)]
enum FrameKind {
    Request { id: u64, value: Value },
    Notification(Value),
    Reply(Value),
}

#[derive(Debug)]
pub struct Frame(FrameKind);

struct Connection {
    status: watch::Sender<Status>,
    capabilities: OnceLock<ServerCapabilities>,
    stderr: Mutex<StderrTail>,
    registry: Mutex<Registry>,
    tx: mpsc::Sender<Frame>,
    stop: Cancellation,
    lifecycle: LifecyclePolicy,
    created_at: Instant,
    lifecycle_notify: Notify,
}

#[derive(Clone)]
pub struct Client(Arc<Connection>);

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("closed", &self.is_closed())
            .finish()
    }
}

#[derive(Debug)]
pub struct SessionLease {
    client: Client,
}

impl SessionLease {
    pub fn client(&self) -> &Client {
        &self.client
    }

    pub(super) fn retain(&self) -> Self {
        let mut registry = self
            .client
            .0
            .registry
            .lock()
            .expect("acp server lock poisoned");
        registry.active_sessions += 1;
        registry.last_active_at = Instant::now();
        Self {
            client: self.client.clone(),
        }
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        let notify = {
            let mut registry = self
                .client
                .0
                .registry
                .lock()
                .expect("acp server lock poisoned");
            registry.active_sessions = registry.active_sessions.saturating_sub(1);
            registry.last_active_at = Instant::now();
            registry.is_idle()
        };
        if notify {
            self.client.0.lifecycle_notify.notify_one();
        }
    }
}

#[derive(Default)]
struct Pool {
    active: HashMap<Config, Client>,
    draining: Vec<Weak<Connection>>,
}

pub struct Manager {
    clients: Mutex<Pool>,
    lifecycle: LifecyclePolicy,
}

impl Default for Manager {
    fn default() -> Self {
        Self::with_lifecycle(LifecyclePolicy::default())
    }
}

impl Manager {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_lifecycle(lifecycle: LifecyclePolicy) -> Self {
        Self {
            clients: Mutex::default(),
            lifecycle,
        }
    }

    fn acquire_client(
        &self,
        config: Config,
        runtime: &tokio::runtime::Handle,
        track_session: bool,
    ) -> (Client, Option<Client>) {
        let mut pool = self.clients.lock().expect("acp server lock poisoned");
        pool.active
            .retain(|_, client| !client.0.stop.is_cancelled());
        pool.draining
            .retain(|weak| weak.upgrade().is_some_and(|conn| !conn.stop.is_cancelled()));
        let mut retired = None;
        let config = match pool.active.entry(config) {
            Entry::Occupied(entry) => {
                let existing = entry.get();
                let now = Instant::now();
                let mut registry = existing
                    .0
                    .registry
                    .lock()
                    .expect("acp server lock poisoned");
                if existing.0.stop.is_cancelled() {
                    drop(registry);
                    entry.remove_entry().0
                } else if existing.should_rotate_locked(&registry, now) {
                    registry.draining = true;
                    drop(registry);
                    let (config, old) = entry.remove_entry();
                    pool.draining.push(Arc::downgrade(&old.0));
                    retired = Some(old);
                    config
                } else {
                    if track_session {
                        registry.active_sessions += 1;
                        registry.total_sessions = registry.total_sessions.saturating_add(1);
                    }
                    registry.last_active_at = now;
                    return (existing.clone(), None);
                }
            }
            Entry::Vacant(vacant) => vacant.into_key(),
        };
        let (client, rx) = Client::new(self.lifecycle);
        if track_session {
            let mut registry = client.0.registry.lock().expect("acp server lock poisoned");
            registry.active_sessions = 1;
            registry.total_sessions = 1;
        }
        let cmd = config.command();
        runtime.spawn(client.clone().run(cmd, rx));
        pool.active.insert(config, client.clone());
        (client, retired)
    }

    #[cfg(test)]
    pub async fn connect(&self, config: Config) -> Result<Client, Error> {
        let runtime = runtime().map_err(|e| Error::Startup(e.to_string()))?;
        let (client, retired) = self.acquire_client(config, &runtime, false);
        if let Some(old) = retired {
            old.0.lifecycle_notify.notify_one();
        }
        client.ready().await?;
        Ok(client)
    }

    pub async fn connect_session(&self, config: Config) -> Result<SessionLease, Error> {
        let runtime = runtime().map_err(|e| Error::Startup(e.to_string()))?;
        let (client, retired) = self.acquire_client(config, &runtime, true);
        let lease = SessionLease { client };
        if let Some(old) = retired {
            old.0.lifecycle_notify.notify_one();
        }
        lease.client().ready().await?;
        Ok(lease)
    }

    pub fn close_all(&self) {
        let (active, draining) = {
            let mut pool = self.clients.lock().expect("acp server lock poisoned");
            let active: Vec<Client> = pool.active.drain().map(|(_, client)| client).collect();
            let draining: Vec<Client> = pool
                .draining
                .drain(..)
                .filter_map(|weak| weak.upgrade().map(Client))
                .collect();
            (active, draining)
        };
        for client in active.into_iter().chain(draining) {
            client.close(Error::Disconnected("工作台已关闭".into()));
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.close_all();
    }
}

#[derive(Debug)]
pub struct InFlight {
    client: Client,
    id: u64,
    response: oneshot::Receiver<Result<Value, Error>>,
}

impl InFlight {
    /// Cancels this request if the writer has not yet started sending it.
    /// Returns `true` when retracted before writing; `false` when already in-flight or completed.
    pub fn try_cancel(&self) -> bool {
        let (removed, notify) = {
            let mut registry = self
                .client
                .0
                .registry
                .lock()
                .expect("acp server lock poisoned");
            if let Entry::Occupied(entry) = registry.pending.entry(self.id)
                && !entry.get().writing
            {
                entry.remove();
                registry.last_active_at = Instant::now();
                (true, registry.is_idle())
            } else {
                (false, false)
            }
        };
        if notify {
            self.client.0.lifecycle_notify.notify_one();
        }
        removed
    }

    fn remove(&self) -> Option<Pending> {
        let (removed, notify) = {
            let mut registry = self
                .client
                .0
                .registry
                .lock()
                .expect("acp server lock poisoned");
            let removed = registry.pending.remove(&self.id);
            let notify = if removed.is_some() {
                registry.last_active_at = Instant::now();
                registry.is_idle()
            } else {
                false
            };
            (removed, notify)
        };
        if notify {
            self.client.0.lifecycle_notify.notify_one();
        }
        removed
    }

    pub async fn send(&mut self, frame: Frame) -> Result<(), Error> {
        debug_assert!(matches!(frame.0, FrameKind::Request { id, .. } if id == self.id));
        if let Err(err) = self.client.send(frame).await {
            self.remove();
            return match (&mut self.response).await {
                Ok(Err(cause)) => Err(cause),
                _ => Err(err),
            };
        }
        Ok(())
    }

    pub async fn recv(&mut self) -> Result<Value, Error> {
        (&mut self.response)
            .await
            .map_err(|_| Error::Disconnected("响应通道已关闭".into()))?
    }

    pub async fn wait(&mut self, limit: Duration) -> Result<Value, Error> {
        match timeout(limit, self.recv()).await {
            Ok(result) => result,
            Err(_) => {
                if let Some(pending) = self.remove() {
                    pending.fail(Error::Timeout);
                }
                (&mut self.response).await.unwrap_or(Err(Error::Timeout))
            }
        }
    }

    pub async fn call(&mut self, frame: Frame, limit: Duration) -> Result<Value, Error> {
        let call = async {
            self.send(frame).await?;
            self.recv().await
        };
        match timeout(limit, call).await {
            Ok(result) => result,
            Err(_) => {
                if let Some(pending) = self.remove() {
                    pending.fail(Error::Timeout);
                }
                (&mut self.response).await.unwrap_or(Err(Error::Timeout))
            }
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.remove();
    }
}

impl Client {
    pub fn is_closed(&self) -> bool {
        self.0.stop.is_cancelled()
    }

    pub fn capabilities(&self) -> ServerCapabilities {
        self.0.capabilities.get().copied().unwrap_or_default()
    }

    pub fn stderr_tail(&self) -> String {
        self.0
            .stderr
            .lock()
            .expect("acp stderr lock poisoned")
            .text()
    }

    fn new(lifecycle: LifecyclePolicy) -> (Self, mpsc::Receiver<Frame>) {
        let now = Instant::now();
        let (tx, rx) = mpsc::channel(OUTBOUND_CAPACITY);
        let client = Self(Arc::new(Connection {
            status: watch::channel(Status::Starting).0,
            capabilities: OnceLock::new(),
            stderr: Mutex::default(),
            registry: Mutex::new(Registry::new(now)),
            tx,
            stop: Cancellation::default(),
            lifecycle,
            created_at: now,
            lifecycle_notify: Notify::new(),
        }));
        (client, rx)
    }

    fn should_rotate_locked(&self, registry: &Registry, now: Instant) -> bool {
        self.0.lifecycle.should_rotate(
            self.0.created_at,
            now,
            registry.total_sessions,
            registry.draining,
        )
    }

    async fn ready(&self) -> Result<(), Error> {
        let mut rx = self.0.status.subscribe();
        let status = rx
            .wait_for(|status| !matches!(status, Status::Starting))
            .await
            .expect("client holds status sender");
        match &*status {
            Status::Ready => Ok(()),
            Status::Closed(error) => Err(error.clone()),
            Status::Starting => unreachable!(),
        }
    }

    fn closed_error(&self) -> Error {
        match &*self.0.status.borrow() {
            Status::Closed(error) => error.clone(),
            Status::Starting | Status::Ready => Error::Disconnected("连接已关闭".into()),
        }
    }

    fn close_locked(&self, registry: &mut Registry, error: Error) {
        if self.0.stop.is_cancelled() {
            return;
        }
        self.0.stop.cancel();
        self.0.status.send_replace(Status::Closed(error.clone()));
        registry.subscribers.clear();
        for (_, pending) in registry.pending.drain() {
            pending.fail(error.clone());
        }
    }

    fn close(&self, error: Error) {
        let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
        self.close_locked(&mut registry, error);
    }

    fn evaluate_lifecycle(&self) -> LifecycleAction {
        let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
        if self.0.stop.is_cancelled() {
            return LifecycleAction::Retired;
        }
        registry.subscribers.retain(|sub| !sub.wake.is_closed());
        if matches!(*self.0.status.borrow(), Status::Starting) || !registry.is_idle() {
            return LifecycleAction::WaitNotify;
        }
        let now = Instant::now();
        match self.0.lifecycle.evaluate_idle(
            self.0.created_at,
            registry.last_active_at,
            now,
            registry.total_sessions,
            registry.draining,
        ) {
            IdleLifecycleDecision::RetireAged => {
                self.close_locked(
                    &mut registry,
                    Error::Disconnected("Antigravity ACP 进程已老化回收".into()),
                );
                LifecycleAction::Retired
            }
            IdleLifecycleDecision::RetireIdle => {
                self.close_locked(
                    &mut registry,
                    Error::Disconnected("Antigravity ACP 进程空闲超时回收".into()),
                );
                LifecycleAction::Retired
            }
            IdleLifecycleDecision::WaitUntil(deadline) => LifecycleAction::WaitUntil(deadline),
            IdleLifecycleDecision::WaitNotify => LifecycleAction::WaitNotify,
        }
    }

    async fn watch_lifecycle(&self) {
        watch_lifecycle(&self.0.lifecycle_notify, || self.evaluate_lifecycle()).await;
    }

    fn subscribe(&self, route: Route) -> Subscription {
        let (wake, ready) = mpsc::channel(1);
        let queue = Arc::default();
        let id = {
            let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
            registry.next_subscriber_id += 1;
            let id = registry.next_subscriber_id;
            if !self.0.stop.is_cancelled() {
                registry.subscribers.retain(|sub| !sub.wake.is_closed());
                registry.subscribers.push(Subscriber {
                    id,
                    route,
                    queue: Arc::clone(&queue),
                    wake,
                });
                registry.last_active_at = Instant::now();
            }
            id
        };
        Subscription {
            client: self.clone(),
            id,
            queue,
            ready,
        }
    }

    pub fn subscribe_opening(&self) -> Subscription {
        self.subscribe(Route::Opening)
    }

    pub fn subscribe_session(&self, session_id: &str) -> Subscription {
        self.subscribe(Route::Session(session_id.to_owned()))
    }

    pub fn prepare(&self, method: &str, params: Value) -> Result<(InFlight, Frame), Error> {
        let (reply, response) = oneshot::channel();
        let id = {
            let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
            if self.0.stop.is_cancelled() {
                return Err(self.closed_error());
            }
            if method == "initialize" && matches!(*self.0.status.borrow(), Status::Ready) {
                return Err(Error::Protocol("连接已初始化".into()));
            }
            registry.next_id += 1;
            let id = registry.next_id;
            registry.pending.insert(
                id,
                Pending {
                    method: method.into(),
                    writing: false,
                    reply,
                },
            );
            registry.last_active_at = Instant::now();
            id
        };
        let guard = InFlight {
            client: self.clone(),
            id,
            response,
        };
        let mut value = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
        });
        value["params"] = params;
        Ok((guard, Frame(FrameKind::Request { id, value })))
    }

    pub async fn send(&self, frame: Frame) -> Result<(), Error> {
        self.0.tx.send(frame).await.map_err(|_| self.closed_error())
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, Error> {
        let (mut pending, frame) = self.prepare(method, params)?;
        pending.call(frame, limit).await
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), Error> {
        if method == "initialize" {
            return Err(Error::Protocol("initialize 必须作为请求发送".into()));
        }
        {
            let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
            if self.0.stop.is_cancelled() {
                return Err(self.closed_error());
            }
            registry.last_active_at = Instant::now();
        }
        let mut value = json!({
            "jsonrpc": "2.0",
            "method": method,
        });
        value["params"] = params;
        self.send(Frame(FrameKind::Notification(value))).await
    }

    /// Closes a remote ACP session when the server advertises `sessionCapabilities.close`.
    /// Returns `Ok(true)` if `session/close` succeeded, or `Ok(false)` if unsupported.
    pub async fn close_session(&self, session_id: &str, limit: Duration) -> Result<bool, Error> {
        if !self.capabilities().close {
            return Ok(false);
        }
        self.request("session/close", json!({"sessionId": session_id}), limit)
            .await?;
        Ok(true)
    }

    async fn initialize(&self) -> Result<(), Error> {
        let params = json!({"protocolVersion": 1, "clientCapabilities": {}});
        let result = self
            .request("initialize", params, INITIALIZE_TIMEOUT)
            .await?;
        if !result.is_object() {
            return Err(Error::Protocol("initialize 返回值无效".into()));
        }
        if result["protocolVersion"] != 1 {
            return Err(Error::Protocol("Antigravity ACP 版本不受支持".into()));
        }
        let capabilities = ServerCapabilities::from_initialize(&result);
        let _ = self.0.capabilities.set(capabilities);
        {
            let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
            if self.0.stop.is_cancelled() {
                return Err(self.closed_error());
            }
            let transitioned = self.0.status.send_if_modified(|status| {
                if !matches!(status, Status::Starting) {
                    return false;
                }
                *status = Status::Ready;
                true
            });
            if transitioned {
                registry.last_active_at = Instant::now();
            }
        }
        self.0.lifecycle_notify.notify_one();
        Ok(())
    }

    async fn run(self, cmd: Command, rx: mpsc::Receiver<Frame>) {
        let (mut child, mut pipes) =
            match ProcessTree::spawn(cmd, Stdio::piped(), &self.0.stop).await {
                Ok(pair) => pair,
                Err(error) => {
                    self.close(
                        if error
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                        {
                            Error::NotInstalled
                        } else {
                            Error::Startup(format!("{error:#}"))
                        },
                    );
                    return;
                }
            };
        let stdin = pipes.stdin.expect("acp server input is piped");
        let exited: Mutex<Option<ExitStatus>> = Mutex::new(None);
        let failure = {
            // Keep reading buffered responses after the root process exits.
            let drive = async {
                tokio::try_join!(
                    self.initialize(),
                    self.write(stdin, rx),
                    self.read(pipes.stdout),
                    async {
                        drain_stderr(&mut pipes.stderr, &self.0.stderr).await;
                        Ok::<(), Error>(())
                    },
                    async {
                        let status = child.wait().await.map_err(disconnected)?;
                        *exited.lock().expect("acp exit status lock poisoned") = Some(status);
                        Ok::<(), Error>(())
                    },
                )
            };
            tokio::select! {
                _ = self.0.stop.cancelled() => None,
                _ = self.watch_lifecycle() => None,
                Err(error) = drive => Some(error),
            }
        };
        let mut exited_status = *exited.lock().expect("acp exit status lock poisoned");
        if exited_status.is_none()
            && matches!(failure, Some(Error::Disconnected(_)))
            && let Ok(Ok(status)) = timeout(CHILD_EXIT_WAIT, child.wait()).await
        {
            exited_status = Some(status);
        }
        let _ = child.terminate().await;
        if let Some(error) = failure {
            let _ = timeout(
                STDERR_DRAIN_TIMEOUT,
                drain_stderr(&mut pipes.stderr, &self.0.stderr),
            )
            .await;
            let tail = self.stderr_tail();
            self.close(attach_diagnostics(error, exited_status, &tail));
        }
    }

    async fn write(
        &self,
        mut stdin: ChildStdin,
        mut rx: mpsc::Receiver<Frame>,
    ) -> Result<(), Error> {
        while let Some(frame) = rx.recv().await {
            let value = match frame.0 {
                FrameKind::Notification(value) | FrameKind::Reply(value) => value,
                FrameKind::Request { id, value } => {
                    let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
                    let Some(pending) = registry.pending.get_mut(&id) else {
                        continue;
                    };
                    // Once writing starts, cancellation cannot safely retract a partial frame.
                    pending.writing = true;
                    registry.last_active_at = Instant::now();
                    value
                }
            };
            timeout(IO_TIMEOUT, write_frame(&mut stdin, value))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(disconnected)?;
        }
        Ok(())
    }

    async fn read(&self, stdout: ChildStdout) -> Result<(), Error> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum InboundMethod {
            Permission,
            Update,
            Other,
        }

        let mut reader = BufReader::new(stdout);
        let mut frame = Vec::new();
        let mut replies = tokio::task::JoinSet::new();
        loop {
            let mut value = read_jsonrpc_frame(&mut reader, &mut frame, true)
                .await
                .map_err(|err| match err {
                    JsonRpcReadError::Disconnected(reason) => Error::Disconnected(reason),
                    JsonRpcReadError::Protocol(reason) => Error::Protocol(reason),
                })?;
            if value.get("method").is_none() {
                self.respond(value)?;
                continue;
            }
            if value.get("result").is_some() || value.get("error").is_some() {
                return Err(Error::Protocol("请求与响应字段混用".into()));
            }
            let method = match value["method"].as_str() {
                Some("session/request_permission") => InboundMethod::Permission,
                Some("session/update") => InboundMethod::Update,
                Some(_) => InboundMethod::Other,
                None => return Err(Error::Protocol("method 无效".into())),
            };
            if let Some(id) = value.get_mut("id").map(Value::take) {
                if !id.is_string() && !id.is_i64() && !id.is_u64() {
                    return Err(Error::Protocol("反向请求 id 无效".into()));
                }
                while replies.try_join_next().is_some() {}
                if replies.len() >= MAX_REVERSE_REQUESTS {
                    return Err(Error::Protocol("并发反向请求过多".into()));
                }
                let reply_value = if method == InboundMethod::Permission {
                    let params = value
                        .get_mut("params")
                        .map(Value::take)
                        .unwrap_or(Value::Null);
                    // Enqueue before sending the auto-cancel reply so events stay ordered ahead of subsequent updates.
                    self.dispatch_permission(params);
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {"outcome": {"outcome": "cancelled"}},
                    })
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32601, "message": "Method not found"},
                    })
                };
                let reply_frame = Frame(FrameKind::Reply(reply_value));
                if replies.is_empty() {
                    if let Err(mpsc::error::TrySendError::Full(frame)) =
                        self.0.tx.try_send(reply_frame)
                    {
                        let client = self.clone();
                        replies.spawn(async move {
                            let _ = client.send(frame).await;
                        });
                    }
                } else {
                    let client = self.clone();
                    replies.spawn(async move {
                        let _ = client.send(reply_frame).await;
                    });
                }
            } else if method == InboundMethod::Update {
                let mut params = value
                    .get_mut("params")
                    .map(Value::take)
                    .unwrap_or(Value::Null);
                let Some(Value::String(session_id)) = params.get_mut("sessionId").map(Value::take)
                else {
                    continue;
                };
                if session_id.is_empty() {
                    continue;
                }
                let Some(update) = params
                    .get_mut("update")
                    .map(Value::take)
                    .filter(Value::is_object)
                else {
                    continue;
                };
                self.dispatch_session_event(session_id, SessionEvent::Update(update));
            }
        }
    }

    fn dispatch_session_event(&self, session_id: String, event: SessionEvent) {
        let notify = {
            let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
            let before = registry.subscribers.len();
            registry.subscribers.retain(|sub| !sub.wake.is_closed());
            let pruned = registry.subscribers.len() < before;
            let session_last = registry
                .subscribers
                .iter()
                .rposition(|sub| matches!(&sub.route, Route::Session(id) if id == &session_id));
            let (last_idx, match_session) = match session_last {
                Some(idx) => (Some(idx), true),
                None => (
                    registry
                        .subscribers
                        .iter()
                        .rposition(|sub| matches!(sub.route, Route::Opening)),
                    false,
                ),
            };
            let dispatched = if let Some(last_idx) = last_idx {
                for sub in &registry.subscribers[..last_idx] {
                    let matched = if match_session {
                        matches!(&sub.route, Route::Session(id) if id == &session_id)
                    } else {
                        matches!(sub.route, Route::Opening)
                    };
                    if matched {
                        sub.send(QueuedEvent {
                            session_id: Some(session_id.clone()),
                            event: event.clone(),
                        });
                    }
                }
                registry.subscribers[last_idx].send(QueuedEvent {
                    session_id: Some(session_id),
                    event,
                });
                true
            } else {
                false
            };
            if pruned || dispatched {
                registry.last_active_at = Instant::now();
            }
            pruned && registry.is_idle()
        };
        if notify {
            self.0.lifecycle_notify.notify_one();
        }
    }

    fn dispatch_permission(&self, params: Value) {
        if let Some(session_id) = params["sessionId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        {
            self.dispatch_session_event(session_id, SessionEvent::PermissionCancelled(params));
            return;
        }
        let notify = {
            let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
            let before = registry.subscribers.len();
            registry.subscribers.retain(|sub| !sub.wake.is_closed());
            let pruned = registry.subscribers.len() < before;
            let mut active_sessions = registry
                .subscribers
                .iter()
                .filter(|sub| matches!(sub.route, Route::Session(_)));
            let dispatched =
                if let (Some(only), None) = (active_sessions.next(), active_sessions.next()) {
                    only.send(QueuedEvent {
                        session_id: None,
                        event: SessionEvent::PermissionCancelled(params),
                    });
                    true
                } else {
                    false
                };
            if pruned || dispatched {
                registry.last_active_at = Instant::now();
            }
            pruned && registry.is_idle()
        };
        if notify {
            self.0.lifecycle_notify.notify_one();
        }
    }

    fn respond(&self, value: Value) -> Result<(), Error> {
        let (id, result) = parse_jsonrpc_response(value).map_err(Error::Protocol)?;
        let result = result.map_err(Error::Rpc);
        let (reply, notify) = {
            let mut registry = self.0.registry.lock().expect("acp server lock poisoned");
            if let Entry::Occupied(entry) = registry.pending.entry(id)
                && entry.get().writing
            {
                let pending = entry.remove();
                registry.last_active_at = Instant::now();
                (Some(pending.reply), registry.is_idle())
            } else {
                (None, false)
            }
        };
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
        if notify {
            self.0.lifecycle_notify.notify_one();
        }
        Ok(())
    }
}

async fn drain_stderr(stderr: &mut ChildStderr, tail: &Mutex<StderrTail>) {
    let mut buf = [0u8; 8192];
    loop {
        match stderr.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                tail.lock()
                    .expect("acp stderr lock poisoned")
                    .push(&buf[..n]);
            }
        }
    }
}

fn attach_diagnostics(error: Error, exited: Option<ExitStatus>, stderr: &str) -> Error {
    let stderr = stderr.trim();
    let exit_code = exited
        .filter(|status| !status.success())
        .and_then(|status| status.code());
    match error {
        Error::Disconnected(reason) => {
            let detail = match (exit_code, stderr.is_empty()) {
                (Some(code), false) => format!("进程退出 (退出码 {code}): {stderr}"),
                (Some(code), true) => format!("{reason} (退出码 {code})"),
                (None, false) => format!("{reason}: {stderr}"),
                (None, true) => reason,
            };
            Error::Disconnected(detail)
        }
        Error::Protocol(reason) if !stderr.is_empty() => {
            Error::Protocol(format!("{reason}: {stderr}"))
        }
        Error::Startup(reason) if !stderr.is_empty() => {
            Error::Startup(format!("{reason}: {stderr}"))
        }
        other => other,
    }
}

fn disconnected(error: impl fmt::Display) -> Error {
    Error::Disconnected(error.to_string())
}

const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_sync<T: Sync>() {}
    assert_send::<Config>();
    assert_sync::<Config>();
    assert_send::<Error>();
    assert_sync::<Error>();
    assert_send::<RpcError>();
    assert_sync::<RpcError>();
    assert_send::<Manager>();
    assert_sync::<Manager>();
    assert_send::<LifecyclePolicy>();
    assert_sync::<LifecyclePolicy>();
    assert_send::<Client>();
    assert_sync::<Client>();
    assert_send::<SessionLease>();
    assert_sync::<SessionLease>();
    assert_send::<InFlight>();
    assert_send::<Frame>();
    assert_send::<Subscription>();
    assert_send::<SessionEvent>();
    assert_sync::<SessionEvent>();
    assert_send::<ServerCapabilities>();
    assert_sync::<ServerCapabilities>();
};

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_TIMEOUT: Duration = Duration::from_secs(15);

    fn server(init_result: Value, body: &str) -> Config {
        let init_json = serde_json::to_string(&init_result).expect("valid initialize result");
        let script = r#"
            const assert = require('node:assert/strict');
            const send = frame => console.log(JSON.stringify({ jsonrpc: '2.0', ...frame }));
            assert.deepEqual(process.argv.slice(1), ['acp', '--process-per-session']);
            const initResult = INIT_RESULT;
            let sentinelReady = Promise.resolve();
            if (process.env.ACP_TEST_SENTINEL_PORT) {
                const net = require('node:net');
                sentinelReady = new Promise((resolve, reject) => {
                    const sock = net.createConnection(
                        { host: '127.0.0.1', port: Number(process.env.ACP_TEST_SENTINEL_PORT) },
                        () => sock.write(`${process.pid}\n`, resolve),
                    );
                    sock.on('error', reject);
                    globalThis.__acpTestSentinel = sock;
                });
            }
            let initialized = false, saved;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const frame = JSON.parse(line);
                assert.equal(frame.jsonrpc, '2.0');
                const { id, method, params } = frame;
                if (method === 'initialize') {
                    assert.equal(initialized, false, 'duplicate initialize');
                    assert.equal(params.protocolVersion, 1);
                    initialized = true;
                    return sentinelReady.then(() => send({ id, result: initResult }));
                }
                assert.equal(initialized, true, 'frame before initialize');
                BODY
            });
        "#
        .replace("INIT_RESULT", &init_json)
        .replace("BODY", body);
        Config {
            program: "node".into(),
            args: vec!["-e".into(), script.into()],
            cwd: std::env::current_dir().expect("current dir"),
            env: BTreeMap::new(),
        }
    }

    fn default_init() -> Value {
        json!({
            "protocolVersion": 1,
            "agentInfo": {
                "name": "Antigravity ACP Server",
                "version": "1.5.31"
            },
            "agentCapabilities": {
                "loadSession": true,
                "promptCapabilities": { "image": true },
                "sessionCapabilities": {
                    "close": {},
                    "resume": {},
                    "fork": {}
                },
                "_meta": {
                    "antigravity": {
                        "systemPrompt": { "append": true },
                        "autoReview": { "enabled": true }
                    }
                }
            }
        })
    }

    #[tokio::test]
    async fn opening_to_bind_session_isolates_concurrent_early_notifications_losslessly() {
        let manager = Manager::new();
        let config = server(
            default_init(),
            r#"
            saved ??= [];
            if (method === 'session/new' || method === 'session/fork') {
                saved.push({ id, tag: params.tag });
                if (saved.length === 2) {
                    const a = saved.find(x => x.tag === 'a');
                    const b = saved.find(x => x.tag === 'b');
                    // Emit early notifications for S_a, S_b, and already-bound S_c before replying.
                    send({ method: 'session/update', params: { sessionId: 'S_c', update: { sessionUpdate: 'usage_update', used: 99, size: 1000 } } });
                    send({ method: 'session/update', params: { sessionId: 'S_a', update: { sessionUpdate: 'available_commands_update', availableCommands: [{ name: 'usage' }] } } });
                    send({ method: 'session/update', params: { sessionId: 'S_b', update: { sessionUpdate: 'config_option_update', configOptions: [{ id: 'm', value: 'b' }] } } });
                    send({ method: 'session/update', params: { sessionId: 'S_a', update: { sessionUpdate: 'usage_update', used: 10, size: 100 } } });
                    send({ method: 'session/update', params: { sessionId: 'S_b', update: { sessionUpdate: 'usage_update', used: 20, size: 200 } } });
                    send({ id: b.id, result: { sessionId: 'S_b' } });
                    send({ id: a.id, result: { sessionId: 'S_a' } });
                }
                return;
            }
            if (method === 'emit_live') {
                send({ method: 'session/update', params: { sessionId: 'S_a', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'live-a' } } } });
                send({ method: 'session/update', params: { sessionId: 'S_b', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'live-b' } } } });
                send({ method: 'session/update', params: { sessionId: 'S_c', update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'live-c' } } } });
                return send({ id, result: {} });
            }
            "#,
        );
        let client = manager.connect(config).await.expect("connect");
        let mut sub_c = client.subscribe_session("S_c");
        let mut sub_a = client.subscribe_opening();
        let mut sub_b = client.subscribe_opening();

        let (res_a, res_b) = tokio::join!(
            client.request("session/new", json!({"tag": "a"}), TEST_TIMEOUT),
            client.request("session/fork", json!({"tag": "b"}), TEST_TIMEOUT),
        );
        let sid_a = res_a.expect("new")["sessionId"]
            .as_str()
            .expect("sid a")
            .to_owned();
        let sid_b = res_b.expect("fork")["sessionId"]
            .as_str()
            .expect("sid b")
            .to_owned();
        assert_eq!(sid_a, "S_a");
        assert_eq!(sid_b, "S_b");

        sub_a.bind_session(&sid_a);
        sub_b.bind_session(&sid_b);

        let early_a = sub_a.drain_buffered();
        assert_eq!(
            early_a,
            vec![
                SessionEvent::Update(json!({
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": [{"name": "usage"}]
                })),
                SessionEvent::Update(json!({
                    "sessionUpdate": "usage_update",
                    "used": 10,
                    "size": 100
                })),
            ]
        );
        let early_b = sub_b.drain_buffered();
        assert_eq!(
            early_b,
            vec![
                SessionEvent::Update(json!({
                    "sessionUpdate": "config_option_update",
                    "configOptions": [{"id": "m", "value": "b"}]
                })),
                SessionEvent::Update(json!({
                    "sessionUpdate": "usage_update",
                    "used": 20,
                    "size": 200
                })),
            ]
        );
        let early_c = sub_c.drain_buffered();
        assert_eq!(
            early_c,
            vec![SessionEvent::Update(json!({
                "sessionUpdate": "usage_update",
                "used": 99,
                "size": 1000
            }))]
        );

        client
            .request("emit_live", json!({}), TEST_TIMEOUT)
            .await
            .expect("emit_live");

        assert_eq!(
            timeout(TEST_TIMEOUT, sub_a.recv()).await.expect("a"),
            Some(SessionEvent::Update(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "live-a"}
            })))
        );
        assert_eq!(
            timeout(TEST_TIMEOUT, sub_b.recv()).await.expect("b"),
            Some(SessionEvent::Update(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "live-b"}
            })))
        );
        assert_eq!(
            timeout(TEST_TIMEOUT, sub_c.recv()).await.expect("c"),
            Some(SessionEvent::Update(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "live-c"}
            })))
        );
    }

    #[tokio::test]
    async fn permission_enqueued_before_async_cancel_reply_and_unknown_reverse_request_returns_32601()
     {
        let manager = Manager::new();
        let config = server(
            default_init(),
            r#"
            if (method === 'session/prompt') {
                saved = { promptId: id, sid: params.sessionId };
                send({
                    id: 'perm-1',
                    method: 'session/request_permission',
                    params: {
                        sessionId: params.sessionId,
                        toolCall: { toolCallId: 'cmd-1', kind: 'execute', title: 'rm -rf' },
                        _meta: { antigravity: { autoReview: { escalated: true, trigger: 'dangerous' } } }
                    }
                });
                return;
            }
            if (!method && id === 'perm-1') {
                assert.deepEqual(frame.result, { outcome: { outcome: 'cancelled' } });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: saved.sid,
                        update: { sessionUpdate: 'tool_call_update', toolCallId: 'cmd-1', status: 'failed' }
                    }
                });
                send({ id: 'unknown-1', method: 'fs/read_text_file', params: { path: '/etc/passwd' } });
                return;
            }
            if (!method && id === 'unknown-1') {
                assert.equal(frame.error.code, -32601);
                assert.equal(frame.error.message, 'Method not found');
                send({ id: saved.promptId, result: { stopReason: 'end_turn' } });
                return;
            }
            "#,
        );
        let client = manager.connect(config).await.expect("connect");
        let mut sub = client.subscribe_session("S_perm");
        let reply = client
            .request(
                "session/prompt",
                json!({"sessionId": "S_perm", "prompt": [{"type": "text", "text": "go"}]}),
                TEST_TIMEOUT,
            )
            .await
            .expect("prompt");
        assert_eq!(reply, json!({"stopReason": "end_turn"}));

        let first = timeout(TEST_TIMEOUT, sub.recv()).await.expect("first");
        let second = timeout(TEST_TIMEOUT, sub.recv()).await.expect("second");
        assert!(
            matches!(
                &first,
                Some(SessionEvent::PermissionCancelled(p))
                    if p["toolCall"]["toolCallId"] == "cmd-1"
                        && p["_meta"]["antigravity"]["autoReview"]["trigger"] == "dangerous"
            ),
            "expected PermissionCancelled first, got {first:?}"
        );
        assert_eq!(
            second,
            Some(SessionEvent::Update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "cmd-1",
                "status": "failed"
            })))
        );
    }
}
