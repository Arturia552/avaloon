use super::usage;
use crate::{
    AgentConfig,
    process::{
        Agent, AgentSession, BoardMcpEndpoint, Cancellation, CodexPolicy, Invocation,
        NativeNextTurn, NativeTurnControl, NativeTurnOutcome, NativeTurnRequest,
    },
};
use anyhow::Result;
use serde_json::Value;
use std::{future::Future, path::Path};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Recovery {
    New,
    Compact,
}

pub(super) struct Outcome {
    pub thread: Option<String>,
    pub session_model: Option<Option<String>>,
    pub reply: Result<String>,
    pub recovery: Option<Recovery>,
    pub context_usage: Option<Value>,
}

#[derive(Default)]
pub(super) struct ObservedEvent {
    pub thread: Option<String>,
    pub session_model: Option<Option<String>>,
    pub session_title: Option<String>,
    pub context_usage: Option<Value>,
    pub no_retry: bool,
}

pub(super) fn observe_event(event: &Value, observed: &mut ObservedEvent) {
    match event["kind"].as_str() {
        Some("thread") => observed.thread = event["thread"].as_str().map(str::to_owned),
        Some("session_config") => {
            observed.session_model = Some(
                event["model"]
                    .as_str()
                    .filter(|m| !m.is_empty() && *m != "default")
                    .map(str::to_owned),
            );
        }
        Some("session_title") => {
            if let Some(title) = event["title"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                observed.session_title = Some(title.to_owned());
            }
        }
        Some("context_usage") => observed.context_usage = Some(event.clone()),
        Some("usage_request") if event["correctionBytes"].is_u64() => observed.no_retry = true,
        Some("turn_status") if event["status"] == "interrupted" => observed.no_retry = true,
        _ => {}
    }
}

pub(crate) fn is_context_overflow_error(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}").to_ascii_lowercase();
    [
        "contextwindowexceeded",
        "context_length_exceeded",
        "context_window_exceeded",
        "maximum context length",
        "context window exceeded",
        "context length exceeded",
        "context limit exceeded",
        "context too long",
        "max_context",
        "上下文超限",
        "上下文长度超限",
    ]
    .iter()
    .any(|s| message.contains(s))
}

pub(super) fn recovery(error: &anyhow::Error, resumed: bool, opened: bool) -> Option<Recovery> {
    if is_context_overflow_error(error) {
        return Some(Recovery::Compact);
    }
    if !resumed {
        return None;
    }
    let message = error.to_string().to_ascii_lowercase();
    let rejected = !opened
        && [
            "session/load 失败",
            "session/resume 失败",
            "未确认原任务会话",
            "任务会话正在使用或不可用",
            "会话工作目录",
            "会话持久化模式不匹配",
        ]
        .iter()
        .any(|s| message.contains(s));
    let missing = [
        "no rollout found",
        "会话提前关闭",
        "thread not found",
        "session not found",
        "thread expired",
        "session expired",
        "invalid thread",
        "invalid session",
    ]
    .iter()
    .any(|s| message.contains(s))
        || !opened
            && message.contains("thread")
            && (message.contains("not found") || message.contains("does not exist"));
    (rejected || missing).then_some(Recovery::New)
}

#[expect(
    clippy::too_many_arguments,
    reason = "forwards invocation, session, policy, optional board MCP endpoint, cancellation, and event callback"
)]
pub(super) async fn invoke(
    agent: &Agent,
    lead: &AgentConfig,
    invocation: Invocation<'_>,
    session: AgentSession<'_>,
    policy: CodexPolicy,
    board_mcp: Option<&BoardMcpEndpoint>,
    cancel: &Cancellation,
    mut on_event: impl FnMut(&Value) + Send,
) -> Outcome {
    let mut observed = ObservedEvent::default();
    let mut meter = usage::Meter::new(lead, session, &invocation);
    let reply = agent
        .run_session_with_board_async(
            lead.clone(),
            invocation,
            session,
            None,
            board_mcp,
            policy,
            None,
            None,
            cancel,
            |event| {
                observe_event(&event, &mut observed);
                meter.observe(&event, &mut on_event);
            },
        )
        .await;
    on_event(&meter.finish(usage::outcome(&reply, cancel)));
    let recovery = reply.as_ref().err().and_then(|error| {
        if cancel.is_cancelled() || observed.no_retry {
            return None;
        }
        recovery(
            error,
            matches!(session, AgentSession::Resume { .. }),
            observed.thread.is_some(),
        )
    });
    Outcome {
        thread: observed.thread,
        session_model: observed.session_model,
        reply,
        recovery,
        context_usage: observed.context_usage,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "forwards native loop workspace dir, initial request, session mode, optional board MCP endpoint, native control, cancellation, event sink, and continuation callback"
)]
pub(super) async fn invoke_native_loop<F, Fut>(
    agent: &Agent,
    dir: &Path,
    initial: NativeTurnRequest,
    session: AgentSession<'_>,
    board_mcp: Option<&BoardMcpEndpoint>,
    control: NativeTurnControl,
    cancel: &Cancellation,
    on_event: impl FnMut(Value) + Send,
    on_turn_done: F,
) -> Result<()>
where
    F: FnMut(NativeTurnOutcome) -> Fut + Send,
    Fut: Future<Output = Result<NativeNextTurn>> + Send,
{
    invoke_turn_loop(
        agent,
        dir,
        initial,
        session,
        CodexPolicy::NativeDirect,
        board_mcp,
        control,
        cancel,
        on_event,
        on_turn_done,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "forwards turn loop workspace dir, initial request, session mode, policy, optional board MCP endpoint, native control, cancellation, event sink, and continuation callback"
)]
pub(super) async fn invoke_turn_loop<F, Fut>(
    agent: &Agent,
    dir: &Path,
    initial: NativeTurnRequest,
    session: AgentSession<'_>,
    policy: CodexPolicy,
    board_mcp: Option<&BoardMcpEndpoint>,
    control: NativeTurnControl,
    cancel: &Cancellation,
    on_event: impl FnMut(Value) + Send,
    on_turn_done: F,
) -> Result<()>
where
    F: FnMut(NativeTurnOutcome) -> Fut + Send,
    Fut: Future<Output = Result<NativeNextTurn>> + Send,
{
    agent
        .run_turn_loop_async(
            policy,
            dir,
            initial,
            session,
            board_mcp,
            control,
            cancel,
            on_event,
            on_turn_done,
        )
        .await
}
