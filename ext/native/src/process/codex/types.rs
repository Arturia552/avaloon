use super::{EVENT_CAPACITY, manager::Connection};
use crate::process::{
    CodexPolicy, FRAME_LIMIT, RpcError, codex_command, codex_events::consistent_ids,
};
use anyhow::{Context, ensure};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, Weak},
};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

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

    pub(super) fn command(&self, policy: Option<CodexPolicy>) -> Command {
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
            Self::NotInstalled => f.write_str("未安装 Codex"),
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
    pub(super) received_at: i64,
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

    pub(super) fn matches(&self, route: &Route) -> bool {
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

pub(super) struct Subscriber {
    pub(super) queue: Arc<Mutex<VecDeque<Event>>>,
    pub(super) wake: mpsc::Sender<()>,
}

pub struct Subscription {
    pub(super) conn: Weak<Connection>,
    pub(super) queue: Arc<Mutex<VecDeque<Event>>>,
    pub(super) ready: mpsc::Receiver<()>,
}

impl Subscriber {
    pub(super) fn send(&self, event: Event) {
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

    pub(super) fn started_turn(&self, thread: &str) -> anyhow::Result<Option<String>> {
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
pub(super) enum Status {
    Starting,
    Ready,
    Closed(Error),
}

pub(super) struct Pending {
    pub(super) method: String,
    pub(super) writing: bool,
    pub(super) reply: oneshot::Sender<Result<Value, Error>>,
}

impl Pending {
    pub(super) fn fail(self, cause: Error) {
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

pub(super) struct Registry {
    pub(super) next_id: u64,
    pub(super) pending: HashMap<u64, Pending>,
    pub(super) subscribers: Vec<(Route, Subscriber)>,
    pub(super) last_active_at: Instant,
    pub(super) active_sessions: usize,
    pub(super) total_sessions: usize,
    pub(super) draining: bool,
}

impl Registry {
    pub(super) fn new(now: Instant) -> Self {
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

    pub(super) fn is_idle(&self) -> bool {
        self.active_sessions == 0 && self.pending.is_empty() && self.subscribers.is_empty()
    }
}

pub(super) enum Frame {
    Request(u64, Value),
    Initialized,
    Reply(Value),
}

pub(super) fn disconnected(error: impl fmt::Display) -> Error {
    Error::Disconnected(error.to_string())
}
