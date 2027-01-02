//! Stateful canvas main-stage view controller, anti-double-WebView invariant enforcement,
//! smart auto-present decision engine, `window.avaloon` host guardrail dispatcher,
//! and stage status-bar view-model derivation.

use crate::bridge::{
    CanvasBridgeAck, CanvasBridgePromptMode, CanvasBridgeToastTone, SandboxPostMessage,
    format_bridge_ack_message, format_bridge_action_text, format_bridge_prompt_text,
    parse_sandbox_post_message_detailed,
};
use crate::types::{CANVAS_BRIDGE_COOLDOWN_MS, CanvasAuthorKind, CanvasKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

const MAX_REMEMBERED_SESSIONS: usize = 256;
const MAX_COOLDOWN_ENTRIES: usize = 256;
const COOLDOWN_EVICT_AGE_MS: i64 = 60_000;
const STATUS_EXCERPT_MAX_CHARS: usize = 140;

/// Primary workspace view mode for a repository session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasMainView {
    /// Conversation thread primary view.
    #[default]
    Chat,
    /// Full-stage interactive canvas primary view.
    Canvas,
}

impl CanvasMainView {
    /// Returns the lowercase wire name (`"chat"` or `"canvas"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Canvas => "canvas",
        }
    }
}

/// Snapshot returned after every [`CanvasStageEngine`] view transition.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CanvasStageViewState {
    /// Resulting primary workspace view (`chat` or `canvas`).
    pub main_view: CanvasMainView,
    /// Active canvas ID selected for the main stage, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_canvas_id: Option<String>,
    /// True when the caller must close any open right-side `canvas` inspector tab
    /// to uphold the single-WebView mount invariant.
    pub should_close_canvas_inspector: bool,
    /// True when `main_view` or `stage_canvas_id` changed during this call.
    pub changed: bool,
}

/// Minimal canvas metadata entry consumed by [`CanvasStageEngine::evaluate_auto_present`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CanvasAutoPresentCanvas {
    /// Canvas identifier.
    pub id: String,
    /// Canvas content kind.
    pub kind: CanvasKind,
    /// Current version number.
    pub current_version: i64,
    /// Whether this canvas is archived.
    pub archived: bool,
    /// Author category that created this canvas.
    pub created_by_kind: CanvasAuthorKind,
    /// Last update timestamp in milliseconds.
    pub updated_at: i64,
}

/// Snapshot inputs for [`CanvasStageEngine::evaluate_auto_present`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CanvasAutoPresentInput {
    /// Active repository root path.
    pub root: String,
    /// Active requirement / session ID.
    pub requirement: String,
    /// Whether the session snapshot has loaded.
    pub snapshot_ready: bool,
    /// Whether running on mobile.
    pub is_mobile: bool,
    /// Whether a choice question is awaiting user response in chat.
    pub has_pending_question: bool,
    /// Whether a discussion summary or question is awaiting user action in chat.
    pub has_pending_discussion: bool,
    /// Whether a plan is awaiting user confirmation in chat.
    pub has_pending_plan: bool,
    /// Whether any right-side inspector panel is currently open.
    pub inspector_open: bool,
    /// Whether the currently open right-side inspector tab is `canvas`.
    pub inspector_is_canvas: bool,
    /// Canvas ID currently focused in the right-side inspector, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspector_canvas_id: Option<String>,
    /// Current session canvas summaries.
    pub canvases: Vec<CanvasAutoPresentCanvas>,
}

/// Action recommended by [`CanvasStageEngine::evaluate_auto_present`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CanvasAutoPresentAction {
    /// Do not change view or inspector focus.
    #[default]
    None,
    /// Enter or follow inside the main canvas stage (`main_view = Canvas`).
    EnterStage,
    /// Open or focus the right-side canvas inspector tab (desktop only).
    OpenInspector,
}

/// Decision returned by [`CanvasStageEngine::evaluate_auto_present`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CanvasAutoPresentDecision {
    /// Recommended presentation action.
    pub action: CanvasAutoPresentAction,
    /// Target canvas ID when `action != None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canvas_id: Option<String>,
    /// Resulting main view after applying any stage transition.
    pub main_view: CanvasMainView,
    /// Resulting stage canvas ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_canvas_id: Option<String>,
    /// True when the caller must close any open right-side `canvas` inspector tab.
    pub should_close_canvas_inspector: bool,
}

/// Input evaluated by [`CanvasStageEngine::evaluate_bridge_message`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct BridgeMessageEvalInput {
    /// Raw JSON string delivered by `WebView.onMessage`.
    pub raw: String,
    /// Active repository root path (for per-canvas cooldown isolation).
    pub root: String,
    /// Active requirement ID (for per-canvas cooldown isolation).
    pub requirement: String,
    /// Canvas ID emitting the message.
    pub canvas_id: String,
    /// Canvas slug used when formatting outgoing prompt/action prefixes.
    pub slug: String,
    /// Canvas kind (`html`, `react`, `vue`, `mermaid`).
    pub kind: CanvasKind,
    /// Canvas version number.
    pub version: i64,
    /// Current wall-clock timestamp in milliseconds (`None` falls back to system clock).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<i64>,
    /// Whether the backing session is read-only.
    pub read_only: bool,
    /// Whether the client/session is currently offline or disconnected.
    pub offline: bool,
    /// Whether the current surface allows dispatching prompts/actions (`true` by default).
    pub allow_prompt_dispatch: bool,
    /// Whether the current surface allows filling composer drafts (`true` by default).
    pub allow_fill_draft: bool,
    /// Whether the current surface allows persisting `ui_state` (`true` by default).
    pub allow_state_persist: bool,
}

