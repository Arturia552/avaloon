//! ACP session opening, restoring, forking, cancellation cleanup, and session metadata tracking.

use super::{
    options::SessionOptions,
    protocol::{
        ContextUsage, MIN_CLI_VERSION, Prompt, attach_board_mcp, emit_context_usage,
        emit_prompt_usage, emit_session_title, map_request_error, parse_context_usage,
        parse_session_title, parse_usage_command_available,
    },
    runner::{PromptWatchdog, SessionRunner, TurnControl},
    server::{Config, InFlight, Manager, SessionEvent, SessionLease, Subscription},
};
use super::super::{AgentSession, BoardMcpEndpoint, Cancellation};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

pub(crate) type EphemeralCleanup = Arc<dyn Fn(String) + Send + Sync>;

pub(super) const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const OPTIONS_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Default)]
pub(super) struct EarlySessionUpdates {
    pub(super) usage_command: Option<bool>,
    pub(super) session_titles: Vec<String>,
}

pub(super) struct OpenedSession {
    pub(super) id: String,
    pub(super) options: SessionOptions,
    pub(super) sub: Subscription,
    pub(super) system_prompt_injected: bool,
    pub(super) early: EarlySessionUpdates,
}

impl OpenedSession {
    fn finish(
        id: String,
        mut sub: Subscription,
        mut result: Value,
        mut early: EarlySessionUpdates,
        mut updated_config: Value,
    ) -> Self {
        for event in sub.drain_buffered() {
            apply_open_event(&mut early, &mut updated_config, event);
        }
        if !result["configOptions"].is_array() && updated_config.is_array() {
            result["configOptions"] = updated_config;
        }
        let mut options = SessionOptions::default();
        options.update(&result);
        Self {
            id,
            options,
            sub,
            system_prompt_injected: false,
            early,
        }
    }

    pub(super) fn into_runner<'a, E>(
        self,
        lease: &'a SessionLease,
        board_mcp: Option<BoardMcpEndpoint>,
        cancel: &'a Cancellation,
        control: Option<&'a mut TurnControl>,
        emit: E,
    ) -> (SessionRunner<'a, E>, SessionOptions, EarlySessionUpdates, bool) {
        let runner = SessionRunner {
            lease,
            id: self.id.clone(),
            sub: self.sub,
            board_mcp,
            cancel,
            control,
            watchdog: PromptWatchdog::disabled(),
            emit,
            meta: SessionMeta {
                thread: self.id,
                usage_command: self.early.usage_command,
                ..SessionMeta::default()
            },
            closed: false,
        };
        (
            runner,
            self.options,
            self.early,
            self.system_prompt_injected,
        )
    }

    pub(super) async fn close(self, lease: &SessionLease) -> String {
        drop(self.sub);
        let client = lease.client();
        if client.close_session(&self.id, CLOSE_TIMEOUT).await.is_err() {
            client.drain_when_idle();
        }
        self.id
    }
}


#[derive(Default)]
pub(super) struct SessionMeta {
    pub(super) usage_command: Option<bool>,
    pub(super) turn: Option<TurnUsage>,
    pub(super) query_unconfirmed: bool,
    thread: String,
    pub(super) last_session_title: Option<String>,
}

#[derive(Default)]
pub(super) struct TurnUsage {
    pub(super) options: SessionOptions,
    pub(super) native: Option<ContextUsage>,
    turn_id: Option<String>,
    pub(super) accept_untagged: bool,
    tagged: HashMap<String, ContextUsage>,
}

fn turn_id(value: &Value) -> Option<&str> {
    value["turnId"].as_str().filter(|id| !id.is_empty())
}

impl SessionMeta {
    pub(super) fn begin_turn(&mut self, options: &mut SessionOptions, fresh: bool) {
        self.turn = Some(TurnUsage {
            options: std::mem::take(options),
            accept_untagged: fresh,
            ..Default::default()
        });
    }

    pub(super) fn observe_activity(&mut self, update: &Value) {
        if let Some(turn) = &mut self.turn {
            turn.accept_untagged = true;
            if turn.turn_id.is_none()
                && let Some(id) = turn_id(update)
            {
                turn.turn_id = Some(id.to_owned());
            }
        }
    }

    pub(super) fn stamp(&self, event: &mut Value) {
        event["provider"] = json!("antigravity");
        event["thread"] = json!(self.thread);
        if let Some(turn) = &self.turn {
            event["turnId"] = json!(turn.turn_id);
            event["model"] = json!(turn.options.current_model);
        }
    }

    pub(super) fn emit_usage(
        &self,
        emit: &mut impl FnMut(Value),
        sample: Option<ContextUsage>,
        origin: &str,
        total: &Value,
    ) {
        emit_context_usage(
            &mut |mut event| {
                self.stamp(&mut event);
                emit(event);
            },
            sample,
            origin,
            total,
        );
    }

