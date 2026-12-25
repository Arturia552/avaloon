use super::{
    AgentSession, BoardMcpEndpoint, Cancellation, Cli, CodexPolicy, ExecutionTimeouts, FRAME_LIMIT,
    IdleLifecycleDecision, Invocation, JsonRpcReadError, LifecycleAction, NativeNextTurn,
    NativeTurnCommand, NativeTurnControl, NativeTurnOutcome, NativeTurnRequest, ProcessTree,
    RoleConfig, SessionPurpose, StopTarget, TaskControl, TaskControlEvent, TaskInstruction,
    TaskRunError, TimeoutKind, codex_command,
    codex_events::{CodexTurn, consistent_ids, resolve_validator, turn_failure},
    codex_policy::CodexRequest,
    command_event::{CommandEvent, CommandOutcome, CommandOutputBuffer},
    parse_jsonrpc_response, read_jsonrpc_frame, watch_lifecycle, write_frame,
};
pub use super::{LifecyclePolicy, RpcError};
use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque, hash_map::Entry},
    ffi::OsString,
    fmt,
    future::Future,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};
use tokio::{
    io::BufReader,
    process::{ChildStdin, ChildStdout},
    sync::{Notify, mpsc, oneshot, watch},
    time::{Instant, timeout},
};

const IO_TIMEOUT: Duration = Duration::from_secs(15);
const STEER_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REVERSE_REQUESTS: usize = 128;
const EVENT_CAPACITY: usize = 512;

#[derive(Clone, Copy, Debug)]
struct TurnWatchdog {
    timeouts: ExecutionTimeouts,
    stop_confirm: Duration,
}

impl TurnWatchdog {
    fn for_session(purpose: SessionPurpose) -> Self {
        Self::for_session_with_timeouts(purpose, ExecutionTimeouts::agent())
    }

    fn for_session_with_timeouts(purpose: SessionPurpose, mut timeouts: ExecutionTimeouts) -> Self {
        if matches!(purpose, SessionPurpose::Simplify) {
            timeouts.silence = None;
        }
        Self {
            timeouts,
            stop_confirm: STOP_CONFIRM_TIMEOUT,
        }
    }
}

enum TurnStopReason<'a> {
    Cancelled,
    Intervened(&'a mut TaskControl),
    TimedOut(TimeoutKind),
}

fn decline_approval_request(method: &str) -> Option<Value> {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            Some(json!({"decision":"decline"}))
        }
        "item/permissions/requestApproval" => Some(json!({"permissions":{},"scope":"turn"})),
        _ => None,
    }
}

struct NativeMessageSlot {
    hidden: bool,
    text: String,
}

struct NativeOpenCommand {
    command: String,
    output: CommandOutputBuffer,
    started: Instant,
}

struct NativeOpenTool {
    kind: &'static str,
    text: Value,
    started: Instant,
}

#[derive(Default)]
struct NativeCodexPartial {
    order: Vec<String>,
    messages: HashMap<String, NativeMessageSlot>,
    open_commands: HashMap<String, NativeOpenCommand>,
    open_tools: HashMap<String, NativeOpenTool>,
}

fn codex_tool_event_meta(kind: &str, item: &Value) -> (&'static str, Value) {
    if kind == "webSearch" {
        return ("search", item["query"].clone());
    }
    let tool = item["tool"].as_str().unwrap_or_default();
    if kind == "collabAgentToolCall" {
        let targets = item["receiverThreadIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|id| match item["agentsStates"][id]["status"].as_str() {
                Some(status) => format!("{id} ({status})"),
                None => id.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let label = format!("子代理 {tool} {targets}").trim_end().to_owned();
        return ("subagent_call", json!(label));
    }
    let label = if let Some(server) = item["server"]
        .as_str()
        .or_else(|| item["namespace"].as_str())
        .filter(|s| !s.is_empty())
    {
        format!("{server}.{tool}")
    } else {
        tool.to_owned()
    };
    ("tool", json!(label))
}

impl NativeCodexPartial {
    fn ensure_message_slot(&mut self, id: &str) -> &mut NativeMessageSlot {
        if !self.messages.contains_key(id) {
            self.order.push(id.to_owned());
        }
        self.messages
            .entry(id.to_owned())
            .or_insert_with(|| NativeMessageSlot {
                hidden: false,
                text: String::new(),
            })
    }

    fn observe_item(&mut self, item: &Value, done: bool) {
        let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let kind = item["type"].as_str().unwrap_or_default();
        let done = done && !(kind == "commandExecution" && item["status"] == "inProgress");
        match kind {
            "agentMessage" => {
                let slot = self.ensure_message_slot(id);
                let moderated = matches!(
                    item["moderation"]["display"]["mode"].as_str(),
                    Some("hide" | "block")
                );
                let hidden_phase = item["phase"].as_str().is_some_and(|phase| {
                    !matches!(phase, "partial_answer" | "commentary" | "final_answer")
                        && item["delivery"] != "async"
                });
                if moderated || hidden_phase {
                    slot.hidden = true;
                }
                if done
                    && let Some(text) = item["text"].as_str().filter(|s| !s.is_empty())
                {
                    slot.text = text.to_owned();
                }
            }
            "commandExecution" => {
                if !done {
                    let command = item["command"].as_str().unwrap_or_default().to_owned();
                    self.open_commands
                        .entry(id.to_owned())
                        .or_insert_with(|| NativeOpenCommand {
                            command,
                            output: CommandOutputBuffer::default(),
                            started: Instant::now(),
                        });
                } else {
                    self.open_commands.remove(id);
                }
            }
            "webSearch" | "mcpToolCall" | "dynamicToolCall" | "collabAgentToolCall" => {
                if !done {
                    let (event_kind, label) = codex_tool_event_meta(kind, item);
                    self.open_tools
                        .entry(id.to_owned())
                        .or_insert_with(|| NativeOpenTool {
                            kind: event_kind,
                            text: label,
                            started: Instant::now(),
                        });
                } else {
                    self.open_tools.remove(id);
                }
            }
            _ => {}
        }
    }

    fn observe(&mut self, method: &str, params: &Value) {
        match method {
            "item/started" => self.observe_item(&params["item"], false),
            "item/completed" => self.observe_item(&params["item"], true),
            "item/agentMessage/delta" => {
                if let (Some(id), Some(delta)) = (
                    params["itemId"].as_str().filter(|s| !s.is_empty()),
                    params["delta"].as_str().filter(|s| !s.is_empty()),
                ) {
                    self.ensure_message_slot(id).text.push_str(delta);
                }
            }
            "item/commandExecution/outputDelta" => {
                if let (Some(id), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                    && let Some(cmd) = self.open_commands.get_mut(id)
                {
                    cmd.output.push_str(delta);
                }
            }
            _ => {}
        }
    }

    fn observe_turn_completed(
        &mut self,
        thread: &str,
        turn_id: &str,
        turn_value: &Value,
        turn: &mut CodexTurn<'_>,
        emit: &mut impl FnMut(Value),
    ) {
        let Some(items) = turn_value["items"].as_array() else {
            return;
        };
        for item in items {
            let kind = item["type"].as_str().unwrap_or_default();
            if kind == "agentMessage" {
                self.observe_item(item, true);
            } else if matches!(
                kind,
                "commandExecution"
                    | "webSearch"
                    | "mcpToolCall"
                    | "dynamicToolCall"
                    | "collabAgentToolCall"
            ) && item["status"] != "inProgress"
            {
                self.observe_item(item, true);
                turn.notify(
                    "item/completed",
                    &json!({"threadId": thread, "turnId": turn_id, "item": item}),
                    emit,
                );
            }
        }
    }

    fn partial_reply(&self) -> String {
        let mut parts = Vec::new();
        for id in &self.order {
            if let Some(slot) = self.messages.get(id)
                && !slot.hidden
            {
                let trimmed = slot.text.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed);
                }
            }
        }
        parts.join("\n\n")
    }

    fn cancel_open_tools(&mut self, turn_id: &str, emit: &mut impl FnMut(Value)) {
        for (id, tool) in self.open_tools.drain() {
            let duration = tool.started.elapsed().as_millis() as u64;
            emit(json!({
                "kind": tool.kind,
                "op": format!("codex:{turn_id}:item:{id}"),
                "text": tool.text,
                "exit": CommandOutcome::Cancelled.exit(None),
                "outcome": "cancelled",
                "duration": duration,
                "error": "已停止",
            }));
        }
    }

    fn cancel_open_commands(&mut self, turn_id: &str, emit: &mut impl FnMut(Value)) {
        for (id, cmd) in self.open_commands.drain() {
            let output = cmd.output.render();
            let event = CommandEvent {
                command: &cmd.command,
                status: None,
                code: None,
                error: None,
                output: Some(output.as_str()),
                full_output: None,
            };
            let op = format!("codex:{turn_id}:item:{id}");
            let duration = cmd.started.elapsed().as_millis() as u64;
            emit(event.progress(&op, Some(duration), Some(CommandOutcome::Cancelled)));
        }
    }
}

fn not_started(task: bool, error: impl Into<anyhow::Error>) -> anyhow::Error {
    let error = error.into();
    if task {
        error.context(TaskRunError::NotStarted)
    } else {
        error
    }
}

fn is_turn_activity(params: &Value, thread: &str, turn: &str) -> bool {
    consistent_ids(params, thread, turn)
        && params["threadId"] == thread
        && (params["turnId"] == turn || params["turn"]["id"] == turn)
}

fn terminal_status(turn: &Value, thread: &str, id: &str) -> Option<&'static str> {
    if turn["id"] != id || !consistent_ids(turn, thread, id) {
        return None;
    }
    match turn["status"].as_str()? {
        "interrupted" => Some("interrupted"),
        "completed" => Some("completed"),
        "failed" => Some("failed"),
        _ => None,
    }
}

fn read_terminal_status(reply: &Value, thread: &str, id: &str) -> Option<&'static str> {
    let snapshot = &reply["thread"];
    if snapshot["id"] != thread
        || !consistent_ids(reply, thread, id)
        || snapshot["status"]["type"] == "active"
    {
        return None;
    }
    let mut matches = snapshot["turns"]
        .as_array()?
        .iter()
        .filter(|turn| turn["id"] == id);
    let turn = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    terminal_status(turn, thread, id)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Config {
    pub program: OsString,
    pub cwd: PathBuf,
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, Option<OsString>>,
}

impl Config {
    pub fn new(cwd: &Path) -> Self {
        Self::from_command(cwd, codex_command())
    }