/// Dispatch instruction produced by [`CanvasStageEngine::evaluate_bridge_message`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BridgeDispatchAction {
    /// Ignore malformed, unsupported, or non-ackable disallowed messages.
    #[default]
    Ignore,
    /// Sandbox initialized (`ready`).
    Ready,
    /// Sandbox reported updated scroll height (`resize`).
    Resize,
    /// Sandbox reported a runtime error (`runtime_error`).
    RuntimeError,
    /// Sandbox intercepted an external link click (`link_click`).
    LinkClick,
    /// Mermaid sandbox emitted rendered SVG (`mermaid_svg`).
    MermaidSvg,
    /// Dispatch formatted outgoing prompt/action text to the session.
    SendPrompt,
    /// Fill composer input draft with `text`.
    FillDraft,
    /// Display a transient host toast notification.
    Toast,
    /// Write `text` to the host clipboard and reply with `avaloon_bridge_ack`.
    CopyText,
    /// Persist `state` (`replace`) via `POST /canvas/state` and reply with `avaloon_bridge_ack`.
    PersistState,
    /// Reject a request immediately using the pre-serialized `ack_json`.
    Reject,
}

/// Evaluated host dispatch plan produced by [`CanvasStageEngine::evaluate_bridge_message`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct BridgeDispatchPlan {
    /// Dispatch action for the host component/store.
    pub action: BridgeDispatchAction,
    /// Correlation ID for ack-bearing requests.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Pre-serialized `avaloon_bridge_ack` JSON frame when `action == Reject`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_json: Option<String>,
    /// Human-readable rejection reason when `action == Reject`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Formatted prompt text, draft text, clipboard text, toast text, or error message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Optional delivery mode (`queue` or `interrupt`) for `SendPrompt`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<CanvasBridgePromptMode>,
    /// Optional toast severity tone for `Toast`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<CanvasBridgeToastTone>,
    /// State JSON payload (`Value::Object` or `Value::Null`) for `PersistState`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    /// Whether `PersistState` replaces the entire persisted state object.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replace: Option<bool>,
    /// Reported scroll height for `Resize`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// Optional 1-based line number for `RuntimeError`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Optional 1-based column number for `RuntimeError`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub col: Option<u32>,
    /// Intercepted href for `LinkClick`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    /// Raw SVG markup for `MermaidSvg`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub svg: Option<String>,
    /// Original action name when `avaloon_action` triggered `SendPrompt`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge_action: Option<String>,
}

impl BridgeDispatchPlan {
    fn ignore() -> Self {
        Self::default()
    }

    fn reject(request_id: String, reason: impl Into<String>) -> Self {
        let reason_str = reason.into();
        let ack = CanvasBridgeAck::rejected(reason_str.clone());
        let ack_json = format_bridge_ack_message(&request_id, &ack);
        Self {
            action: BridgeDispatchAction::Reject,
            request_id: Some(request_id),
            ack_json: Some(ack_json),
            reason: Some(reason_str),
            ..Self::default()
        }
    }
}

/// Semantic category rendered by the top status strip in canvas main-stage view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasStageStatusKind {
    /// No active status strip needed.
    #[default]
    Hidden,
    /// Agent or tasks are actively running, streaming, building, or delivering.
    Running,
    /// New assistant reply arrived while viewing the canvas.
    Reply,
    /// Session encountered an error, conflict, or interrupted delivery.
    Error,
    /// Choice question is awaiting user input in chat.
    Question,
    /// Discussion summary/question or execution plan is awaiting user confirmation.
    Discussion,
    /// Candidate commit is ready for review and merge.
    Candidate,
}

/// Semantic visual tone for [`CanvasStageStatusModel`], aligned with `shared/ui` `SemanticTone`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasStageStatusTone {
    /// Neutral subtle tone.
    #[default]
    Muted,
    /// Standard foreground tone.
    Default,
    /// Active accent tone.
    Primary,
    /// Positive completion tone.
    Success,
    /// Warning / attention needed tone.
    Warning,
    /// Error / failure tone.
    Danger,
}

/// Raw session signals fed into [`derive_stage_status`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CanvasStageStatusInput {
    /// Requirement `state` string (e.g. `draft`, `planning`, `running`, `artifact_ready`, `failed`).
    pub session_state: String,
    /// Optional `executionState` override from the requirement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_state: Option<String>,
    /// Whether any turn, coordinator action, or send request is currently busy.
    pub session_busy: bool,
    /// Whether an assistant reply is actively streaming.
    pub streaming: bool,
    /// Whether a stop request is in progress.
    pub stopping: bool,
    /// Whether the user can currently stop the active run.
    pub can_stop: bool,
    /// Count of running/waiting tasks.
    pub active_task_count: usize,
    /// Live streaming text or active stage description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_excerpt: Option<String>,
    /// Session or delivery error message, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Whether a choice question is pending.
    pub has_question: bool,
    /// Prompt text of the pending choice question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question_prompt: Option<String>,
    /// Current discussion round status (`awaitingAnswer`, `awaitingConfirmation`, `confirmed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discussion_status: Option<String>,
    /// Summary or question text of the current discussion round.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discussion_summary: Option<String>,
    /// Whether a non-discussion plan is waiting for user confirmation (`ready`).
    pub has_pending_plan: bool,
    /// Whether a candidate commit is ready for review/merge.
    pub has_candidate: bool,
    /// Optional candidate status summary text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_summary: Option<String>,
    /// Message ID of the latest assistant reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_reply_id: Option<i64>,
    /// Text excerpt of the latest assistant reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_reply_excerpt: Option<String>,
    /// Assistant reply ID already dismissed by the user in the status bar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dismissed_reply_id: Option<i64>,
    /// Whether the current error banner has been dismissed by the user.
    pub dismissed_error: bool,
    /// Total number of virtual modules tracked in an active multi-file canvas build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas_build_total: Option<usize>,
    /// Number of completed virtual modules in an active multi-file canvas build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas_build_done: Option<usize>,
    /// Active module path or self-check label during a multi-file canvas build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas_build_active_label: Option<String>,
}