    pub(super) fn prompt_usage(&mut self, result: &Value, emit: &mut impl FnMut(Value)) {
        if let Some(turn) = &mut self.turn {
            let mut identified = false;
            if let Some(id) = turn_id(result) {
                if turn
                    .turn_id
                    .as_deref()
                    .is_some_and(|observed| observed != id)
                {
                    turn.native = None;
                }
                identified = turn.turn_id.is_none();
                turn.turn_id = Some(id.to_owned());
            }
            if let Some(id) = &turn.turn_id
                && let Some(sample) = turn.tagged.remove(id)
            {
                self.record_native(sample, emit);
            } else if identified && let Some(sample) = turn.native {
                self.emit_usage(emit, Some(sample), "usage_update", &Value::Null);
            }
        }
        emit_prompt_usage(result, &mut |mut event| {
            self.stamp(&mut event);
            event["sampledAt"] = result["sampledAt"].clone();
            emit(event);
        });
    }

    fn record_native(&mut self, sample: ContextUsage, emit: &mut impl FnMut(Value)) {
        let turn = self.turn.as_mut().expect("active prompt");
        if turn.native.is_some_and(|last| {
            last.sampled_at > sample.sampled_at
                || (last.used, last.size) == (sample.used, sample.size)
        }) {
            return;
        }
        turn.native = Some(sample);
        self.emit_usage(emit, Some(sample), "usage_update", &Value::Null);
    }

    fn sample(&self, update: &Value) -> Option<ContextUsage> {
        let turn = self.turn.as_ref()?;
        let model = update["modelId"]
            .as_str()
            .or_else(|| update["model"].as_str());
        if model.is_some_and(|m| Some(m) != turn.options.current_model.as_deref())
            || turn_id(update)
                .zip(turn.turn_id.as_deref())
                .is_some_and(|(a, b)| a != b)
        {
            return None;
        }
        parse_context_usage(update, update["sampledAt"].as_i64()?)
    }

    pub(super) fn emit_session_title(&mut self, emit: &mut impl FnMut(Value), title: String) {
        emit_session_title(emit, &mut self.last_session_title, title);
    }

    pub(super) fn handle_update(&mut self, update: &Value, emit: &mut impl FnMut(Value)) -> bool {
        match update["sessionUpdate"].as_str() {
            Some("available_commands_update") => {
                self.usage_command = Some(parse_usage_command_available(update));
                true
            }
            Some("usage_update") => {
                if let Some(sample) = self.sample(update)
                    && let Some(turn) = &mut self.turn
                {
                    if let Some(id) = turn_id(update)
                        && turn.turn_id.is_none()
                    {
                        turn.tagged.insert(id.to_owned(), sample);
                    } else if turn.accept_untagged || turn_id(update).is_some() {
                        turn.tagged.clear();
                        self.record_native(sample, emit);
                    }
                }
                true
            }
            Some("config_option_update") if self.turn.is_some() => {
                let turn = self.turn.as_mut().expect("active prompt");
                let previous = turn.options.current_model.clone();
                turn.options.update(update);
                if previous != turn.options.current_model {
                    turn.native = None;
                    turn.tagged.clear();
                    turn.accept_untagged = false;
                    emit(json!({"kind": "session_config", "model": turn.options.current_model}));
                }
                true
            }
            Some("session_info_update") => {
                if let Some(title) = parse_session_title(update) {
                    self.emit_session_title(emit, title);
                }
                true
            }
            _ => false,
        }
    }
}

pub(super) fn apply_open_event(
    early: &mut EarlySessionUpdates,
    config_options: &mut Value,
    event: SessionEvent,
) {
    let SessionEvent::Update(mut update) = event else {
        return;
    };
    match update["sessionUpdate"].as_str() {
        Some("available_commands_update") => {
            early.usage_command = Some(parse_usage_command_available(&update));
        }
        Some("session_info_update") => {
            if let Some(title) = parse_session_title(&update) {
                early.session_titles.push(title);
            }
        }
        Some("config_option_update") if update["configOptions"].is_array() => {
            *config_options = update["configOptions"].take();
        }
        _ => {}
    }
}

enum CancelOpenMode {
    New {
        on_ephemeral: Option<EphemeralCleanup>,
    },
    Fork {
        source: uuid::Uuid,
        on_ephemeral: Option<EphemeralCleanup>,
    },
    Restore {
        session_id: String,
    },
}

