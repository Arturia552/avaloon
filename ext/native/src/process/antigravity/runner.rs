//! ACP turn execution loop, watchdog/control handling, native hot loop, options/usage queries,
//! and ephemeral conversation cleanup.

use super::{
    options::{
        DefaultOptionsContext, DefaultOptionsKey, ModelSelectOutcome, OptionsCachePolicy,
        SessionOptions, apply_effort_defaults, open_probe_session, snapshot_matches_target,
    },
    protocol::{
        ContextUsage, SchemaInstructionMode, StructuredReplyError, append_stopped, appends_stopped,
        attach_board_mcp, is_rpc_error, map_request_error, parse_context_usage,
        parse_structured_reply, parse_usage_command_available, parse_usage_report, prepare_prompt,
        prompt_stopped, user_blocks,
    },
    server::{Client, Config, Error, InFlight, Manager, SessionEvent, SessionLease, Subscription},
    session::{
        CLOSE_TIMEOUT, EphemeralCleanup, OPTIONS_TIMEOUT, OpenedSession, SessionMeta,
        connect_session_cancellable, open_new_session, open_session,
    },
    tool_call::{
        ToolCall, non_empty_str, push_unique, record_permission_cancelled, tool_progress,
    },
};
use super::super::{
    AgentSession, BoardMcpEndpoint, Cancellation, Cli, CodexPolicy, ExecutionTimeouts, FRAME_LIMIT,
    Invocation, NativeNextTurn, NativeTurnCommand, NativeTurnControl, NativeTurnOutcome,
    NativeTurnRequest, ProcessTree, RoleConfig, SessionPurpose, StopTarget, TaskControl,
    TaskControlEvent, TaskInstruction, TaskRunError, TimeoutKind, command_event::CommandOutcome,
};
use crate::prompts;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::Path,
    process::Command,
    time::Duration,
};
use tokio::time::timeout;

const GRACE: Duration = Duration::from_millis(500);
pub(super) const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const TURN_USAGE_TIMEOUT: Duration = Duration::from_secs(6);
const USAGE_UPDATE_GRACE: Duration = Duration::from_millis(50);
const REASONING_COALESCE_INTERVAL: Duration = Duration::from_millis(120);
const CLEAN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
pub(super) struct PromptWatchdog {
    pub(super) timeouts: ExecutionTimeouts,
    pub(super) stop_confirm: Duration,
}

impl PromptWatchdog {
    pub(super) fn for_session(purpose: SessionPurpose) -> Self {
        Self::for_session_with_timeouts(purpose, ExecutionTimeouts::agent())
    }

    pub(super) fn for_session_with_timeouts(purpose: SessionPurpose, mut timeouts: ExecutionTimeouts) -> Self {
        if matches!(
            purpose,
            SessionPurpose::Standard(CodexPolicy::Coordinator)
                | SessionPurpose::CandidateReview
                | SessionPurpose::Simplify
        ) {
            timeouts.silence = None;
        }
        Self {
            timeouts,
            stop_confirm: STOP_CONFIRM_TIMEOUT,
        }
    }

    pub(super) const fn disabled() -> Self {
        Self {
            timeouts: ExecutionTimeouts::none(),
            stop_confirm: STOP_CONFIRM_TIMEOUT,
        }
    }
}

#[derive(Default)]
pub(super) struct ReasoningAccumulator {
    buf: String,
    op: String,
    dirty: bool,
    last_emit: Option<std::time::Instant>,
}

impl ReasoningAccumulator {
    fn emit_current(&mut self, event: &mut impl FnMut(Value)) {
        if !self.buf.is_empty() {
            event(json!({
                "kind": "reasoning",
                "op": &self.op,
                "text": &self.buf,
            }));
        }
        self.dirty = false;
    }

    fn flush(&mut self, event: &mut impl FnMut(Value)) {
        if self.dirty {
            self.emit_current(event);
        }
    }

    fn reset(&mut self, event: &mut impl FnMut(Value)) {
        self.flush(event);
        self.buf.clear();
        self.op.clear();
        self.last_emit = None;
    }

    fn push(&mut self, chunk: &str, event: &mut impl FnMut(Value)) {
        if chunk.is_empty() {
            return;
        }
        if self.op.is_empty() {
            self.op = format!("acp-reasoning-{}", uuid::Uuid::new_v4());
            self.last_emit = None;
        }
        self.buf.push_str(chunk);
        self.dirty = true;
        let now = std::time::Instant::now();
        if self
            .last_emit
            .is_none_or(|t| now.duration_since(t) >= REASONING_COALESCE_INTERVAL)
        {
            self.emit_current(event);
            self.last_emit = Some(now);
        }
    }
}


pub(super) struct TurnControl {
    channel: TaskControl,
    dir: std::path::PathBuf,
    prompt_sent: bool,
    state: ControlState,
    outstanding: Vec<InFlight>,
    missing_terminal: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ControlState {
    Idle,
    AppendingBoard,
    Appending,
    Closing,
    WaitingForStop,
    Stopped,
}

impl TurnControl {
    fn defer_board(&mut self) {
        self.channel.report(TaskControlEvent::Deferred);
        self.state = ControlState::Idle;
    }

    fn track_append(&mut self, pending: InFlight) {
        if !pending.try_cancel() {
            self.outstanding.push(pending);
        }
    }

    fn finish(mut self) {
        if self.state == ControlState::Stopped {
            self.channel.report(TaskControlEvent::StopConfirmed);
        }
    }
}


enum AppendOutcome {
    Sent(InFlight),
    Deferred,
    FallbackToInterrupt,
    Cancelled,
}

pub(super) struct PromptEventState<'a> {
    pub(super) cwd: &'a Path,
    pub(super) structured: bool,
    pub(super) auto_review_supported: bool,
    pub(super) reply: String,
    pub(super) commentary: Vec<String>,
    pub(super) message_id: Option<String>,
    pub(super) received: bool,
    pub(super) calls: HashMap<String, ToolCall>,
    pub(super) reasoning: ReasoningAccumulator,
}

impl PromptEventState<'_> {
    fn flush_commentary(&mut self, emit: &mut impl FnMut(Value)) {
        let text = std::mem::take(&mut self.reply);
        self.message_id = None;
        if !text.is_empty() {
            emit(json!({"kind": "message_reset"}));
        }
        if !self.structured {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                self.commentary.push(trimmed.to_owned());
                emit(json!({
                    "kind": "commentary",
                    "op": format!("acp-commentary-{}", uuid::Uuid::new_v4()),
                    "text": trimmed,
                }));
            }
        }
    }

    fn partial_reply(&self) -> String {
        let tail = self.reply.trim();
        if self.commentary.is_empty() {
            return tail.to_owned();
        }
        let mut out = self.commentary.join("\n\n");
        if !tail.is_empty() {
            out.push_str("\n\n");
            out.push_str(tail);
        }
        out
    }

    pub(super) fn handle(
        &mut self,
        emit: &mut impl FnMut(Value),
        meta: &mut SessionMeta,
        event: SessionEvent,
    ) {
        match event {
            SessionEvent::PermissionCancelled(perm_params) => {
                if let Some(progress) = record_permission_cancelled(
                    &mut self.calls,
                    &perm_params,
                    self.cwd,
                    self.auto_review_supported,
                ) {
                    emit(progress);
                }
            }
            SessionEvent::Update(mut update) => {
                if meta.handle_update(&update, emit) {
                    return;
                }
                let kind = update["sessionUpdate"].as_str();
                if matches!(
                    kind,
                    Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call")
                ) {
                    meta.observe_activity(&update);
                    if !self.received {
                        self.received = true;
                        let mut received = json!({"kind": "turn_received"});
                        meta.stamp(&mut received);
                        emit(received);
                    }
                }
                if matches!(kind, Some("tool_call" | "tool_call_update")) {
                    if kind == Some("tool_call") {
                        self.reasoning.reset(emit);
                        self.flush_commentary(emit);
                    }
                    for progress in tool_progress(&mut self.calls, &update, self.cwd) {
                        emit(progress);
                    }
                    return;
                }
                if update["content"]["type"] == "text"
                    && let Some(text) = update["content"]["text"].as_str()
                {
                    if kind == Some("agent_message_chunk") {
                        self.reasoning.reset(emit);
                        if let Some(value) = update.get("messageId")
                            && self.message_id.as_deref() != non_empty_str(value)
                        {
                            self.flush_commentary(emit);
                            self.message_id = non_empty_str(value).map(str::to_owned);
                        }
                        self.reply.push_str(text);
                        if !text.is_empty() {
                            emit(json!({
                                "kind": "message_delta",
                                "delta": text,
                            }));
                        }
                        if !self.structured {
                            return;
                        }
                        update
                            .as_object_mut()
                            .expect("message chunk")
                            .remove("sampledAt");
                    } else if kind == Some("agent_thought_chunk") {
                        self.reasoning.push(text, emit);
                        return;
                    }
                }
                emit(json!({ "kind": "acp", "update": update }));
            }
        }
    }
}

pub(super) struct SessionRunner<'a, E> {
    pub(super) lease: &'a SessionLease,
    pub(super) id: String,
    pub(super) sub: Subscription,
    pub(super) board_mcp: Option<BoardMcpEndpoint>,
    pub(super) cancel: &'a Cancellation,
    pub(super) control: Option<&'a mut TurnControl>,
    pub(super) watchdog: PromptWatchdog,
    pub(super) emit: E,
    pub(super) meta: SessionMeta,
    pub(super) closed: bool,
}

impl<E> SessionRunner<'_, E> {
    fn client(&self) -> &Client {
        self.lease.client()
    }

    fn close_attempted(&self) -> bool {
        self.closed
            || self.control.as_ref().is_some_and(|control| {
                matches!(
                    control.state,
                    ControlState::Closing | ControlState::WaitingForStop | ControlState::Stopped
                )
            })
    }

    pub(super) async fn close(self) {
        if self.close_attempted() {
            return;
        }
        drop(self.sub);
        let client = self.lease.client();
        if client.close_session(&self.id, CLOSE_TIMEOUT).await.is_err() {
            client.drain_when_idle();
        }
    }
}