/// Pure view model rendered by `CanvasStageStatusBar.tsx`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CanvasStageStatusModel {
    /// Status strip category.
    pub kind: CanvasStageStatusKind,
    /// Visual tone token.
    pub tone: CanvasStageStatusTone,
    /// Short primary status label.
    pub label: String,
    /// Optional single-line truncated detail excerpt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    /// Whether a stop button should be offered.
    pub can_stop: bool,
    /// Whether the banner can be dismissed locally.
    pub dismissible: bool,
    /// Optional primary action button label (e.g. switch back to chat to act).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_label: Option<String>,
}

fn compact_excerpt(raw: Option<&str>, strip_error_prefix: bool) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    let cleaned = if strip_error_prefix {
        text.strip_prefix("Error:")
            .or_else(|| text.strip_prefix("Error："))
            .unwrap_or(text)
            .trim()
    } else {
        text
    };
    let mut collapsed = String::with_capacity(cleaned.len().min(STATUS_EXCERPT_MAX_CHARS * 4));
    let mut prev_space = false;
    let mut char_count = 0usize;
    let mut truncated = false;
    for ch in cleaned.chars() {
        if ch.is_whitespace() {
            if !prev_space && !collapsed.is_empty() {
                if char_count >= STATUS_EXCERPT_MAX_CHARS {
                    truncated = true;
                    break;
                }
                collapsed.push(' ');
                char_count += 1;
                prev_space = true;
            }
            continue;
        }
        prev_space = false;
        if char_count >= STATUS_EXCERPT_MAX_CHARS {
            truncated = true;
            break;
        }
        collapsed.push(ch);
        char_count += 1;
    }
    let trimmed = collapsed.trim_end();
    if trimmed.is_empty() {
        return None;
    }
    if truncated {
        Some(format!("{trimmed}..."))
    } else {
        Some(trimmed.to_owned())
    }
}

fn is_active_session_state(state: &str) -> bool {
    matches!(
        state,
        "planning" | "running" | "building" | "delivering" | "waiting" | "queued" | "handing_off"
    )
}

fn is_error_session_state(state: &str) -> bool {
    matches!(
        state,
        "failed" | "inspect" | "integration_conflict" | "delivery_interrupted"
    )
}