fn cancel_open(lease: &SessionLease, mut pending: InFlight, mode: CancelOpenMode) {
    if pending.try_cancel() {
        return;
    }
    let handle = super::super::runtime()
        .ok()
        .or_else(|| tokio::runtime::Handle::try_current().ok());
    let Some(handle) = handle else {
        return;
    };
    let lease = lease.retain();
    handle.spawn(async move {
        let Ok(result) = pending.wait(OPTIONS_TIMEOUT).await else {
            return;
        };
        if !result.is_object() {
            return;
        }
        let (sid, cleanup) = match mode {
            CancelOpenMode::New { on_ephemeral } => {
                let Some(id) = result["sessionId"]
                    .as_str()
                    .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                else {
                    return;
                };
                (id.to_owned(), on_ephemeral)
            }
            CancelOpenMode::Fork {
                source,
                on_ephemeral,
            } => {
                let Some(id) = result["sessionId"]
                    .as_str()
                    .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed != source))
                else {
                    return;
                };
                (id.to_owned(), on_ephemeral)
            }
            CancelOpenMode::Restore { session_id } => {
                if !result
                    .get("sessionId")
                    .is_none_or(|returned| returned == session_id.as_str())
                {
                    return;
                }
                (session_id, None)
            }
        };
        let client = lease.client();
        if client.close_session(&sid, CLOSE_TIMEOUT).await.is_err() {
            client.drain_when_idle();
        }
        drop(lease);
        if let Some(cleanup) = cleanup {
            cleanup(sid);
        }
    });
}

pub(super) async fn connect_session_cancellable(
    manager: &Manager,
    server: Config,
    cancel: &Cancellation,
) -> Result<SessionLease> {
    ensure!(!cancel.is_cancelled(), "已停止");
    tokio::select! {
        biased;
        _ = cancel.cancelled() => bail!("已停止"),
        lease = manager.connect_session(server) => Ok(lease?),
    }
}

async fn send_cancellable_open(
    lease: &SessionLease,
    method: &'static str,
    params: Value,
    cancel: &Cancellation,
    cancel_mode: CancelOpenMode,
) -> Result<Value> {
    ensure!(!cancel.is_cancelled(), "已停止");
    let (mut pending, frame) = lease
        .client()
        .prepare(method, params)
        .map_err(|err| map_request_error(method, err))?;
    let outcome = {
        let call = pending.call(frame, OPTIONS_TIMEOUT);
        tokio::pin!(call);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            result = &mut call => Some(result),
        }
    };
    let result = match outcome {
        Some(Ok(result)) => result,
        Some(Err(err)) => return Err(map_request_error(method, err)),
        None => {
            cancel_open(lease, pending, cancel_mode);
            bail!("已停止");
        }
    };
    ensure!(result.is_object(), "ACP 响应缺少有效 result");
    Ok(result)
}

