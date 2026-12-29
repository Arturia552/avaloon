use super::{
    IO_TIMEOUT, REPLY_TIMEOUT,
    client::Client,
    partial::{TurnWatchdog, confirmed_thread, not_started},
    types::{Config, Error, Frame, Registry, Status},
};
use crate::process::{
    AgentSession, BoardMcpEndpoint, Cancellation, Cli, CodexPolicy, Invocation, LifecyclePolicy,
    NativeNextTurn, NativeTurnControl, NativeTurnOutcome, NativeTurnRequest, RoleConfig,
    SessionPurpose, StopTarget, TaskControl, codex_policy::CodexRequest, trim_explicit_model,
};
use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, hash_map::Entry},
    future::Future,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tokio::{
    sync::{Notify, mpsc, watch},
    time::{Instant, timeout},
};

fn with_usage_model<'a>(
    model: Option<&'a str>,
    emit: &'a mut impl FnMut(Value),
) -> impl FnMut(Value) + 'a {
    move |mut event| {
        if let Some(model) = model
            && matches!(
                event["kind"].as_str(),
                Some("context_usage" | "usage" | "usage_partial")
            )
        {
            event["model"] = json!(model);
        }
        emit(event);
    }
}

#[derive(Clone, Copy)]
enum AcquireMode {
    Shared,
    Session,
}

pub(super) struct Connection {
    pub(super) status: watch::Sender<Status>,
    pub(super) instance: OnceLock<String>,
    pub(super) registry: Mutex<Registry>,
    pub(super) tx: mpsc::Sender<Frame>,
    pub(super) stop: Cancellation,
    pub(super) lifecycle: LifecyclePolicy,
    pub(super) lifecycle_notify: Notify,
    pub(super) created_at: Instant,
}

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
                if crate::process::instance_stopped(instance) {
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
        let runtime = crate::process::runtime().map_err(|e| Error::Startup(e.to_string()))?;
        let (client, lease, drained) = self.acquire_client((config, policy), &runtime, mode);
        if let Some(old) = drained {
            old.0.lifecycle_notify.notify_one();
        }
        client.ready().await?;
        Ok((client, lease))
    }

    pub(in crate::process) async fn execute(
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
    pub(super) async fn execute_with_watchdog(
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
        let validation = (|| -> anyhow::Result<()> {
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
            Ok(())
        })();
        let reply = async {
            validation.map_err(|e| not_started(task, e))?;
            ensure!(!cancel.is_cancelled(), "已停止");
            if persistent {
                emit(json!({"kind":"thread","thread":thread}));
            }
            let model = trim_explicit_model(request.turn["model"].as_str())
                .or_else(|| trim_explicit_model(result["model"].as_str()))
                .map(str::to_owned);
            client
                .run_turn(
                    thread,
                    request.turn,
                    IO_TIMEOUT,
                    watchdog,
                    control,
                    cancel,
                    &mut with_usage_model(model.as_deref(), &mut emit),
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
    pub(in crate::process) async fn execute_native_loop<F, Fut>(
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
        self.execute_turn_loop(
            config,
            CodexPolicy::NativeDirect,
            dir,
            initial,
            session,
            board_mcp,
            control,
            cancel,
            emit,
            on_turn_done,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "turn hot loop takes server config, policy, workspace dir, initial request, session mode, optional board MCP endpoint, native control, cancellation, event sink, and continuation callback"
    )]
    pub(in crate::process) async fn execute_turn_loop<F, Fut>(
        &self,
        config: Config,
        policy: CodexPolicy,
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
        self.execute_turn_loop_with_watchdog(
            config,
            policy,
            dir,
            initial,
            session,
            board_mcp,
            TurnWatchdog::for_session(SessionPurpose::Standard(policy)),
            control,
            cancel,
            emit,
            on_turn_done,
        )
        .await
    }

    #[allow(dead_code)]
    #[expect(
        clippy::too_many_arguments,
        reason = "internal native hot loop entry point injects watchdog thresholds for tests"
    )]
    pub(super) async fn execute_native_loop_with_watchdog<F, Fut>(
        &self,
        config: Config,
        dir: &Path,
        initial: NativeTurnRequest,
        session: AgentSession<'_>,
        board_mcp: Option<&BoardMcpEndpoint>,
        watchdog: TurnWatchdog,
        control: NativeTurnControl,
        cancel: &Cancellation,
        emit: impl FnMut(Value) + Send,
        on_turn_done: F,
    ) -> anyhow::Result<()>
    where
        F: FnMut(NativeTurnOutcome) -> Fut + Send,
        Fut: Future<Output = anyhow::Result<NativeNextTurn>> + Send,
    {
        self.execute_turn_loop_with_watchdog(
            config,
            CodexPolicy::NativeDirect,
            dir,
            initial,
            session,
            board_mcp,
            watchdog,
            control,
            cancel,
            emit,
            on_turn_done,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal turn hot loop entry point injects policy and watchdog thresholds"
    )]
    pub(super) async fn execute_turn_loop_with_watchdog<F, Fut>(
        &self,
        config: Config,
        policy: CodexPolicy,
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
        let initial_role = RoleConfig::try_from(initial.config)?;
        ensure!(
            initial_role.cli == Cli::Codex,
            "Codex 原生循环仅支持 codex 代理引擎"
        );
        let mut structured = initial.schema.is_some();
        let initial_inv = Invocation {
            dir,
            system_prompt: initial.system_prompt.as_deref(),
            prompt: &initial.prompt,
            schema: initial.schema.as_deref(),
            images: &initial.images,
        };
        let mut request = policy.request(&initial_role, &initial_inv, session, None, board_mcp)?;
        let (client, lease) = tokio::select! {
            _ = cancel.cancelled() => bail!("已停止"),
            result = self.connect_session(config, Some(policy)) => result?,
        };
        if policy.restricts_mcp() {
            let config = tokio::select! {
                _ = cancel.cancelled() => bail!("已停止"),
                result = client.request(
                    "config/read",
                    json!({"cwd":request.thread["cwd"]}),
                    IO_TIMEOUT,
                ) => result?,
            };
            request.disable_inherited_mcp(&config)?;
        }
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
        let validation = (|| -> anyhow::Result<()> {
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
            Ok(())
        })();
        let loop_result: anyhow::Result<()> = async {
            validation?;
            ensure!(!cancel.is_cancelled(), "已停止");
            if persistent {
                emit(json!({"kind":"thread","thread":thread}));
            }
            let mut turn_params = request.turn;
            let mut model = trim_explicit_model(result["model"].as_str()).map(str::to_owned);
            loop {
                ensure!(!cancel.is_cancelled(), "已停止");
                let requested =
                    trim_explicit_model(turn_params["model"].as_str()).map(str::to_owned);
                let mut outcome = client
                    .run_native_turn(
                        thread,
                        turn_params,
                        IO_TIMEOUT,
                        watchdog,
                        &mut control,
                        cancel,
                        &mut with_usage_model(requested.as_deref().or(model.as_deref()), &mut emit),
                    )
                    .await?;
                if requested.is_some()
                    && !matches!(
                        outcome,
                        NativeTurnOutcome::Interrupted {
                            transmitted: false,
                            ..
                        }
                    )
                {
                    model = requested;
                }
                if structured
                    && let NativeTurnOutcome::Interrupted { partial_reply, .. } = &mut outcome
                {
                    partial_reply.clear();
                }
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
                        structured = next_req.schema.is_some();
                        let next_inv = Invocation {
                            dir,
                            system_prompt: next_req.system_prompt.as_deref(),
                            prompt: &next_req.prompt,
                            schema: next_req.schema.as_deref(),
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
