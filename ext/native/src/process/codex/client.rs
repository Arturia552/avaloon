use super::{
    IO_TIMEOUT, MAX_REVERSE_REQUESTS, REPLY_TIMEOUT, STEER_TIMEOUT,
    manager::{Connection, SessionLease},
    partial::{
        NativeCodexPartial, TurnStopReason, TurnWatchdog, confirmed_thread,
        decline_approval_request, is_turn_activity, not_started, read_terminal_status,
        terminal_status,
    },
    types::{
        Config, Error, Event, Frame, Message, Pending, Registry, Route, Status, Subscriber,
        Subscription, disconnected,
    },
};
use crate::process::{
    Cancellation, CodexPolicy, IdleLifecycleDecision, JsonRpcReadError, LifecycleAction,
    LifecyclePolicy, NativeTurnCommand, NativeTurnControl, NativeTurnOutcome, ProcessTree,
    RpcError, StopTarget, TaskControl, TaskControlEvent, TaskInstruction, TimeoutKind,
    codex_events::{CodexTurn, consistent_ids, resolve_validator, turn_failure},
    codex_policy::CodexRequest,
    parse_jsonrpc_response, read_jsonrpc_frame, watch_lifecycle, write_frame,
};
use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::hash_map::Entry,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::BufReader,
    process::{ChildStdin, ChildStdout},
    sync::{Notify, mpsc, oneshot, watch},
    time::{Instant, timeout},
};

#[derive(Clone)]
pub struct Client(pub(super) Arc<Connection>);

pub(super) struct InFlight {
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

    pub(super) async fn call(
        &mut self,
        method: &str,
        frame: Frame,
        limit: Duration,
    ) -> Result<Value, Error> {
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

    pub(super) fn cancel_thread(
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
        crate::process::runtime()?.spawn(async move {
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

    pub(super) fn new(lifecycle: LifecyclePolicy) -> (Self, mpsc::Receiver<Frame>) {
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

    pub(super) async fn ready(&self) -> Result<(), Error> {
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

    pub(super) fn should_retire_locked(&self, registry: &Registry, now: Instant) -> bool {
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

    pub(super) fn close(&self, error: Error) {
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

    pub(super) fn prepare(&self, method: &str, params: Value) -> Result<(InFlight, Frame), Error> {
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

    pub(super) async fn unsubscribe(&self, thread: &str) {
        let _ = self
            .request(
                "thread/unsubscribe",
                json!({"threadId":thread}),
                Duration::from_secs(2),
            )
            .await;
    }

    pub(super) async fn read_terminal(
        &self,
        thread: &str,
        id: &str,
    ) -> Option<(&'static str, Value)> {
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

    pub(super) async fn run_turn(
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
                    if let Some(reply) =
                        turn.notify_at(&message.method, &message.params, message.received_at, emit)
                    {
                        return reply;
                    }
                }
            }
        };
        let mut polled_error = Value::Null;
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
                            if let Some((status, error)) = self.read_terminal(thread, id).await {
                                polled_error = error;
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
        turn.observe_failure(&polled_error);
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
        while !crate::process::instance_stopped(instance) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Some("interrupted")
    }

    pub(super) async fn interrupt(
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
                    turn.notify_at(&message.method, &message.params, message.received_at, emit);
                }
                "item/completed" if message.params["item"]["type"] == "commandExecution" => {
                    turn.notify(&message.method, &message.params, emit);
                }
                "error" if message.params["willRetry"] != true => {
                    turn.observe_failure(&message.params["error"]);
                }
                "turn/completed" => {
                    if let Some(status) = terminal_status(&message.params["turn"], thread, id) {
                        turn.observe_failure(&message.params["turn"]["error"]);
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
    pub(super) async fn run_native_turn(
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
                transmitted: false,
            });
        }
        params["threadId"] = json!(thread);
        let _cwd = params["cwd"].as_str().context("缺少任务工作目录")?;
        let validator = match params.get("outputSchema").cloned() {
            Some(schema) => {
                let resolve = resolve_validator(schema);
                tokio::pin!(resolve);
                let mut control_open = true;
                loop {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => bail!("已停止"),
                        cmd = control.recv(), if control_open => match cmd {
                            Some(NativeTurnCommand::Interrupt) => {
                                return Ok(NativeTurnOutcome::Interrupted {
                                    partial_reply: String::new(),
                                    confirmed: true,
                                    transmitted: false,
                                });
                            }
                            None => control_open = false,
                        },
                        result = &mut resolve => break Some(result?),
                    }
                }
            }
            None => None,
        };
        ensure!(!cancel.is_cancelled(), "已停止");
        if control.take_pending().is_some() {
            return Ok(NativeTurnOutcome::Interrupted {
                partial_reply: String::new(),
                confirmed: true,
                transmitted: false,
            });
        }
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
        let mut turn = CodexTurn::new(thread, id, validator);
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
                    if let Some(reply) =
                        turn.notify_at(&message.method, &message.params, message.received_at, emit)
                    {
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
                            transmitted: true,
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
                            transmitted: true,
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
                            turn.notify_at(
                                &message.method,
                                &message.params,
                                message.received_at,
                                emit,
                            );
                        }
                        "error" if message.params["willRetry"] != true => {
                            turn.observe_failure(&message.params["error"]);
                        }
                        "item/agentMessage/delta" => {
                            partial.observe(&message.method, &message.params);
                            if !turn.is_structured() {
                                turn.notify(&message.method, &message.params, emit);
                            }
                        }
                        "item/commandExecution/outputDelta"
                        | "item/started"
                        | "item/completed" => {
                            partial.observe(&message.method, &message.params);
                            turn.notify(&message.method, &message.params, emit);
                        }
                        "turn/completed" => {
                            if let Some(status) =
                                terminal_status(&message.params["turn"], thread, id)
                            {
                                turn.observe_failure(&message.params["turn"]["error"]);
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

    pub(super) async fn run(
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
                received_at: crate::state::now(),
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