pub(super) async fn open_new_session(
    lease: &SessionLease,
    cwd: &Path,
    system_prompt_append: Option<&str>,
    board_mcp: Option<&BoardMcpEndpoint>,
    cancel: &Cancellation,
    on_ephemeral: &Option<EphemeralCleanup>,
) -> Result<OpenedSession> {
    let mut params = json!({"cwd": cwd});
    if let Some(append) = system_prompt_append.filter(|s| !s.is_empty()) {
        params["_meta"] = json!({
            "antigravity": {
                "systemPrompt": {
                    "append": append
                }
            }
        });
    }
    attach_board_mcp(&mut params, board_mcp);
    let mut sub = lease
        .client()
        .subscribe_opening_with_board_mcp(board_mcp.is_some());
    let result = send_cancellable_open(
        lease,
        "session/new",
        params,
        cancel,
        CancelOpenMode::New {
            on_ephemeral: on_ephemeral.clone(),
        },
    )
    .await?;
    let id = result["sessionId"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .context("Antigravity 未返回预期的任务会话")?
        .to_owned();
    sub.bind_session(&id);
    Ok(OpenedSession::finish(
        id,
        sub,
        result,
        EarlySessionUpdates::default(),
        Value::Null,
    ))
}

async fn open_fork_session(
    lease: &SessionLease,
    cwd: &Path,
    source_id: &str,
    message_id: &str,
    board_mcp: Option<&BoardMcpEndpoint>,
    cancel: &Cancellation,
    on_ephemeral: &Option<EphemeralCleanup>,
) -> Result<OpenedSession> {
    let source =
        uuid::Uuid::parse_str(source_id).map_err(|_| anyhow!("Antigravity 任务会话 ID 无效"))?;
    let mut sub = lease
        .client()
        .subscribe_opening_with_board_mcp(board_mcp.is_some());
    let mut params = json!({
        "cwd": cwd,
        "sessionId": source_id,
        "_meta": {"jetbrains": {"air": {"fork": {"version": 1, "messageId": message_id}}}}
    });
    attach_board_mcp(&mut params, board_mcp);
    let result = send_cancellable_open(
        lease,
        "session/fork",
        params,
        cancel,
        CancelOpenMode::Fork {
            source,
            on_ephemeral: on_ephemeral.clone(),
        },
    )
    .await?;
    let forked = result["sessionId"]
        .as_str()
        .context("Antigravity 未返回分叉后的任务会话")?
        .to_owned();
    let forked_uuid = uuid::Uuid::parse_str(&forked)
        .map_err(|_| anyhow!("Antigravity 分叉返回的任务会话 ID 无效"))?;
    ensure!(
        forked_uuid != source,
        "Antigravity session/fork 未返回新的任务会话"
    );
    sub.bind_session(&forked);
    Ok(OpenedSession::finish(
        forked,
        sub,
        result,
        EarlySessionUpdates::default(),
        Value::Null,
    ))
}

pub(super) async fn open_restore_session(
    lease: &SessionLease,
    method: &'static str,
    cwd: &Path,
    id: &str,
    board_mcp: Option<&BoardMcpEndpoint>,
    cancel: &Cancellation,
) -> Result<OpenedSession> {
    ensure!(!cancel.is_cancelled(), "已停止");
    let mut sub = lease
        .client()
        .subscribe_session_with_board_mcp(id, board_mcp.is_some());
    let mut params = json!({
        "cwd": cwd,
        "sessionId": id
    });
    attach_board_mcp(&mut params, board_mcp);
    let (mut pending, frame) = lease
        .client()
        .prepare(method, params)
        .map_err(|err| map_request_error(method, err))?;
    let mut early = EarlySessionUpdates::default();
    let mut updated_config = Value::Null;
    let outcome = {
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let call = pending.call(frame, OPTIONS_TIMEOUT);
        tokio::pin!(call);
        let mut sub_open = true;
        loop {
            tokio::select! {
                biased;
                _ = &mut cancelled => break None,
                event = sub.recv(), if sub_open => match event {
                    Some(event) => apply_open_event(&mut early, &mut updated_config, event),
                    None => sub_open = false,
                },
                result = &mut call => break Some(result),
            }
        }
    };
    let result = match outcome {
        Some(Ok(result)) => result,
        Some(Err(err)) => return Err(map_request_error(method, err)),
        None => {
            cancel_open(
                lease,
                pending,
                CancelOpenMode::Restore {
                    session_id: id.to_owned(),
                },
            );
            bail!("已停止");
        }
    };
    ensure!(result.is_object(), "ACP 响应缺少有效 result");
    ensure!(
        result
            .get("sessionId")
            .is_none_or(|returned| returned == id),
        "Antigravity 未确认原任务会话"
    );
    Ok(OpenedSession::finish(
        id.to_owned(),
        sub,
        result,
        early,
        updated_config,
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "session open takes distinct call parameters"
)]
pub(super) async fn open_session(
    lease: &SessionLease,
    cwd: &Path,
    session: AgentSession<'_>,
    board_mcp: Option<&BoardMcpEndpoint>,
    fork_turn: Option<&str>,
    needs_image: bool,
    prompt: &Prompt,
    cancel: &Cancellation,
    on_ephemeral: &Option<EphemeralCleanup>,
) -> Result<OpenedSession> {
    let caps = lease.client().capabilities();
    ensure!(
        !needs_image || caps.antigravity.image,
        "Antigravity ACP 不支持图片"
    );
    ensure!(
        board_mcp.is_none() || caps.antigravity.mcp_http,
        "Antigravity ACP 不支持 HTTP MCP（缺少 mcpCapabilities.http），请升级 Antigravity CLI 至 >= {MIN_CLI_VERSION}"
    );
    match session {
        AgentSession::Resume { thread: id, .. } => {
            ensure!(
                uuid::Uuid::parse_str(id).is_ok(),
                "Antigravity 任务会话 ID 无效"
            );
            open_restore_session(lease, caps.restore_method(), cwd, id, board_mcp, cancel).await
        }
        AgentSession::Fork { thread: id, .. } => {
            ensure!(caps.fork, "Antigravity ACP 不支持 session/fork");
            let message_id = fork_turn
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .context("Antigravity 缺少回复 messageId，无法精确派生任务会话")?;
            open_fork_session(
                lease,
                cwd,
                id,
                message_id,
                board_mcp,
                cancel,
                on_ephemeral,
            )
            .await
        }
        AgentSession::New | AgentSession::Ephemeral => {
            let injected = caps.antigravity.system_prompt_append;
            let append = injected
                .then(|| prompt.session_new_system_prompt())
                .flatten();
            let mut opened = open_new_session(
                lease,
                cwd,
                append.as_deref(),
                board_mcp,
                cancel,
                on_ephemeral,
            )
            .await?;
            opened.system_prompt_injected = injected;
            Ok(opened)
        }
    }
}