    pub(crate) fn from_command(cwd: &Path, cmd: Command) -> Self {
        let mut env: BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(key, value)| (key.to_owned(), value.map(OsString::from)))
            .collect();
        for key in ["CODEX_HOME", "CODEX_API_KEY", "CODEX_CA_CERTIFICATE"] {
            env.insert(key.into(), std::env::var_os(key));
        }
        Self {
            program: cmd.get_program().to_owned(),
            cwd: cwd.to_owned(),
            args: cmd.get_args().map(OsString::from).collect(),
            env,
        }
    }

    fn command(&self, policy: Option<CodexPolicy>) -> Command {
        let mut cmd = Command::new(&self.program);
        if !self.cwd.as_os_str().is_empty() {
            cmd.current_dir(&self.cwd);
        }
        cmd.args(&self.args);
        if let Some(policy) = policy {
            policy.configure_process(&mut cmd);
        } else {
            cmd.arg("app-server");
        }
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
            Self::NotInstalled => f.write_str("未安装 Codex CLI"),
            Self::Startup(reason) => write!(f, "启动 Codex App Server 失败: {reason}"),
            Self::Protocol(reason) => write!(f, "Codex 协议错误: {reason}"),
            Self::Rpc(err) => write!(f, "Codex RPC 错误 {}: {}", err.code, err.message),
            Self::Disconnected(reason) => write!(f, "Codex App Server 断开连接: {reason}"),
            Self::Timeout => f.write_str("Codex App Server 超时"),
            Self::OutcomeUnknown { method, cause } => write!(f, "{method} 执行结果未知: {cause}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    All,
    Notifications(&'static str),
    Thread(String),
    Turn { thread: String, turn: String },
}

#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct Message {
    pub method: String,
    pub params: Value,
}

impl Message {
    pub fn thread_id(&self) -> Option<&str> {
        self.params["threadId"]
            .as_str()
            .or_else(|| self.params["thread"]["id"].as_str())
    }

    pub fn turn_id(&self) -> Option<&str> {
        self.params["turnId"]
            .as_str()
            .or_else(|| self.params["turn"]["id"].as_str())
    }

    fn matches(&self, route: &Route) -> bool {
        match route {
            Route::All => true,
            Route::Notifications(prefix) => self.method.starts_with(*prefix),
            Route::Thread(thread) => match self.thread_id() {
                Some(id) => id == thread,
                None => matches!(
                    self.method.as_str(),
                    "warning" | "guardianWarning" | "configWarning" | "deprecationNotice"
                ),
            },
            Route::Turn { thread, turn } => {
                self.thread_id() == Some(thread) && self.turn_id() == Some(turn)
            }
        }
    }
}

#[derive(Debug)]
pub enum Event {
    Notification(Arc<Message>),
    Request {
        id: Value,
        message: Message,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    },
}

struct Subscriber {
    queue: Arc<Mutex<VecDeque<Event>>>,
    wake: mpsc::Sender<()>,
}

pub struct Subscription {
    conn: Weak<Connection>,
    queue: Arc<Mutex<VecDeque<Event>>>,
    ready: mpsc::Receiver<()>,
}

impl Subscriber {
    fn send(&self, event: Event) {
        let mut queue = self.queue.lock().expect("event queue lock poisoned");
        if queue.len() >= EVENT_CAPACITY
            && let Event::Notification(next) = &event
            && (next.method.ends_with("/delta") || next.method.ends_with("Delta"))
        {
            if let Some(Event::Notification(last)) = queue.back_mut()
                && last.method == next.method
                && last.thread_id() == next.thread_id()
                && last.turn_id() == next.turn_id()
                && next.params["itemId"].is_string()
                && last.params["itemId"] == next.params["itemId"]
                && last.params["summaryIndex"] == next.params["summaryIndex"]
                && let Some(delta) = next.params["delta"].as_str()
                && let Some(Value::String(text)) = Arc::make_mut(last).params.get_mut("delta")
                && text.len() + delta.len() <= FRAME_LIMIT
            {
                text.push_str(delta);
            }
            return;
        }
        // Keep critical events in order. A full wake channel already signals the reader.
        queue.push_back(event);
        if queue.len() == 1 {
            let _ = self.wake.try_send(());
        }
    }
}

impl Subscription {
    pub async fn recv(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self
                .queue
                .lock()
                .expect("event queue lock poisoned")
                .pop_front()
            {
                return Some(event);
            }
            self.ready.recv().await?;
        }
    }

    fn started_turn(&self, thread: &str) -> anyhow::Result<Option<String>> {
        let queue = self.queue.lock().expect("event queue lock poisoned");
        let mut started = None;
        for event in queue.iter() {
            let Event::Notification(message) = event else {
                continue;
            };
            if message.method != "turn/started" {
                continue;
            }
            let turn = &message.params["turn"];
            let id = turn["id"].as_str().context("Codex 启动通知缺少轮次标识")?;
            ensure!(
                !id.trim().is_empty()
                    && message.params["threadId"] == thread
                    && consistent_ids(&message.params, thread, id)
                    && started.is_none_or(|previous| previous == id)
                    && turn
                        .get("status")
                        .is_none_or(|status| status == "inProgress")
                    && turn["error"].is_null(),
                "Codex 启动通知无法确认唯一轮次"
            );
            started = Some(id);
        }
        Ok(started.map(str::to_owned))
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.ready.close();
        let Some(conn) = self.conn.upgrade() else {
            return;
        };
        let notify = {
            let mut registry = conn.registry.lock().expect("app server lock poisoned");
            let before = registry.subscribers.len();
            registry
                .subscribers
                .retain(|(_, tx)| !Arc::ptr_eq(&tx.queue, &self.queue) && !tx.wake.is_closed());
            if registry.subscribers.len() != before {
                registry.last_active_at = Instant::now();
                registry.is_idle()
            } else {
                false
            }
        };
        if notify {
            conn.lifecycle_notify.notify_one();
        }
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
    pending: HashMap<u64, Pending>,
    subscribers: Vec<(Route, Subscriber)>,
    last_active_at: Instant,
    active_sessions: usize,
    total_sessions: usize,
    draining: bool,
}

impl Registry {
    fn new(now: Instant) -> Self {
        Self {
            next_id: 0,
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

enum Frame {
    Request(u64, Value),
    Initialized,
    Reply(Value),
}

#[derive(Clone, Copy)]
enum AcquireMode {
    Shared,
    Session,
}

struct Connection {
    status: watch::Sender<Status>,
    instance: OnceLock<String>,
    registry: Mutex<Registry>,
    tx: mpsc::Sender<Frame>,
    stop: Cancellation,
    lifecycle: LifecyclePolicy,
    lifecycle_notify: Notify,
    created_at: Instant,
}

#[derive(Clone)]
pub struct Client(Arc<Connection>);

pub(crate) struct SessionLease {
    client: Client,
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        let notify = {
            let mut registry = self
                .client
                .0
                .registry
                .lock()
                .expect("app server lock poisoned");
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
    active: HashMap<(Config, Option<CodexPolicy>), Client>,
    draining: Vec<(Option<CodexPolicy>, Weak<Connection>)>,
}

#[derive(Default)]
pub struct Manager {
    clients: Mutex<Pool>,
    lifecycle: LifecyclePolicy,
    pub(crate) quota: Arc<crate::quota::QuotaCache>,
}

impl Manager {
    /// Creates a manager using a custom [`LifecyclePolicy`].
    pub fn with_lifecycle(lifecycle: LifecyclePolicy) -> Self {
        Self {
            clients: Mutex::default(),
            lifecycle,
            quota: Arc::default(),
        }
    }

    pub async fn connect(&self, config: Config) -> Result<Client, Error> {
        self.connect_with_policy(config, None).await
    }

    pub(crate) async fn recheck_stop(&self, target: &StopTarget) -> bool {
        let Some(id) = target.turn_id.as_deref().filter(|id| !id.is_empty()) else {
            return false;
        };
        if target.thread.is_empty() {
            return false;
        }
        let check = async {
            let original = if let Some(instance) = target.instance.as_deref() {
                if super::instance_stopped(instance) {
                    return true;
                }
                let pool = self.clients.lock().expect("app server lock poisoned");
                pool.active
                    .values()
                    .cloned()
                    .chain(
                        pool.draining
                            .iter()
                            .filter_map(|(_, weak)| weak.upgrade().map(Client)),
                    )
                    .find(|client| {
                        !client.0.stop.is_cancelled()
                            && client
                                .0
                                .instance
                                .get()
                                .is_some_and(|value| value == instance)
                    })
            } else {
                None
            };
            let client = match original {
                Some(client) => client,
                None => match self.connect(Config::new(Path::new(""))).await {
                    Ok(client) => client,
                    Err(_) => return false,
                },
            };
            client.read_terminal(&target.thread, id).await.is_some()
        };
        timeout(IO_TIMEOUT, check).await.unwrap_or(false)
    }

    pub(crate) async fn connect_with_policy(
        &self,
        config: Config,
        policy: Option<CodexPolicy>,
    ) -> Result<Client, Error> {
        let (client, _) = self.acquire(config, policy, AcquireMode::Shared).await?;
        Ok(client)
    }

    pub(crate) async fn connect_session(
        &self,
        config: Config,
        policy: Option<CodexPolicy>,
    ) -> Result<(Client, SessionLease), Error> {
        let (client, lease) = self.acquire(config, policy, AcquireMode::Session).await?;
        Ok((
            client,
            lease.expect("session acquisition always creates a lease"),
        ))
    }

    fn acquire_client(
        &self,
        key: (Config, Option<CodexPolicy>),
        runtime: &tokio::runtime::Handle,
        mode: AcquireMode,
    ) -> (Client, Option<SessionLease>, Option<Client>) {
        let mut pool = self.clients.lock().expect("app server lock poisoned");
        pool.active
            .retain(|_, client| !client.0.stop.is_cancelled());
        pool.draining
            .retain(|(_, weak)| weak.upgrade().is_some_and(|conn| !conn.stop.is_cancelled()));
        let now = Instant::now();
        let mut drained = None;
        let key = match pool.active.entry(key) {
            Entry::Occupied(entry) => {
                let existing = entry.get();
                let mut registry = existing
                    .0
                    .registry
                    .lock()
                    .expect("app server lock poisoned");
                if existing.0.stop.is_cancelled() {
                    drop(registry);
                    entry.remove_entry().0
                } else if existing.should_retire_locked(&registry, now) {
                    registry.draining = true;
                    drop(registry);
                    let (key, old) = entry.remove_entry();
                    pool.draining.push((key.1, Arc::downgrade(&old.0)));
                    drained = Some(old);
                    key
                } else {
                    registry.last_active_at = now;
                    let lease = match mode {
                        AcquireMode::Shared => None,
                        AcquireMode::Session => {
                            registry.active_sessions += 1;
                            registry.total_sessions = registry.total_sessions.saturating_add(1);
                            Some(SessionLease {
                                client: existing.clone(),
                            })
                        }
                    };
                    return (existing.clone(), lease, None);
                }
            }
            Entry::Vacant(vacant) => vacant.into_key(),
        };
        let (client, rx) = Client::new(self.lifecycle);
        let lease = match mode {
            AcquireMode::Shared => None,
            AcquireMode::Session => {
                let mut registry = client.0.registry.lock().expect("app server lock poisoned");
                registry.active_sessions = 1;
                registry.total_sessions = 1;
                Some(SessionLease {
                    client: client.clone(),
                })
            }
        };
        runtime.spawn(
            client
                .clone()
                .run(key.0.clone(), key.1, self.quota.clone(), rx),
        );
        pool.active.insert(key, client.clone());
        (client, lease, drained)
    }

    async fn acquire(
        &self,
        config: Config,
        policy: Option<CodexPolicy>,
        mode: AcquireMode,
    ) -> Result<(Client, Option<SessionLease>), Error> {
        let runtime = super::runtime().map_err(|e| Error::Startup(e.to_string()))?;
        let (client, lease, drained) = self.acquire_client((config, policy), &runtime, mode);
        if let Some(old) = drained {
            old.0.lifecycle_notify.notify_one();
        }
        client.ready().await?;
        Ok((client, lease))
    }

    pub(super) async fn execute(
        &self,
        config: Config,
        purpose: impl Into<SessionPurpose>,
        request: CodexRequest,
        control: Option<TaskControl>,
        cancel: &Cancellation,
        emit: impl FnMut(Value) + Send,
    ) -> anyhow::Result<String> {
        let purpose = purpose.into();
        self.execute_with_watchdog(
            config,
            purpose.codex_policy(),
            request,
            TurnWatchdog::for_session(purpose),
            control,
            cancel,
            emit,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal execution entry point injects watchdog thresholds for tests"
    )]
    async fn execute_with_watchdog(
        &self,
        config: Config,
        policy: CodexPolicy,
        mut request: CodexRequest,
        watchdog: TurnWatchdog,
        control: Option<TaskControl>,
        cancel: &Cancellation,
        mut emit: impl FnMut(Value) + Send,
    ) -> anyhow::Result<String> {
        let task = control.is_some();
        let setup_error = |error| not_started(task, error);
        let (client, lease) = tokio::select! {
            _ = cancel.cancelled() => bail!("已停止"),
            result = self.connect_session(config, Some(policy)) => result.map_err(setup_error)?,
        };
        if policy.restricts_mcp() {
            let config = tokio::select! {
                _ = cancel.cancelled() => bail!("已停止"),
                result = client.request(
                    "config/read",
                    json!({"cwd":request.thread["cwd"]}),
                    IO_TIMEOUT,
                ) => result.map_err(setup_error)?,
            };
            request
                .disable_inherited_mcp(&config)
                .map_err(|e| not_started(task, e))?;
        }
        ensure!(!cancel.is_cancelled(), "已停止");
        let expected = request.thread["threadId"]
            .as_str()
            .map(uuid::Uuid::parse_str)
            .transpose()
            .context("原 Codex 会话标识无效")
            .map_err(|e| not_started(task, e))?;
        let persistent = request.thread["ephemeral"] != true;
        let method = request.method;
        let (mut pending, frame) = client
            .prepare(method, request.thread)
            .map_err(setup_error)?;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                pending.cancel_thread(method, expected, lease)?;
                bail!("已停止");
            }
            result = pending.call(method, frame, REPLY_TIMEOUT) => result.map_err(setup_error)?,
        };
        let thread =
            confirmed_thread(&result, method, expected).map_err(|e| not_started(task, e))?;
        let validation = (|| {
            if expected.is_some() {
                let cwd = Path::new(request.turn["cwd"].as_str().context("缺少任务工作目录")?);
                let paths = [result.get("cwd"), result["thread"].get("cwd")];
                ensure!(
                    paths.iter().any(Option::is_some),
                    "Codex 未确认任务工作目录"
                );
                for path in paths.into_iter().flatten() {
                    let path = Path::new(path.as_str().context("Codex 未确认任务工作目录")?);
                    ensure!(
                        path == cwd
                            || (path.is_absolute()
                                && path.canonicalize().context("Codex 会话工作目录无效")?
                                    == cwd.canonicalize()?),
                        "Codex 会话工作目录与任务工作区不一致"
                    );
                }
                ensure!(
                    !matches!(
                        result["thread"]["status"]["type"].as_str(),
                        Some("active" | "systemError")
                    ),
                    "Codex 任务会话正在使用或不可用"
                );
            }
            ensure!(
                result["thread"]["ephemeral"]
                    .as_bool()
                    .is_none_or(|value| value != persistent),
                "Codex 会话持久化模式不匹配"
            );
            policy.check_permissions(&result)
        })();
        let reply = async {
            validation.map_err(|e| not_started(task, e))?;
            ensure!(!cancel.is_cancelled(), "已停止");
            if persistent {
                emit(json!({"kind":"thread","thread":thread}));
            }
            client
                .run_turn(
                    thread,
                    request.turn,
                    IO_TIMEOUT,
                    watchdog,
                    control,
                    cancel,
                    &mut emit,
                )
                .await
        }
        .await;
        // Release the thread and its per-worktree environment, keeping the server alive.
        client.unsubscribe(thread).await;
        drop(lease);
        reply
    }

    #[allow(dead_code)]
    #[expect(
        clippy::too_many_arguments,
        reason = "native hot loop takes server config, workspace dir, initial request, session mode, optional board MCP endpoint, native control, cancellation, event sink, and continuation callback"
    )]
    pub(super) async fn execute_native_loop<F, Fut>(
        &self,
        config: Config,
        dir: &Path,
        initial: NativeTurnRequest,
        session: AgentSession<'_>,
        board_mcp: Option<&BoardMcpEndpoint>,
        control: NativeTurnControl,
        cancel: &Cancellation,
        emit: impl FnMut(Value) + Send,
        on_turn_done: F,
    ) -> anyhow::Result<()>
    where
        F: FnMut(NativeTurnOutcome) -> Fut + Send,
        Fut: Future<Output = anyhow::Result<NativeNextTurn>> + Send,
    {
        self.execute_native_loop_with_watchdog(
            config,
            dir,
            initial,
            session,
            board_mcp,
            TurnWatchdog::for_session(SessionPurpose::Standard(CodexPolicy::NativeDirect)),
            control,
            cancel,
            emit,
            on_turn_done,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal native hot loop entry point injects watchdog thresholds for tests"
    )]
    async fn execute_native_loop_with_watchdog<F, Fut>(
        &self,
        config: Config,
        dir: &Path,
        initial: NativeTurnRequest,
        session: AgentSession<'_>,
        board_mcp: Option<&BoardMcpEndpoint>,
        watchdog: TurnWatchdog,
        mut control: NativeTurnControl,
        cancel: &Cancellation,
        mut emit: impl FnMut(Value) + Send,
        mut on_turn_done: F,
    ) -> anyhow::Result<()>
    where
        F: FnMut(NativeTurnOutcome) -> Fut + Send,
        Fut: Future<Output = anyhow::Result<NativeNextTurn>> + Send,
    {
        ensure!(!cancel.is_cancelled(), "已停止");
        let policy = CodexPolicy::NativeDirect;
        let initial_role = RoleConfig::try_from(initial.config)?;
        ensure!(
            initial_role.cli == Cli::Codex,
            "Codex 原生循环仅支持 codex 代理引擎"
        );
        let initial_inv = Invocation {
            dir,
            system_prompt: initial.system_prompt.as_deref(),
            prompt: &initial.prompt,
            schema: None,
            images: &initial.images,
        };
        let request = policy.request(&initial_role, &initial_inv, session, None, board_mcp)?;
        let (client, lease) = tokio::select! {
            _ = cancel.cancelled() => bail!("已停止"),
            result = self.connect_session(config, Some(policy)) => result?,
        };
        ensure!(!cancel.is_cancelled(), "已停止");
        let expected = request.thread["threadId"]
            .as_str()
            .map(uuid::Uuid::parse_str)
            .transpose()
            .context("原 Codex 会话标识无效")?;
        let persistent = request.thread["ephemeral"] != true;
        let method = request.method;
        let (mut pending, frame) = client.prepare(method, request.thread)?;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                pending.cancel_thread(method, expected, lease)?;
                bail!("已停止");
            }
            result = pending.call(method, frame, REPLY_TIMEOUT) => result?,
        };
        let thread = confirmed_thread(&result, method, expected)?;
        let validation = (|| {
            if expected.is_some() {
                let cwd = Path::new(request.turn["cwd"].as_str().context("缺少任务工作目录")?);
                let paths = [result.get("cwd"), result["thread"].get("cwd")];
                ensure!(
                    paths.iter().any(Option::is_some),
                    "Codex 未确认任务工作目录"
                );
                for path in paths.into_iter().flatten() {
                    let path = Path::new(path.as_str().context("Codex 未确认任务工作目录")?);
                    ensure!(
                        path == cwd
                            || (path.is_absolute()
                                && path.canonicalize().context("Codex 会话工作目录无效")?
                                    == cwd.canonicalize()?),
                        "Codex 会话工作目录与任务工作区不一致"
                    );
                }
                ensure!(
                    !matches!(
                        result["thread"]["status"]["type"].as_str(),
                        Some("active" | "systemError")
                    ),
                    "Codex 任务会话正在使用或不可用"
                );
            }
            ensure!(
                result["thread"]["ephemeral"]
                    .as_bool()
                    .is_none_or(|value| value != persistent),
                "Codex 会话持久化模式不匹配"
            );
            policy.check_permissions(&result)
        })();
        let loop_result: anyhow::Result<()> = async {
            validation?;
            ensure!(!cancel.is_cancelled(), "已停止");
            if persistent {
                emit(json!({"kind":"thread","thread":thread}));
            }
            let mut turn_params = request.turn;
            loop {
                ensure!(!cancel.is_cancelled(), "已停止");
                let outcome = client
                    .run_native_turn(
                        thread,
                        turn_params,
                        IO_TIMEOUT,
                        watchdog,
                        &mut control,
                        cancel,
                        &mut emit,
                    )
                    .await?;
                control.clear_pending();
                let confirmed = !matches!(
                    outcome,
                    NativeTurnOutcome::Interrupted {
                        confirmed: false,
                        ..
                    }
                );
                match on_turn_done(outcome).await? {
                    NativeNextTurn::Stop => break,
                    NativeNextTurn::Continue(next_req) => {
                        ensure!(confirmed, "未能确认 Codex 轮次已停止，无法原位热接续");
                        ensure!(!cancel.is_cancelled(), "已停止");
                        let next_role = RoleConfig::try_from(next_req.config)?;
                        ensure!(next_role.cli == Cli::Codex, "已有会话不能切换代理引擎");
                        let next_inv = Invocation {
                            dir,
                            system_prompt: next_req.system_prompt.as_deref(),
                            prompt: &next_req.prompt,
                            schema: None,
                            images: &next_req.images,
                        };
                        let next_request = policy.request(
                            &next_role,
                            &next_inv,
                            AgentSession::Resume {
                                thread,
                                session_model: None,
                                model_override: false,
                                effort_override: false,
                            },
                            None,
                            None,
                        )?;
                        turn_params = next_request.turn;
                    }
                }
            }
            Ok(())
        }
        .await;
        // Release the thread and its per-worktree environment, keeping the server alive.
        client.unsubscribe(thread).await;
        drop(lease);
        loop_result
    }

    pub(crate) fn close_policy_clients(&self) {
        let stale: Vec<Client> = {
            let mut pool = self.clients.lock().expect("app server lock poisoned");
            let keys: Vec<_> = pool
                .active
                .keys()
                .filter(|(_, policy)| policy.is_some())
                .cloned()
                .collect();
            let mut stale: Vec<Client> = keys
                .into_iter()
                .filter_map(|key| pool.active.remove(&key))
                .collect();
            let mut kept_draining = Vec::with_capacity(pool.draining.len());
            for (policy, weak) in pool.draining.drain(..) {
                if policy.is_some() {
                    if let Some(conn) = weak.upgrade() {
                        stale.push(Client(conn));
                    }
                } else if weak.upgrade().is_some_and(|conn| !conn.stop.is_cancelled()) {
                    kept_draining.push((policy, weak));
                }
            }
            pool.draining = kept_draining;
            stale
        };
        for client in stale {
            client.close(Error::Disconnected("Codex 账号已变更".into()));
        }
    }

    pub fn close_all(&self) {
        let clients = {
            let mut pool = self.clients.lock().expect("app server lock poisoned");
            let mut all: Vec<Client> = pool.active.drain().map(|(_, client)| client).collect();
            all.extend(
                pool.draining
                    .drain(..)
                    .filter_map(|(_, weak)| weak.upgrade().map(Client)),
            );
            all
        };
        for client in clients {
            client.close(Error::Disconnected("工作台已关闭".into()));
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.close_all();
    }
}