/// Derives the pure [`CanvasStageStatusModel`] for the canvas main-stage top status bar.
#[must_use]
pub fn derive_stage_status(input: &CanvasStageStatusInput) -> CanvasStageStatusModel {
    let state = input
        .execution_state
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(input.session_state.as_str())
        .trim();

    if input.has_question {
        return CanvasStageStatusModel {
            kind: CanvasStageStatusKind::Question,
            tone: CanvasStageStatusTone::Warning,
            label: "待回答问题".to_owned(),
            excerpt: compact_excerpt(input.question_prompt.as_deref(), false),
            can_stop: false,
            dismissible: false,
            action_label: Some("回对话回答".to_owned()),
        };
    }

    let discussion_status = input.discussion_status.as_deref().unwrap_or("");
    if discussion_status == "awaitingAnswer" || discussion_status == "awaitingConfirmation" {
        let (label, action) = if discussion_status == "awaitingAnswer" {
            ("讨论待回答", "回对话回答")
        } else {
            ("摘要待确认", "回对话确认")
        };
        return CanvasStageStatusModel {
            kind: CanvasStageStatusKind::Discussion,
            tone: CanvasStageStatusTone::Warning,
            label: label.to_owned(),
            excerpt: compact_excerpt(input.discussion_summary.as_deref(), false),
            can_stop: false,
            dismissible: false,
            action_label: Some(action.to_owned()),
        };
    }

    if input.has_pending_plan || state == "ready" {
        return CanvasStageStatusModel {
            kind: CanvasStageStatusKind::Discussion,
            tone: CanvasStageStatusTone::Warning,
            label: "计划待确认".to_owned(),
            excerpt: compact_excerpt(input.discussion_summary.as_deref(), false),
            can_stop: false,
            dismissible: false,
            action_label: Some("查看计划".to_owned()),
        };
    }

    let is_session_running =
        input.stopping || input.streaming || input.session_busy || is_active_session_state(state);
    let build_total = input.canvas_build_total.unwrap_or(0);
    let build_done = input.canvas_build_done.unwrap_or(0).min(build_total);
    let build_active_label = compact_excerpt(input.canvas_build_active_label.as_deref(), false);
    let has_canvas_build_progress =
        build_total > 0 && (build_done < build_total || build_active_label.is_some());
    let has_error_signal = is_error_session_state(state)
        || input
            .error_message
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty());

    if is_session_running || (has_canvas_build_progress && !has_error_signal) {
        let label = if input.stopping {
            "正在停止...".to_owned()
        } else if has_canvas_build_progress && !matches!(state, "planning" | "waiting" | "queued")
        {
            format!("构建中 {build_done}/{build_total} 模块")
        } else {
            match state {
                "planning" => "正在规划...".to_owned(),
                "building" => "正在合成候选...".to_owned(),
                "delivering" => "正在交付...".to_owned(),
                "handing_off" => "正在接力...".to_owned(),
                "waiting" | "queued" => "排队中...".to_owned(),
                "running" if input.active_task_count > 0 => {
                    format!("执行中 ({} 项任务)", input.active_task_count)
                }
                "running" => "执行中...".to_owned(),
                _ if input.streaming => "正在回复...".to_owned(),
                _ => "处理中...".to_owned(),
            }
        };
        let excerpt = if has_canvas_build_progress {
            build_active_label.or_else(|| compact_excerpt(input.live_excerpt.as_deref(), false))
        } else {
            compact_excerpt(input.live_excerpt.as_deref(), false)
        };
        return CanvasStageStatusModel {
            kind: CanvasStageStatusKind::Running,
            tone: CanvasStageStatusTone::Primary,
            label,
            excerpt,
            can_stop: !input.stopping && input.can_stop,
            dismissible: false,
            action_label: Some("查看对话".to_owned()),
        };
    }

    let err_excerpt = compact_excerpt(input.error_message.as_deref(), true);
    if !input.dismissed_error && (is_error_session_state(state) || err_excerpt.is_some()) {
        let label = match state {
            "integration_conflict" => "合并冲突",
            "delivery_interrupted" => "交付中断",
            "inspect" => "需要排查",
            _ => "执行出错",
        };
        return CanvasStageStatusModel {
            kind: CanvasStageStatusKind::Error,
            tone: CanvasStageStatusTone::Danger,
            label: label.to_owned(),
            excerpt: err_excerpt,
            can_stop: false,
            dismissible: true,
            action_label: Some("回对话查看".to_owned()),
        };
    }

    if state == "artifact_ready"
        || (input.has_candidate && !matches!(state, "merged" | "applied" | "completed"))
    {
        return CanvasStageStatusModel {
            kind: CanvasStageStatusKind::Candidate,
            tone: CanvasStageStatusTone::Success,
            label: "候选提交就绪".to_owned(),
            excerpt: compact_excerpt(
                input
                    .candidate_summary
                    .as_deref()
                    .or(input.last_reply_excerpt.as_deref()),
                false,
            ),
            can_stop: false,
            dismissible: false,
            action_label: Some("去审查合并".to_owned()),
        };
    }

    let reply_excerpt = compact_excerpt(input.last_reply_excerpt.as_deref(), false);
    let reply_dismissed = matches!(
        (input.last_reply_id, input.dismissed_reply_id),
        (Some(last), Some(dismissed)) if last == dismissed
    );
    if !reply_dismissed && reply_excerpt.is_some() {
        return CanvasStageStatusModel {
            kind: CanvasStageStatusKind::Reply,
            tone: CanvasStageStatusTone::Default,
            label: "新回复".to_owned(),
            excerpt: reply_excerpt,
            can_stop: false,
            dismissible: true,
            action_label: Some("回对话".to_owned()),
        };
    }

    CanvasStageStatusModel::default()
}

#[derive(Debug, Clone, Default)]
struct SessionStageMemory {
    main_view: CanvasMainView,
    stage_canvas_id: Option<String>,
    manually_dismissed: bool,
}

#[derive(Debug)]
struct AutoPresentCandidate<'a> {
    item: &'a CanvasAutoPresentCanvas,
    is_new: bool,
    is_interactive: bool,
}

fn current_epoch_ms() -> i64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

fn make_session_key(root: &str, requirement: &str) -> Option<String> {
    let r = root.trim();
    let req = requirement.trim();
    if r.is_empty() || req.is_empty() {
        None
    } else {
        Some(format!("{r}\0{req}"))
    }
}