impl<E: FnMut(Value)> SessionRunner<'_, E> {
    fn emit_session_title(&mut self, title: String) {
        self.meta.emit_session_title(&mut self.emit, title);
    }

    fn apply_meta_event(&mut self, config_options: &mut Value, event: SessionEvent) {
        let SessionEvent::Update(mut update) = event else {
            return;
        };
        if !self.meta.handle_update(&update, &mut self.emit)
            && update["sessionUpdate"] == "config_option_update"
            && update["configOptions"].is_array()
        {
            *config_options = update["configOptions"].take();
        }
    }

    async fn wait_for_usage_command(&mut self) -> Result<()> {
        let cancel = self.cancel;
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let deadline = tokio::time::sleep_until(tokio::time::Instant::now() + OPTIONS_TIMEOUT);
        tokio::pin!(deadline);
        while self.meta.usage_command.is_none() {
            let event = tokio::select! {
                biased;
                _ = &mut cancelled => bail!("已停止"),
                _ = &mut deadline => {
                    return Err(anyhow::Error::new(Error::Timeout)
                        .context("等待 Antigravity /usage 命令超时"));
                }
                event = self.sub.recv() => event.context("Antigravity ACP 输出提前结束")?,
            };
            if let SessionEvent::Update(update) = event
                && update["sessionUpdate"] == "available_commands_update"
            {
                self.meta.usage_command = Some(parse_usage_command_available(&update));
            }
        }
        ensure!(
            self.meta.usage_command == Some(true),
            "Antigravity ACP 未提供 /usage"
        );
        Ok(())
    }

    async fn cancel_prompt_silent(&mut self, pending: &mut InFlight) {
        if pending.try_cancel() {
            return;
        }
        let _ = timeout(
            GRACE,
            self.client()
                .notify("session/cancel", json!({"sessionId": self.id})),
        )
        .await;
        self.meta.query_unconfirmed = !pending.wait(GRACE).await.as_ref().is_ok_and(prompt_stopped);
    }

    async fn query_usage(&mut self, limit: Duration) -> Result<(Value, Option<ContextUsage>)> {
        ensure!(!self.cancel.is_cancelled(), "已停止");
        let until = tokio::time::Instant::now() + limit;
        let params = json!({"sessionId": self.id, "prompt": [{"type": "text", "text": "/usage"}]});
        let (mut pending, frame) = self
            .client()
            .prepare("session/prompt", params)
            .map_err(|err| map_request_error("session/prompt", err))?;
        let send_res = {
            let send = pending.send(frame);
            tokio::pin!(send);
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => None,
                res = tokio::time::timeout_at(until, &mut send) => Some(res),
            }
        };
        match send_res {
            Some(Ok(Ok(()))) => {}
            Some(Ok(Err(err))) => return Err(map_request_error("session/prompt", err)),
            Some(Err(_)) => {
                self.cancel_prompt_silent(&mut pending).await;
                return Err(anyhow::Error::new(Error::Timeout)
                    .context("Antigravity session/prompt 请求超时"));
            }
            None => {
                self.cancel_prompt_silent(&mut pending).await;
                bail!("已停止");
            }
        }
        let mut text = String::new();
        let mut report_time = None;
        // Untagged command notifications can fill a gap but cannot replace a business sample.
        if let Some(turn) = &mut self.meta.turn {
            turn.accept_untagged = turn.native.is_none();
        }
        let cancel = self.cancel;
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let deadline = tokio::time::sleep_until(until);
        tokio::pin!(deadline);
        let mut sub_open = true;
        let mut handle = |meta: &mut SessionMeta, emit: &mut E, event: SessionEvent| {
            let SessionEvent::Update(update) = event else {
                return;
            };
            if update["sessionUpdate"] == "agent_message_chunk"
                && update["content"]["type"] == "text"
                && let Some(chunk) = update["content"]["text"].as_str()
                && text.len() < FRAME_LIMIT
            {
                if text.is_empty() {
                    report_time = update["sampledAt"].as_i64();
                }
                text.push_str(chunk);
            } else {
                meta.handle_update(&update, emit);
            }
        };
        let result = loop {
            tokio::select! {
                biased;
                _ = &mut cancelled => {
                    self.cancel_prompt_silent(&mut pending).await;
                    bail!("已停止");
                }
                _ = &mut deadline => {
                    self.cancel_prompt_silent(&mut pending).await;
                    return Err(anyhow::Error::new(Error::Timeout)
                        .context("Antigravity session/prompt 请求超时"));
                }
                event = self.sub.recv(), if sub_open => match event {
                    Some(event) => handle(&mut self.meta, &mut self.emit, event),
                    None => sub_open = false,
                },
                res = pending.recv() => {
                    break res.map_err(|err| map_request_error("session/prompt", err))?;
                }
            }
        };
        for event in self.sub.drain_buffered() {
            handle(&mut self.meta, &mut self.emit, event);
        }
        ensure!(result.is_object(), "ACP 响应缺少有效 result");
        ensure!(
            result["stopReason"] == "end_turn" && text.len() <= FRAME_LIMIT,
            "Antigravity /usage 未完成"
        );
        let data = parse_usage_report(&text)?;
        let context = report_time.and_then(|time| parse_context_usage(&data["context"], time));
        Ok((data, context))
    }

    async fn request_options(&mut self, method: &str, params: Value) -> Result<Value> {
        ensure!(!self.cancel.is_cancelled(), "已停止");
        let (mut pending, frame) = self
            .client()
            .prepare(method, params)
            .map_err(|err| map_request_error(method, err))?;
        let mut updated = Value::Null;
        let outcome = {
            let cancel = self.cancel;
            let cancelled = cancel.cancelled();
            tokio::pin!(cancelled);
            let call = pending.call(frame, OPTIONS_TIMEOUT);
            tokio::pin!(call);
            let mut sub_open = true;
            loop {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => break None,
                    event = self.sub.recv(), if sub_open => match event {
                        Some(event) => self.apply_meta_event(&mut updated, event),
                        None => sub_open = false,
                    },
                    result = &mut call => break Some(result),
                }
            }
        };
        let mut result = match outcome {
            Some(Ok(result)) => result,
            Some(Err(err)) => return Err(map_request_error(method, err)),
            None => bail!("已停止"),
        };
        for event in self.sub.drain_buffered() {
            self.apply_meta_event(&mut updated, event);
        }
        ensure!(result.is_object(), "ACP 响应缺少有效 result");
        if !result["configOptions"].is_array() && updated.is_array() {
            result["configOptions"] = updated;
        }
        Ok(result)
    }

    async fn restore_active(&mut self, method: &str, cwd: &Path) -> Result<Value> {
        let mut params = json!({
            "cwd": cwd,
            "sessionId": self.id
        });
        attach_board_mcp(&mut params, self.board_mcp.as_ref());
        let result = self.request_options(method, params).await?;
        ensure!(
            result
                .get("sessionId")
                .is_none_or(|returned| returned == self.id.as_str()),
            "Antigravity 未确认原任务会话"
        );
        Ok(result)
    }

    async fn refresh_options(&mut self, cwd: &Path, options: &mut SessionOptions) -> Result<()> {
        if let Some(method) = self.client().capabilities().refresh_method() {
            match self.restore_active(method, cwd).await {
                Ok(result) => options.update(&result),
                // Some CLIs only allow restoring an inactive session; never swallow disconnects/timeouts.
                Err(error) if is_rpc_error(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub(super) async fn select_model(
        &mut self,
        cwd: &Path,
        options: &mut SessionOptions,
        model: Option<&str>,
    ) -> Result<ModelSelectOutcome> {
        let Some(model) = model else {
            return Ok(ModelSelectOutcome::Unchanged);
        };
        if options.has_models && !options.models.iter().any(|item| item.id == model) {
            options.efforts.clear();
            return Ok(ModelSelectOutcome::Unchanged);
        }
        if options.current_model.as_deref() == Some(model) {
            return Ok(ModelSelectOutcome::Unchanged);
        }
        let (method, params) = match &options.model_config {
            Some(key) => (
                "session/set_config_option",
                json!({"sessionId": self.id, "configId": key, "value": model}),
            ),
            None => (
                "session/set_model",
                json!({"sessionId": self.id, "modelId": model}),
            ),
        };
        let result = self.request_options(method, params).await?;
        let refreshed_config = result["configOptions"].is_array();
        options.current_effort = None;
        options.update(&result);
        if !refreshed_config {
            self.refresh_options(cwd, options).await?;
        }
        options.current_model = Some(model.to_owned());
        Ok(ModelSelectOutcome::Switched { refreshed_config })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "session configure takes distinct cwd, options, role, session mode, ephemeral tracking, and default-options cache context"
    )]
    async fn configure(
        &mut self,
        cwd: &Path,
        options: &mut SessionOptions,
        config: &RoleConfig,
        session: AgentSession<'_>,
        ephemeral: &mut Vec<String>,
        on_ephemeral: &Option<EphemeralCleanup>,
        options_cache: Option<DefaultOptionsContext<'_>>,
    ) -> Result<()> {
        let lease = self.lease;
        let cancel = self.cancel;
        let resumed = matches!(
            session,
            AgentSession::Resume { .. } | AgentSession::Fork { .. }
        );
        let (reset_model, reset_effort, previous_model) = match session {
            AgentSession::Resume {
                model_override,
                effort_override,
                session_model,
                ..
            }
            | AgentSession::Fork {
                model_override,
                effort_override,
                session_model,
                ..
            } => (
                model_override && config.model().is_none(),
                effort_override && config.effort().is_none(),
                session_model,
            ),
            AgentSession::Ephemeral | AgentSession::New => (false, false, None),
        };
        let missing_model = config.model().is_some() && !options.has_models;
        if options.has_models {
            options.validate_model(config.model())?;
        }
        let options_cache = if matches!(session, AgentSession::New) {
            if let Some(ctx) = options_cache
                && options.is_cacheable_default_snapshot()
            {
                ctx.cache.put_if_current(ctx.generation, ctx.key, options);
            }
            None
        } else {
            options_cache
        };
        let options_cache = options_cache.as_ref();
        let mut checked_cache = false;
        let mut cached_defaults = if resumed && (reset_model || missing_model) {
            checked_cache = true;
            options_cache.and_then(|ctx| ctx.cache.get(&ctx.key))
        } else {
            None
        };
        let allow_rpc_fallback = !reset_model && !reset_effort;
        let mut probe = if resumed && (reset_model || missing_model) && cached_defaults.is_none() {
            open_probe_session(
                lease,
                cwd,
                cancel,
                ephemeral,
                on_ephemeral,
                allow_rpc_fallback,
                options_cache,
            )
            .await?
        } else {
            None
        };
        let result = async {
            let mut model = config.model().map(str::to_owned);
            let mut effort = config.effort().map(str::to_owned);
            let initial_defaults = probe
                .as_ref()
                .map(|(_, defaults)| defaults)
                .or(cached_defaults.as_ref());
            if let Some(defaults) = initial_defaults {
                if reset_model {
                    model = Some(
                        defaults
                            .current_model
                            .as_deref()
                            .context("Antigravity 未返回 CLI 默认模型")?
                            .to_owned(),
                    );
                }
                if !options.has_models {
                    options.models.clone_from(&defaults.models);
                    options.model_config.clone_from(&defaults.model_config);
                    options.has_models = defaults.has_models;
                }
            }
            let switching_different_model = model.as_deref().is_some_and(|target| {
                options
                    .current_model
                    .as_deref()
                    .or(previous_model)
                    .is_some_and(|prev| prev != target)
            });
            let select_outcome = self.select_model(cwd, options, model.as_deref()).await?;
            if options.has_models || !resumed {
                options.validate_model(model.as_deref())?;
            }
            if options.current_model.is_none() {
                options.current_model = previous_model.map(str::to_owned);
            }
            let effort_reset_by_model_switch = matches!(
                select_outcome,
                ModelSelectOutcome::Switched {
                    refreshed_config: true
                }
            ) && options.current_effort.is_some()
                && switching_different_model;
            if reset_effort && !effort_reset_by_model_switch && options.current_model.is_none() {
                self.refresh_options(cwd, options).await?;
            }
            let need_default_effort = reset_effort
                && !effort_reset_by_model_switch
                && (!options.has_efforts || !options.efforts.is_empty());
            let need_missing_effort = effort.is_some() && !options.has_efforts;
            if resumed && (need_default_effort || need_missing_effort) {
                if probe.is_none() && !checked_cache {
                    cached_defaults = options_cache.and_then(|ctx| ctx.cache.get(&ctx.key));
                }
                let mut cached_match = if probe.is_none() {
                    cached_defaults.take().filter(|defaults| {
                        let target = options.current_model.as_deref().or(defaults.single_model());
                        snapshot_matches_target(defaults, target)
                    })
                } else {
                    None
                };
                if let Some(defaults) = cached_match.as_mut() {
                    let target = options.current_model.as_deref().or(defaults.single_model());
                    if defaults.has_models {
                        defaults.validate_model(target)?;
                    }
                    let target_known = target.is_some();
                    apply_effort_defaults(
                        options,
                        defaults,
                        target_known,
                        need_default_effort,
                        &mut effort,
                    )?;
                } else {
                    if probe.is_none() {
                        probe = open_probe_session(
                            lease,
                            cwd,
                            cancel,
                            ephemeral,
                            on_ephemeral,
                            allow_rpc_fallback,
                            options_cache,
                        )
                        .await?;
                    }
                    if let Some((probe_runner, defaults)) = &mut probe {
                        let single_model = defaults.single_model().map(str::to_owned);
                        let target = options.current_model.as_deref().or(single_model.as_deref());
                        if defaults.has_models {
                            defaults.validate_model(target)?;
                        }
                        probe_runner.select_model(cwd, defaults, target).await?;
                        let target_known = target.is_some();
                        apply_effort_defaults(
                            options,
                            defaults,
                            target_known,
                            need_default_effort,
                            &mut effort,
                        )?;
                    }
                }
            }
            if options.has_efforts || !resumed {
                options.validate_effort(effort.as_deref())?;
            }
            if let Some(effort) = effort.as_deref() {
                let key = options.effort_config.as_deref().unwrap_or("thought_level");
                let result = self
                    .request_options(
                        "session/set_config_option",
                        json!({"sessionId": self.id, "configId": key, "value": effort}),
                    )
                    .await?;
                options.update(&result);
                if options.has_efforts {
                    options.validate_effort(Some(effort))?;
                }
            }
            Ok(())
        }
        .await;
        if let Some((probe_runner, _)) = probe {
            probe_runner.close().await;
        }
        result
    }

    async fn cancel_prompt(&mut self, pending: &mut InFlight, limit: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + limit;
        timeout(
            limit,
            self.client()
                .notify("session/cancel", json!({"sessionId": self.id})),
        )
        .await
        .map_err(|_| map_request_error("session/cancel", Error::Timeout))?
        .map_err(|err| map_request_error("session/cancel", err))?;
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let result = pending
            .wait(remaining)
            .await
            .map_err(|err| map_request_error("session/prompt", err))?;
        ensure!(prompt_stopped(&result), "Antigravity 未确认停止");
        self.meta.prompt_usage(&result, &mut self.emit);
        Ok(())
    }

    async fn abort_prompt_on_timeout(
        &mut self,
        prompt_pending: &mut InFlight,
        prompt_completed: Option<Value>,
        append_pending: Option<InFlight>,
        kind: TimeoutKind,
    ) -> anyhow::Error {
        let detail = kind.describe("Antigravity 轮次");
        if let Some(append) = append_pending {
            let control = self.control.as_mut().expect("active task");
            control.track_append(append);
            if control.state == ControlState::AppendingBoard {
                control.defer_board();
            }
        }
        let stop_confirmed = if self
            .control
            .as_ref()
            .is_some_and(|control| control.state == ControlState::Appending)
        {
            let _ = self
                .interrupt_prompt(prompt_pending, prompt_completed)
                .await;
            self.control.as_ref().expect("active task").state == ControlState::Stopped
        } else {
            prompt_pending.try_cancel()
                || self
                    .cancel_prompt(prompt_pending, self.watchdog.stop_confirm)
                    .await
                    .is_ok()
        };
        if stop_confirmed {
            anyhow!("{detail}，已取消当前轮次")
        } else {
            anyhow!("{detail}，且未能确认 Antigravity 轮次已停止")
        }
    }

    async fn append_prompt(
        &mut self,
        instruction: TaskInstruction,
        original: &InFlight,
    ) -> AppendOutcome {
        let caps = self.client().capabilities().antigravity;
        let control = self.control.as_mut().expect("active task");
        let (prompt, images) = match instruction {
            TaskInstruction::AppendBoard { prompt } => {
                if caps.steer
                    && let Some(pending) = original.try_append_board(json!({
                        "sessionId": self.id, "prompt": [{"type": "text", "text": prompt}]
                    }))
                {
                    control.state = ControlState::AppendingBoard;
                    return AppendOutcome::Sent(pending);
                }
                return AppendOutcome::Deferred;
            }
            TaskInstruction::Append { prompt, images } => (prompt, images),
            TaskInstruction::Interrupt => return AppendOutcome::FallbackToInterrupt,
        };
        if !caps.steer || (!images.is_empty() && !caps.image) {
            return AppendOutcome::FallbackToInterrupt;
        }
        let dir = control.dir.clone();
        let blocks = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return AppendOutcome::Cancelled,
            res = tokio::task::spawn_blocking(move || user_blocks(&dir, &prompt, &images)) => {
                match res {
                    Ok(Ok(blocks)) => blocks,
                    _ => return AppendOutcome::FallbackToInterrupt,
                }
            }
        };
        if self.cancel.is_cancelled() {
            return AppendOutcome::Cancelled;
        }
        let mut params = json!({"sessionId": self.id});
        params["prompt"] = Value::Array(blocks);
        let Ok((mut pending, frame)) = self.client().prepare("session/prompt", params) else {
            return AppendOutcome::FallbackToInterrupt;
        };
        self.control.as_mut().expect("active task").state = ControlState::Appending;
        let outcome = {
            let send = pending.send(frame);
            tokio::pin!(send);
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return AppendOutcome::Cancelled,
                res = timeout(CONTROL_TIMEOUT, &mut send) => res,
            }
        };
        match outcome {
            Ok(Ok(())) => AppendOutcome::Sent(pending),
            _ => AppendOutcome::FallbackToInterrupt,
        }
    }

    async fn interrupt_prompt(
        &mut self,
        prompt_pending: &mut InFlight,
        completed: Option<Value>,
    ) -> Result<Value> {
        let client = self.lease.client();
        let control = self.control.as_mut().expect("active task");
        control.channel.report(TaskControlEvent::WaitingForStop);
        control.state = ControlState::WaitingForStop;
        let limit = self.watchdog.stop_confirm;
        let _ = timeout(
            limit,
            client.notify("session/cancel", json!({"sessionId": self.id})),
        )
        .await;
        // InFlight::wait removes the request on timeout. Keep recv alive through close.
        let terminals = async {
            let original = match completed {
                Some(value) => Some(value),
                None if prompt_pending.try_cancel() => None,
                None => match prompt_pending.recv().await {
                    Ok(value) => Some(value),
                    Err(_) => return false,
                },
            };
            if let Some(value) = original {
                if !prompt_stopped(&value) {
                    return false;
                }
                self.meta.prompt_usage(&value, &mut self.emit);
            }
            !control.missing_terminal && appends_stopped(&mut control.outstanding).await
        };
        tokio::pin!(terminals);
        let first = timeout(limit, &mut terminals).await;
        if !matches!(first, Ok(true)) {
            control.channel.report(TaskControlEvent::StopUnconfirmed);
        }
        let closed = matches!(
            client.close_session(&self.id, CLOSE_TIMEOUT).await,
            Ok(true)
        );
        if closed
            || matches!(first, Ok(true))
            || (first.is_err() && matches!(timeout(limit, &mut terminals).await, Ok(true)))
        {
            control.state = ControlState::Stopped;
            bail!("已停止");
        }
        client.drain_when_idle();
        bail!("未能确认 Antigravity 轮次已停止")
    }

    async fn settle_board_appends(&mut self) -> Result<()> {
        if self.close_attempted() {
            return Ok(());
        }
        let Some(control) = &mut self.control else {
            return Ok(());
        };
        if control.outstanding.is_empty() && !control.missing_terminal {
            return Ok(());
        }
        let limit = if self.cancel.is_cancelled() || control.missing_terminal {
            Duration::ZERO
        } else {
            self.watchdog.stop_confirm
        };
        let terminals = appends_stopped(&mut control.outstanding);
        tokio::pin!(terminals);
        let first = timeout(limit, &mut terminals).await;
        if !control.missing_terminal && matches!(first, Ok(true)) {
            return Ok(());
        }
        control.state = ControlState::Closing;
        let client = self.lease.client();
        if matches!(
            client.close_session(&self.id, CLOSE_TIMEOUT).await,
            Ok(true)
        ) || (!control.missing_terminal
            && first.is_err()
            && matches!(timeout(limit, &mut terminals).await, Ok(true)))
        {
            return Ok(());
        }
        client.drain_when_idle();
        Err(TaskRunError::RecheckStop.into())
    }

    async fn prompt(
        &mut self,
        prompt: Vec<Value>,
        cwd: &Path,
        structured: bool,
    ) -> Result<(String, Option<String>)> {
        ensure!(!self.cancel.is_cancelled(), "已停止");
        let mut params = json!({"sessionId": self.id});
        params["prompt"] = Value::Array(prompt);
        let (mut prompt_pending, prompt_frame) = self
            .client()
            .prepare("session/prompt", params)
            .map_err(|err| map_request_error("session/prompt", err))?;
        let send_res = {
            let send = prompt_pending.send(prompt_frame);
            tokio::pin!(send);
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => None,
                res = &mut send => Some(res),
            }
        };
        match send_res {
            Some(Ok(())) => {
                if let Some(control) = &mut self.control {
                    control.prompt_sent = true;
                }
            }
            Some(Err(err)) => return Err(map_request_error("session/prompt", err)),
            None => {
                if !prompt_pending.try_cancel() {
                    let _ = self
                        .cancel_prompt(&mut prompt_pending, self.watchdog.stop_confirm)
                        .await;
                }
                bail!("已停止");
            }
        }
        let mut events = PromptEventState {
            cwd,
            structured,
            auto_review_supported: self.client().capabilities().antigravity.auto_review,
            reply: String::new(),
            commentary: Vec::new(),
            message_id: None,
            received: false,
            calls: HashMap::new(),
            reasoning: ReasoningAccumulator::default(),
        };
        let cancel = self.cancel;
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let turn_start = tokio::time::Instant::now();
        let total_deadline = self
            .watchdog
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
            self.watchdog
                .timeouts
                .silence
                .and_then(|limit| turn_start.checked_add(limit))
                .unwrap_or(turn_start),
        );
        tokio::pin!(silence_sleep);
        let mut silence_armed = self
            .watchdog
            .timeouts
            .silence
            .and_then(|limit| turn_start.checked_add(limit))
            .is_some();
        let append_timer = tokio::time::sleep_until(tokio::time::Instant::now());
        tokio::pin!(append_timer);
        let mut append_pending: Option<InFlight> = None;
        let mut prompt_completed: Option<Value> = None;
        let mut sub_open = true;
        let mut timed_out = false;
        let result: Result<Value> = loop {
            let state = self.control.as_ref().map(|control| control.state);
            tokio::select! {
                biased;
                _ = &mut cancelled => {
                    if let Some(append) = append_pending.take() {
                        self.control.as_mut().expect("active task").track_append(append);
                    }
                    if prompt_completed.is_none() && !prompt_pending.try_cancel() {
                        let _ = self
                            .cancel_prompt(&mut prompt_pending, self.watchdog.stop_confirm)
                            .await;
                    }
                    break Err(anyhow!("已停止"));
                }
                limit = &mut total_sleep => {
                    timed_out = true;
                    break Err(self
                        .abort_prompt_on_timeout(
                            &mut prompt_pending,
                            prompt_completed.take(),
                            append_pending.take(),
                            TimeoutKind::Total(limit),
                        )
                        .await);
                }
                _ = &mut silence_sleep, if silence_armed => {
                    timed_out = true;
                    let limit = self
                        .watchdog
                        .timeouts
                        .silence
                        .expect("silence timeout enabled");
                    break Err(self
                        .abort_prompt_on_timeout(
                            &mut prompt_pending,
                            prompt_completed.take(),
                            append_pending.take(),
                            TimeoutKind::Silence(limit),
                        )
                        .await);
                }
                _ = &mut append_timer, if append_pending.is_some() => {
                    let control = self.control.as_mut().expect("active task");
                    control.track_append(append_pending.take().expect("active append"));
                    if control.state == ControlState::AppendingBoard {
                        control.defer_board();
                        continue;
                    }
                    break self
                        .interrupt_prompt(&mut prompt_pending, prompt_completed.take())
                        .await;
                }
                event = self.sub.recv(), if sub_open => match event {
                    Some(event) => {
                        if let Some(limit) = self.watchdog.timeouts.silence {
                            if let Some(deadline) = tokio::time::Instant::now().checked_add(limit) {
                                silence_sleep.as_mut().reset(deadline);
                                silence_armed = true;
                            } else {
                                silence_armed = false;
                            }
                        }
                        events.handle(&mut self.emit, &mut self.meta, event);
                    }
                    None => sub_open = false,
                },
                Some(instruction) = async { self.control.as_mut()?.channel.recv().await },
                    if state == Some(ControlState::Idle) && prompt_completed.is_none() =>
                {
                    if !events.received && matches!(instruction, TaskInstruction::AppendBoard { .. }) {
                        self.control.as_mut().expect("active task").defer_board();
                        continue;
                    }
                    match self.append_prompt(instruction, &prompt_pending).await {
                        AppendOutcome::Deferred => {
                            self.control.as_mut().expect("active task").defer_board();
                        }
                        AppendOutcome::Sent(inflight) => {
                            append_pending = Some(inflight);
                            append_timer
                                .as_mut()
                                .reset(tokio::time::Instant::now() + CONTROL_TIMEOUT);
                        }
                        AppendOutcome::FallbackToInterrupt => {
                            break self
                                .interrupt_prompt(&mut prompt_pending, None)
                                .await;
                        }
                        AppendOutcome::Cancelled => {
                            if !prompt_pending.try_cancel() {
                                let _ = self
                                    .cancel_prompt(&mut prompt_pending, self.watchdog.stop_confirm)
                                    .await;
                            }
                            break Err(anyhow!("已停止"));
                        }
                    }
                }
                append_res = async {
                    append_pending.as_mut().expect("active append").recv().await
                }, if append_pending.is_some() => {
                    append_pending = None;
                    match append_res {
                        Ok(result) if result["stopReason"] == "end_turn" => {
                            let control = self.control.as_mut().expect("active task");
                            control.state = ControlState::Idle;
                            control.channel.report(TaskControlEvent::Appended);
                            if let Some(limit) = self.watchdog.timeouts.silence
                                && let Some(deadline) =
                                    tokio::time::Instant::now().checked_add(limit)
                            {
                                silence_sleep.as_mut().reset(deadline);
                                silence_armed = true;
                            }
                            if let Some(completed) = prompt_completed.take() {
                                break Ok(completed);
                            }
                        }
                        failure => {
                            let control = self.control.as_mut().expect("active task");
                            control.missing_terminal |= !append_stopped(&failure);
                            if control.state == ControlState::AppendingBoard {
                                control.defer_board();
                                continue;
                            }
                            break self
                                .interrupt_prompt(
                                    &mut prompt_pending,
                                    prompt_completed.take(),
                                )
                                .await;
                        }
                    }
                }
                res = prompt_pending.recv(), if prompt_completed.is_none() => {
                    if state == Some(ControlState::AppendingBoard) {
                        let control = self.control.as_mut().expect("active task");
                        control.track_append(append_pending.take().expect("active board append"));
                        control.defer_board();
                    }
                    if state == Some(ControlState::Appending)
                        && !res.as_ref().is_ok_and(Value::is_object)
                    {
                        self.control.as_mut().expect("active task").track_append(
                            append_pending.take().expect("active append")
                        );
                        break self.interrupt_prompt(&mut prompt_pending, Some(Value::Null)).await;
                    }
                    match res {
                        Ok(result) => {
                            if !result.is_object() {
                                break Err(anyhow!("ACP 响应缺少有效 result"));
                            }
                            if append_pending.is_none() {
                                break Ok(result);
                            }
                            prompt_completed = Some(result);
                        }
                        Err(err) => {
                            drop(append_pending.take());
                            break Err(map_request_error("session/prompt", err));
                        }
                    }
                }
            }
        };
        if result.is_ok() {
            for event in self.sub.drain_buffered() {
                events.handle(&mut self.emit, &mut self.meta, event);
            }
        }
        let result = result.inspect(|result| self.meta.prompt_usage(result, &mut self.emit));
        let cancelled = !timed_out
            && (self.cancel.is_cancelled()
                || self
                    .control
                    .as_ref()
                    .is_some_and(|control| control.state != ControlState::Idle)
                || result
                    .as_ref()
                    .is_ok_and(|r| r["stopReason"] == "cancelled"));
        let result = result.and_then(|result| match result["stopReason"].as_str() {
            Some("end_turn") => Ok(result),
            Some("cancelled") => Err(anyhow!("已停止")),
            reason => Err(anyhow!(
                "Antigravity 未返回完整的轮次: {}",
                reason.unwrap_or("缺少 stopReason")
            )),
        });
        events.reasoning.flush(&mut self.emit);
        if !events.calls.is_empty() {
            let fallback_error = result
                .as_ref()
                .err()
                .map_or_else(|| "ACP 未报告工具结束状态".to_owned(), ToString::to_string);
            let outcome = if cancelled {
                CommandOutcome::Cancelled
            } else {
                CommandOutcome::Failed
            };
            for (id, call) in events.calls {
                (self.emit)(call.event(&id, Some(outcome), Some(&fallback_error)));
            }
        }
        self.settle_board_appends().await?;
        result?;
        ensure!(!self.cancel.is_cancelled(), "已停止");
        ensure!(!events.reply.trim().is_empty(), "Antigravity 没有返回答复");
        if !structured {
            (self.emit)(json!({
                "kind": "final_answer",
                "op": format!("acp-final-{}", uuid::Uuid::new_v4()),
                "text": &events.reply,
            }));
        }
        Ok((events.reply, events.message_id))
    }

    fn drain_idle_meta(&mut self, options: &mut SessionOptions) {
        let mut updated = Value::Null;
        for event in self.sub.drain_buffered() {
            self.apply_meta_event(&mut updated, event);
        }
        if updated.is_array() {
            let previous = options.current_model.clone();
            options.update(&json!({"configOptions": updated}));
            if previous != options.current_model {
                (self.emit)(json!({"kind": "session_config", "model": options.current_model}));
            }
        }
    }

    fn begin_turn(&mut self, options: &mut SessionOptions, fresh: bool) {
        // Only a new session has no previous prompt whose notifications may still arrive.
        self.drain_idle_meta(options);
        self.meta.begin_turn(options, fresh);
    }

    fn end_turn(&mut self, options: &mut SessionOptions) {
        self.drain_idle_meta(options);
        *options = self.meta.turn.take().expect("active prompt").options;
    }

    fn begin_correction(&mut self, options: &mut SessionOptions, correction: &str) -> Result<()> {
        self.drain_idle_meta(options);
        let turn = self.meta.turn.as_ref().expect("active prompt");
        let mut event = Value::Null;
        self.meta.emit_usage(
            &mut |sample| event = sample,
            turn.native,
            "usage_update",
            &Value::Null,
        );
        let window = prompts::context::ContextWindow::read(
            &event,
            "antigravity",
            Some(&self.id),
            turn.options.current_model.as_deref(),
            crate::state::now(),
        );
        prompts::RequestBudget::for_window(window).check(correction.chars().count() as u64)?;
        *options = self.meta.turn.take().expect("active prompt").options;
        (self.emit)(json!({"kind": "usage_request", "correctionBytes": correction.len()}));
        self.begin_turn(options, false);
        Ok(())
    }

    async fn finish_usage(
        &mut self,
        options: &mut SessionOptions,
        quota: Option<&crate::quota::AntigravityCache>,
    ) {
        self.drain_idle_meta(options);
        // A terminal RPC reply can arrive just before its final session/update.
        let deadline = tokio::time::sleep(USAGE_UPDATE_GRACE);
        tokio::pin!(deadline);
        while self.meta.usage_command != Some(true)
            && self
                .meta
                .turn
                .as_ref()
                .is_some_and(|turn| turn.native.is_none())
            && !self.close_attempted()
        {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => break,
                _ = &mut deadline => break,
                event = self.sub.recv() => match event {
                    Some(event) => self.apply_meta_event(&mut Value::Null, event),
                    None => break,
                },
            }
        }
        let turn = self.meta.turn.as_ref().expect("active prompt");
        let need_window = turn.native.is_none();
        let model = turn.options.current_model.clone();
        let mut command = None;
        let mut thread_total = Value::Null;
        if !self.cancel.is_cancelled()
            && !self.close_attempted()
            && self.meta.usage_command == Some(true)
        {
            let refresh = quota.and_then(|cache| cache.begin_acp_refresh(need_window));
            if (refresh.is_some() || (quota.is_none() && need_window))
                && let Ok((mut data, context)) = self.query_usage(TURN_USAGE_TIMEOUT).await
            {
                command = context;
                thread_total = data["threadTotal"].take();
                if let Some(cache) = quota
                    && data["groups"].is_array()
                {
                    let _ = cache.update(&data);
                }
            }
        }
        self.drain_idle_meta(options);
        let turn = self.meta.turn.as_ref().expect("active prompt");
        if turn.options.current_model != model {
            command = None;
        }
        if turn.native.is_none() || thread_total.is_object() {
            self.meta.emit_usage(
                &mut self.emit,
                turn.native.or(command),
                if turn.native.is_none() && (command.is_some() || thread_total.is_object()) {
                    "usage_command"
                } else {
                    "usage_update"
                },
                &thread_total,
            );
        }
        *options = self.meta.turn.take().expect("active prompt").options;
    }

    async fn native_interrupt_prompt(
        &mut self,
        prompt_pending: &mut InFlight,
        events: &mut PromptEventState<'_>,
    ) -> Result<NativeTurnOutcome> {
        let limit = self.watchdog.stop_confirm;
        let deadline = tokio::time::Instant::now() + limit;
        let cancel = self.cancel;
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let notify_sent = {
            let notify = self
                .client()
                .notify("session/cancel", json!({"sessionId": self.id}));
            tokio::pin!(notify);
            tokio::select! {
                biased;
                _ = &mut cancelled => bail!("已停止"),
                res = timeout(limit, &mut notify) => matches!(res, Ok(Ok(()))),
            }
        };
        let confirmed = if notify_sent {
            let sleep = tokio::time::sleep_until(deadline);
            tokio::pin!(sleep);
            let mut sub_open = true;
            let reply = loop {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => bail!("已停止"),
                    _ = &mut sleep => break None,
                    event = self.sub.recv(), if sub_open => match event {
                        Some(event) => events.handle(&mut self.emit, &mut self.meta, event),
                        None => sub_open = false,
                    },
                    res = prompt_pending.recv() => break Some(res),
                }
            };
            for event in self.sub.drain_buffered() {
                events.handle(&mut self.emit, &mut self.meta, event);
            }
            match reply {
                Some(Ok(result)) if result.is_object() && prompt_stopped(&result) => {
                    self.meta.prompt_usage(&result, &mut self.emit);
                    true
                }
                _ => false,
            }
        } else {
            for event in self.sub.drain_buffered() {
                events.handle(&mut self.emit, &mut self.meta, event);
            }
            false
        };
        events.reasoning.flush(&mut self.emit);
        let fallback_error = if confirmed {
            "已停止"
        } else {
            "未能确认 Antigravity 轮次已停止"
        };
        for (id, call) in events.calls.drain() {
            (self.emit)(call.event(&id, Some(CommandOutcome::Cancelled), Some(fallback_error)));
        }
        if !confirmed {
            let _ = self.client().close_session(&self.id, CLOSE_TIMEOUT).await;
            self.closed = true;
            self.client().drain_when_idle();
        }
        (self.emit)(json!({
            "kind": "turn_status",
            "thread": self.id,
            "status": if confirmed { "interrupted" } else { "unknown" },
        }));
        Ok(NativeTurnOutcome::Interrupted {
            partial_reply: if events.structured {
                String::new()
            } else {
                events.partial_reply()
            },
            confirmed,
            transmitted: true,
        })
    }

    async fn prompt_native(
        &mut self,
        prompt: Vec<Value>,
        cwd: &Path,
        structured: bool,
        control: &mut NativeTurnControl,
    ) -> Result<NativeTurnOutcome> {
        ensure!(!self.cancel.is_cancelled(), "已停止");
        if control.take_pending().is_some() {
            (self.emit)(json!({
                "kind": "turn_status",
                "thread": self.id,
                "status": "interrupted",
            }));
            return Ok(NativeTurnOutcome::Interrupted {
                partial_reply: String::new(),
                confirmed: true,
                transmitted: false,
            });
        }
        let mut params = json!({"sessionId": self.id});
        params["prompt"] = Value::Array(prompt);
        let (mut prompt_pending, prompt_frame) = self
            .client()
            .prepare("session/prompt", params)
            .map_err(|err| map_request_error("session/prompt", err))?;
        let mut events = PromptEventState {
            cwd,
            structured,
            auto_review_supported: self.client().capabilities().antigravity.auto_review,
            reply: String::new(),
            commentary: Vec::new(),
            message_id: None,
            received: false,
            calls: HashMap::new(),
            reasoning: ReasoningAccumulator::default(),
        };
        enum SendExit {
            Sent,
            Cancelled,
            Interrupted,
        }
        let send_exit = {
            let send = prompt_pending.send(prompt_frame);
            tokio::pin!(send);
            let mut control_open = true;
            loop {
                tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => break SendExit::Cancelled,
                    cmd = control.recv(), if control_open => match cmd {
                        Some(NativeTurnCommand::Interrupt) => break SendExit::Interrupted,
                        None => control_open = false,
                    },
                    res = &mut send => match res {
                        Ok(()) => break SendExit::Sent,
                        Err(err) => return Err(map_request_error("session/prompt", err)),
                    },
                }
            }
        };
        match send_exit {
            SendExit::Sent => {}
            SendExit::Cancelled => {
                if !prompt_pending.try_cancel() {
                    let _ = self
                        .cancel_prompt(&mut prompt_pending, self.watchdog.stop_confirm)
                        .await;
                }
                bail!("已停止");
            }
            SendExit::Interrupted => {
                if prompt_pending.try_cancel() {
                    (self.emit)(json!({
                        "kind": "turn_status",
                        "thread": self.id,
                        "status": "interrupted",
                    }));
                    return Ok(NativeTurnOutcome::Interrupted {
                        partial_reply: String::new(),
                        confirmed: true,
                        transmitted: false,
                    });
                }
                return self
                    .native_interrupt_prompt(&mut prompt_pending, &mut events)
                    .await;
            }
        }
        let cancel = self.cancel;
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let turn_start = tokio::time::Instant::now();
        let total_deadline = self
            .watchdog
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
            self.watchdog
                .timeouts
                .silence
                .and_then(|limit| turn_start.checked_add(limit))
                .unwrap_or(turn_start),
        );
        tokio::pin!(silence_sleep);
        let mut silence_armed = self
            .watchdog
            .timeouts
            .silence
            .and_then(|limit| turn_start.checked_add(limit))
            .is_some();
        let mut sub_open = true;
        let mut control_open = true;
        let mut timed_out = false;
        let result: Result<Value> = loop {
            tokio::select! {
                biased;
                _ = &mut cancelled => {
                    if !prompt_pending.try_cancel() {
                        let _ = self
                            .cancel_prompt(&mut prompt_pending, self.watchdog.stop_confirm)
                            .await;
                    }
                    break Err(anyhow!("已停止"));
                }
                limit = &mut total_sleep => {
                    timed_out = true;
                    break Err(self
                        .abort_prompt_on_timeout(
                            &mut prompt_pending,
                            None,
                            None,
                            TimeoutKind::Total(limit),
                        )
                        .await);
                }
                _ = &mut silence_sleep, if silence_armed => {
                    timed_out = true;
                    let limit = self
                        .watchdog
                        .timeouts
                        .silence
                        .expect("silence timeout enabled");
                    break Err(self
                        .abort_prompt_on_timeout(
                            &mut prompt_pending,
                            None,
                            None,
                            TimeoutKind::Silence(limit),
                        )
                        .await);
                }
                event = self.sub.recv(), if sub_open => match event {
                    Some(event) => {
                        if let Some(limit) = self.watchdog.timeouts.silence {
                            if let Some(deadline) = tokio::time::Instant::now().checked_add(limit) {
                                silence_sleep.as_mut().reset(deadline);
                                silence_armed = true;
                            } else {
                                silence_armed = false;
                            }
                        }
                        events.handle(&mut self.emit, &mut self.meta, event);
                    }
                    None => sub_open = false,
                },
                cmd = control.recv(), if control_open => match cmd {
                    Some(NativeTurnCommand::Interrupt) => {
                        return self
                            .native_interrupt_prompt(&mut prompt_pending, &mut events)
                            .await;
                    }
                    None => control_open = false,
                },
                res = prompt_pending.recv() => match res {
                    Ok(result) => {
                        if !result.is_object() {
                            break Err(anyhow!("ACP 响应缺少有效 result"));
                        }
                        break Ok(result);
                    }
                    Err(err) => break Err(map_request_error("session/prompt", err)),
                },
            }
        };
        if result.is_ok() {
            for event in self.sub.drain_buffered() {
                events.handle(&mut self.emit, &mut self.meta, event);
            }
        }
        let result = result.inspect(|result| self.meta.prompt_usage(result, &mut self.emit));
        let cancelled = !timed_out
            && (self.cancel.is_cancelled()
                || result
                    .as_ref()
                    .is_ok_and(|r| r["stopReason"] == "cancelled"));
        let result = result.and_then(|result| match result["stopReason"].as_str() {
            Some("end_turn") => Ok(result),
            Some("cancelled") => Err(anyhow!("已停止")),
            reason => Err(anyhow!(
                "Antigravity 未返回完整的轮次: {}",
                reason.unwrap_or("缺少 stopReason")
            )),
        });
        events.reasoning.flush(&mut self.emit);
        if !events.calls.is_empty() {
            let fallback_error = result
                .as_ref()
                .err()
                .map_or_else(|| "ACP 未报告工具结束状态".to_owned(), ToString::to_string);
            let outcome = if cancelled {
                CommandOutcome::Cancelled
            } else {
                CommandOutcome::Failed
            };
            for (id, call) in events.calls {
                (self.emit)(call.event(&id, Some(outcome), Some(&fallback_error)));
            }
        }
        result?;
        ensure!(!self.cancel.is_cancelled(), "已停止");
        ensure!(!events.reply.trim().is_empty(), "Antigravity 没有返回答复");
        if !structured {
            (self.emit)(json!({
                "kind": "final_answer",
                "op": format!("acp-final-{}", uuid::Uuid::new_v4()),
                "text": &events.reply,
            }));
        }
        Ok(NativeTurnOutcome::Completed {
            reply: events.reply,
            message_id: events.message_id,
        })
    }
}