fn confirmed_thread<'a>(
    result: &'a Value,
    method: &str,
    expected: Option<uuid::Uuid>,
) -> anyhow::Result<&'a str> {
    let thread = result["thread"]["id"].as_str().unwrap_or_default();
    let id = uuid::Uuid::parse_str(thread).context("Codex 未返回有效的会话标识")?;
    if let Some(expected) = expected {
        if method == "thread/resume" {
            ensure!(id == expected, "Codex 未确认原任务会话");
        } else {
            ensure!(
                id != expected
                    && result["thread"]["forkedFromId"]
                        .as_str()
                        .and_then(|parent| uuid::Uuid::parse_str(parent).ok())
                        == Some(expected),
                "Codex 未从预期会话派生新的任务会话"
            );
        }
    }
    Ok(thread)
}

struct InFlight {
    client: Client,
    id: u64,
    response: oneshot::Receiver<Result<Value, Error>>,
}

impl InFlight {
    fn remove(&self) -> Option<Pending> {
        let (removed, notify) = {
            let mut registry = self
                .client
                .0
                .registry
                .lock()
                .expect("app server lock poisoned");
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

    async fn call(&mut self, method: &str, frame: Frame, limit: Duration) -> Result<Value, Error> {
        // A dropped response sender bypasses Pending::fail and its write-state check.
        let lost_reply = |cause: Error| {
            if method == "turn/start" {
                Error::OutcomeUnknown {
                    method: method.into(),
                    cause: Box::new(cause),
                }
            } else {
                cause
            }
        };
        let call = async {
            self.client.send(frame).await?;
            (&mut self.response)
                .await
                .map_err(|_| lost_reply(Error::Disconnected("响应通道已关闭".into())))?
        };
        match timeout(limit, call).await {
            Ok(result) => result,
            Err(_) => {
                if let Some(pending) = self.remove() {
                    pending.fail(Error::Timeout);
                }
                (&mut self.response)
                    .await
                    .unwrap_or_else(|_| Err(lost_reply(Error::Timeout)))
            }
        }
    }

    fn cancel_thread(
        mut self,
        method: &'static str,
        expected: Option<uuid::Uuid>,
        lease: SessionLease,
    ) -> anyhow::Result<()> {
        let cancelled_before_write = {
            let mut registry = self
                .client
                .0
                .registry
                .lock()
                .expect("app server lock poisoned");
            if let Entry::Occupied(entry) = registry.pending.entry(self.id)
                && !entry.get().writing
            {
                entry.remove();
                registry.last_active_at = Instant::now();
                Some(registry.is_idle())
            } else {
                None
            }
        };
        if let Some(notify) = cancelled_before_write {
            if notify {
                self.client.0.lifecycle_notify.notify_one();
            }
            return Ok(());
        }
        // Writing has begun or the reply already raced cancellation.
        super::runtime()?.spawn(async move {
            let _lease = lease;
            if let Ok(Ok(Ok(result))) = timeout(REPLY_TIMEOUT, &mut self.response).await
                && let Ok(thread) = confirmed_thread(&result, method, expected)
            {
                self.client.unsubscribe(thread).await;
            }
        });
        Ok(())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.remove();
    }
}

impl Client {
    pub(crate) fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    fn new(lifecycle: LifecyclePolicy) -> (Self, mpsc::Receiver<Frame>) {
        let (tx, rx) = mpsc::channel(128);
        let now = Instant::now();
        let client = Self(Arc::new(Connection {
            status: watch::channel(Status::Starting).0,
            instance: OnceLock::new(),
            registry: Mutex::new(Registry::new(now)),
            tx,
            stop: Cancellation::default(),
            lifecycle,
            lifecycle_notify: Notify::new(),
            created_at: now,
        }));
        (client, rx)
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

    fn should_retire_locked(&self, registry: &Registry, now: Instant) -> bool {
        self.0.lifecycle.should_rotate(
            self.0.created_at,
            now,
            registry.total_sessions,
            registry.draining,
        )
    }

    fn is_idle(&self, registry: &mut Registry) -> bool {
        let before = registry.subscribers.len();
        registry.subscribers.retain(|(_, tx)| !tx.wake.is_closed());
        if registry.subscribers.len() != before {
            registry.last_active_at = Instant::now();
        }
        !matches!(*self.0.status.borrow(), Status::Starting) && registry.is_idle()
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
        self.0.lifecycle_notify.notify_one();
    }

    fn close(&self, error: Error) {
        let mut registry = self.0.registry.lock().expect("app server lock poisoned");
        self.close_locked(&mut registry, error);
    }

    fn next_lifecycle_step(&self) -> LifecycleAction {
        let mut registry = self.0.registry.lock().expect("app server lock poisoned");
        if self.0.stop.is_cancelled() {
            return LifecycleAction::Retired;
        }
        if !self.is_idle(&mut registry) {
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
                    Error::Disconnected("Codex App Server 已达到生命周期上限并回收".into()),
                );
                LifecycleAction::Retired
            }
            IdleLifecycleDecision::RetireIdle => {
                self.close_locked(
                    &mut registry,
                    Error::Disconnected("Codex App Server 已空闲回收".into()),
                );
                LifecycleAction::Retired
            }
            IdleLifecycleDecision::WaitUntil(deadline) => LifecycleAction::WaitUntil(deadline),
            IdleLifecycleDecision::WaitNotify => LifecycleAction::WaitNotify,
        }
    }

    async fn watch_lifecycle(&self) {
        watch_lifecycle(&self.0.lifecycle_notify, || self.next_lifecycle_step()).await;
    }

    pub fn subscribe(&self, route: Route) -> Subscription {
        let (wake, ready) = mpsc::channel(1);
        let queue = Arc::default();
        let mut registry = self.0.registry.lock().expect("app server lock poisoned");
        if !self.0.stop.is_cancelled() {
            registry.subscribers.retain(|(_, tx)| !tx.wake.is_closed());
            registry.subscribers.push((
                route,
                Subscriber {
                    queue: Arc::clone(&queue),
                    wake,
                },
            ));
            registry.last_active_at = Instant::now();
        }
        Subscription {
            conn: Arc::downgrade(&self.0),
            queue,
            ready,
        }
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, Error> {
        let (mut pending, frame) = self.prepare(method, params)?;
        pending.call(method, frame, limit).await
    }

    fn prepare(&self, method: &str, params: Value) -> Result<(InFlight, Frame), Error> {
        let (reply, response) = oneshot::channel();
        let id = {
            let mut registry = self.0.registry.lock().expect("app server lock poisoned");
            if self.0.stop.is_cancelled() {
                return Err(Error::Disconnected("连接已关闭".into()));
            }
            if matches!(method, "initialize" | "initialized")
                && matches!(*self.0.status.borrow(), Status::Ready)
            {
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
        let mut value = json!({"id": id, "method": method});
        value["params"] = params;
        Ok((guard, Frame::Request(id, value)))
    }

    async fn unsubscribe(&self, thread: &str) {
        let _ = self
            .request(
                "thread/unsubscribe",
                json!({"threadId":thread}),
                Duration::from_secs(2),
            )
            .await;
    }

    async fn read_terminal(&self, thread: &str, id: &str) -> Option<&'static str> {
        let reply = self
            .request(
                "thread/read",
                json!({"threadId":thread,"includeTurns":true}),
                IO_TIMEOUT,
            )
            .await
            .ok()?;
        read_terminal_status(&reply, thread, id)
    }

    async fn run_turn(
        &self,
        thread: &str,
        mut params: Value,
        start_timeout: Duration,
        watchdog: TurnWatchdog,
        mut control: Option<TaskControl>,
        cancel: &Cancellation,
        emit: &mut (impl FnMut(Value) + Send),
    ) -> anyhow::Result<String> {
        params["threadId"] = json!(thread);
        let task = control.is_some();
        let setup_error = |error| not_started(task, error);
        let cwd = params["cwd"]
            .as_str()
            .context("缺少任务工作目录")
            .map_err(setup_error)?;
        let cwd = PathBuf::from(cwd);
        let validator = match params.get("outputSchema").cloned() {
            Some(schema) => Some(tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("已停止"),
                result = resolve_validator(schema) => result.map_err(setup_error)?,
            }),
            None => None,
        };
        ensure!(!cancel.is_cancelled(), "已停止");
        // Notifications may arrive before the turn/start response.
        let mut events = self.subscribe(Route::Thread(thread.to_owned()));
        // Once submitted, obtain the server ID even if cancellation races the response.
        let (id, failure) = match self.request("turn/start", params, start_timeout).await {
            Ok(started) => {
                let turn = &started["turn"];
                let notified = events.started_turn(thread)?;
                let id = turn["id"]
                    .as_str()
                    .or(notified.as_deref())
                    .filter(|id| !id.trim().is_empty())
                    .context("Codex 未确认轮次")?;
                ensure!(
                    consistent_ids(&started, thread, id)
                        && notified.as_deref().is_none_or(|other| other == id),
                    "Codex 轮次标识不匹配"
                );
                let failure = (turn["status"] != "inProgress" || !turn["error"].is_null())
                    .then(|| turn_failure(&turn["error"]));
                (id.to_owned(), failure)
            }
            Err(error) => {
                if let Some(id) = events.started_turn(thread)? {
                    if !matches!(error, Error::OutcomeUnknown { .. }) {
                        return Err(error.into());
                    }
                    (id, None)
                } else {
                    // Pending::fail wraps transport failures after writing in OutcomeUnknown.
                    let not_submitted = match &error {
                        Error::Rpc(rpc) => matches!(rpc.code, -32602..=-32600 | -32001),
                        Error::Disconnected(_) | Error::Timeout | Error::Protocol(_) => true,
                        _ => false,
                    };
                    return Err(not_started(task && not_submitted, error));
                }
            }
        };
        let id = id.as_str();
        if let Some(control) = &mut control {
            control.set_stop_target(StopTarget {
                thread: thread.to_owned(),
                turn_id: Some(id.to_owned()),
                instance: self.0.instance.get().cloned(),
            });
        }
        if let Some(error) = failure {
            return Err(error);
        }
        let mut turn = CodexTurn::new(thread, id, validator);
        turn.received(emit);
        let turn_start = Instant::now();
        let total_deadline = watchdog
            .timeouts
            .total
            .and_then(|limit| turn_start.checked_add(limit).map(|at| (at, limit)));
        let total_sleep = async {
            match total_deadline {
                Some((deadline, limit)) => {
                    tokio::time::sleep_until(deadline).await;
                    limit
                }
                None => std::future::pending().await,
            }
        };
        tokio::pin!(total_sleep);
        let silence_sleep = tokio::time::sleep_until(
            watchdog
                .timeouts
                .silence
                .and_then(|limit| turn_start.checked_add(limit))
                .unwrap_or(turn_start),
        );
        tokio::pin!(silence_sleep);
        let mut silence_armed = watchdog
            .timeouts
            .silence
            .and_then(|limit| turn_start.checked_add(limit))
            .is_some();

        let mut stop_reason = loop {
            let event = tokio::select! {
                biased;
                _ = cancel.cancelled() => break TurnStopReason::Cancelled,
                limit = &mut total_sleep => break TurnStopReason::TimedOut(TimeoutKind::Total(limit)),
                _ = &mut silence_sleep, if silence_armed => {
                    let limit = watchdog.timeouts.silence.expect("silence timeout enabled");
                    break TurnStopReason::TimedOut(TimeoutKind::Silence(limit));
                }
                Some((instruction, control)) = async {
                    let control = control.as_mut()?;
                    Some((control.recv().await?, control))
                } => {
                    let append = match instruction {
                        TaskInstruction::Append { prompt, images } => Some((prompt, images, false)),
                        TaskInstruction::AppendBoard { prompt } => Some((prompt, Vec::new(), true)),
                        TaskInstruction::Interrupt => None,
                    };
                    if let Some((prompt, images, board)) = append {
                        let params = json!({
                            "threadId":thread, "expectedTurnId":id,
                            "input":CodexRequest::input(&cwd, &prompt, &images),
                        });
                        let result = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => break TurnStopReason::Cancelled,
                            limit = &mut total_sleep => {
                                break TurnStopReason::TimedOut(TimeoutKind::Total(limit));
                            }
                            result = self.request("turn/steer", params, STEER_TIMEOUT) => result,
                        };
                        if let Ok(reply) = result
                            && reply["turnId"] == id
                            && consistent_ids(&reply, thread, id)
                        {
                            control.report(TaskControlEvent::Appended);
                            if let Some(limit) = watchdog.timeouts.silence
                                && let Some(deadline) = Instant::now().checked_add(limit)
                            {
                                silence_sleep.as_mut().reset(deadline);
                                silence_armed = true;
                            }
                            continue;
                        }
                        if board {
                            control.report(TaskControlEvent::Deferred);
                            continue;
                        }
                    }
                    control.report(TaskControlEvent::WaitingForStop);
                    break TurnStopReason::Intervened(control);
                }
                event = events.recv() => match event {
                    Some(event) => event,
                    None => {
                        turn.finish("unknown", emit);
                        let _ = timeout(watchdog.stop_confirm, self.wait_for_exit()).await;
                        bail!("Codex 事件流已断开，轮次未完成");
                    }
                },
            };
            match event {
                Event::Request { message, reply, .. } => {
                    if consistent_ids(&message.params, thread, id)
                        && message.thread_id() == Some(thread)
                        && let Some(limit) = watchdog.timeouts.silence
                        && let Some(deadline) = Instant::now().checked_add(limit)
                    {
                        silence_sleep.as_mut().reset(deadline);
                        silence_armed = true;
                    }
                    let result = match message.method.as_str() {
                        "item/commandExecution/requestApproval"
                        | "item/fileChange/requestApproval" => json!({"decision":"decline"}),
                        "item/permissions/requestApproval" => {
                            json!({"permissions":{},"scope":"turn"})
                        }
                        _ => continue,
                    };
                    let _ = reply.send(Ok(result));
                }
                Event::Notification(message) => {
                    if is_turn_activity(&message.params, thread, id)
                        && let Some(limit) = watchdog.timeouts.silence
                        && let Some(deadline) = Instant::now().checked_add(limit)
                    {
                        silence_sleep.as_mut().reset(deadline);
                        silence_armed = true;
                    }
                    if let Some(reply) = turn.notify(&message.method, &message.params, emit) {
                        return reply;
                    }
                }
            }
        };
        let status = {
            let interrupt = self.interrupt(thread, id, &mut events, &mut turn, emit);
            tokio::pin!(interrupt);
            let first = timeout(watchdog.stop_confirm, &mut interrupt).await;
            if !matches!(first, Ok(Some(_)))
                && let TurnStopReason::Intervened(control) = &mut stop_reason
            {
                control.report(TaskControlEvent::StopUnconfirmed);
            }
            match first {
                Ok(status) => status,
                Err(_) => {
                    // Keep the original RPC and event stream alive during the recheck.
                    let poll = async {
                        loop {
                            if let Some(status) = self.read_terminal(thread, id).await {
                                return Some(status);
                            }
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    };
                    tokio::select! {
                        status = &mut interrupt => status,
                        status = poll => status,
                        _ = tokio::time::sleep(watchdog.stop_confirm) => None,
                    }
                }
            }
        };
        if status.is_none() {
            // The lifecycle watcher only retires this server after all other users leave.
            self.0
                .registry
                .lock()
                .expect("app server lock poisoned")
                .draining = true;
            self.0.lifecycle_notify.notify_one();
        }
        turn.finish(status.unwrap_or("unknown"), emit);
        match stop_reason {
            TurnStopReason::Cancelled => {
                ensure!(status.is_some(), "未能确认 Codex 轮次已停止");
                bail!("已停止");
            }
            TurnStopReason::Intervened(control) => {
                ensure!(status.is_some(), "未能确认 Codex 轮次已停止");
                control.report(TaskControlEvent::StopConfirmed);
                bail!("已停止");
            }
            TurnStopReason::TimedOut(kind) => {
                let detail = kind.describe("Codex 轮次");
                if status.is_some() {
                    bail!("{detail}，已中断当前轮次");
                }
                bail!("{detail}，且未能确认 Codex 轮次已停止");
            }
        }
    }

    async fn wait_for_exit(&self) -> Option<&'static str> {
        let instance = self.0.instance.get()?;
        while !super::instance_stopped(instance) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Some("interrupted")
    }

    async fn interrupt(
        &self,
        thread: &str,
        id: &str,
        events: &mut Subscription,
        turn: &mut CodexTurn<'_>,
        emit: &mut impl FnMut(Value),
    ) -> Option<&'static str> {
        let interrupt = self.request(
            "turn/interrupt",
            json!({"threadId":thread,"turnId":id}),
            IO_TIMEOUT,
        );
        tokio::pin!(interrupt);
        let mut awaiting_reply = true;
        loop {
            // An interrupt acknowledgement is not a terminal event.
            let event = tokio::select! {
                biased;
                _ = &mut interrupt, if awaiting_reply => {
                    awaiting_reply = false;
                    continue;
                }
                event = events.recv() => match event {
                    Some(event) => event,
                    None => return self.wait_for_exit().await,
                },
            };
            let Event::Notification(message) = event else {
                continue;
            };
            if message.params["threadId"] != thread || !consistent_ids(&message.params, thread, id)
            {
                continue;
            }
            if message.turn_id() != Some(id) {
                continue;
            }
            match message.method.as_str() {
                "thread/tokenUsage/updated" | "item/commandExecution/outputDelta" => {
                    turn.notify(&message.method, &message.params, emit);
                }
                "item/completed" if message.params["item"]["type"] == "commandExecution" => {
                    turn.notify(&message.method, &message.params, emit);
                }
                "turn/completed" => {
                    if let Some(status) = terminal_status(&message.params["turn"], thread, id) {
                        return Some(status);
                    }
                }
                _ => {}
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors run_turn with native turn control instead of worker TaskControl"
    )]
    async fn run_native_turn(
        &self,
        thread: &str,
        mut params: Value,
        start_timeout: Duration,
        watchdog: TurnWatchdog,
        control: &mut NativeTurnControl,
        cancel: &Cancellation,
        emit: &mut (impl FnMut(Value) + Send),
    ) -> anyhow::Result<NativeTurnOutcome> {
        ensure!(!cancel.is_cancelled(), "已停止");
        if control.take_pending().is_some() {
            return Ok(NativeTurnOutcome::Interrupted {
                partial_reply: String::new(),
                confirmed: true,
            });
        }
        params["threadId"] = json!(thread);
        let _cwd = params["cwd"].as_str().context("缺少任务工作目录")?;
        // Notifications may arrive before the turn/start response.
        let mut events = self.subscribe(Route::Thread(thread.to_owned()));
        // Once submitted, obtain the server ID even if cancellation or interrupt races the response.
        let (id, failure) = match self.request("turn/start", params, start_timeout).await {
            Ok(started) => {
                let turn = &started["turn"];
                let notified = events.started_turn(thread)?;
                let id = turn["id"]
                    .as_str()
                    .or(notified.as_deref())
                    .filter(|id| !id.trim().is_empty())
                    .context("Codex 未确认轮次")?;
                ensure!(
                    consistent_ids(&started, thread, id)
                        && notified.as_deref().is_none_or(|other| other == id),
                    "Codex 轮次标识不匹配"
                );
                let failure = (turn["status"] != "inProgress" || !turn["error"].is_null())
                    .then(|| turn_failure(&turn["error"]));
                (id.to_owned(), failure)
            }
            Err(error) => {
                if let Some(id) = events.started_turn(thread)? {
                    if !matches!(error, Error::OutcomeUnknown { .. }) {
                        return Err(error.into());
                    }
                    (id, None)
                } else {
                    return Err(error.into());
                }
            }
        };
        let id = id.as_str();
        if let Some(error) = failure {
            return Err(error);
        }
        let mut turn = CodexTurn::new(thread, id, None);
        let mut partial = NativeCodexPartial::default();
        turn.received(emit);
        let turn_start = Instant::now();
        let total_deadline = watchdog
            .timeouts
            .total
            .and_then(|limit| turn_start.checked_add(limit).map(|at| (at, limit)));
        let total_sleep = async {
            match total_deadline {
                Some((deadline, limit)) => {
                    tokio::time::sleep_until(deadline).await;
                    limit
                }
                None => std::future::pending().await,
            }
        };
        tokio::pin!(total_sleep);
        let silence_sleep = tokio::time::sleep_until(
            watchdog
                .timeouts
                .silence
                .and_then(|limit| turn_start.checked_add(limit))
                .unwrap_or(turn_start),
        );
        tokio::pin!(silence_sleep);
        let mut silence_armed = watchdog
            .timeouts
            .silence
            .and_then(|limit| turn_start.checked_add(limit))
            .is_some();
        let mut control_open = true;

        enum NativeStopReason {
            Cancelled,
            Interrupted,
            TimedOut(TimeoutKind),
        }

        let stop_reason = loop {
            let event = tokio::select! {
                biased;
                _ = cancel.cancelled() => break NativeStopReason::Cancelled,
                limit = &mut total_sleep => break NativeStopReason::TimedOut(TimeoutKind::Total(limit)),
                _ = &mut silence_sleep, if silence_armed => {
                    let limit = watchdog.timeouts.silence.expect("silence timeout enabled");
                    break NativeStopReason::TimedOut(TimeoutKind::Silence(limit));
                }
                cmd = control.recv(), if control_open => match cmd {
                    Some(NativeTurnCommand::Interrupt) => break NativeStopReason::Interrupted,
                    None => {
                        control_open = false;
                        continue;
                    }
                },
                event = events.recv() => match event {
                    Some(event) => event,
                    None => {
                        partial.cancel_open_tools(id, emit);
                        partial.cancel_open_commands(id, emit);
                        turn.finish("unknown", emit);
                        let _ = timeout(watchdog.stop_confirm, self.wait_for_exit()).await;
                        bail!("Codex 事件流已断开，轮次未完成");
                    }
                },
            };
            match event {
                Event::Request { message, reply, .. } => {
                    if consistent_ids(&message.params, thread, id)
                        && message.thread_id() == Some(thread)
                        && let Some(limit) = watchdog.timeouts.silence
                        && let Some(deadline) = Instant::now().checked_add(limit)
                    {
                        silence_sleep.as_mut().reset(deadline);
                        silence_armed = true;
                    }
                    if let Some(result) = decline_approval_request(&message.method) {
                        let _ = reply.send(Ok(result));
                    }
                }
                Event::Notification(message) => {
                    if is_turn_activity(&message.params, thread, id) {
                        if let Some(limit) = watchdog.timeouts.silence
                            && let Some(deadline) = Instant::now().checked_add(limit)
                        {
                            silence_sleep.as_mut().reset(deadline);
                            silence_armed = true;
                        }
                        partial.observe(&message.method, &message.params);
                    }
                    if let Some(reply) = turn.notify(&message.method, &message.params, emit) {
                        return reply.map(|reply| NativeTurnOutcome::Completed {
                            reply,
                            message_id: None,
                        });
                    }
                }
            }
        };

        match stop_reason {
            NativeStopReason::Interrupted => {
                enum NativeInterruptWait {
                    Confirmed(&'static str),
                    Unconfirmed,
                    Cancelled,
                }
                let wait = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => NativeInterruptWait::Cancelled,
                    res = timeout(
                        watchdog.stop_confirm,
                        self.native_interrupt(thread, id, &mut events, &mut turn, &mut partial, emit),
                    ) => match res {
                        Ok(Some(status)) => NativeInterruptWait::Confirmed(status),
                        Ok(None) | Err(_) => NativeInterruptWait::Unconfirmed,
                    },
                };
                match wait {
                    NativeInterruptWait::Cancelled => {
                        partial.cancel_open_tools(id, emit);
                        partial.cancel_open_commands(id, emit);
                        turn.finish("unknown", emit);
                        bail!("已停止");
                    }
                    NativeInterruptWait::Confirmed(status) => {
                        partial.cancel_open_tools(id, emit);
                        if status != "interrupted" {
                            partial.cancel_open_commands(id, emit);
                        }
                        turn.finish(status, emit);
                        Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: partial.partial_reply(),
                            confirmed: true,
                        })
                    }
                    NativeInterruptWait::Unconfirmed => {
                        self.0
                            .registry
                            .lock()
                            .expect("app server lock poisoned")
                            .draining = true;
                        self.0.lifecycle_notify.notify_one();
                        partial.cancel_open_tools(id, emit);
                        partial.cancel_open_commands(id, emit);
                        turn.finish("unknown", emit);
                        Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: partial.partial_reply(),
                            confirmed: false,
                        })
                    }
                }
            }
            NativeStopReason::Cancelled | NativeStopReason::TimedOut(_) => {
                let status = timeout(
                    watchdog.stop_confirm,
                    self.interrupt(thread, id, &mut events, &mut turn, emit),
                )
                .await
                .ok()
                .flatten();
                if status.is_none() {
                    self.0
                        .registry
                        .lock()
                        .expect("app server lock poisoned")
                        .draining = true;
                    self.0.lifecycle_notify.notify_one();
                }
                partial.cancel_open_tools(id, emit);
                if status != Some("interrupted") {
                    partial.cancel_open_commands(id, emit);
                }
                turn.finish(status.unwrap_or("unknown"), emit);
                match stop_reason {
                    NativeStopReason::Cancelled => {
                        ensure!(status.is_some(), "未能确认 Codex 轮次已停止");
                        bail!("已停止");
                    }
                    NativeStopReason::TimedOut(kind) => {
                        let detail = kind.describe("Codex 轮次");
                        if status.is_some() {
                            bail!("{detail}，已中断当前轮次");
                        }
                        bail!("{detail}，且未能确认 Codex 轮次已停止");
                    }
                    NativeStopReason::Interrupted => unreachable!(),
                }
            }
        }
    }

    async fn native_interrupt(
        &self,
        thread: &str,
        id: &str,
        events: &mut Subscription,
        turn: &mut CodexTurn<'_>,
        partial: &mut NativeCodexPartial,
        emit: &mut impl FnMut(Value),
    ) -> Option<&'static str> {
        let interrupt = self.request(
            "turn/interrupt",
            json!({"threadId":thread,"turnId":id}),
            IO_TIMEOUT,
        );
        tokio::pin!(interrupt);
        let mut awaiting_reply = true;
        loop {
            // An interrupt acknowledgement is not a terminal event.
            let event = tokio::select! {
                biased;
                _ = &mut interrupt, if awaiting_reply => {
                    awaiting_reply = false;
                    continue;
                }
                event = events.recv() => match event {
                    Some(event) => event,
                    // A disconnected connection cannot be reused in-place.
                    None => return None,
                },
            };
            match event {
                Event::Request { message, reply, .. } => {
                    if let Some(result) = decline_approval_request(&message.method) {
                        let _ = reply.send(Ok(result));
                    }
                }
                Event::Notification(message) => {
                    if message.params["threadId"] != thread
                        || !consistent_ids(&message.params, thread, id)
                    {
                        continue;
                    }
                    if message.turn_id() != Some(id) {
                        continue;
                    }
                    match message.method.as_str() {
                        "thread/tokenUsage/updated" => {
                            turn.notify(&message.method, &message.params, emit);
                        }
                        "item/commandExecution/outputDelta"
                        | "item/agentMessage/delta"
                        | "item/started"
                        | "item/completed" => {
                            partial.observe(&message.method, &message.params);
                            turn.notify(&message.method, &message.params, emit);
                        }
                        "turn/completed" => {
                            if let Some(status) =
                                terminal_status(&message.params["turn"], thread, id)
                            {
                                partial.observe_turn_completed(
                                    thread,
                                    id,
                                    &message.params["turn"],
                                    turn,
                                    emit,
                                );
                                return Some(status);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    async fn send(&self, frame: Frame) -> Result<(), Error> {
        self.0
            .tx
            .send(frame)
            .await
            .map_err(|_| Error::Disconnected("写入通道已关闭".into()))
    }

    async fn initialize(&self) -> Result<(), Error> {
        let params = json!({"clientInfo": {"name": "agent-workbench", "version": env!("CARGO_PKG_VERSION")}});
        let result = self.request("initialize", params, IO_TIMEOUT).await?;
        if !result.is_object() {
            return Err(Error::Protocol("initialize 返回值无效".into()));
        }
        self.send(Frame::Initialized).await
    }

    async fn run(
        self,
        config: Config,
        policy: Option<CodexPolicy>,
        quota: Arc<crate::quota::QuotaCache>,
        rx: mpsc::Receiver<Frame>,
    ) {
        let cmd = config.command(policy);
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
        if let Some(instance) = child.instance() {
            let _ = self.0.instance.set(instance);
        }
        let stdin = pipes.stdin.expect("app server input is piped");
        let mut sink = tokio::io::sink();
        // Keep reading buffered responses after the root process exits.
        let drive = async {
            tokio::try_join!(
                self.initialize(),
                self.write(stdin, rx),
                self.read(pipes.stdout, |message| quota
                    .notification(&config, &self, message)),
                async {
                    tokio::io::copy(&mut pipes.stderr, &mut sink)
                        .await
                        .map_err(disconnected)
                },
                async { child.wait().await.map_err(disconnected) },
            )
        };
        tokio::select! {
            _ = self.0.stop.cancelled() => {}
            _ = self.watch_lifecycle() => {}
            Err(error) = drive => self.close(error),
        }
        let _ = child.terminate().await;
    }

    async fn write(
        &self,
        mut stdin: ChildStdin,
        mut rx: mpsc::Receiver<Frame>,
    ) -> Result<(), Error> {
        while let Some(frame) = rx.recv().await {
            let initialized = matches!(frame, Frame::Initialized);
            let value = match frame {
                Frame::Initialized => json!({"method":"initialized"}),
                Frame::Reply(value) => value,
                Frame::Request(id, value) => {
                    let mut registry = self.0.registry.lock().expect("app server lock poisoned");
                    let Some(pending) = registry.pending.get_mut(&id) else {
                        continue;
                    };
                    // Once writing starts, cancellation cannot safely retract a partial frame.
                    pending.writing = true;
                    value
                }
            };
            timeout(IO_TIMEOUT, write_frame(&mut stdin, value))
                .await
                .map_err(|_| Error::Timeout)?
                .map_err(disconnected)?;
            if initialized {
                let became_ready = {
                    let mut registry = self.0.registry.lock().expect("app server lock poisoned");
                    let changed = self.0.status.send_if_modified(|status| {
                        if !matches!(status, Status::Starting) {
                            return false;
                        }
                        *status = Status::Ready;
                        true
                    });
                    if changed {
                        registry.last_active_at = Instant::now();
                    }
                    changed
                };
                if became_ready {
                    self.0.lifecycle_notify.notify_one();
                }
            }
        }
        Ok(())
    }

    async fn read(&self, stdout: ChildStdout, on_account: impl Fn(&Message)) -> Result<(), Error> {
        let mut reader = BufReader::new(stdout);
        let mut frame = Vec::new();
        let mut replies = tokio::task::JoinSet::new();
        loop {
            let mut value = read_jsonrpc_frame(&mut reader, &mut frame, false)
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
            let method = value["method"]
                .as_str()
                .ok_or_else(|| Error::Protocol("method 无效".into()))?;
            let message = Message {
                method: method.into(),
                params: value["params"].take(),
            };
            if let Some(id) = value.get("id") {
                if !id.is_string() && !id.is_i64() && !id.is_u64() {
                    return Err(Error::Protocol("反向请求 id 无效".into()));
                }
                while replies.try_join_next().is_some() {}
                if replies.len() >= MAX_REVERSE_REQUESTS {
                    return Err(Error::Protocol("并发反向请求过多".into()));
                }
                let response = self.route_request(id.clone(), message);
                let client = self.clone();
                let id = id.clone();
                replies.spawn(async move {
                    let value = match timeout(REPLY_TIMEOUT, response).await {
                        Ok(Ok(Ok(result))) => json!({"id":id,"result":result}),
                        Ok(Ok(Err(error))) => json!({"id":id,"error":error}),
                        Ok(Err(_)) => {
                            json!({"id":id,"error":{"code":-32601,"message":"Unsupported request"}})
                        }
                        Err(_) => {
                            json!({"id":id,"error":{"code":-32000,"message":"Request timed out"}})
                        }
                    };
                    let _ = client.send(Frame::Reply(value)).await;
                });
            } else {
                if message.method.starts_with("account/") && !self.0.stop.is_cancelled() {
                    on_account(&message);
                }
                let message = Arc::new(message);
                let notify = {
                    let mut registry = self.0.registry.lock().expect("app server lock poisoned");
                    let before = registry.subscribers.len();
                    registry.subscribers.retain(|(route, tx)| {
                        if tx.wake.is_closed() {
                            return false;
                        }
                        if message.matches(route) {
                            tx.send(Event::Notification(message.clone()));
                        }
                        true
                    });
                    if registry.subscribers.len() != before {
                        registry.last_active_at = Instant::now();
                        registry.is_idle()
                    } else {
                        false
                    }
                };
                if notify {
                    self.0.lifecycle_notify.notify_one();
                }
            }
        }
    }

    fn route_request(
        &self,
        id: Value,
        message: Message,
    ) -> oneshot::Receiver<Result<Value, RpcError>> {
        let (reply, response) = oneshot::channel();
        let registry = self.0.registry.lock().expect("app server lock poisoned");
        // Only the most specific live listener may answer a server request.
        let target = registry
            .subscribers
            .iter()
            .filter(|(route, tx)| {
                !matches!(route, Route::Notifications(_))
                    && !tx.wake.is_closed()
                    && message.matches(route)
            })
            .max_by_key(|(route, _)| match route {
                Route::All | Route::Notifications(_) => 0,
                Route::Thread(_) => 1,
                Route::Turn { .. } => 2,
            });
        if let Some((_, tx)) = target {
            tx.send(Event::Request { id, message, reply });
        }
        response
    }

    fn respond(&self, value: Value) -> Result<(), Error> {
        let (id, result) = parse_jsonrpc_response(value).map_err(Error::Protocol)?;
        let result = result.map_err(Error::Rpc);
        let (reply, notify) = {
            let mut registry = self.0.registry.lock().expect("app server lock poisoned");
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

fn disconnected(error: impl fmt::Display) -> Error {
    Error::Disconnected(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(body: &str) -> Config {
        let script = r#"
            const assert = require('node:assert/strict');
            const send = frame => console.log(JSON.stringify(frame));
            assert.equal(process.argv[1], 'app-server');
            let phase = 0, saved;
            require('node:readline').createInterface({input: process.stdin}).on('line', line => {
                const frame = JSON.parse(line);
                const {id, method, params} = frame;
                if (phase === 0) {
                    assert.equal(method, 'initialize');
                    assert.ok(params.clientInfo.name);
                    phase++;
                    return send({id, result: {userAgent: 'mock'}});
                }
                if (phase === 1) {
                    assert.deepEqual(frame, {method:'initialized'});
                    phase++;
                    return;
                }
                assert.notEqual(method, 'initialize');
                assert.notEqual(method, 'initialized');
                BODY
            });
        "#
        .replace("BODY", body);
        Config {
            program: "node".into(),
            args: vec!["-e".into(), script.into()],
            cwd: std::env::current_dir().unwrap(),
            env: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn worker_rejects_unconfirmed_resume_and_fork_before_turn() -> anyhow::Result<()> {
        use crate::process::{AgentSession, Invocation, RoleConfig, Subagents};
        let config = server(
            r#"
            if (method === 'thread/unsubscribe') return send({id,result:{}});
            assert.ok(method === 'thread/resume' || method === 'thread/fork');
            const parent = params.threadId, child = '57aa4bf8-c7c5-453d-8017-8b504ba87113';
            const thread = {id:child, forkedFromId:parent, cwd:params.cwd};
            switch (params.model) {
                case 'same': thread.id = parent; break;
                case 'wrong-parent': thread.forkedFromId = child; break;
                case 'missing-parent': delete thread.forkedFromId; break;
                case 'wrong-dir': thread.cwd = require('node:path').dirname(params.cwd); break;
                case 'missing': return send({id,error:{code:-32602,message:'thread not found'}});
            }
            send({id,result:{cwd:params.cwd,thread}});
            "#,
        );
        let manager = Manager::default();
        let policy = CodexPolicy::Worker(Subagents::Disabled);
        let args = Invocation {
            dir: &config.cwd,
            system_prompt: None,
            prompt: "repair",
            schema: None,
            images: &[],
        };
        let thread = "283efe9a-38da-4fa6-91df-caf472044b13";
        let resume = AgentSession::Resume {
            thread,
            session_model: None,
            model_override: false,
            effort_override: false,
        };
        let fork = AgentSession::Fork {
            thread,
            session_model: None,
            model_override: false,
            effort_override: false,
        };
        for (mode, case, expected) in [
            (resume, "wrong-id", "未确认原任务会话"),
            (resume, "missing", "thread not found"),
            (fork, "same", "派生"),
            (fork, "wrong-parent", "派生"),
            (fork, "missing-parent", "派生"),
            (fork, "wrong-dir", "工作目录"),
        ] {
            let mut request = policy.request(&RoleConfig::default(), &args, mode, None, None)?;
            request.thread["model"] = json!(case);
            let error = manager
                .execute(
                    config.clone(),
                    policy,
                    request,
                    None,
                    &Cancellation::default(),
                    |_| panic!("unexpected turn for {case}"),
                )
                .await
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{case}: {error}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn disconnect_fails_all_calls_without_replay_and_next_connect_rebuilds() {
        let manager = Manager::default();
        let config = server(
            r#"
            if (method === 'broken') return send({id});
            if (!saved) { saved = id; return; }
            process.exit(0);
        "#,
        );
        let client = manager.connect(config.clone()).await.unwrap();
        let (a, b) = tokio::join!(
            client.request("one", json!({}), IO_TIMEOUT),
            client.request("two", json!({}), IO_TIMEOUT)
        );
        for result in [a, b] {
            assert!(
                matches!(result, Err(Error::OutcomeUnknown { cause, .. }) if matches!(*cause, Error::Disconnected(_)))
            );
        }
        let rebuilt = manager.connect(config).await.unwrap();
        let error = rebuilt
            .request("broken", json!({}), IO_TIMEOUT)
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::OutcomeUnknown {cause, ..} if matches!(*cause, Error::Protocol(_)))
        );
    }

    fn worker_new_request(dir: &Path) -> anyhow::Result<(CodexPolicy, CodexRequest)> {
        use crate::process::{AgentSession, Invocation, RoleConfig, Subagents};
        let policy = CodexPolicy::Worker(Subagents::Disabled);
        let args = Invocation {
            dir,
            system_prompt: None,
            prompt: "go",
            schema: None,
            images: &[],
        };
        let request = policy.request(&RoleConfig::default(), &args, AgentSession::New, None, None)?;
        Ok((policy, request))
    }

    #[tokio::test]
    async fn task_setup_failure_preserves_the_cause_and_allows_retry() -> anyhow::Result<()> {
        let config = server(
            r#"
            assert.equal(method, 'thread/start');
            send({id, error: {code: -32603, message: 'setup failed'}});
            "#,
        );
        let (policy, request) = worker_new_request(&config.cwd)?;
        let cancel = Cancellation::default();
        let (_sender, control) = TaskControl::channel(&cancel);
        let error = Manager::default()
            .execute(config, policy, request, Some(control), &cancel, |_| {})
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<TaskRunError>(),
            Some(&TaskRunError::NotStarted)
        );
        assert!(matches!(error.downcast_ref::<Error>(), Some(Error::Rpc(_))));
        Ok(())
    }

    #[tokio::test]
    async fn turn_start_distinguishes_rejection_unknown_outcome_and_recovered_target()
    -> anyhow::Result<()> {
        let config = server(
            r#"
            assert.equal(method, 'turn/start');
            const threadId = params.threadId;
            const turn = {id: 'turn-1', status: 'inProgress'};
            switch (params.scenario) {
                case 'reject': return send({id, error: {code: -32602, message: 'invalid input'}});
                case 'internal': return send({id, error: {code: -32603, message: 'internal'}});
                case 'wrong': return send({id, result: {threadId: 'other', turn}});
                case 'missing': return send({id, result: {threadId, turn: {}}});
                case 'conflict':
                    send({method: 'turn/started', params: {threadId, turn}});
                    return send({id, result: {threadId, turn: {...turn, id: 'other'}}});
                case 'failed':
                    return send({id, result: {threadId, turn: {...turn, status: 'failed'}}});
                case 'recover':
                    send({method: 'turn/started', params: {threadId, turn}});
                    return send({method: 'turn/completed', params: {
                        threadId, turn: {...turn, status: 'interrupted'}
                    }});
                case 'lost': return process.exit(0);
                default: assert.fail(params.scenario);
            }
            "#,
        );
        let manager = Manager::default();
        let client = manager.connect(config).await?;
        let cancel = Cancellation::default();
        for scenario in [
            "cwd", "reject", "internal", "wrong", "missing", "conflict", "failed", "recover",
            "lost",
        ] {
            let (_sender, mut control) = TaskControl::channel(&cancel);
            let (tx, rx) = std::sync::mpsc::channel();
            control.record_stops(Box::new(move |target, _| {
                tx.send(target.clone()).unwrap();
                Ok(())
            }));
            let mut params = json!({"scenario":scenario, "cwd":"."});
            if scenario == "cwd" {
                params["cwd"] = Value::Null;
            }
            let error = client
                .run_turn(
                    "thread",
                    params,
                    Duration::from_secs(1),
                    TurnWatchdog::for_session(SessionPurpose::Simplify),
                    Some(control),
                    &cancel,
                    &mut |_| {},
                )
                .await
                .unwrap_err();
            assert_eq!(
                error.downcast_ref::<TaskRunError>().copied(),
                matches!(scenario, "cwd" | "reject").then_some(TaskRunError::NotStarted),
                "{scenario}: {error:#}"
            );
            if matches!(scenario, "failed" | "recover") {
                let target = rx.try_recv()?;
                assert_eq!(target.thread, "thread");
                assert_eq!(target.turn_id.as_deref(), Some("turn-1"));
            } else {
                assert!(rx.try_recv().is_err(), "{scenario}");
            }
            if scenario == "lost" {
                assert!(matches!(
                    error.downcast_ref::<Error>(),
                    Some(Error::OutcomeUnknown { .. })
                ));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn deferred_board_messages_keep_the_turn_and_control_channel_alive() -> anyhow::Result<()>
    {
        let config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            const turnId = 'turn-1';
            if (method === 'thread/start') {
                return send({id, result: {thread: {id: threadId, ephemeral: false}}});
            }
            if (method === 'turn/start') {
                assert.equal(saved, undefined);
                saved = true;
                return send({id, result: {threadId, turn: {id: turnId, status: 'inProgress'}}});
            }
            if (method === 'turn/steer') {
                assert.equal(params.threadId, threadId);
                assert.equal(params.expectedTurnId, turnId);
                assert.equal(params.input.length, 1);
                switch (params.input[0].text) {
                    case 'reject': return send({id, error: {code: -32000, message: 'busy'}});
                    case 'wrong turn': return send({id, result: {turnId: 'other'}});
                    case 'wrong thread': return send({id, result: {threadId: 'other', turnId}});
                    case 'timeout': return;
                    case 'accepted':
                        send({id, result: {threadId, turnId}});
                        return send({method: 'turn/completed', params: {threadId, turn: {
                            id: turnId, status: 'completed', items: [
                                {id: 'answer', type: 'agentMessage', phase: 'final_answer', text: 'ok'}
                            ]
                        }}});
                }
            }
            if (method === 'thread/unsubscribe') return send({id, result: {}});
            assert.fail(method);
            "#,
        );
        let manager = Manager::default();
        let (policy, request) = worker_new_request(&config.cwd)?;
        let cancel = Cancellation::default();
        let (sender, control) = TaskControl::channel(&cancel);
        let (result, ()) = tokio::join!(
            manager.execute(config, policy, request, Some(control), &cancel, |_| {}),
            async {
                for prompt in [
                    "reject",
                    "wrong turn",
                    "wrong thread",
                    "timeout",
                    "accepted",
                ] {
                    let mut receipt = sender
                        .notify(
                            TaskInstruction::AppendBoard {
                                prompt: prompt.into(),
                            },
                            &cancel,
                        )
                        .expect("control still open");
                    let expected = if prompt == "accepted" {
                        TaskControlEvent::Appended
                    } else {
                        TaskControlEvent::Deferred
                    };
                    assert_eq!(receipt.recv().await, Some(expected), "{prompt}");
                    assert_eq!(receipt.recv().await, None);
                }
            }
        );
        assert_eq!(result?, "ok");
        assert!(!cancel.is_cancelled());
        Ok(())
    }

    #[tokio::test]
    async fn interrupt_accepts_late_evidence_but_user_cancellation_wins() -> anyhow::Result<()> {
        for mode in ["event", "query", "cancel"] {
            let config = server(
                &r#"
                const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
                const turnId = 'turn-1';
                if (method === 'thread/start') {
                    return send({id, result: {thread: {id: threadId, ephemeral: false}}});
                }
                if (method === 'turn/start') {
                    return send({id, result: {threadId, turn: {id: turnId, status: 'inProgress'}}});
                }
                if (method === 'turn/interrupt') {
                    assert.deepEqual(params, {threadId, turnId});
                    assert.equal(saved, undefined);
                    saved = true;
                    send({method: 'thread/closed', params: {threadId}});
                    return send({method: 'turn/completed', params: {
                        threadId, turnId, turn: {id: 'other', status: 'interrupted'}
                    }});
                }
                if (method === 'thread/read') {
                    assert.equal(saved, true);
                    assert.deepEqual(params, {threadId, includeTurns: true});
                    if ('MODE' === 'query') {
                        return send({id, result: {thread: {
                            id: threadId, turns: [{id: turnId, status: 'failed'}]
                        }}});
                    }
                    return send({method: 'turn/completed', params: {
                        threadId, turn: {id: turnId, status: 'interrupted'}
                    }});
                }
                if (method === 'thread/unsubscribe') return send({id, result: {}});
                assert.fail(method);
            "#
                .replace("MODE", mode),
            );
            let manager = Manager::default();
            let (policy, request) = worker_new_request(&config.cwd)?;
            let cancel = Cancellation::default();
            let (sender, control) = TaskControl::channel(&cancel);
            let mut receipt = sender.notify(TaskInstruction::Interrupt, &cancel).unwrap();
            let mut events = Vec::new();
            let (result, ()) = tokio::join!(
                manager.execute_with_watchdog(
                    config,
                    policy,
                    request,
                    TurnWatchdog {
                        timeouts: ExecutionTimeouts::none(),
                        stop_confirm: Duration::from_millis(500),
                    },
                    Some(control),
                    &cancel,
                    |event| events.push(event),
                ),
                async {
                    assert_eq!(receipt.recv().await, Some(TaskControlEvent::WaitingForStop));
                    assert_eq!(
                        receipt.recv().await,
                        Some(TaskControlEvent::StopUnconfirmed)
                    );
                    if mode == "cancel" {
                        cancel.cancel();
                        assert_eq!(receipt.recv().await, None);
                    } else {
                        assert_eq!(receipt.recv().await, Some(TaskControlEvent::StopConfirmed));
                    }
                }
            );
            assert_eq!(result.unwrap_err().to_string(), "已停止");
            let expected = if mode == "query" {
                "failed"
            } else {
                "interrupted"
            };
            assert!(
                events
                    .iter()
                    .any(|e| e["kind"] == "turn_status" && e["status"] == expected)
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn disconnect_without_instance_evidence_cannot_confirm_stop() {
        let (client, _rx) = Client::new(LifecyclePolicy::default());
        let mut events = client.subscribe(Route::Thread("thread".into()));
        let mut turn = CodexTurn::new("thread", "turn", None);
        client.close(Error::Disconnected("lost".into()));
        assert_eq!(
            client
                .interrupt("thread", "turn", &mut events, &mut turn, &mut |_| {})
                .await,
            None
        );
    }

    #[test]
    fn stop_query_requires_an_unambiguous_terminal_turn_on_the_original_thread() {
        let mut reply = json!({"thread":{"id":"thread","turns":[
            {"id":"target","status":"inProgress"}, {"id":"other","status":"completed"}
        ]}});
        assert_eq!(read_terminal_status(&reply, "thread", "target"), None);
        assert_eq!(read_terminal_status(&reply, "wrong", "other"), None);
        assert_eq!(read_terminal_status(&reply, "thread", "missing"), None);
        reply["thread"]["turns"][0]["status"] = json!("completed");
        assert_eq!(
            read_terminal_status(&reply, "thread", "target"),
            Some("completed")
        );
        reply["thread"]["turns"][0]["threadId"] = json!("wrong");
        assert_eq!(read_terminal_status(&reply, "thread", "target"), None);
        reply["thread"]["turns"][1]["id"] = json!("target");
        assert_eq!(read_terminal_status(&reply, "thread", "target"), None);
    }

    #[tokio::test]
    async fn intervene_without_turn_completed_times_out_and_reports_stop_unconfirmed()
    -> anyhow::Result<()> {
        assert_eq!(STOP_CONFIRM_TIMEOUT, Duration::from_secs(5));
        let config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            if (method === 'thread/start') {
                return send({id, result: {cwd: params.cwd, thread: {id: threadId, cwd: params.cwd, ephemeral: false}}});
            }
            if (method === 'turn/start') {
                const turn = {id: 'turn-1', status: 'inProgress', error: null};
                send({id, result: {threadId, turn}});
                return send({method: 'turn/started', params: {threadId, turn}});
            }
            if (method === 'turn/interrupt' || method === 'thread/unsubscribe' || method === 'ping') {
                return send({id, result: {}});
            }
            "#,
        );
        let manager = Manager::default();
        let (policy, request) = worker_new_request(&config.cwd)?;
        let (other, _lease) = manager
            .connect_session(config.clone(), Some(policy))
            .await?;
        let cancel = Cancellation::default();
        let (sender, control) = TaskControl::channel(&cancel);
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let mut started_tx = Some(started_tx);
        let mut events = Vec::new();
        let watchdog = TurnWatchdog {
            timeouts: ExecutionTimeouts::none(),
            stop_confirm: Duration::from_millis(250),
        };

        let (exec_res, (first, second)) = tokio::join!(
            manager.execute_with_watchdog(
                config,
                policy,
                request,
                watchdog,
                Some(control),
                &cancel,
                |event| {
                    if event["kind"] == "turn_received"
                        && let Some(tx) = started_tx.take()
                    {
                        let _ = tx.send(());
                    }
                    events.push(event);
                },
            ),
            async {
                timeout(Duration::from_secs(5), started_rx)
                    .await
                    .expect("turn should start")
                    .expect("turn_received signal");
                let mut receipt = sender
                    .notify(TaskInstruction::Interrupt, &cancel)
                    .expect("active task control");
                let first = timeout(Duration::from_secs(5), receipt.recv())
                    .await
                    .expect("WaitingForStop timeout");
                let second = timeout(Duration::from_secs(5), receipt.recv())
                    .await
                    .expect("StopUnconfirmed timeout");
                (first, second)
            }
        );

        assert!(!cancel.is_cancelled());
        assert_eq!(first, Some(TaskControlEvent::WaitingForStop));
        assert_eq!(second, Some(TaskControlEvent::StopUnconfirmed));
        assert!(other.request("ping", json!({}), IO_TIMEOUT).await.is_ok());
        let err = exec_res.unwrap_err().to_string();
        assert!(err.contains("未能确认 Codex 轮次已停止"), "{err}");
        assert!(
            events
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["status"] == "unknown"),
            "{events:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn intervene_with_turn_completed_reports_stop_confirmed() -> anyhow::Result<()> {
        let config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            if (method === 'thread/start') {
                return send({id, result: {cwd: params.cwd, thread: {id: threadId, cwd: params.cwd, ephemeral: false}}});
            }
            if (method === 'turn/start') {
                const turn = {id: 'turn-1', status: 'inProgress', error: null};
                send({id, result: {threadId, turn}});
                return send({method: 'turn/started', params: {threadId, turn}});
            }
            if (method === 'turn/interrupt') {
                send({id, result: {}});
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        turn: {id: 'turn-1', status: 'interrupted', error: null, items: []},
                    },
                });
            }
            if (method === 'thread/unsubscribe') {
                return send({id, result: {}});
            }
            "#,
        );
        let manager = Manager::default();
        let (policy, request) = worker_new_request(&config.cwd)?;
        let cancel = Cancellation::default();
        let (sender, control) = TaskControl::channel(&cancel);
        let (started_tx, started_rx) = oneshot::channel::<()>();
        let mut started_tx = Some(started_tx);
        let mut events = Vec::new();
        let watchdog = TurnWatchdog {
            timeouts: ExecutionTimeouts::none(),
            stop_confirm: Duration::from_secs(1),
        };

        let (exec_res, (first, second)) = tokio::join!(
            manager.execute_with_watchdog(
                config,
                policy,
                request,
                watchdog,
                Some(control),
                &cancel,
                |event| {
                    if event["kind"] == "turn_received"
                        && let Some(tx) = started_tx.take()
                    {
                        let _ = tx.send(());
                    }
                    events.push(event);
                },
            ),
            async {
                timeout(Duration::from_secs(5), started_rx)
                    .await
                    .expect("turn should start")
                    .expect("turn_received signal");
                let mut receipt = sender
                    .notify(TaskInstruction::Interrupt, &cancel)
                    .expect("active task control");
                let first = timeout(Duration::from_secs(5), receipt.recv())
                    .await
                    .expect("WaitingForStop timeout");
                let second = timeout(Duration::from_secs(5), receipt.recv())
                    .await
                    .expect("StopConfirmed timeout");
                (first, second)
            }
        );

        assert_eq!(first, Some(TaskControlEvent::WaitingForStop));
        assert_eq!(second, Some(TaskControlEvent::StopConfirmed));
        assert_eq!(exec_res.unwrap_err().to_string(), "已停止");
        assert!(
            events
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["status"] == "interrupted"),
            "{events:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn run_turn_watchdog_silence_and_total_timeout() -> anyhow::Result<()> {
        let silent_config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            if (method === 'thread/start') {
                return send({id, result: {cwd: params.cwd, thread: {id: threadId, cwd: params.cwd, ephemeral: false}}});
            }
            if (method === 'turn/start') {
                const turn = {id: 'turn-1', status: 'inProgress', error: null};
                send({id, result: {threadId, turn}});
                return send({method: 'turn/started', params: {threadId, turn}});
            }
            if (method === 'turn/interrupt') {
                send({id, result: {}});
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        turn: {id: 'turn-1', status: 'interrupted', error: null, items: []},
                    },
                });
            }
            if (method === 'thread/unsubscribe') {
                return send({id, result: {}});
            }
            "#,
        );
        let manager = Manager::default();
        let (policy, request) = worker_new_request(&silent_config.cwd)?;
        let mut events = Vec::new();
        let err = manager
            .execute_with_watchdog(
                silent_config,
                policy,
                request,
                TurnWatchdog {
                    timeouts: ExecutionTimeouts::new(
                        Some(Duration::from_millis(350)),
                        Some(Duration::from_secs(10)),
                    ),
                    stop_confirm: Duration::from_secs(1),
                },
                None,
                &Cancellation::default(),
                |event| events.push(event),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("静默超时"), "expected silence timeout: {err}");
        assert!(!err.contains("未能确认"), "interrupt should confirm: {err}");
        assert_ne!(err, "已停止");
        assert!(
            events
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["status"] == "interrupted"),
            "{events:?}"
        );

        let total_config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            if (method === 'thread/start') {
                return send({id, result: {cwd: params.cwd, thread: {id: threadId, cwd: params.cwd, ephemeral: false}}});
            }
            if (method === 'turn/start') {
                const turn = {id: 'turn-1', status: 'inProgress', error: null};
                send({id, result: {threadId, turn}});
                send({method: 'turn/started', params: {threadId, turn}});
                saved = setInterval(() => {
                    send({
                        method: 'item/agentMessage/delta',
                        params: {threadId, turnId: 'turn-1', itemId: 'msg-1', delta: 'x'},
                    });
                }, 80);
                return;
            }
            if (method === 'turn/interrupt') {
                if (saved) clearInterval(saved);
                return send({id, result: {}});
            }
            if (method === 'thread/unsubscribe') {
                return send({id, result: {}});
            }
            "#,
        );
        let manager = Manager::default();
        let (policy, request) = worker_new_request(&total_config.cwd)?;
        let mut events = Vec::new();
        let err = manager
            .execute_with_watchdog(
                total_config,
                policy,
                request,
                TurnWatchdog {
                    timeouts: ExecutionTimeouts::new(
                        Some(Duration::from_millis(450)),
                        Some(Duration::from_millis(950)),
                    ),
                    stop_confirm: Duration::from_millis(250),
                },
                None,
                &Cancellation::default(),
                |event| events.push(event),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("总时长超时"), "expected total timeout: {err}");
        assert!(
            !err.contains("静默超时"),
            "unexpected silence timeout: {err}"
        );
        assert!(
            err.contains("未能确认 Codex 轮次已停止"),
            "expected unconfirmed stop detail: {err}"
        );
        assert_ne!(err, "已停止");
        assert!(
            events
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["status"] == "unknown"),
            "{events:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn board_mcp_injected_across_start_resume_fork_while_reusing_app_server_pool()
    -> anyhow::Result<()> {
        use crate::process::{AgentSession, BoardMcpEndpoint, Invocation, RoleConfig, Subagents};

        let config = server(
            r#"
            const firstId = '283efe9a-38da-4fa6-91df-caf472044b13';
            const forkedId = '57aa4bf8-c7c5-453d-8017-8b504ba87113';
            saved ??= { seq: 0, threads: new Map() };
            if (method === 'thread/start' || method === 'thread/resume' || method === 'thread/fork') {
                const board = params.config?.mcp_servers?.workbench_board;
                assert.ok(board, `missing workbench_board in ${method}`);
                assert.equal(board.enabled, true);
                assert.equal(board.required, true);
                assert.ok(board.url.endsWith('/mcp'));
                const auth = board.http_headers?.Authorization;
                assert.ok(auth && auth.startsWith('Bearer '), `bad auth header: ${auth}`);
                const threadId = method === 'thread/fork'
                    ? forkedId
                    : (method === 'thread/resume' ? params.threadId : firstId);
                saved.threads.set(threadId, `${process.pid}:${method}:${auth}`);
                const thread = { id: threadId, cwd: params.cwd, ephemeral: false };
                if (method === 'thread/fork') thread.forkedFromId = params.threadId;
                const result = { cwd: params.cwd, thread };
                if (params.sandbox === 'read-only') {
                    result.approvalPolicy = 'never';
                    result.sandbox = { type: 'readOnly', networkAccess: false };
                }
                return send({ id, result });
            }
            if (method === 'turn/start') {
                saved.seq += 1;
                const turnId = `turn-${saved.seq}`;
                const summary = saved.threads.get(params.threadId);
                const turn = { id: turnId, status: 'inProgress', error: null };
                send({ id, result: { threadId: params.threadId, turn } });
                send({ method: 'turn/started', params: { threadId: params.threadId, turn } });
                send({
                    method: 'item/completed',
                    params: {
                        threadId: params.threadId,
                        turnId,
                        item: { id: `msg-${saved.seq}`, type: 'agentMessage', phase: 'final_answer', text: summary },
                    },
                });
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId: params.threadId,
                        turnId,
                        turn: { id: turnId, status: 'completed', error: null, items: [] },
                    },
                });
            }
            if (method === 'thread/unsubscribe') {
                return send({ id, result: {} });
            }
            "#,
        );
        let manager = Manager::default();
        let args = Invocation {
            dir: &config.cwd,
            system_prompt: None,
            prompt: "go",
            schema: None,
            images: &[],
        };
        let ep1 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-worker-1");
        let ep2 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-worker-2");
        let ep3 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-worker-3");
        let thread_id = "283efe9a-38da-4fa6-91df-caf472044b13";

        // Worker start, resume, and fork with distinct tokens all reuse one app-server process.
        let worker_policy = CodexPolicy::Worker(Subagents::Disabled);
        let r_start = manager
            .execute(
                config.clone(),
                worker_policy,
                worker_policy.request(
                    &RoleConfig::default(),
                    &args,
                    AgentSession::New,
                    None,
                    Some(&ep1),
                )?,
                None,
                &Cancellation::default(),
                |_| {},
            )
            .await?;
        let r_resume = manager
            .execute(
                config.clone(),
                worker_policy,
                worker_policy.request(
                    &RoleConfig::default(),
                    &args,
                    AgentSession::Resume {
                        thread: thread_id,
                        session_model: None,
                        model_override: false,
                        effort_override: false,
                    },
                    None,
                    Some(&ep2),
                )?,
                None,
                &Cancellation::default(),
                |_| {},
            )
            .await?;
        let r_fork = manager
            .execute(
                config.clone(),
                worker_policy,
                worker_policy.request(
                    &RoleConfig::default(),
                    &args,
                    AgentSession::Fork {
                        thread: thread_id,
                        session_model: None,
                        model_override: false,
                        effort_override: false,
                    },
                    None,
                    Some(&ep3),
                )?,
                None,
                &Cancellation::default(),
                |_| {},
            )
            .await?;

        let pid_start = r_start.split(':').next().unwrap();
        let pid_resume = r_resume.split(':').next().unwrap();
        let pid_fork = r_fork.split(':').next().unwrap();
        assert_eq!(pid_start, pid_resume);
        assert_eq!(pid_resume, pid_fork);
        assert!(r_start.ends_with(":thread/start:Bearer tok-worker-1"), "{r_start}");
        assert!(r_resume.ends_with(":thread/resume:Bearer tok-worker-2"), "{r_resume}");
        assert!(r_fork.ends_with(":thread/fork:Bearer tok-worker-3"), "{r_fork}");

        // ReadOnly policy also injects workbench_board and reuses its own pooled app-server across tokens.
        let ro_policy = CodexPolicy::ReadOnly;
        let ro_ep1 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-ro-1");
        let ro_ep2 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-ro-2");
        let ro1 = manager
            .execute(
                config.clone(),
                ro_policy,
                ro_policy.request(
                    &RoleConfig::default(),
                    &args,
                    AgentSession::New,
                    None,
                    Some(&ro_ep1),
                )?,
                None,
                &Cancellation::default(),
                |_| {},
            )
            .await?;
        let ro2_request = ro_policy.request(
            &RoleConfig::default(),
            &args,
            AgentSession::New,
            None,
            Some(&ro_ep2),
        )?;
        let ro2 = manager
            .execute(
                config,
                ro_policy,
                ro2_request,
                None,
                &Cancellation::default(),
                |_| {},
            )
            .await?;
        assert_eq!(ro1.split(':').next().unwrap(), ro2.split(':').next().unwrap());
        assert!(ro1.ends_with(":thread/start:Bearer tok-ro-1"), "{ro1}");
        assert!(ro2.ends_with(":thread/start:Bearer tok-ro-2"), "{ro2}");
        Ok(())
    }

    #[tokio::test]
    async fn restricted_codex_policies_disable_board_mcp_even_when_endpoint_supplied()
    -> anyhow::Result<()> {
        use crate::process::{AgentSession, BoardMcpEndpoint, Invocation, RoleConfig};

        let config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            if (method === 'config/read') {
                return send({ id, result: { config: { mcp_servers: { workbench_board: { url: 'http://127.0.0.1:1/mcp' }, docs: {} } } } });
            }
            if (method === 'thread/start') {
                assert.deepEqual(params.config.mcp_servers, {
                    workbench_board: { enabled: false },
                    docs: { enabled: false },
                });
                return send({
                    id,
                    result: {
                        cwd: params.cwd,
                        approvalPolicy: 'never',
                        sandbox: { type: 'readOnly', networkAccess: false },
                        thread: { id: threadId, cwd: params.cwd, ephemeral: true },
                    },
                });
            }
            if (method === 'turn/start') {
                const turn = { id: 'turn-1', status: 'inProgress', error: null };
                send({ id, result: { threadId, turn } });
                send({ method: 'turn/started', params: { threadId, turn } });
                send({
                    method: 'item/completed',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        item: { id: 'msg-1', type: 'agentMessage', phase: 'final_answer', text: 'isolated' },
                    },
                });
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        turn: { id: 'turn-1', status: 'completed', error: null, items: [] },
                    },
                });
            }
            if (method === 'thread/unsubscribe') {
                return send({ id, result: {} });
            }
            "#,
        );
        let manager = Manager::default();
        let args = Invocation {
            dir: &config.cwd,
            system_prompt: None,
            prompt: "question",
            schema: None,
            images: &[],
        };
        let ep = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-blocked");
        for policy in [CodexPolicy::SourceQuestion, CodexPolicy::ComposerPredict] {
            let reply = manager
                .execute(
                    config.clone(),
                    policy,
                    policy.request(
                        &RoleConfig::default(),
                        &args,
                        AgentSession::Ephemeral,
                        None,
                        Some(&ep),
                    )?,
                    None,
                    &Cancellation::default(),
                    |_| {},
                )
                .await?;
            assert_eq!(reply, "isolated");
        }
        Ok(())
    }

    #[test]
    fn turn_watchdog_for_session_disables_silence_only_for_simplify() {
        use crate::process::{
            DEFAULT_AGENT_SILENCE_TIMEOUT, DEFAULT_AGENT_TOTAL_TIMEOUT, Subagents,
        };

        let defaults = ExecutionTimeouts::agent_defaults();
        let simplify = TurnWatchdog::for_session_with_timeouts(SessionPurpose::Simplify, defaults);
        assert_eq!(simplify.timeouts.silence, None);
        assert_eq!(simplify.timeouts.total, Some(DEFAULT_AGENT_TOTAL_TIMEOUT));
        assert_eq!(simplify.stop_confirm, STOP_CONFIRM_TIMEOUT);

        let review =
            TurnWatchdog::for_session_with_timeouts(SessionPurpose::CandidateReview, defaults);
        assert_eq!(review.timeouts.silence, Some(DEFAULT_AGENT_SILENCE_TIMEOUT));
        assert_eq!(review.timeouts.total, Some(DEFAULT_AGENT_TOTAL_TIMEOUT));

        for policy in [
            CodexPolicy::Worker(Subagents::Disabled),
            CodexPolicy::ReadOnly,
            CodexPolicy::Coordinator,
        ] {
            let standard = TurnWatchdog::for_session_with_timeouts(policy.into(), defaults);
            assert_eq!(standard.timeouts, defaults);
        }

        let env_timeouts = ExecutionTimeouts::agent_with_env(|key| match key {
            "WORKBENCH_AGENT_SILENCE_TIMEOUT_SECS" => Some("120".into()),
            "WORKBENCH_AGENT_TOTAL_TIMEOUT_SECS" => Some("1800".into()),
            _ => None,
        });
        let simplify_env =
            TurnWatchdog::for_session_with_timeouts(SessionPurpose::Simplify, env_timeouts);
        assert_eq!(simplify_env.timeouts.silence, None);
        assert_eq!(simplify_env.timeouts.total, Some(Duration::from_secs(1800)));

        let review_env =
            TurnWatchdog::for_session_with_timeouts(SessionPurpose::CandidateReview, env_timeouts);
        assert_eq!(
            review_env.timeouts.silence,
            Some(Duration::from_secs(120))
        );
        assert_eq!(review_env.timeouts.total, Some(Duration::from_secs(1800)));

        let disabled_total = ExecutionTimeouts::agent_with_env(|key| match key {
            "WORKBENCH_AGENT_TOTAL_TIMEOUT_SECS" => Some("0".into()),
            _ => None,
        });
        assert_eq!(
            TurnWatchdog::for_session_with_timeouts(SessionPurpose::Simplify, disabled_total)
                .timeouts,
            ExecutionTimeouts::new(None, None)
        );

        let base = ExecutionTimeouts::agent();
        assert_eq!(
            TurnWatchdog::for_session(SessionPurpose::Simplify).timeouts,
            ExecutionTimeouts::new(None, base.total)
        );
        assert_eq!(
            TurnWatchdog::for_session(SessionPurpose::CandidateReview).timeouts,
            base
        );
        assert_eq!(
            TurnWatchdog::for_session(CodexPolicy::Worker(Subagents::Disabled).into()).timeouts,
            base
        );
    }

    fn codex_native_req(
        prompt: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> NativeTurnRequest {
        NativeTurnRequest {
            config: crate::AgentConfig {
                provider: "codex".into(),
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
            },
            prompt: prompt.into(),
            system_prompt: None,
            images: Vec::new(),
        }
    }

    #[tokio::test]
    async fn native_loop_interrupt_continues_in_place_on_same_thread_with_partial_reply_and_settled_tools()
    -> anyhow::Result<()> {
        let config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            saved ??= { starts: 0, turns: 0, unsubscribed: 0 };
            if (method === 'thread/start') {
                saved.starts += 1;
                assert.equal(saved.starts, 1, 'thread/start must only be called once');
                return send({ id, result: { cwd: params.cwd, thread: { id: threadId, cwd: params.cwd, ephemeral: false } } });
            }
            if (method === 'thread/resume') {
                assert.fail('hot continue must not call thread/resume');
            }
            if (method === 'turn/start') {
                assert.equal(params.threadId, threadId);
                assert.equal(saved.unsubscribed, 0, 'must not unsubscribe before hot continue');
                saved.turns += 1;
                const turnId = `turn-${saved.turns}`;
                const turn = { id: turnId, status: 'inProgress', error: null };
                send({ id, result: { threadId, turn } });
                send({ method: 'turn/started', params: { threadId, turn } });
                if (saved.turns === 1) {
                    assert.equal(params.input[0].text, 'first native turn');
                    send({
                        method: 'item/completed',
                        params: {
                            threadId,
                            turnId,
                            item: { id: 'msg-1', type: 'agentMessage', phase: 'commentary', text: '先定位模块' },
                        },
                    });
                    send({
                        method: 'item/started',
                        params: {
                            threadId,
                            turnId,
                            item: { id: 'cmd-1', type: 'commandExecution', command: 'cargo check', status: 'inProgress' },
                        },
                    });
                    send({
                        method: 'item/commandExecution/outputDelta',
                        params: { threadId, turnId, itemId: 'cmd-1', delta: 'compiling...' },
                    });
                    send({
                        method: 'item/started',
                        params: {
                            threadId,
                            turnId,
                            item: { id: 'msg-2', type: 'agentMessage', phase: 'final_answer' },
                        },
                    });
                    send({
                        method: 'item/agentMessage/delta',
                        params: { threadId, turnId, itemId: 'msg-2', delta: '发现两处问题：' },
                    });
                    send({
                        method: 'item/started',
                        params: {
                            threadId,
                            turnId,
                            item: { id: 'mcp-1', type: 'mcpToolCall', server: 'workbench_board', tool: 'board_read', status: 'inProgress' },
                        },
                    });
                    return;
                }
                assert.equal(saved.turns, 2);
                assert.equal(params.input[0].text, 'second native turn');
                send({
                    method: 'item/completed',
                    params: {
                        threadId,
                        turnId,
                        item: { id: 'msg-3', type: 'agentMessage', phase: 'final_answer', text: '热接续已回答' },
                    },
                });
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId,
                        turn: { id: turnId, status: 'completed', error: null, items: [] },
                    },
                });
            }
            if (method === 'turn/interrupt') {
                assert.deepEqual(params, { threadId, turnId: 'turn-1' });
                send({ id, result: {} });
                // Mismatched turnId must be ignored.
                send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId: 'other-turn',
                        turn: { id: 'other-turn', status: 'interrupted', error: null, items: [] },
                    },
                });
                send({
                    method: 'item/agentMessage/delta',
                    params: { threadId, turnId: 'turn-1', itemId: 'msg-2', delta: '1. 队列' },
                });
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        turn: { id: 'turn-1', status: 'interrupted', error: null, items: [] },
                    },
                });
            }
            if (method === 'thread/unsubscribe') {
                assert.equal(params.threadId, threadId);
                saved.unsubscribed += 1;
                return send({ id, result: {} });
            }
            assert.fail(`unexpected method ${method}`);
            "#,
        );
        let manager = Manager::default();
        let cancel = Cancellation::default();
        let (sender, control) = NativeTurnControl::channel();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events_sink = Arc::clone(&events);
        let outcomes = Arc::new(Mutex::new(Vec::<NativeTurnOutcome>::new()));
        let outcomes_cb = Arc::clone(&outcomes);
        let dir = config.cwd.clone();

        let (res, ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                config,
                &dir,
                codex_native_req("first native turn", None, None),
                AgentSession::New,
                None,
                TurnWatchdog {
                    timeouts: ExecutionTimeouts::none(),
                    stop_confirm: Duration::from_secs(2),
                },
                control,
                &cancel,
                move |event| {
                    if event["kind"] == "tool"
                        && event["op"] == "codex:turn-1:item:mcp-1"
                        && let Some(tx) = ready_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                    events_sink.lock().unwrap().push(event);
                },
                move |outcome| {
                    let outcomes_cb = Arc::clone(&outcomes_cb);
                    async move {
                        let mut list = outcomes_cb.lock().unwrap();
                        let idx = list.len();
                        list.push(outcome.clone());
                        drop(list);
                        if idx == 0 {
                            assert_eq!(
                                outcome,
                                NativeTurnOutcome::Interrupted {
                                    partial_reply: "先定位模块\n\n发现两处问题：1. 队列".into(),
                                    confirmed: true,
                                }
                            );
                            Ok(NativeNextTurn::Continue(codex_native_req(
                                "second native turn",
                                None,
                                None,
                            )))
                        } else {
                            assert_eq!(
                                outcome,
                                NativeTurnOutcome::Completed {
                                    reply: "热接续已回答".into(),
                                    message_id: None,
                                }
                            );
                            Ok(NativeNextTurn::Stop)
                        }
                    }
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx)
                    .await
                    .expect("ready timeout")
                    .expect("ready signal");
                assert!(sender.interrupt());
            }
        );
        res?;
        assert_eq!(outcomes.lock().unwrap().len(), 2);

        let recorded = events.lock().unwrap();
        assert!(
            recorded.iter().any(|e| {
                e["kind"] == "command"
                    && e["op"] == "codex:turn-1:item:cmd-1"
                    && e["outcome"] == "cancelled"
                    && e["output"] == "compiling..."
            }),
            "unfinished command must be settled as cancelled: {recorded:?}"
        );
        assert!(
            recorded.iter().any(|e| {
                e["kind"] == "tool"
                    && e["op"] == "codex:turn-1:item:mcp-1"
                    && e["outcome"] == "cancelled"
                    && e["exit"] == 1
            }),
            "unfinished mcp tool must be settled as cancelled: {recorded:?}"
        );
        assert!(
            recorded
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["turnId"] == "turn-1" && e["status"] == "interrupted"),
            "{recorded:?}"
        );
        assert!(
            recorded
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["turnId"] == "turn-2" && e["status"] == "completed"),
            "{recorded:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn native_loop_pure_stop_returns_partial_reply_and_keeps_server_healthy()
    -> anyhow::Result<()> {
        let config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            if (method === 'thread/start') {
                return send({ id, result: { cwd: params.cwd, thread: { id: threadId, cwd: params.cwd, ephemeral: false } } });
            }
            if (method === 'turn/start') {
                const turn = { id: 'turn-1', status: 'inProgress', error: null };
                send({ id, result: { threadId, turn } });
                send({ method: 'turn/started', params: { threadId, turn } });
                send({
                    method: 'item/agentMessage/delta',
                    params: { threadId, turnId: 'turn-1', itemId: 'msg-1', delta: '纯停止半截文本' },
                });
                send({
                    method: 'item/started',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        item: { id: 's-1', type: 'webSearch', query: 'rust' },
                    },
                });
                return;
            }
            if (method === 'turn/interrupt') {
                send({ id, result: {} });
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        turn: { id: 'turn-1', status: 'interrupted', error: null, items: [] },
                    },
                });
            }
            if (method === 'thread/unsubscribe') {
                return send({ id, result: {} });
            }
            assert.fail(`unexpected method ${method}`);
            "#,
        );
        let manager = Manager::default();
        let (first, first_lease) = manager
            .connect_session(config.clone(), Some(CodexPolicy::NativeDirect))
            .await?;
        drop(first_lease);
        let cancel = Cancellation::default();
        let (sender, control) = NativeTurnControl::channel();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
        let dir = config.cwd.clone();

        let (res, ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                config.clone(),
                &dir,
                codex_native_req("stop me", None, None),
                AgentSession::New,
                None,
                TurnWatchdog {
                    timeouts: ExecutionTimeouts::none(),
                    stop_confirm: Duration::from_secs(2),
                },
                control,
                &cancel,
                move |event| {
                    if event["kind"] == "search"
                        && let Some(tx) = ready_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                },
                |outcome| async move {
                    assert_eq!(
                        outcome,
                        NativeTurnOutcome::Interrupted {
                            partial_reply: "纯停止半截文本".into(),
                            confirmed: true,
                        }
                    );
                    Ok(NativeNextTurn::Stop)
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx)
                    .await
                    .expect("ready timeout")
                    .expect("ready signal");
                assert!(sender.interrupt());
            }
        );
        res?;
        let (second, _second_lease) = manager
            .connect_session(config, Some(CodexPolicy::NativeDirect))
            .await?;
        assert!(
            first.same_connection(&second),
            "confirmed pure stop must not mark Codex server draining"
        );
        Ok(())
    }

    #[tokio::test]
    async fn native_loop_updates_model_and_effort_in_place_on_same_thread() -> anyhow::Result<()> {
        let config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            saved ??= { turns: 0, unsubscribed: 0 };
            if (method === 'thread/start') {
                assert.equal(params.model, 'gpt-5');
                return send({ id, result: { cwd: params.cwd, thread: { id: threadId, cwd: params.cwd, ephemeral: false } } });
            }
            if (method === 'turn/start') {
                assert.equal(params.threadId, threadId);
                assert.equal(saved.unsubscribed, 0);
                saved.turns += 1;
                const turnId = `turn-${saved.turns}`;
                const turn = { id: turnId, status: 'inProgress', error: null };
                send({ id, result: { threadId, turn } });
                send({ method: 'turn/started', params: { threadId, turn } });
                if (saved.turns === 1) {
                    assert.equal(params.model, 'gpt-5');
                    assert.equal(params.effort, 'low');
                    send({
                        method: 'item/agentMessage/delta',
                        params: { threadId, turnId, itemId: 'm-1', delta: '旧模型输出' },
                    });
                    send({
                        method: 'item/started',
                        params: {
                            threadId,
                            turnId,
                            item: { id: 't-1', type: 'mcpToolCall', server: 'board', tool: 'read' },
                        },
                    });
                    return;
                }
                assert.equal(saved.turns, 2);
                assert.equal(params.model, 'gpt-5-mini');
                assert.equal(params.effort, 'high');
                send({
                    method: 'item/completed',
                    params: {
                        threadId,
                        turnId,
                        item: { id: 'm-2', type: 'agentMessage', phase: 'final_answer', text: 'switched-ok' },
                    },
                });
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId,
                        turn: { id: turnId, status: 'completed', error: null, items: [] },
                    },
                });
            }
            if (method === 'turn/interrupt') {
                send({ id, result: {} });
                return send({
                    method: 'turn/completed',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        turn: { id: 'turn-1', status: 'interrupted', error: null, items: [] },
                    },
                });
            }
            if (method === 'thread/unsubscribe') {
                saved.unsubscribed += 1;
                return send({ id, result: {} });
            }
            assert.fail(`unexpected method ${method}`);
            "#,
        );
        let manager = Manager::default();
        let cancel = Cancellation::default();
        let (sender, control) = NativeTurnControl::channel();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
        let dir = config.cwd.clone();
        let mut turn = 0usize;

        let (res, ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                config,
                &dir,
                codex_native_req("turn 1", Some("gpt-5"), Some("low")),
                AgentSession::New,
                None,
                TurnWatchdog {
                    timeouts: ExecutionTimeouts::none(),
                    stop_confirm: Duration::from_secs(2),
                },
                control,
                &cancel,
                move |event| {
                    if event["kind"] == "tool"
                        && let Some(tx) = ready_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                },
                move |outcome| {
                    let current = turn;
                    turn += 1;
                    async move {
                        if current == 0 {
                            assert_eq!(
                                outcome,
                                NativeTurnOutcome::Interrupted {
                                    partial_reply: "旧模型输出".into(),
                                    confirmed: true,
                                }
                            );
                            Ok(NativeNextTurn::Continue(codex_native_req(
                                "turn 2",
                                Some("gpt-5-mini"),
                                Some("high"),
                            )))
                        } else {
                            assert_eq!(
                                outcome,
                                NativeTurnOutcome::Completed {
                                    reply: "switched-ok".into(),
                                    message_id: None,
                                }
                            );
                            Ok(NativeNextTurn::Stop)
                        }
                    }
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx)
                    .await
                    .expect("ready timeout")
                    .expect("ready signal");
                assert!(sender.interrupt());
            }
        );
        res?;
        Ok(())
    }

    #[tokio::test]
    async fn native_loop_interrupt_timeout_marks_draining_and_returns_unconfirmed()
    -> anyhow::Result<()> {
        assert_eq!(STOP_CONFIRM_TIMEOUT, Duration::from_secs(5));
        let config = server(
            r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            if (method === 'thread/start') {
                return send({ id, result: { cwd: params.cwd, thread: { id: threadId, cwd: params.cwd, ephemeral: false } } });
            }
            if (method === 'turn/start') {
                const turn = { id: 'turn-1', status: 'inProgress', error: null };
                send({ id, result: { threadId, turn } });
                send({ method: 'turn/started', params: { threadId, turn } });
                send({
                    method: 'item/agentMessage/delta',
                    params: { threadId, turnId: 'turn-1', itemId: 'm-1', delta: '超时半截文本' },
                });
                send({
                    method: 'item/started',
                    params: {
                        threadId,
                        turnId: 'turn-1',
                        item: { id: 'cmd-hang', type: 'commandExecution', command: 'sleep 60', status: 'inProgress' },
                    },
                });
                return;
            }
            if (method === 'turn/interrupt') {
                // Ack interrupt RPC only; never send turn/completed.
                return send({ id, result: {} });
            }
            if (method === 'thread/unsubscribe') {
                return send({ id, result: {} });
            }
            assert.fail(`unexpected method ${method}`);
            "#,
        );
        let manager = Manager::default();
        let (first, first_lease) = manager
            .connect_session(config.clone(), Some(CodexPolicy::NativeDirect))
            .await?;
        drop(first_lease);
        let cancel = Cancellation::default();
        let (sender, control) = NativeTurnControl::channel();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events_sink = Arc::clone(&events);
        let dir = config.cwd.clone();
        let short_watchdog = TurnWatchdog {
            timeouts: ExecutionTimeouts::none(),
            stop_confirm: Duration::from_millis(250),
        };

        let (res, ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                config.clone(),
                &dir,
                codex_native_req("hang", None, None),
                AgentSession::New,
                None,
                short_watchdog,
                control,
                &cancel,
                move |event| {
                    if event["kind"] == "command"
                        && event["op"] == "codex:turn-1:item:cmd-hang"
                        && event["exit"].is_null()
                        && let Some(tx) = ready_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                    events_sink.lock().unwrap().push(event);
                },
                |outcome| async move {
                    assert_eq!(
                        outcome,
                        NativeTurnOutcome::Interrupted {
                            partial_reply: "超时半截文本".into(),
                            confirmed: false,
                        }
                    );
                    Ok(NativeNextTurn::Stop)
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx)
                    .await
                    .expect("ready timeout")
                    .expect("ready signal");
                assert!(sender.interrupt());
            }
        );
        res?;

        let recorded = events.lock().unwrap();
        assert!(
            recorded.iter().any(|e| {
                e["kind"] == "command"
                    && e["op"] == "codex:turn-1:item:cmd-hang"
                    && e["outcome"] == "cancelled"
                    && e["exit"] == 1
            }),
            "unfinished command must be settled as cancelled on timeout: {recorded:?}"
        );
        assert!(
            recorded
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["status"] == "unknown"),
            "{recorded:?}"
        );

        let (second, _second_lease) = manager
            .connect_session(config.clone(), Some(CodexPolicy::NativeDirect))
            .await?;
        assert!(
            !first.same_connection(&second),
            "timeout must mark server draining so next session rotates to a fresh app-server"
        );

        // Returning Continue after confirmed=false must fail fast instead of reusing the wedged thread.
        let (sender2, control2) = NativeTurnControl::channel();
        let (ready_tx2, ready_rx2) = oneshot::channel::<()>();
        let ready_tx2 = Arc::new(Mutex::new(Some(ready_tx2)));
        let (res2, ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                config,
                &dir,
                codex_native_req("hang-2", None, None),
                AgentSession::New,
                None,
                short_watchdog,
                control2,
                &cancel,
                move |event| {
                    if event["kind"] == "command"
                        && event["exit"].is_null()
                        && let Some(tx) = ready_tx2.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                },
                |outcome| async move {
                    assert!(matches!(
                        outcome,
                        NativeTurnOutcome::Interrupted {
                            confirmed: false,
                            ..
                        }
                    ));
                    Ok(NativeNextTurn::Continue(codex_native_req(
                        "should-not-run",
                        None,
                        None,
                    )))
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx2)
                    .await
                    .expect("ready 2 timeout")
                    .expect("ready 2 signal");
                assert!(sender2.interrupt());
            }
        );
        let err = res2.unwrap_err().to_string();
        assert!(err.contains("未能确认 Codex 轮次已停止"), "{err}");
        Ok(())
    }
}