fn dedup_non_empty(ids: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Stateful Rust engine driving per-session canvas stage view memory, anti-double-WebView
/// invariants, smart auto-present decisions, `window.avaloon` security guardrails,
/// and stage status-bar derivation.
#[derive(Debug, Default)]
pub struct CanvasStageEngine {
    active_session_key: Option<String>,
    active_canvas_ids: Vec<String>,
    sessions: HashMap<String, SessionStageMemory>,
    session_order: VecDeque<String>,
    seen_session_key: Option<String>,
    seen_versions: HashMap<String, i64>,
    last_prompt_at_ms: HashMap<String, i64>,
}

impl CanvasStageEngine {
    /// Creates a new empty stage engine.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the active session's current primary view (`chat` or `canvas`).
    #[must_use]
    pub fn main_view(&self) -> CanvasMainView {
        self.current_memory()
            .map_or(CanvasMainView::Chat, |mem| mem.main_view)
    }

    /// Returns the active session's selected stage canvas ID, if any.
    #[must_use]
    pub fn stage_canvas_id(&self) -> Option<&str> {
        self.current_memory()
            .and_then(|mem| mem.stage_canvas_id.as_deref())
    }

    /// Returns whether the user explicitly exited the canvas stage back to chat in the active session.
    #[must_use]
    pub fn is_canvas_stage_dismissed(&self) -> bool {
        self.current_memory()
            .is_some_and(|mem| mem.manually_dismissed)
    }

    fn current_memory(&self) -> Option<&SessionStageMemory> {
        let key = self.active_session_key.as_deref()?;
        self.sessions.get(key)
    }

    fn ensure_session_mut(&mut self, key: &str) -> &mut SessionStageMemory {
        if !self.sessions.contains_key(key) {
            if self.sessions.len() >= MAX_REMEMBERED_SESSIONS {
                while let Some(oldest) = self.session_order.pop_front() {
                    if self.active_session_key.as_deref() == Some(oldest.as_str()) {
                        self.session_order.push_back(oldest);
                        break;
                    }
                    if self.sessions.remove(&oldest).is_some() {
                        break;
                    }
                }
            }
            self.session_order.push_back(key.to_owned());
            self.sessions
                .insert(key.to_owned(), SessionStageMemory::default());
        }
        self.sessions
            .get_mut(key)
            .expect("session entry inserted immediately above")
    }

    fn current_pair(&self) -> (CanvasMainView, Option<String>) {
        self.current_memory()
            .map_or((CanvasMainView::Chat, None), |mem| {
                (mem.main_view, mem.stage_canvas_id.clone())
            })
    }

    fn build_state(
        &self,
        prev: (CanvasMainView, Option<String>),
        force_close_inspector: bool,
    ) -> CanvasStageViewState {
        let (main_view, stage_canvas_id) = self.current_pair();
        let changed = prev.0 != main_view || prev.1 != stage_canvas_id;
        CanvasStageViewState {
            main_view,
            stage_canvas_id,
            should_close_canvas_inspector: force_close_inspector
                || main_view == CanvasMainView::Canvas,
            changed,
        }
    }

    /// Activates a repository session, restoring remembered view state and reconciling against
    /// `active_canvas_ids` when already loaded (`Some`).
    pub fn activate_session(
        &mut self,
        root: &str,
        requirement: &str,
        active_canvas_ids: Option<&[String]>,
    ) -> CanvasStageViewState {
        let prev = self.current_pair();
        let Some(key) = make_session_key(root, requirement) else {
            self.active_session_key = None;
            self.active_canvas_ids.clear();
            self.seen_session_key = None;
            self.seen_versions.clear();
            return self.build_state(prev, false);
        };

        let switched = self.active_session_key.as_deref() != Some(key.as_str());
        self.active_session_key = Some(key.clone());
        if switched {
            self.active_canvas_ids.clear();
            if self.seen_session_key.as_deref() != Some(key.as_str()) {
                self.seen_session_key = None;
                self.seen_versions.clear();
            }
        }

        if let Some(ids) = active_canvas_ids {
            let cleaned = dedup_non_empty(ids);
            self.active_canvas_ids = cleaned.clone();
            let mem = self.ensure_session_mut(&key);
            reconcile_memory(mem, &cleaned);
        } else {
            let mem = self.ensure_session_mut(&key);
            if mem.main_view == CanvasMainView::Canvas && mem.stage_canvas_id.is_none() {
                mem.main_view = CanvasMainView::Chat;
            }
        }

        self.build_state(prev, false)
    }

    /// Reconciles the active session against its latest non-archived active canvas IDs,
    /// falling back to `chat` automatically when no active canvases remain.
    pub fn sync_canvases(&mut self, active_canvas_ids: &[String]) -> CanvasStageViewState {
        let prev = self.current_pair();
        let cleaned = dedup_non_empty(active_canvas_ids);
        self.active_canvas_ids = cleaned.clone();
        let Some(key) = self.active_session_key.clone() else {
            return self.build_state(prev, false);
        };
        let mem = self.ensure_session_mut(&key);
        reconcile_memory(mem, &cleaned);
        self.build_state(prev, false)
    }

    /// Enters the main canvas stage for `canvas_id` (or the remembered / first active canvas).
    ///
    /// Automatically falls back to `chat` if no active canvas exists to display.
    pub fn enter_stage(&mut self, canvas_id: Option<&str>) -> CanvasStageViewState {
        let prev = self.current_pair();
        let Some(key) = self.active_session_key.clone() else {
            return self.build_state(prev, false);
        };
        let explicit = canvas_id.map(str::trim).filter(|s| !s.is_empty());
        let active_ids = self.active_canvas_ids.clone();
        let mem = self.ensure_session_mut(&key);

        let target = if let Some(id) = explicit {
            Some(id.to_owned())
        } else if let Some(existing) = mem.stage_canvas_id.as_deref()
            && active_ids.iter().any(|id| id == existing)
        {
            Some(existing.to_owned())
        } else {
            active_ids.first().cloned()
        };

        if let Some(target_id) = target {
            if !self.active_canvas_ids.iter().any(|id| id == &target_id) {
                self.active_canvas_ids.push(target_id.clone());
            }
            let mem = self.ensure_session_mut(&key);
            mem.main_view = CanvasMainView::Canvas;
            mem.stage_canvas_id = Some(target_id);
            mem.manually_dismissed = false;
        } else {
            mem.main_view = CanvasMainView::Chat;
            mem.stage_canvas_id = None;
        }

        self.build_state(prev, false)
    }

    /// Exits the main canvas stage back to `chat`, preserving the selected `stage_canvas_id`.
    ///
    /// When `manual` is `true`, marks the session as manually dismissed so auto-present does not
    /// immediately yank the user back to the canvas stage.
    pub fn exit_stage(&mut self, manual: bool) -> CanvasStageViewState {
        let prev = self.current_pair();
        let Some(key) = self.active_session_key.clone() else {
            return self.build_state(prev, false);
        };
        let mem = self.ensure_session_mut(&key);
        mem.main_view = CanvasMainView::Chat;
        if manual {
            mem.manually_dismissed = true;
        }
        self.build_state(prev, false)
    }

    /// Toggles between `chat` and `canvas` main views.
    ///
    /// If already in `canvas` view and `canvas_id` targets a different canvas, switches to that
    /// canvas instead of exiting.
    pub fn toggle_stage(&mut self, canvas_id: Option<&str>) -> CanvasStageViewState {
        let explicit = canvas_id.map(str::trim).filter(|s| !s.is_empty());
        if self.main_view() == CanvasMainView::Canvas {
            if let Some(target) = explicit
                && self.stage_canvas_id() != Some(target)
            {
                return self.enter_stage(Some(target));
            }
            self.exit_stage(true)
        } else {
            self.enter_stage(explicit)
        }
    }

    /// Updates the selected stage canvas ID for the active session without forcing a view switch.
    pub fn set_stage_canvas(&mut self, canvas_id: &str) -> CanvasStageViewState {
        let prev = self.current_pair();
        let trimmed = canvas_id.trim();
        let Some(key) = self.active_session_key.clone() else {
            return self.build_state(prev, false);
        };
        if trimmed.is_empty() {
            return self.build_state(prev, false);
        }
        let mem = self.ensure_session_mut(&key);
        mem.stage_canvas_id = Some(trimmed.to_owned());
        self.build_state(prev, false)
    }

    /// Enforces the anti-double-WebView invariant when the right-side `canvas` inspector opens:
    /// exits the main canvas stage back to `chat` so the same canvas is never dual-mounted.
    pub fn on_open_canvas_inspector(&mut self, canvas_id: Option<&str>) -> CanvasStageViewState {
        let prev = self.current_pair();
        let Some(key) = self.active_session_key.clone() else {
            return self.build_state(prev, false);
        };
        let explicit = canvas_id.map(str::trim).filter(|s| !s.is_empty());
        let mem = self.ensure_session_mut(&key);
        if let Some(id) = explicit {
            mem.stage_canvas_id = Some(id.to_owned());
        }
        if mem.main_view == CanvasMainView::Canvas {
            mem.main_view = CanvasMainView::Chat;
        }
        self.build_state(prev, false)
    }

    /// Exits the main canvas stage back to `chat` when wide diff opens so WebView2 does not
    /// occlude or conflict with the wide diff surface.
    pub fn on_open_wide_diff(&mut self) -> CanvasStageViewState {
        self.exit_stage(false)
    }

    /// Evaluates smart canvas auto-present rules on snapshot updates.
    ///
    /// - Seeds baseline versions on first snapshot of a session without triggering auto-present.
    /// - Already in `canvas` main view: follows any non-user canvas creation or update.
    /// - In `chat` main view: auto-enters `canvas` stage when an agent creates a new interactive
    ///   (`html`/`react`/`vue`) canvas while there is no blocking question/discussion/plan and the
    ///   user has not manually exited the stage; otherwise opens the right-side canvas inspector
    ///   on desktop when appropriate.
    pub fn evaluate_auto_present(
        &mut self,
        input: &CanvasAutoPresentInput,
    ) -> CanvasAutoPresentDecision {
        let Some(session_key) = make_session_key(&input.root, &input.requirement) else {
            self.seen_session_key = None;
            self.seen_versions.clear();
            return CanvasAutoPresentDecision {
                action: CanvasAutoPresentAction::None,
                canvas_id: None,
                main_view: self.main_view(),
                stage_canvas_id: self.stage_canvas_id().map(str::to_owned),
                should_close_canvas_inspector: self.main_view() == CanvasMainView::Canvas,
            };
        };

        if !input.snapshot_ready {
            self.seen_session_key = None;
            self.seen_versions.clear();
            return self.current_auto_present_none(&session_key);
        }

        if self.active_session_key.is_none() {
            self.active_session_key = Some(session_key.clone());
        }

        if self.seen_session_key.as_deref() != Some(session_key.as_str()) {
            self.seen_session_key = Some(session_key.clone());
            self.seen_versions.clear();
            for item in &input.canvases {
                self.seen_versions
                    .insert(item.id.clone(), item.current_version);
            }
            return self.current_auto_present_none(&session_key);
        }

        let mut best: Option<AutoPresentCandidate<'_>> = None;
        let mut map_changed = self.seen_versions.len() != input.canvases.len();

        for item in &input.canvases {
            let prev_ver = self.seen_versions.get(&item.id).copied();
            if prev_ver != Some(item.current_version) {
                map_changed = true;
            }
            if item.archived || item.created_by_kind == CanvasAuthorKind::User {
                continue;
            }
            let is_new = prev_ver.is_none();
            let is_updated = prev_ver.is_some_and(|ver| item.current_version > ver);
            if !is_new && !is_updated {
                continue;
            }
            let is_interactive = item.kind.is_interactive_sandbox();
            let prefer = match &best {
                None => true,
                Some(prev) => {
                    item.updated_at > prev.item.updated_at
                        || (item.updated_at == prev.item.updated_at
                            && ((is_interactive && !prev.is_interactive)
                                || (is_interactive == prev.is_interactive
                                    && is_new
                                    && !prev.is_new)))
                }
            };
            if prefer {
                best = Some(AutoPresentCandidate {
                    item,
                    is_new,
                    is_interactive,
                });
            }
        }

        if map_changed {
            self.seen_versions.clear();
            for item in &input.canvases {
                self.seen_versions
                    .insert(item.id.clone(), item.current_version);
            }
        }

        let Some(candidate) = best else {
            return self.current_auto_present_none(&session_key);
        };

        let chosen_id = candidate.item.id.clone();
        if self.active_session_key.as_deref() == Some(session_key.as_str()) {
            let active_ids: Vec<String> = input
                .canvases
                .iter()
                .filter(|c| !c.archived)
                .map(|c| c.id.clone())
                .collect();
            self.active_canvas_ids = dedup_non_empty(&active_ids);
        }

        let mem = self.ensure_session_mut(&session_key);

        if mem.main_view == CanvasMainView::Canvas {
            mem.stage_canvas_id = Some(chosen_id.clone());
            return CanvasAutoPresentDecision {
                action: CanvasAutoPresentAction::EnterStage,
                canvas_id: Some(chosen_id.clone()),
                main_view: CanvasMainView::Canvas,
                stage_canvas_id: Some(chosen_id),
                should_close_canvas_inspector: true,
            };
        }

        let has_blocking =
            input.has_pending_question || input.has_pending_discussion || input.has_pending_plan;

        if candidate.is_interactive && candidate.is_new && !has_blocking && !mem.manually_dismissed
        {
            mem.main_view = CanvasMainView::Canvas;
            mem.stage_canvas_id = Some(chosen_id.clone());
            mem.manually_dismissed = false;
            return CanvasAutoPresentDecision {
                action: CanvasAutoPresentAction::EnterStage,
                canvas_id: Some(chosen_id.clone()),
                main_view: CanvasMainView::Canvas,
                stage_canvas_id: Some(chosen_id),
                should_close_canvas_inspector: true,
            };
        }

        let should_open_desktop_inspector = if input.is_mobile {
            false
        } else if candidate.is_interactive {
            if mem.manually_dismissed {
                input.inspector_is_canvas
                    && input.inspector_canvas_id.as_deref() != Some(chosen_id.as_str())
            } else {
                !input.inspector_open
                    || (input.inspector_is_canvas
                        && input.inspector_canvas_id.as_deref() != Some(chosen_id.as_str()))
            }
        } else {
            !input.inspector_open
                || (input.inspector_is_canvas
                    && input.inspector_canvas_id.as_deref() != Some(chosen_id.as_str()))
        };

        let main_view = mem.main_view;
        let stage_canvas_id = mem.stage_canvas_id.clone();

        if should_open_desktop_inspector {
            CanvasAutoPresentDecision {
                action: CanvasAutoPresentAction::OpenInspector,
                canvas_id: Some(chosen_id),
                main_view,
                stage_canvas_id,
                should_close_canvas_inspector: false,
            }
        } else {
            CanvasAutoPresentDecision {
                action: CanvasAutoPresentAction::None,
                canvas_id: None,
                main_view,
                stage_canvas_id,
                should_close_canvas_inspector: false,
            }
        }
    }

    fn current_auto_present_none(&self, session_key: &str) -> CanvasAutoPresentDecision {
        let (main_view, stage_canvas_id) = self
            .sessions
            .get(session_key)
            .map_or((CanvasMainView::Chat, None), |mem| {
                (mem.main_view, mem.stage_canvas_id.clone())
            });
        CanvasAutoPresentDecision {
            action: CanvasAutoPresentAction::None,
            canvas_id: None,
            main_view,
            stage_canvas_id,
            should_close_canvas_inspector: main_view == CanvasMainView::Canvas,
        }
    }

    /// Parses and evaluates a raw sandbox WebView `postMessage` string against all security
    /// guardrails (`userActivated`, per-canvas 1000ms cooldown, read-only/offline blocks,
    /// payload limits, Mermaid bridge isolation) and produces a [`BridgeDispatchPlan`].
    pub fn evaluate_bridge_message(
        &mut self,
        input: &BridgeMessageEvalInput,
    ) -> BridgeDispatchPlan {
        let msg = match parse_sandbox_post_message_detailed(&input.raw) {
            Ok(parsed) => parsed,
            Err(rej) => {
                if let Some(request_id) = rej.request_id {
                    return BridgeDispatchPlan::reject(request_id, rej.reason);
                }
                return BridgeDispatchPlan::ignore();
            }
        };

        let is_avaloon_msg = matches!(
            msg,
            SandboxPostMessage::AvaloonPrompt { .. }
                | SandboxPostMessage::AvaloonFillDraft { .. }
                | SandboxPostMessage::AvaloonAction { .. }
                | SandboxPostMessage::AvaloonToast { .. }
                | SandboxPostMessage::AvaloonCopy { .. }
                | SandboxPostMessage::AvaloonStateSet { .. }
        );
        if is_avaloon_msg && !input.kind.is_interactive_sandbox() {
            return match msg {
                SandboxPostMessage::AvaloonPrompt { request_id, .. }
                | SandboxPostMessage::AvaloonAction { request_id, .. }
                | SandboxPostMessage::AvaloonCopy { request_id, .. }
                | SandboxPostMessage::AvaloonStateSet { request_id, .. } => {
                    BridgeDispatchPlan::reject(request_id, "当前画布类型不支持交互桥")
                }
                _ => BridgeDispatchPlan::ignore(),
            };
        }

        let now_ms = input.now_ms.unwrap_or_else(current_epoch_ms);

        match msg {
            SandboxPostMessage::Ready => BridgeDispatchPlan {
                action: BridgeDispatchAction::Ready,
                ..BridgeDispatchPlan::default()
            },
            SandboxPostMessage::Resize { height } => BridgeDispatchPlan {
                action: BridgeDispatchAction::Resize,
                height: Some(height),
                ..BridgeDispatchPlan::default()
            },
            SandboxPostMessage::RuntimeError { message, line, col } => BridgeDispatchPlan {
                action: BridgeDispatchAction::RuntimeError,
                text: Some(message),
                line,
                col,
                ..BridgeDispatchPlan::default()
            },
            SandboxPostMessage::LinkClick { href } => BridgeDispatchPlan {
                action: BridgeDispatchAction::LinkClick,
                href: Some(href),
                ..BridgeDispatchPlan::default()
            },
            SandboxPostMessage::MermaidSvg { svg } => {
                if input.kind != CanvasKind::Mermaid {
                    return BridgeDispatchPlan::ignore();
                }
                BridgeDispatchPlan {
                    action: BridgeDispatchAction::MermaidSvg,
                    svg: Some(svg),
                    ..BridgeDispatchPlan::default()
                }
            }
            SandboxPostMessage::AvaloonPrompt {
                request_id,
                text,
                mode,
                user_activated,
            } => self.evaluate_prompt_or_action(
                input,
                now_ms,
                request_id,
                user_activated,
                mode,
                None,
                format_bridge_prompt_text(&input.slug, input.version, &text),
            ),
            SandboxPostMessage::AvaloonAction {
                request_id,
                action,
                payload,
                mode,
                user_activated,
            } => {
                let formatted = format_bridge_action_text(
                    &input.slug,
                    input.version,
                    &action,
                    payload.as_ref(),
                );
                self.evaluate_prompt_or_action(
                    input,
                    now_ms,
                    request_id,
                    user_activated,
                    mode,
                    Some(action),
                    formatted,
                )
            }
            SandboxPostMessage::AvaloonFillDraft { text } => {
                if !input.allow_fill_draft || input.read_only {
                    return BridgeDispatchPlan::ignore();
                }
                BridgeDispatchPlan {
                    action: BridgeDispatchAction::FillDraft,
                    text: Some(text),
                    ..BridgeDispatchPlan::default()
                }
            }
            SandboxPostMessage::AvaloonToast { message, tone } => BridgeDispatchPlan {
                action: BridgeDispatchAction::Toast,
                text: Some(message),
                tone: Some(tone.unwrap_or_default()),
                ..BridgeDispatchPlan::default()
            },
            SandboxPostMessage::AvaloonCopy { request_id, text } => BridgeDispatchPlan {
                action: BridgeDispatchAction::CopyText,
                request_id: Some(request_id),
                text: Some(text),
                ..BridgeDispatchPlan::default()
            },
            SandboxPostMessage::AvaloonStateSet {
                request_id,
                state,
                replace,
            } => {
                if !input.allow_state_persist {
                    return BridgeDispatchPlan::reject(request_id, "当前视图不支持保存画布状态");
                }
                if input.read_only {
                    return BridgeDispatchPlan::reject(
                        request_id,
                        "当前会话为只读模式，无法保存画布状态",
                    );
                }
                if input.offline {
                    return BridgeDispatchPlan::reject(
                        request_id,
                        "当前处于离线状态，无法保存画布状态",
                    );
                }
                BridgeDispatchPlan {
                    action: BridgeDispatchAction::PersistState,
                    request_id: Some(request_id),
                    state: Some(state),
                    replace,
                    ..BridgeDispatchPlan::default()
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_prompt_or_action(
        &mut self,
        input: &BridgeMessageEvalInput,
        now_ms: i64,
        request_id: String,
        user_activated: bool,
        mode: Option<CanvasBridgePromptMode>,
        bridge_action: Option<String>,
        formatted_text: String,
    ) -> BridgeDispatchPlan {
        if !input.allow_prompt_dispatch {
            return BridgeDispatchPlan::reject(request_id, "当前视图不支持向对话发送消息");
        }
        if input.read_only {
            return BridgeDispatchPlan::reject(request_id, "当前会话为只读模式，无法发送消息");
        }
        if input.offline {
            return BridgeDispatchPlan::reject(request_id, "当前处于离线状态，无法发送消息");
        }
        if !user_activated {
            return BridgeDispatchPlan::reject(
                request_id,
                "仅支持由用户主动点击或按键触发对话发送",
            );
        }

        let cooldown_key = format!("{}\0{}\0{}", input.root, input.requirement, input.canvas_id);
        let cooldown_ms = i64::try_from(CANVAS_BRIDGE_COOLDOWN_MS).unwrap_or(1_000);
        if let Some(&prev_ms) = self.last_prompt_at_ms.get(&cooldown_key) {
            let elapsed = now_ms.saturating_sub(prev_ms);
            if elapsed >= 0 && elapsed < cooldown_ms {
                return BridgeDispatchPlan::reject(request_id, "操作过于频繁，请 1 秒后再试");
            }
        }

        if self.last_prompt_at_ms.len() >= MAX_COOLDOWN_ENTRIES {
            self.last_prompt_at_ms
                .retain(|_, ts| now_ms.saturating_sub(*ts) < COOLDOWN_EVICT_AGE_MS);
            if self.last_prompt_at_ms.len() >= MAX_COOLDOWN_ENTRIES {
                self.last_prompt_at_ms.clear();
            }
        }
        self.last_prompt_at_ms.insert(cooldown_key, now_ms);

        BridgeDispatchPlan {
            action: BridgeDispatchAction::SendPrompt,
            request_id: Some(request_id),
            text: Some(formatted_text),
            mode,
            bridge_action,
            ..BridgeDispatchPlan::default()
        }
    }

    /// Derives the pure [`CanvasStageStatusModel`] for the canvas main-stage top status strip.
    #[must_use]
    pub fn derive_stage_status(&self, input: &CanvasStageStatusInput) -> CanvasStageStatusModel {
        derive_stage_status(input)
    }
}

fn reconcile_memory(mem: &mut SessionStageMemory, active_canvas_ids: &[String]) {
    if active_canvas_ids.is_empty() {
        mem.main_view = CanvasMainView::Chat;
        mem.stage_canvas_id = None;
        return;
    }
    let current_valid = mem
        .stage_canvas_id
        .as_deref()
        .is_some_and(|id| active_canvas_ids.iter().any(|candidate| candidate == id));
    if !current_valid {
        mem.stage_canvas_id = active_canvas_ids.first().cloned();
    }
}