impl Manager {
    pub(crate) async fn recheck_stop(&self, target: &StopTarget) -> bool {
        !target.thread.is_empty()
            && target
                .instance
                .as_deref()
                .is_some_and(super::super::instance_stopped)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors process::Agent::run_session_with_board_async parameters for acp-runtime-wiring"
    )]
    pub(crate) async fn execute(
        &self,
        server: Config,
        args: Invocation<'_>,
        config: &RoleConfig,
        session: AgentSession<'_>,
        purpose: impl Into<SessionPurpose>,
        board_mcp: Option<&BoardMcpEndpoint>,
        fork_turn: Option<&str>,
        control: Option<TaskControl>,
        cancel: &Cancellation,
        quota: Option<&crate::quota::AntigravityCache>,
        on_ephemeral: Option<EphemeralCleanup>,
        event: impl FnMut(Value) + Send,
    ) -> (Result<String>, Vec<String>) {
        let purpose = purpose.into();
        self.execute_with_watchdog(
            server,
            args,
            config,
            session,
            purpose.codex_policy(),
            board_mcp,
            fork_turn,
            control,
            cancel,
            quota,
            on_ephemeral,
            PromptWatchdog::for_session(purpose),
            event,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal execution entry point injects watchdog thresholds for tests"
    )]
    pub(super) async fn execute_with_watchdog(
        &self,
        server: Config,
        args: Invocation<'_>,
        config: &RoleConfig,
        session: AgentSession<'_>,
        policy: CodexPolicy,
        board_mcp: Option<&BoardMcpEndpoint>,
        fork_turn: Option<&str>,
        control: Option<TaskControl>,
        cancel: &Cancellation,
        quota: Option<&crate::quota::AntigravityCache>,
        on_ephemeral: Option<EphemeralCleanup>,
        watchdog: PromptWatchdog,
        event: impl FnMut(Value) + Send,
    ) -> (Result<String>, Vec<String>) {
        let effective_board_mcp = (!policy.restricts_mcp()).then_some(board_mcp).flatten();
        let mut ephemeral = Vec::new();
        let mut control = control.map(|channel| TurnControl {
            channel,
            dir: args.dir.to_owned(),
            prompt_sent: false,
            state: ControlState::Idle,
            outstanding: Vec::new(),
            missing_terminal: false,
        });
        let result = async {
            ensure!(!cancel.is_cancelled(), "已停止");
            let dir = args.dir.to_owned();
            let system_prompt = args.system_prompt.map(str::to_owned);
            let prompt_text = args.prompt.to_owned();
            let schema = args.schema.map(str::to_owned);
            let images = args.images.to_vec();
            let schema_mode = if matches!(session, AgentSession::Resume { .. })
                && policy == CodexPolicy::Coordinator
                && args
                    .system_prompt
                    .is_some_and(prompts::is_coordinator_slim_resume_system_prompt)
            {
                SchemaInstructionMode::OmitOnUnchangedResume
            } else {
                SchemaInstructionMode::Inline
            };
            let mut prompt = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("已停止"),
                prepared = tokio::task::spawn_blocking(move || {
                    prepare_prompt(
                        &Invocation {
                            dir: &dir,
                            system_prompt: system_prompt.as_deref(),
                            prompt: &prompt_text,
                            schema: schema.as_deref(),
                            images: &images,
                        },
                        schema_mode,
                    )
                }) => prepared.context("准备 Antigravity 提示词任务异常退出")??,
            };
            if matches!(session, AgentSession::New) && policy == CodexPolicy::Coordinator {
                // The scene and schema can change on the next turn.
                prompt.session_prefix = Some(prompts::COORDINATOR_STATIC_PREFIX);
            }
            let cwd = std::path::absolute(args.dir)?;
            let needs_options_cache = match session {
                AgentSession::New => true,
                AgentSession::Ephemeral => false,
                AgentSession::Resume {
                    model_override,
                    effort_override,
                    ..
                }
                | AgentSession::Fork {
                    model_override,
                    effort_override,
                    ..
                } => {
                    model_override
                        || effort_override
                        || config.model().is_some()
                        || config.effort().is_some()
                }
            };
            let options_cache = needs_options_cache.then(|| {
                let cache = self.default_options_cache();
                DefaultOptionsContext {
                    cache,
                    key: DefaultOptionsKey::new(&server, &cwd),
                    generation: cache.generation(),
                }
            });
            let lease = connect_session_cancellable(self, server, cancel).await?;
            let opened = open_session(
                &lease,
                &cwd,
                session,
                effective_board_mcp,
                fork_turn,
                !args.images.is_empty(),
                &prompt,
                cancel,
                &on_ephemeral,
            )
            .await?;
            if matches!(session, AgentSession::Ephemeral) {
                push_unique(&mut ephemeral, opened.id.clone());
            }
            if cancel.is_cancelled() {
                let id = opened.close(&lease).await;
                drop(lease);
                if matches!(session, AgentSession::New | AgentSession::Fork { .. }) {
                    push_unique(&mut ephemeral, id);
                }
                bail!("已停止");
            }
            if let Some(control) = &mut control {
                control.channel.set_stop_target(StopTarget {
                    thread: opened.id.clone(),
                    turn_id: None,
                    instance: lease.client().instance(),
                });
            }
            let (mut runner, mut options, early, system_prompt_injected) = opened.into_runner(
                &lease,
                effective_board_mcp.cloned(),
                cancel,
                control.as_mut(),
                event,
            );
            runner.watchdog = watchdog;
            let turn_result: Result<String> = async {
                if !matches!(session, AgentSession::Ephemeral) {
                    (runner.emit)(json!({"kind": "thread", "thread": runner.id}));
                }
                for title in early.session_titles {
                    runner.emit_session_title(title);
                }
                runner
                    .configure(
                        &cwd,
                        &mut options,
                        config,
                        session,
                        &mut ephemeral,
                        &on_ephemeral,
                        options_cache,
                    )
                    .await?;
                if !matches!(session, AgentSession::Ephemeral) {
                    (runner.emit)(
                        json!({"kind": "session_config", "model": options.current_model}),
                    );
                }
                if prompt.validator.is_some() {
                    let schema_bytes = prompt.schema_instruction.as_ref().map_or(0, String::len);
                    (runner.emit)(json!({
                        "kind": "usage_request",
                        "model": options.current_model,
                        "schemaBytes": schema_bytes,
                    }));
                }
                let (prompt_blocks, validator) = prompt.into_parts(system_prompt_injected);
                runner.begin_turn(
                    &mut options,
                    matches!(session, AgentSession::New | AgentSession::Ephemeral),
                );
                let (reply, message_id) = runner
                    .prompt(prompt_blocks, &cwd, validator.is_some())
                    .await?;
                let (reply, final_message_id) = if let Some(validator) = validator {
                    let (object, final_message_id) =
                        match parse_structured_reply(&reply, &validator) {
                            Ok(object) => (object, message_id),
                            Err(error) if runner.close_attempted() => {
                                return Err(error.into_error());
                            }
                            Err(error) => {
                                let correction = prompts::acp_correction_prompt(
                                    &error.correction_detail(),
                                    policy,
                                );
                                (runner.emit)(json!({"kind": "message_reset"}));
                                runner.begin_correction(&mut options, &correction)?;
                                let (fixed, fixed_message_id) = runner
                                    .prompt(
                                        vec![json!({"type": "text", "text": correction})],
                                        &cwd,
                                        true,
                                    )
                                    .await?;
                                let object = parse_structured_reply(&fixed, &validator)
                                    .map_err(StructuredReplyError::into_error)?;
                                (object, fixed_message_id.or(message_id))
                            }
                        };
                    (object.to_string(), final_message_id)
                } else {
                    (reply, message_id)
                };
                if !matches!(session, AgentSession::Ephemeral)
                    && let Some(message_id) = final_message_id
                {
                    (runner.emit)(json!({
                        "kind": "turn_status",
                        "thread": runner.id,
                        "messageId": message_id,
                        "status": "completed",
                    }));
                }
                runner.finish_usage(&mut options, quota).await;
                Ok(reply)
            }
            .await;
            runner.close().await;
            drop(lease);
            ensure!(!cancel.is_cancelled(), "已停止");
            turn_result
        }
        .await;
        if let Some(control) = control {
            if !control.prompt_sent && !cancel.is_cancelled() {
                return (result.context(TaskRunError::NotStarted), ephemeral);
            }
            control.finish();
        }
        (result, ephemeral)
    }

    #[allow(dead_code)]
    #[expect(
        clippy::too_many_arguments,
        reason = "native hot loop mirrors execute parameters with native turn control and continuation callback"
    )]
    pub(crate) async fn execute_native_loop<F, Fut>(
        &self,
        server: Config,
        dir: &Path,
        initial: NativeTurnRequest,
        session: AgentSession<'_>,
        board_mcp: Option<&BoardMcpEndpoint>,
        control: NativeTurnControl,
        cancel: &Cancellation,
        quota: Option<&crate::quota::AntigravityCache>,
        on_ephemeral: Option<EphemeralCleanup>,
        event: impl FnMut(Value) + Send,
        on_turn_done: F,
    ) -> (Result<()>, Vec<String>)
    where
        F: FnMut(NativeTurnOutcome) -> Fut + Send,
        Fut: Future<Output = Result<NativeNextTurn>> + Send,
    {
        self.execute_turn_loop(
            server,
            CodexPolicy::NativeDirect,
            dir,
            initial,
            session,
            board_mcp,
            control,
            cancel,
            quota,
            on_ephemeral,
            event,
            on_turn_done,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "turn hot loop mirrors execute parameters with policy, native turn control, and continuation callback"
    )]
    pub(crate) async fn execute_turn_loop<F, Fut>(
        &self,
        server: Config,
        policy: CodexPolicy,
        dir: &Path,
        initial: NativeTurnRequest,
        session: AgentSession<'_>,
        board_mcp: Option<&BoardMcpEndpoint>,
        control: NativeTurnControl,
        cancel: &Cancellation,
        quota: Option<&crate::quota::AntigravityCache>,
        on_ephemeral: Option<EphemeralCleanup>,
        event: impl FnMut(Value) + Send,
        on_turn_done: F,
    ) -> (Result<()>, Vec<String>)
    where
        F: FnMut(NativeTurnOutcome) -> Fut + Send,
        Fut: Future<Output = Result<NativeNextTurn>> + Send,
    {
        self.execute_turn_loop_with_watchdog(
            server,
            policy,
            dir,
            initial,
            session,
            board_mcp,
            control,
            cancel,
            quota,
            on_ephemeral,
            PromptWatchdog::for_session(SessionPurpose::Standard(policy)),
            event,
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
        server: Config,
        dir: &Path,
        initial: NativeTurnRequest,
        session: AgentSession<'_>,
        board_mcp: Option<&BoardMcpEndpoint>,
        control: NativeTurnControl,
        cancel: &Cancellation,
        quota: Option<&crate::quota::AntigravityCache>,
        on_ephemeral: Option<EphemeralCleanup>,
        watchdog: PromptWatchdog,
        event: impl FnMut(Value) + Send,
        on_turn_done: F,
    ) -> (Result<()>, Vec<String>)
    where
        F: FnMut(NativeTurnOutcome) -> Fut + Send,
        Fut: Future<Output = Result<NativeNextTurn>> + Send,
    {
        self.execute_turn_loop_with_watchdog(
            server,
            CodexPolicy::NativeDirect,
            dir,
            initial,
            session,
            board_mcp,
            control,
            cancel,
            quota,
            on_ephemeral,
            watchdog,
            event,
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
        server: Config,
        policy: CodexPolicy,
        dir: &Path,
        initial: NativeTurnRequest,
        session: AgentSession<'_>,
        board_mcp: Option<&BoardMcpEndpoint>,
        mut control: NativeTurnControl,
        cancel: &Cancellation,
        quota: Option<&crate::quota::AntigravityCache>,
        on_ephemeral: Option<EphemeralCleanup>,
        watchdog: PromptWatchdog,
        event: impl FnMut(Value) + Send,
        mut on_turn_done: F,
    ) -> (Result<()>, Vec<String>)
    where
        F: FnMut(NativeTurnOutcome) -> Fut + Send,
        Fut: Future<Output = Result<NativeNextTurn>> + Send,
    {
        let effective_board_mcp = (!policy.restricts_mcp()).then_some(board_mcp).flatten();
        let mut ephemeral = Vec::new();
        let result = async {
            ensure!(!cancel.is_cancelled(), "已停止");
            let initial_role = RoleConfig::try_from(initial.config)?;
            ensure!(
                initial_role.cli == Cli::Antigravity,
                "Antigravity 原生循环仅支持 antigravity 代理引擎"
            );
            let prepare_dir = dir.to_owned();
            let initial_system_prompt = initial.system_prompt;
            let initial_prompt_text = initial.prompt;
            let initial_schema = initial.schema;
            let initial_images = initial.images;
            let initial_has_images = !initial_images.is_empty();
            let initial_schema_mode = if matches!(session, AgentSession::Resume { .. })
                && policy == CodexPolicy::Coordinator
                && initial_system_prompt
                    .as_deref()
                    .is_some_and(prompts::is_coordinator_slim_resume_system_prompt)
            {
                SchemaInstructionMode::OmitOnUnchangedResume
            } else {
                SchemaInstructionMode::Inline
            };
            let mut prompt = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("已停止"),
                prepared = tokio::task::spawn_blocking(move || {
                    prepare_prompt(
                        &Invocation {
                            dir: &prepare_dir,
                            system_prompt: initial_system_prompt.as_deref(),
                            prompt: &initial_prompt_text,
                            schema: initial_schema.as_deref(),
                            images: &initial_images,
                        },
                        initial_schema_mode,
                    )
                }) => prepared.context("准备 Antigravity 提示词任务异常退出")??,
            };
            if matches!(session, AgentSession::New) && policy == CodexPolicy::Coordinator {
                // The scene and schema can change on the next turn.
                prompt.session_prefix = Some(prompts::COORDINATOR_STATIC_PREFIX);
            }
            let cwd = std::path::absolute(dir)?;
            let options_cache_key = DefaultOptionsKey::new(&server, &cwd);
            let needs_options_cache = match session {
                AgentSession::New => true,
                AgentSession::Ephemeral => false,
                AgentSession::Resume {
                    model_override,
                    effort_override,
                    ..
                }
                | AgentSession::Fork {
                    model_override,
                    effort_override,
                    ..
                } => {
                    model_override
                        || effort_override
                        || initial_role.model().is_some()
                        || initial_role.effort().is_some()
                }
            };
            let options_cache = needs_options_cache.then(|| {
                let cache = self.default_options_cache();
                DefaultOptionsContext {
                    cache,
                    key: options_cache_key.clone(),
                    generation: cache.generation(),
                }
            });
            let lease = connect_session_cancellable(self, server, cancel).await?;
            let opened = open_session(
                &lease,
                &cwd,
                session,
                effective_board_mcp,
                None,
                initial_has_images,
                &prompt,
                cancel,
                &on_ephemeral,
            )
            .await?;
            let is_ephemeral = matches!(session, AgentSession::Ephemeral);
            if is_ephemeral {
                push_unique(&mut ephemeral, opened.id.clone());
            }
            if cancel.is_cancelled() {
                let id = opened.close(&lease).await;
                drop(lease);
                if matches!(session, AgentSession::New | AgentSession::Fork { .. }) {
                    push_unique(&mut ephemeral, id);
                }
                bail!("已停止");
            }
            let (mut runner, mut options, early, system_prompt_injected) = opened.into_runner(
                &lease,
                effective_board_mcp.cloned(),
                cancel,
                None,
                event,
            );
            runner.watchdog = watchdog;
            let loop_result: Result<()> = async {
                if !is_ephemeral {
                    (runner.emit)(json!({"kind": "thread", "thread": runner.id}));
                }
                for title in early.session_titles {
                    runner.emit_session_title(title);
                }
                runner
                    .configure(
                        &cwd,
                        &mut options,
                        &initial_role,
                        session,
                        &mut ephemeral,
                        &on_ephemeral,
                        options_cache,
                    )
                    .await?;
                if !is_ephemeral {
                    (runner.emit)(
                        json!({"kind": "session_config", "model": options.current_model}),
                    );
                }
                let mut prev_model = initial_role.model().map(str::to_owned);
                let mut prev_effort = initial_role.effort().map(str::to_owned);
                let mut schema_bytes = prompt
                    .validator
                    .is_some()
                    .then(|| prompt.schema_instruction.as_ref().map_or(0, String::len));
                let mut schema_sent = matches!(session, AgentSession::Resume { .. });
                let (mut prompt_blocks, mut validator) = prompt.into_parts(system_prompt_injected);
                let session_id = runner.id.clone();
                let mut fresh = matches!(session, AgentSession::New | AgentSession::Ephemeral);
                loop {
                    ensure!(!cancel.is_cancelled(), "已停止");
                    if let Some(bytes) = schema_bytes {
                        (runner.emit)(json!({
                            "kind": "usage_request",
                            "model": options.current_model,
                            "schemaBytes": bytes,
                        }));
                    }
                    let structured = validator.is_some();
                    runner.begin_turn(&mut options, fresh);
                    fresh = false;
                    let raw_outcome = runner
                        .prompt_native(prompt_blocks, &cwd, structured, &mut control)
                        .await?;
                    let transmitted = !matches!(
                        raw_outcome,
                        NativeTurnOutcome::Interrupted {
                            transmitted: false,
                            ..
                        }
                    );
                    if transmitted && structured {
                        schema_sent = true;
                    }
                    let outcome = match (raw_outcome, validator) {
                        (
                            NativeTurnOutcome::Completed { reply, message_id },
                            Some(validator),
                        ) => match parse_structured_reply(&reply, &validator) {
                            Ok(object) => {
                                if !is_ephemeral
                                    && let Some(ref mid) = message_id
                                {
                                    (runner.emit)(json!({
                                        "kind": "turn_status",
                                        "thread": runner.id,
                                        "messageId": mid,
                                        "status": "completed",
                                    }));
                                }
                                NativeTurnOutcome::Completed {
                                    reply: object.to_string(),
                                    message_id,
                                }
                            }
                            Err(error) if runner.close_attempted() => {
                                return Err(error.into_error());
                            }
                            Err(error) => {
                                if control.take_pending().is_some() {
                                    (runner.emit)(json!({
                                        "kind": "turn_status",
                                        "thread": runner.id,
                                        "status": "interrupted",
                                    }));
                                    NativeTurnOutcome::Interrupted {
                                        partial_reply: String::new(),
                                        confirmed: true,
                                        transmitted: true,
                                    }
                                } else {
                                    let correction = prompts::acp_correction_prompt(
                                        &error.correction_detail(),
                                        policy,
                                    );
                                    (runner.emit)(json!({"kind": "message_reset"}));
                                    runner.begin_correction(&mut options, &correction)?;
                                    let fixed_outcome = runner
                                        .prompt_native(
                                            vec![json!({"type": "text", "text": correction})],
                                            &cwd,
                                            true,
                                            &mut control,
                                        )
                                        .await?;
                                    match fixed_outcome {
                                        NativeTurnOutcome::Interrupted {
                                            partial_reply,
                                            confirmed,
                                            ..
                                        } => NativeTurnOutcome::Interrupted {
                                            partial_reply,
                                            confirmed,
                                            transmitted: true,
                                        },
                                        NativeTurnOutcome::Completed {
                                            reply: fixed,
                                            message_id: fixed_message_id,
                                        } => {
                                            let object =
                                                parse_structured_reply(&fixed, &validator)
                                                    .map_err(StructuredReplyError::into_error)?;
                                            let final_message_id =
                                                fixed_message_id.or(message_id);
                                            if !is_ephemeral
                                                && let Some(ref mid) = final_message_id
                                            {
                                                (runner.emit)(json!({
                                                    "kind": "turn_status",
                                                    "thread": runner.id,
                                                    "messageId": mid,
                                                    "status": "completed",
                                                }));
                                            }
                                            NativeTurnOutcome::Completed {
                                                reply: object.to_string(),
                                                message_id: final_message_id,
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        (
                            NativeTurnOutcome::Completed { reply, message_id },
                            None,
                        ) => {
                            if !is_ephemeral
                                && let Some(ref mid) = message_id
                            {
                                (runner.emit)(json!({
                                    "kind": "turn_status",
                                    "thread": runner.id,
                                    "messageId": mid,
                                    "status": "completed",
                                }));
                            }
                            NativeTurnOutcome::Completed { reply, message_id }
                        }
                        (interrupted @ NativeTurnOutcome::Interrupted { .. }, _) => interrupted,
                    };
                    control.clear_pending();
                    if matches!(outcome, NativeTurnOutcome::Completed { .. }) {
                        runner.finish_usage(&mut options, quota).await;
                        ensure!(!cancel.is_cancelled(), "已停止");
                    } else {
                        runner.end_turn(&mut options);
                    }
                    let confirmed = !matches!(
                        outcome,
                        NativeTurnOutcome::Interrupted {
                            confirmed: false,
                            ..
                        }
                    );
                    match on_turn_done(outcome).await? {
                        NativeNextTurn::Stop => break Ok(()),
                        NativeNextTurn::Continue(next_req) => {
                            ensure!(
                                confirmed && !runner.meta.query_unconfirmed,
                                "未能确认 Antigravity 轮次已停止，无法原位热接续"
                            );
                            ensure!(!cancel.is_cancelled(), "已停止");
                            let next_role = RoleConfig::try_from(next_req.config)?;
                            ensure!(
                                next_role.cli == Cli::Antigravity,
                                "已有会话不能切换代理引擎"
                            );
                            ensure!(
                                next_req.images.is_empty()
                                    || runner.client().capabilities().antigravity.image,
                                "Antigravity ACP 不支持图片"
                            );
                            runner.drain_idle_meta(&mut options);
                            if next_role.model() != prev_model.as_deref()
                                || next_role.effort() != prev_effort.as_deref()
                            {
                                let current_session_model = options.current_model.clone();
                                let synthetic_session = AgentSession::Resume {
                                    thread: &session_id,
                                    session_model: current_session_model.as_deref(),
                                    model_override: prev_model.is_some(),
                                    effort_override: prev_effort.is_some(),
                                };
                                let cache = self.default_options_cache();
                                let next_options_cache = Some(DefaultOptionsContext {
                                    cache,
                                    key: options_cache_key.clone(),
                                    generation: cache.generation(),
                                });
                                runner
                                    .configure(
                                        &cwd,
                                        &mut options,
                                        &next_role,
                                        synthetic_session,
                                        &mut ephemeral,
                                        &on_ephemeral,
                                        next_options_cache,
                                    )
                                    .await?;
                                if !is_ephemeral {
                                    (runner.emit)(json!({
                                        "kind": "session_config",
                                        "model": options.current_model,
                                    }));
                                }
                                prev_model = next_role.model().map(str::to_owned);
                                prev_effort = next_role.effort().map(str::to_owned);
                            }
                            let prepare_dir = dir.to_owned();
                            let next_system_prompt = next_req.system_prompt;
                            let next_prompt_text = next_req.prompt;
                            let next_schema = next_req.schema;
                            let next_images = next_req.images;
                            let next_schema_mode = if schema_sent
                                && policy == CodexPolicy::Coordinator
                                && next_system_prompt
                                    .as_deref()
                                    .is_some_and(prompts::is_coordinator_slim_resume_system_prompt)
                            {
                                SchemaInstructionMode::OmitOnUnchangedResume
                            } else {
                                SchemaInstructionMode::Inline
                            };
                            let next_prompt = tokio::select! {
                                biased;
                                _ = cancel.cancelled() => bail!("已停止"),
                                prepared = tokio::task::spawn_blocking(move || {
                                    prepare_prompt(
                                        &Invocation {
                                            dir: &prepare_dir,
                                            system_prompt: next_system_prompt.as_deref(),
                                            prompt: &next_prompt_text,
                                            schema: next_schema.as_deref(),
                                            images: &next_images,
                                        },
                                        next_schema_mode,
                                    )
                                }) => prepared.context("准备 Antigravity 提示词任务异常退出")??,
                            };
                            schema_bytes = next_prompt.validator.is_some().then(|| {
                                next_prompt.schema_instruction.as_ref().map_or(0, String::len)
                            });
                            (prompt_blocks, validator) = next_prompt.into_parts(false);
                        }
                    }
                }
            }
            .await;
            runner.close().await;
            drop(lease);
            ensure!(!cancel.is_cancelled(), "已停止");
            loop_result
        }
        .await;
        (result, ephemeral)
    }

    async fn open_ephemeral_session(
        &self,
        server: Config,
        dir: &Path,
        cancel: &Cancellation,
        on_ephemeral: &Option<EphemeralCleanup>,
        ephemeral: &mut Vec<String>,
    ) -> Result<(std::path::PathBuf, SessionLease, OpenedSession)> {
        let cwd = std::path::absolute(dir)?;
        let lease = connect_session_cancellable(self, server, cancel).await?;
        let opened = open_new_session(&lease, &cwd, None, None, cancel, on_ephemeral).await?;
        push_unique(ephemeral, opened.id.clone());
        Ok((cwd, lease, opened))
    }

    pub(crate) fn clear_default_options_cache(&self) {
        self.default_options_cache().clear();
    }

    #[cfg(test)]
    pub(crate) fn set_default_options_ttl(&self, ttl: Duration) {
        self.default_options_cache().set_ttl(ttl);
    }

    pub(crate) async fn options(
        &self,
        server: Config,
        dir: &Path,
        model: Option<&str>,
        on_ephemeral: Option<EphemeralCleanup>,
    ) -> (Result<SessionOptions>, Vec<String>) {
        self.options_with_timeout_and_policy(
            server,
            dir,
            model,
            OPTIONS_TIMEOUT,
            OptionsCachePolicy::UseCache,
            on_ephemeral,
        )
        .await
    }

    pub(crate) async fn options_with_policy(
        &self,
        server: Config,
        dir: &Path,
        model: Option<&str>,
        cache_policy: OptionsCachePolicy,
        on_ephemeral: Option<EphemeralCleanup>,
    ) -> (Result<SessionOptions>, Vec<String>) {
        self.options_with_timeout_and_policy(
            server,
            dir,
            model,
            OPTIONS_TIMEOUT,
            cache_policy,
            on_ephemeral,
        )
        .await
    }

    pub(crate) async fn options_with_timeout(
        &self,
        server: Config,
        dir: &Path,
        model: Option<&str>,
        limit: Duration,
        on_ephemeral: Option<EphemeralCleanup>,
    ) -> (Result<SessionOptions>, Vec<String>) {
        self.options_with_timeout_and_policy(
            server,
            dir,
            model,
            limit,
            OptionsCachePolicy::UseCache,
            on_ephemeral,
        )
        .await
    }

    async fn options_with_timeout_and_policy(
        &self,
        server: Config,
        dir: &Path,
        model: Option<&str>,
        limit: Duration,
        cache_policy: OptionsCachePolicy,
        on_ephemeral: Option<EphemeralCleanup>,
    ) -> (Result<SessionOptions>, Vec<String>) {
        let model = model
            .map(str::trim)
            .filter(|m| !m.is_empty() && *m != "default");
        let cwd = match std::path::absolute(dir) {
            Ok(cwd) => cwd,
            Err(err) => return (Err(err.into()), Vec::new()),
        };
        let cache = self.default_options_cache();
        let cache_key = DefaultOptionsKey::new(&server, &cwd);
        match cache_policy {
            OptionsCachePolicy::UseCache => {
                if let Some(cached) = cache.get(&cache_key)
                    && (model.is_none() || cached.current_model.as_deref() == model)
                {
                    return (Ok(cached), Vec::new());
                }
            }
            OptionsCachePolicy::Bypass => {
                cache.remove(&cache_key);
            }
        }
        let generation = cache.generation();
        let mut ephemeral = Vec::new();
        let cancel = Cancellation::default();
        let result = run_with_timeout(limit, "读取 Antigravity 会话选项超时", &cancel, async {
            let (cwd, lease, opened) = self
                .open_ephemeral_session(server, &cwd, &cancel, &on_ephemeral, &mut ephemeral)
                .await?;
            let (mut runner, mut options, _, _) =
                opened.into_runner(&lease, None, &cancel, None, |_| {});
            cache.put_if_current(generation, cache_key, &options);
            let outcome = runner
                .select_model(&cwd, &mut options, model)
                .await
                .map(|_| options);
            runner.close().await;
            drop(lease);
            outcome
        })
        .await;
        (result, ephemeral)
    }

    pub(crate) async fn usage(
        &self,
        server: Config,
        dir: &Path,
        limit: Duration,
        on_ephemeral: Option<EphemeralCleanup>,
    ) -> (Result<Value>, Vec<String>) {
        let mut ephemeral = Vec::new();
        let cancel = Cancellation::default();
        let cache = self.default_options_cache();
        let generation = cache.generation();
        let server_identity = server.normalized_for_options_cache();
        let result = run_with_timeout(limit, "Antigravity 额度查询超时", &cancel, async {
            let (cwd, lease, opened) = self
                .open_ephemeral_session(server, dir, &cancel, &on_ephemeral, &mut ephemeral)
                .await?;
            let (mut runner, options, _, _) =
                opened.into_runner(&lease, None, &cancel, None, |_| {});
            cache.put_if_current(
                generation,
                DefaultOptionsKey {
                    server: server_identity,
                    cwd,
                },
                &options,
            );
            let outcome = async {
                runner.wait_for_usage_command().await?;
                let (data, _) = runner.query_usage(OPTIONS_TIMEOUT).await?;
                ensure!(data["groups"].is_array(), "Antigravity 账号额度不可用");
                Ok(data)
            }
            .await;
            runner.close().await;
            drop(lease);
            outcome
        })
        .await;
        (result, ephemeral)
    }
}

async fn run_with_timeout<T>(
    limit: Duration,
    timeout_context: &'static str,
    cancel: &Cancellation,
    run: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::pin!(run);
    match timeout(limit, &mut run).await {
        Ok(result) => result,
        Err(elapsed) => {
            cancel.cancel();
            let _ = timeout(GRACE, &mut run).await;
            Err(anyhow::Error::new(elapsed).context(timeout_context))
        }
    }
}

pub(crate) fn valid_conversation_ids(ids: &[String]) -> Vec<String> {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for id in ids {
        if let Ok(parsed) = uuid::Uuid::parse_str(id.trim())
            && seen.insert(parsed)
        {
            unique.push(parsed.hyphenated().to_string());
        }
    }
    unique
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CleanOutcome {
    Succeeded,
    Failed,
    SpawnFailed,
}

async fn run_clean_command(
    make_cmd: &impl Fn() -> Command,
    ids: &[&str],
    limit: Duration,
) -> CleanOutcome {
    if ids.is_empty() {
        return CleanOutcome::Succeeded;
    }
    let mut cmd = make_cmd();
    cmd.args(["conversations", "clean", "--yes"]).args(ids);
    let cancel = Cancellation::default();
    let Ok(mut child) = ProcessTree::spawn_null(cmd, &cancel).await else {
        return CleanOutcome::SpawnFailed;
    };
    tokio::select! {
        result = child.wait() => match result {
            Ok(status) if status.success() => CleanOutcome::Succeeded,
            _ => CleanOutcome::Failed,
        },
        _ = tokio::time::sleep(limit) => {
            let _ = timeout(GRACE, child.terminate()).await;
            CleanOutcome::Failed
        }
    }
}

pub(crate) async fn clean_validated_conversations(
    make_cmd: impl Fn() -> Command,
    unique: &[String],
) {
    clean_validated_conversations_with_timeout(make_cmd, unique, CLEAN_TIMEOUT).await;
}

pub(super) async fn clean_validated_conversations_with_timeout(
    make_cmd: impl Fn() -> Command,
    unique: &[String],
    limit: Duration,
) {
    if unique.is_empty() {
        return;
    }
    let refs: Vec<&str> = unique.iter().map(String::as_str).collect();
    match run_clean_command(&make_cmd, &refs, limit).await {
        CleanOutcome::Succeeded | CleanOutcome::SpawnFailed => return,
        CleanOutcome::Failed if unique.len() == 1 => return,
        CleanOutcome::Failed => {}
    }
    for id in unique {
        if run_clean_command(&make_cmd, &[id.as_str()], limit).await == CleanOutcome::SpawnFailed {
            break;
        }
    }
}
