use super::{
    AgentSession, BoardMcpEndpoint, COMMAND_ERROR_TAIL_CHARS, Cancellation, Cli, CodexPolicy,
    ExecutionTimeouts, FRAME_LIMIT, Invocation, NativeNextTurn, NativeTurnCommand,
    NativeTurnControl, NativeTurnOutcome, NativeTurnRequest, ProcessTree, RoleConfig,
    SessionPurpose, StopTarget, TaskControl, TaskControlEvent, TaskInstruction, TaskRunError,
    TimeoutKind, bound_command_output, command_error_tail,
    command_event::{CommandEvent, CommandOutcome},
    encode_image,
};
use crate::prompts;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    future::Future,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time::timeout;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileChangeKind {
    Add,
    Update,
    Delete,
}

impl FileChangeKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }
}

fn to_posix_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    if let Some(unc) = normalized.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else {
        normalized
            .strip_prefix("//?/")
            .unwrap_or(&normalized)
            .to_owned()
    }
}

fn has_windows_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn strip_dir_prefix<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    if dir == "/" {
        return path.strip_prefix('/');
    }
    if dir.is_empty() || path.len() < dir.len() || !path.is_char_boundary(dir.len()) {
        return None;
    }
    let head = &path[..dir.len()];
    let matched = if cfg!(windows) || has_windows_drive(dir) {
        head.eq_ignore_ascii_case(dir)
    } else {
        head == dir
    };
    if !matched {
        return None;
    }
    let rest = &path[dir.len()..];
    if rest.is_empty() {
        Some("")
    } else {
        rest.strip_prefix('/').map(|s| s.trim_start_matches('/'))
    }
}

fn normalize_file_path(raw: &str, cwd: &Path) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let raw_posix = to_posix_path(raw);
    let mut raw_clean = raw_posix.as_str();
    if raw_clean != "." {
        while let Some(rest) = raw_clean.strip_prefix("./") {
            raw_clean = rest;
        }
    }

    let cwd_posix = to_posix_path(&cwd.to_string_lossy());
    let cwd_clean = if cwd_posix == "/" {
        "/"
    } else {
        let mut s = cwd_posix.trim_end_matches('/');
        while let Some(rest) = s.strip_prefix("./") {
            s = rest;
        }
        s
    };

    let mut rel = strip_dir_prefix(raw_clean, cwd_clean).unwrap_or(raw_clean);
    while let Some(rest) = rel.strip_prefix("./") {
        rel = rest;
    }
    let rel = rel.trim_end_matches('/');
    if rel.is_empty() || rel == "." {
        None
    } else {
        Some(rel.to_owned())
    }
}

fn push_unique(paths: &mut Vec<String>, path: String) {
    if !paths.iter().any(|existing| existing == &path) {
        paths.push(path);
    }
}

fn upsert_file(files: &mut Vec<(String, FileChangeKind)>, path: String, kind: FileChangeKind) {
    if let Some((_, existing)) = files.iter_mut().find(|(p, _)| p == &path) {
        *existing = kind;
    } else {
        files.push((path, kind));
    }
}

fn insert_file_if_missing(
    files: &mut Vec<(String, FileChangeKind)>,
    path: String,
    kind: FileChangeKind,
) {
    if !files.iter().any(|(p, _)| p == &path) {
        files.push((path, kind));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AutoReviewInfo {
    escalated: bool,
    trigger: Option<String>,
    reason: Option<String>,
}

impl AutoReviewInfo {
    fn merge(&mut self, incoming: Self) -> bool {
        let mut changed = false;
        if incoming.escalated && !self.escalated {
            self.escalated = true;
            changed = true;
        }
        if incoming.trigger.is_some() && self.trigger != incoming.trigger {
            self.trigger = incoming.trigger;
            changed = true;
        }
        if incoming.reason.is_some() && self.reason != incoming.reason {
            self.reason = incoming.reason;
            changed = true;
        }
        changed
    }

    fn to_json(&self) -> Value {
        let mut map = serde_json::Map::with_capacity(4);
        map.insert(
            "status".into(),
            json!(if self.escalated {
                "escalated"
            } else {
                "approved"
            }),
        );
        map.insert("escalated".into(), json!(self.escalated));
        if let Some(trigger) = &self.trigger {
            map.insert("trigger".into(), json!(trigger));
        }
        if let Some(reason) = &self.reason {
            map.insert("reason".into(), json!(reason));
        }
        Value::Object(map)
    }
}

fn non_empty_str(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn first_non_empty<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| obj.get(key).and_then(non_empty_str))
}

fn first_distinct<'a>(obj: &'a Value, keys: &[&str], exclude: Option<&str>) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        obj.get(key)
            .and_then(non_empty_str)
            .filter(|text| exclude != Some(*text))
    })
}

fn extract_auto_review_meta(container: &Value) -> Option<&Value> {
    container
        .pointer("/_meta/antigravity/autoReview")
        .filter(|value| value.is_object())
}

const ESCALATED_DECISIONS: &[&str] = &[
    "escalated",
    "escalate",
    "ask",
    "prompt",
    "blocked",
    "denied",
    "deny",
    "rejected",
    "reject",
    "require_approval",
    "needs_review",
    "review",
];
const APPROVED_DECISIONS: &[&str] = &[
    "approved",
    "auto_approved",
    "auto-approved",
    "allow",
    "allowed",
    "auto_allowed",
    "auto-allowed",
    "pass",
    "passed",
];

fn parse_auto_review(raw: &Value, from_permission: bool) -> Option<AutoReviewInfo> {
    let obj = raw.as_object()?;
    let trigger_val = obj.get("trigger");
    let trigger = trigger_val
        .and_then(|value| {
            non_empty_str(value).or_else(|| {
                first_non_empty(
                    value,
                    &[
                        "type", "name", "kind", "code", "category", "rule", "pattern",
                    ],
                )
            })
        })
        .or_else(|| first_non_empty(raw, &["triggerType", "trigger_type", "category", "rule"]))
        .map(str::to_owned);

    let exclude = trigger.as_deref();
    let reason = first_distinct(
        raw,
        &[
            "reason",
            "message",
            "explanation",
            "description",
            "detail",
            "summary",
        ],
        exclude,
    )
    .or_else(|| {
        obj.get("classifier")
            .and_then(|c| first_distinct(c, &["reason", "message"], exclude))
    })
    .or_else(|| {
        trigger_val.and_then(|t| {
            first_distinct(
                t,
                &["reason", "message", "description", "detail", "explanation"],
                exclude,
            )
        })
    })
    .or_else(|| first_distinct(raw, &["rule"], exclude))
    .or_else(|| trigger_val.and_then(|t| first_distinct(t, &["rule", "pattern"], exclude)))
    .map(str::to_owned);

    let parsed_escalated = obj.get("escalated").and_then(Value::as_bool).or_else(|| {
        let decision =
            first_non_empty(raw, &["decision", "status", "verdict", "outcome", "action"])?;
        if ESCALATED_DECISIONS
            .iter()
            .any(|candidate| decision.eq_ignore_ascii_case(candidate))
        {
            Some(true)
        } else if APPROVED_DECISIONS
            .iter()
            .any(|candidate| decision.eq_ignore_ascii_case(candidate))
        {
            Some(false)
        } else {
            None
        }
    });

    let escalated = match parsed_escalated {
        Some(value) => value,
        None if from_permission => true,
        None if trigger.is_some() => true,
        None if reason.is_some() => false,
        None => return None,
    };

    Some(AutoReviewInfo {
        escalated,
        trigger,
        reason,
    })
}

fn parse_permission_auto_review(params: &Value, meta: Option<&Value>) -> AutoReviewInfo {
    let mut info = meta
        .and_then(|raw| parse_auto_review(raw, true))
        .unwrap_or_else(|| AutoReviewInfo {
            escalated: true,
            trigger: non_empty_str(&params["trigger"]).map(str::to_owned),
            reason: None,
        });
    if info.reason.is_none() {
        info.reason = first_distinct(
            params,
            &["reason", "message", "description"],
            info.trigger.as_deref(),
        )
        .map(str::to_owned);
    }
    info.escalated = true;
    info
}

struct ToolCall {
    kind: Option<String>,
    label: String,
    command: Option<String>,
    start: Instant,
    status: Option<String>,
    exit_code: Option<i64>,
    detail: Option<String>,
    stderr: Option<String>,
    output: Option<String>,
    auto_review: Option<AutoReviewInfo>,
    permission_cancelled: bool,
    diff_files: Vec<(String, FileChangeKind)>,
    move_sources: Vec<String>,
    move_dests: Vec<String>,
    touched_paths: Vec<String>,
}

impl ToolCall {
    fn is_command(&self) -> bool {
        self.kind.as_deref() == Some("execute")
    }

    fn record_files(&mut self, update: &Value, cwd: &Path) {
        for item in update["content"].as_array().into_iter().flatten() {
            if item["type"] == "diff"
                && let Some(path) = item["path"]
                    .as_str()
                    .and_then(|p| normalize_file_path(p, cwd))
            {
                let kind = if item["oldText"].is_null() {
                    FileChangeKind::Add
                } else {
                    FileChangeKind::Update
                };
                upsert_file(&mut self.diff_files, path, kind);
            }
        }
        for location in update["locations"].as_array().into_iter().flatten() {
            if let Some(path) = location["path"]
                .as_str()
                .or_else(|| location.as_str())
                .and_then(|p| normalize_file_path(p, cwd))
            {
                push_unique(&mut self.touched_paths, path);
            }
        }
        let Some(input) = update["rawInput"].as_object() else {
            return;
        };
        const PATH_KEYS: &[&str] = &[
            "Path",
            "TargetFile",
            "file_path",
            "path",
            "FilePath",
            "filePath",
            "target_file",
            "TargetPath",
            "target_path",
            "AbsolutePath",
            "notebook_path",
        ];
        const PATH_LIST_KEYS: &[&str] = &["paths", "Paths", "files", "Files"];
        const SOURCE_KEYS: &[&str] = &[
            "from",
            "From",
            "source",
            "Source",
            "source_path",
            "SourcePath",
            "old_path",
            "oldPath",
            "OldPath",
        ];
        const DEST_KEYS: &[&str] = &[
            "to",
            "To",
            "destination",
            "Destination",
            "dest",
            "destination_path",
            "DestinationPath",
            "new_path",
            "newPath",
            "NewPath",
        ];
        for key in PATH_KEYS {
            if let Some(path) = input
                .get(*key)
                .and_then(Value::as_str)
                .and_then(|p| normalize_file_path(p, cwd))
            {
                push_unique(&mut self.touched_paths, path);
            }
        }
        for key in PATH_LIST_KEYS {
            for item in input
                .get(*key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(path) = item
                    .as_str()
                    .or_else(|| item["path"].as_str())
                    .and_then(|p| normalize_file_path(p, cwd))
                {
                    push_unique(&mut self.touched_paths, path);
                }
            }
        }
        for key in SOURCE_KEYS {
            if let Some(path) = input
                .get(*key)
                .and_then(Value::as_str)
                .and_then(|p| normalize_file_path(p, cwd))
            {
                push_unique(&mut self.move_sources, path);
            }
        }
        for key in DEST_KEYS {
            if let Some(path) = input
                .get(*key)
                .and_then(Value::as_str)
                .and_then(|p| normalize_file_path(p, cwd))
            {
                push_unique(&mut self.move_dests, path);
            }
        }
    }

    fn record_auto_review(&mut self, incoming: AutoReviewInfo) -> bool {
        if let Some(existing) = &mut self.auto_review {
            existing.merge(incoming)
        } else {
            self.auto_review = Some(incoming);
            true
        }
    }

    fn escalated(&self) -> bool {
        self.permission_cancelled || self.auto_review.as_ref().is_some_and(|ar| ar.escalated)
    }

    fn escalation_error(&self) -> Option<String> {
        if !self.escalated() {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(ar) = &self.auto_review {
            if let Some(trigger) = ar.trigger.as_deref().filter(|s| !s.is_empty()) {
                parts.push(format!("触发: {trigger}"));
            }
            if let Some(reason) = ar.reason.as_deref().filter(|s| !s.is_empty()) {
                parts.push(reason.to_owned());
            }
        }
        let prefix = if self.auto_review.is_some() {
            "自动审查已升级拦截，无头模式已取消权限请求"
        } else {
            "权限请求在无头模式下已取消"
        };
        if parts.is_empty() {
            Some(prefix.to_owned())
        } else {
            Some(format!("{prefix} ({})", parts.join("；")))
        }
    }

    fn failure_error(&self) -> Option<String> {
        let detail = self
            .detail
            .as_deref()
            .or(self.stderr.as_deref())
            .or_else(|| self.output.as_deref().filter(|_| !self.is_command()));
        Some(match (self.escalation_error(), detail) {
            (Some(esc), None) => esc,
            (Some(esc), Some(detail)) if self.permission_cancelled => {
                let detail_has_context = self
                    .auto_review
                    .as_ref()
                    .and_then(|ar| ar.reason.as_deref().or(ar.trigger.as_deref()))
                    .is_some_and(|needle| detail.contains(needle));
                if detail_has_context {
                    detail.to_owned()
                } else {
                    const SEP: &str = " | ";
                    let remaining = COMMAND_ERROR_TAIL_CHARS
                        .saturating_sub(esc.chars().count().saturating_add(SEP.chars().count()));
                    if remaining == 0 || detail.is_empty() {
                        esc
                    } else {
                        let tail = prompts::take_suffix_chars(detail, remaining);
                        format!("{esc}{SEP}{tail}")
                    }
                }
            }
            (Some(_), Some(detail)) | (None, Some(detail)) => detail.to_owned(),
            (None, None) => return None,
        })
    }

    fn combined_full_output(&self, fallback: Option<&str>) -> Option<String> {
        let mut parts: Vec<&str> = Vec::with_capacity(4);
        for candidate in [
            self.output.as_deref(),
            self.stderr.as_deref(),
            self.detail.as_deref(),
            fallback,
        ] {
            let Some(text) = candidate.map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if !parts.contains(&text) {
                parts.push(text);
            }
        }
        match parts.as_slice() {
            [] => None,
            [only] => Some((*only).to_owned()),
            many => Some(many.join("\n")),
        }
    }

    fn event(&self, id: &str, outcome: Option<CommandOutcome>, fallback: Option<&str>) -> Value {
        let outcome = if self.is_command() && self.escalated() {
            outcome.map(|_| CommandOutcome::Declined)
        } else {
            outcome
        };
        let duration = outcome.map(|_| self.start.elapsed().as_millis() as u64);
        let exit = outcome.map(|result| result.exit(self.exit_code));
        let failure = exit
            .filter(|&code| code != 0)
            .and_then(|_| self.failure_error());
        let error = failure.as_deref().or(fallback);
        let mut progress = if self.is_command() {
            let full_output = self.combined_full_output(fallback);
            CommandEvent {
                command: self.command.as_deref().unwrap_or(&self.label),
                status: self.status.as_deref(),
                code: self.exit_code,
                error: error.or(self.detail.as_deref()),
                output: self
                    .output
                    .as_deref()
                    .or_else(|| self.stderr.as_deref().filter(|_| exit == Some(0))),
                full_output: full_output.as_deref(),
            }
            .progress(id, duration, outcome)
        } else {
            let error = exit
                .filter(|&code| code != 0)
                .map(|_| command_error_tail(error.unwrap_or("ACP 未提供失败详情")));
            json!({"kind":"tool","op":id,"text":self.label,"exit":exit,"duration":duration,"error":error})
        };
        if let Some(auto_review) = &self.auto_review {
            progress["autoReview"] = auto_review.to_json();
        }
        progress
    }

    fn into_files_event(self) -> Option<Value> {
        let mut files = Vec::new();
        let acp_kind = self.kind.as_deref();
        if acp_kind == Some("delete") {
            for (path, _) in self.diff_files {
                upsert_file(&mut files, path, FileChangeKind::Delete);
            }
            for path in self.touched_paths {
                upsert_file(&mut files, path, FileChangeKind::Delete);
            }
        } else {
            for (path, kind) in self.diff_files {
                upsert_file(&mut files, path, kind);
            }
            match acp_kind {
                Some("edit") => {
                    for path in self.touched_paths {
                        insert_file_if_missing(&mut files, path, FileChangeKind::Update);
                    }
                }
                Some("move") => {
                    let has_sources = !self.move_sources.is_empty();
                    let has_dests = !self.move_dests.is_empty();
                    for path in self.move_sources {
                        insert_file_if_missing(&mut files, path, FileChangeKind::Delete);
                    }
                    for path in self.move_dests {
                        insert_file_if_missing(&mut files, path, FileChangeKind::Add);
                    }
                    let fallback = if has_dests && !has_sources {
                        FileChangeKind::Delete
                    } else if has_sources && !has_dests {
                        FileChangeKind::Add
                    } else {
                        FileChangeKind::Update
                    };
                    for path in self.touched_paths {
                        insert_file_if_missing(&mut files, path, fallback);
                    }
                }
                _ => {}
            }
        }
        if files.is_empty() {
            return None;
        }
        let items: Vec<Value> = files
            .into_iter()
            .map(|(path, kind)| json!({"path": path, "kind": kind.as_str()}))
            .collect();
        Some(json!({"kind": "files", "files": items}))
    }
}

fn update_tool_call_fields(call: &mut ToolCall, payload: &Value, cwd: &Path) -> bool {
    let mut display_changed = false;
    if let Some(kind) = payload["kind"].as_str().filter(|s| !s.is_empty())
        && call.kind.as_deref() != Some(kind)
    {
        call.kind = Some(kind.to_owned());
        display_changed = true;
    }
    call.record_files(payload, cwd);
    if let Some(command) = first_non_empty(&payload["rawInput"], &["CommandLine", "command"])
        && call.command.as_deref() != Some(command)
    {
        call.command = Some(command.to_owned());
        display_changed = true;
    }
    if let Some(label) = first_non_empty(payload, &["title", "name"])
        && call.label != label
    {
        call.label = label.to_owned();
        display_changed = true;
    }
    if let Some(status) = payload["status"].as_str() {
        call.status = Some(status.to_owned());
    }
    display_changed
}

fn new_tool_call(id: &str) -> ToolCall {
    ToolCall {
        kind: None,
        label: id.to_owned(),
        command: None,
        start: Instant::now(),
        status: None,
        exit_code: None,
        detail: None,
        stderr: None,
        output: None,
        auto_review: None,
        permission_cancelled: false,
        diff_files: Vec::new(),
        move_sources: Vec::new(),
        move_dests: Vec::new(),
        touched_paths: Vec::new(),
    }
}

fn record_permission_cancelled(
    calls: &mut HashMap<String, ToolCall>,
    params: &Value,
    cwd: &Path,
    auto_review_supported: bool,
) -> Option<Value> {
    let tool_call = &params["toolCall"];
    let id = tool_call["toolCallId"]
        .as_str()
        .or_else(|| params["toolCallId"].as_str())?;
    let new = !calls.contains_key(id);
    let call = calls
        .entry(id.to_owned())
        .or_insert_with(|| new_tool_call(id));
    let display_changed = tool_call.is_object() && update_tool_call_fields(call, tool_call, cwd);
    call.permission_cancelled = true;
    let meta = extract_auto_review_meta(params).or_else(|| extract_auto_review_meta(tool_call));
    let review_changed = if meta.is_some() || auto_review_supported || call.auto_review.is_some() {
        call.record_auto_review(parse_permission_auto_review(params, meta))
    } else {
        if call.detail.is_none()
            && let Some(reason) = first_non_empty(params, &["reason", "message", "description"])
        {
            call.detail = Some(bound_command_output(reason).0.into_owned());
        }
        false
    };
    let outcome = call.status.as_deref().and_then(CommandOutcome::from_status);
    (new || review_changed || (outcome.is_none() && display_changed))
        .then(|| call.event(id, None, None))
}

fn tool_progress(calls: &mut HashMap<String, ToolCall>, update: &Value, cwd: &Path) -> Vec<Value> {
    let Some(id) = update["toolCallId"].as_str() else {
        return Vec::new();
    };
    let new = !calls.contains_key(id);
    let call = calls
        .entry(id.to_owned())
        .or_insert_with(|| new_tool_call(id));
    let display_changed = update_tool_call_fields(call, update, cwd);
    let review_changed = extract_auto_review_meta(update)
        .and_then(|raw| parse_auto_review(raw, false))
        .is_some_and(|info| call.record_auto_review(info));
    let output = &update["rawOutput"];
    if let Some(code) = output["exit_code"]
        .as_i64()
        .or_else(|| output["exitCode"].as_i64())
    {
        call.exit_code = Some(code);
    }
    let error = non_empty_str(&output["error"]["message"])
        .or_else(|| non_empty_str(&output["error"]))
        .or_else(|| non_empty_str(&update["error"]["message"]))
        .or_else(|| non_empty_str(&update["error"]));
    if let Some(stderr) = non_empty_str(&output["stderr"]) {
        call.stderr = Some(bound_command_output(stderr).0.into_owned());
    }
    let text = first_non_empty(output, &["stdout", "output", "message"])
        .or_else(|| non_empty_str(output))
        .or_else(|| {
            update["content"]
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .find_map(|item| non_empty_str(&item["content"]["text"]))
        });
    if let Some(detail) = error {
        call.detail = Some(bound_command_output(detail).0.into_owned());
    }
    if let Some(text) = text {
        call.output = Some(bound_command_output(text).0.into_owned());
    }
    let outcome = call.status.as_deref().and_then(CommandOutcome::from_status);
    if outcome.is_none() && !new && !review_changed && !display_changed {
        return Vec::new();
    }
    let mut events = vec![call.event(id, outcome, None)];
    if outcome.is_some()
        && let Some(finished) = calls.remove(id)
        && events[0]["exit"] == 0
        && let Some(files) = finished.into_files_event()
    {
        events.push(files);
    }
    events
}

const GRACE: Duration = Duration::from_millis(500);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
const TURN_USAGE_TIMEOUT: Duration = Duration::from_secs(6);
const REASONING_COALESCE_INTERVAL: Duration = Duration::from_millis(120);
const OPTIONS_TIMEOUT: Duration = Duration::from_secs(20);
const CLEAN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
struct PromptWatchdog {
    timeouts: ExecutionTimeouts,
    stop_confirm: Duration,
}

impl PromptWatchdog {
    fn for_session(purpose: SessionPurpose) -> Self {
        Self::for_session_with_timeouts(purpose, ExecutionTimeouts::agent())
    }

    fn for_session_with_timeouts(purpose: SessionPurpose, mut timeouts: ExecutionTimeouts) -> Self {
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

    const fn disabled() -> Self {
        Self {
            timeouts: ExecutionTimeouts::none(),
            stop_confirm: STOP_CONFIRM_TIMEOUT,
        }
    }
}

#[derive(Default)]
struct ReasoningAccumulator {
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

/// Maximum JSON Schema validation errors forwarded in one ACP correction turn.
const MAX_SCHEMA_ERRORS: usize = 4;
const MAX_SCHEMA_ERROR_CHARS: usize = 200;

#[derive(Debug)]
enum StructuredReplyError {
    Json(serde_json::Error),
    NotObject(&'static str),
    Schema(Vec<String>),
}

impl StructuredReplyError {
    fn correction_detail(&self) -> String {
        match self {
            Self::Json(error) => format!("JSON 语法错误: {error}。检查字符串转义和括号。"),
            Self::NotObject(actual) => format!("根节点必须是 JSON 对象，实际为 {actual}"),
            Self::Schema(errors) => format!("JSON Schema 校验失败: {}", errors.join("; ")),
        }
    }

    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Json(error) => anyhow!("Antigravity 结构化答复不是有效 JSON: {error}"),
            Self::NotObject(_) => anyhow!("Antigravity 没有返回结构化对象"),
            Self::Schema(errors) => anyhow!(
                "Antigravity 结构化答复不符合 JSON Schema: {}",
                errors.join("; ")
            ),
        }
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn strip_single_outer_fence(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let (open_line, rest) = trimmed.split_once('\n')?;
    let open_line = open_line.strip_suffix('\r').unwrap_or(open_line);
    let lang = open_line.strip_prefix("```")?.trim_matches([' ', '\t']);
    if !lang
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
    {
        return None;
    }
    let (body, close_line) = rest.rsplit_once('\n')?;
    if close_line.trim_start_matches([' ', '\t']) != "```" {
        return None;
    }
    let body = body.strip_suffix('\r').unwrap_or(body);
    if body
        .lines()
        .any(|line| line.trim_start().starts_with("```"))
    {
        return None;
    }
    Some(body)
}

fn parse_structured_reply(
    reply: &str,
    validator: &jsonschema::Validator,
) -> std::result::Result<Value, StructuredReplyError> {
    let candidate = strip_single_outer_fence(reply).unwrap_or(reply);
    let object: Value = serde_json::from_str(candidate).map_err(StructuredReplyError::Json)?;
    if !object.is_object() {
        return Err(StructuredReplyError::NotObject(json_type_name(&object)));
    }
    let schema_errors: Vec<String> = validator
        .iter_errors(&object)
        .take(MAX_SCHEMA_ERRORS)
        .map(|error| {
            let path = error.instance_path().as_str();
            let path = if path.is_empty() { "/" } else { path };
            let detail = format!("{path}: {}", error.masked());
            prompts::truncate_chars_counted(&detail, MAX_SCHEMA_ERROR_CHARS)
                .0
                .into_owned()
        })
        .collect();
    if !schema_errors.is_empty() {
        return Err(StructuredReplyError::Schema(schema_errors));
    }
    Ok(object)
}

struct Prompt {
    session_prefix: Option<&'static str>,
    system_prompt: Option<String>,
    schema_instruction: Option<String>,
    user_blocks: Vec<Value>,
    validator: Option<jsonschema::Validator>,
}

impl Prompt {
    fn session_new_system_prompt(&self) -> Option<Cow<'_, str>> {
        if let Some(prefix) = self.session_prefix {
            return Some(Cow::Borrowed(prefix));
        }
        match (
            self.system_prompt.as_deref(),
            self.schema_instruction.as_deref(),
        ) {
            (Some(sys), Some(schema)) => Some(Cow::Owned(format!("{sys}\n\n{schema}"))),
            (Some(sys), None) => Some(Cow::Borrowed(sys)),
            (None, Some(schema)) => Some(Cow::Borrowed(schema)),
            (None, None) => None,
        }
    }

    fn into_parts(
        self,
        injected_in_session_new: bool,
    ) -> (Vec<Value>, Option<jsonschema::Validator>) {
        if (injected_in_session_new && self.session_prefix.is_none())
            || (self.system_prompt.is_none() && self.schema_instruction.is_none())
        {
            return (self.user_blocks, self.validator);
        }
        let mut blocks = Vec::with_capacity(
            self.user_blocks.len()
                + usize::from(self.system_prompt.is_some())
                + usize::from(self.schema_instruction.is_some()),
        );
        if let Some(sys) = self.system_prompt {
            let sys = self
                .session_prefix
                .filter(|_| injected_in_session_new)
                .and_then(|prefix| sys.strip_prefix(prefix))
                .unwrap_or(&sys);
            blocks.push(json!({"type": "text", "text": sys}));
        }
        blocks.extend(self.user_blocks);
        if let Some(schema) = self.schema_instruction {
            blocks.push(json!({"type": "text", "text": schema}));
        }
        (blocks, self.validator)
    }
}

/// Recommended minimum Antigravity CLI version baseline.
pub(crate) const MIN_CLI_VERSION: &str = "1.6.2";
const MIN_STEER_VERSION: (u32, u32, u32) = (1, 5, 0);

#[must_use]
pub(crate) fn parse_cli_version(raw: &str) -> Option<(u32, u32, u32)> {
    raw.split_whitespace().find_map(parse_version_token)
}

fn parse_version_token(token: &str) -> Option<(u32, u32, u32)> {
    let token = token.trim_matches(|c| matches!(c, '(' | ')' | '[' | ']' | ',' | ';'));
    let candidate = token.strip_prefix(['v', 'V']).unwrap_or(token);
    let (core, suffix) = match candidate.find(['-', '+']) {
        Some(idx) => (&candidate[..idx], Some(&candidate[idx + 1..])),
        None => (candidate, None),
    };
    if let Some(suffix) = suffix
        && (suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_')))
    {
        return None;
    }
    let mut parts = core.split('.');
    let major = parse_version_part(parts.next()?)?;
    let minor = parse_version_part(parts.next()?)?;
    let patch = parse_version_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_version_part(part: &str) -> Option<u32> {
    (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        .then(|| part.parse::<u32>().ok())
        .flatten()
}

#[must_use]
pub(crate) fn is_version_supported(raw: &str) -> Option<bool> {
    let min = parse_cli_version(MIN_CLI_VERSION)?;
    parse_cli_version(raw).map(|version| version >= min)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AntigravityCapabilities {
    pub system_prompt_append: bool,
    pub steer: bool,
    pub image: bool,
    pub auto_review: bool,
    pub mcp_http: bool,
}

impl AntigravityCapabilities {
    pub fn from_initialize(hello: &Value) -> Self {
        let meta = antigravity_meta(hello);
        let system_prompt_append = meta
            .and_then(|ag| ag.get("systemPrompt"))
            .and_then(|sp| sp.get("append"))
            .and_then(Value::as_bool)
            == Some(true);
        let auto_review = meta
            .and_then(|ag| ag.get("autoReview"))
            .is_some_and(|v| v.as_bool() == Some(true) || v.is_object());
        // agy 1.5.0 introduced steering via a second session/prompt without a capability flag.
        let info = &hello["agentInfo"];
        let steer = info["name"] == "Antigravity ACP Server"
            && info["version"]
                .as_str()
                .and_then(parse_cli_version)
                .is_some_and(|version| version >= MIN_STEER_VERSION);
        let image = agent_capabilities(hello)
            .and_then(|caps| {
                caps.get("promptCapabilities")
                    .or_else(|| caps.get("prompt_capabilities"))
            })
            .and_then(|caps| caps.get("image"))
            .and_then(Value::as_bool)
            == Some(true);
        let mcp_http = agent_capabilities(hello)
            .and_then(|caps| {
                caps.get("mcpCapabilities")
                    .or_else(|| caps.get("mcp_capabilities"))
            })
            .and_then(|caps| caps.get("http"))
            .and_then(Value::as_bool)
            == Some(true);
        Self {
            system_prompt_append,
            steer,
            image,
            auto_review,
            mcp_http,
        }
    }
}

fn acp_mcp_servers(board_mcp: Option<&BoardMcpEndpoint>) -> Value {
    match board_mcp {
        Some(endpoint) => json!([{
            "type": "http",
            "name": endpoint.server_name(),
            "url": endpoint.url(),
            "headers": [{
                "name": "Authorization",
                "value": endpoint.bearer_header_value(),
            }],
        }]),
        None => json!([]),
    }
}

fn merge_eager_mcp_meta(params: &mut Value, board_mcp: Option<&BoardMcpEndpoint>) {
    let Some(endpoint) = board_mcp else {
        return;
    };
    let Some(params_obj) = params.as_object_mut() else {
        return;
    };
    let meta = params_obj
        .entry("_meta")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !meta.is_object() {
        *meta = Value::Object(serde_json::Map::new());
    }
    let ag = meta
        .as_object_mut()
        .expect("_meta is object")
        .entry("antigravity")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !ag.is_object() {
        *ag = Value::Object(serde_json::Map::new());
    }
    let server_name = endpoint.server_name();
    let eager = ag
        .as_object_mut()
        .expect("_meta.antigravity is object")
        .entry("eagerMcpServers")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = eager.as_array_mut() {
        if !list.iter().any(|item| item.as_str() == Some(server_name)) {
            list.push(Value::String(server_name.to_owned()));
        }
    } else {
        *eager = json!([server_name]);
    }
}

fn attach_board_mcp(params: &mut Value, board_mcp: Option<&BoardMcpEndpoint>) {
    params["mcpServers"] = acp_mcp_servers(board_mcp);
    merge_eager_mcp_meta(params, board_mcp);
}

use server::{Client, InFlight, SessionEvent, SessionLease, Subscription};

pub(crate) use server::{Config, Error, Manager, ProcessMode};
pub(crate) type EphemeralCleanup = Arc<dyn Fn(String) + Send + Sync>;

const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

fn parse_context_usage(update: &Value) -> Option<(u64, u64)> {
    let used = update["used"].as_u64()?;
    let size = update["size"].as_u64().filter(|&size| size > 0)?;
    Some((used, size))
}

fn quota_reset_time(raw: &str) -> Option<jiff::Timestamp> {
    let (local, zone) = raw.strip_suffix(')')?.rsplit_once(' ')?;
    let time = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", local).ok()?;
    // agy formats reset times on this PC. Abbreviations such as CST are ambiguous.
    let zone = if zone == "UTC" {
        jiff::tz::TimeZone::UTC
    } else {
        jiff::tz::TimeZone::try_system().ok()?
    };
    Some(time.to_zoned_datetime(zone).ok()?.timestamp())
}

fn parse_remaining_count(amount: &str) -> Option<u64> {
    let (before, suffix) = amount.trim().rsplit_once(char::is_whitespace)?;
    if !suffix.eq_ignore_ascii_case("remaining") {
        return None;
    }
    let cleaned: String = before.trim().chars().filter(|&c| c != ',').collect();
    if cleaned.is_empty() || !cleaned.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    cleaned.parse().ok()
}

fn quota_window_key(name: &str) -> &str {
    match name {
        "Five Hour Limit Remaining" => "5h",
        "Weekly Limit Remaining" => "weekly",
        _ => name,
    }
}

fn split_quota_amount(value: &str) -> (&str, Option<jiff::Timestamp>) {
    value
        .split_once(" (resets ")
        .map_or((value, None), |(amount, time)| {
            (amount.trim(), quota_reset_time(time))
        })
}

fn push_quota_note(groups: &[Value], notes: &mut Vec<String>, text: &str) {
    let group = groups
        .last()
        .and_then(|g| g["name"].as_str())
        .filter(|s| !s.is_empty());
    notes.push(match group {
        Some(group) => format!("{group}: {text}"),
        None => text.to_owned(),
    });
}

fn push_remaining_count_or_note(
    groups: &mut [Value],
    notes: &mut Vec<String>,
    bucket_name: &str,
    window: &str,
    amount: &str,
    reset: Option<jiff::Timestamp>,
    note_text: &str,
) {
    if let Some(count) = parse_remaining_count(amount)
        && let Some(group) = groups.last_mut()
    {
        group["buckets"]
            .as_array_mut()
            .expect("quota buckets")
            .push(json!({
                "name": bucket_name,
                "window": window,
                "remaining_count": count,
                "reset_time": reset.map(|ts| ts.to_string()),
            }));
    }
    push_quota_note(groups, notes, note_text);
}

fn push_quota_value(
    groups: &mut Vec<Value>,
    notes: &mut Vec<String>,
    bucket_name: &str,
    value: &str,
    note_text: &str,
) -> Result<()> {
    let (amount, reset) = split_quota_amount(value.trim());
    if let Some(raw_percent) = amount.strip_suffix('%') {
        let trimmed_percent = raw_percent.trim();
        let percent = trimmed_percent
            .parse::<f64>()
            .context("Antigravity 额度百分比无效")?;
        ensure!(
            !trimmed_percent.starts_with('-')
                && percent.is_finite()
                && (0.0..=100.0).contains(&percent),
            "Antigravity 额度百分比无效"
        );
        let group = match groups.last_mut() {
            Some(group) => group,
            None => {
                groups.push(json!({"name": "", "buckets": []}));
                groups.last_mut().expect("pushed group")
            }
        };
        let window = quota_window_key(bucket_name);
        group["buckets"]
            .as_array_mut()
            .expect("quota buckets")
            .push(json!({
                "name": bucket_name,
                "window": window,
                "remaining_fraction": percent / 100.0,
                "reset_time": reset.map(|ts| ts.to_string()),
            }));
        return Ok(());
    }
    push_remaining_count_or_note(
        groups,
        notes,
        bucket_name,
        quota_window_key(bucket_name),
        amount,
        reset,
        note_text,
    );
    Ok(())
}

fn parse_usage_report(text: &str) -> Result<Value> {
    #[derive(Clone, Copy)]
    enum Section {
        Session,
        Quota,
        Other,
    }

    let mut current = Section::Other;
    let mut session_lines: Option<Vec<&str>> = None;
    let mut quota_lines: Option<Vec<&str>> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(heading) = line
            .strip_prefix("###")
            .and_then(|rest| rest.strip_prefix(|c: char| c.is_whitespace()))
        {
            let heading = heading.trim();
            if heading.eq_ignore_ascii_case("session") && session_lines.is_none() {
                current = Section::Session;
                session_lines = Some(Vec::new());
            } else if heading.eq_ignore_ascii_case("quota") && quota_lines.is_none() {
                current = Section::Quota;
                quota_lines = Some(Vec::new());
            } else {
                current = Section::Other;
            }
            continue;
        }
        if line.starts_with("## ") || line.starts_with("# ") {
            current = Section::Other;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        match current {
            Section::Session => {
                if let Some(lines) = session_lines.as_mut() {
                    lines.push(line);
                }
            }
            Section::Quota => {
                if let Some(lines) = quota_lines.as_mut() {
                    lines.push(line);
                }
            }
            Section::Other => {}
        }
    }

    let quota_lines = quota_lines.context("Antigravity /usage 响应无效")?;
    ensure!(!quota_lines.is_empty(), "Antigravity 账号额度不可用");

    let mut data = json!({});
    for line in session_lines.into_iter().flatten() {
        if let Some(context) = line.strip_prefix("- Context: ")
            && let Some((used, size)) = context.split_once(" / ")
            && let Ok(used) = used.parse::<u64>()
            && let Some(size) = size
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
        {
            data["context"] = json!({"used": used, "size": size});
        }
        if let Some(tokens) = line.strip_prefix("- Total tokens: ")
            && let Some(total) = tokens
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
        {
            data["threadTotal"] = json!({"total": total});
        }
    }

    let mut groups = Vec::new();
    let mut notes = Vec::new();
    for line in quota_lines {
        if let Some(rest) = line.strip_prefix("- **")
            && let Some((name, after)) = rest.split_once("**")
        {
            let name = name.trim();
            let after = after.trim();
            if !name.is_empty() {
                groups.push(json!({"name": name, "buckets": []}));
                if let Some(inline_val) = after
                    .strip_prefix(':')
                    .or_else(|| after.strip_prefix('-'))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    push_quota_value(&mut groups, &mut notes, name, inline_val, inline_val)?;
                }
                continue;
            }
        }
        if let Some(item) = line.strip_prefix("- ").map(str::trim) {
            if item.is_empty() {
                continue;
            }
            if let Some((name, value)) = item.split_once(": ") {
                push_quota_value(&mut groups, &mut notes, name.trim(), value, item)?;
                continue;
            }
            let (amount, reset) = split_quota_amount(item);
            push_remaining_count_or_note(
                &mut groups,
                &mut notes,
                "Remaining",
                "remaining",
                amount,
                reset,
                item,
            );
            continue;
        }
        push_quota_note(&groups, &mut notes, line);
    }

    ensure!(
        !groups.is_empty() || !notes.is_empty(),
        "Antigravity 账号额度不可用"
    );
    data["groups"] = Value::Array(groups);
    if !notes.is_empty() {
        data["description"] = Value::String(notes.join("; "));
    }
    Ok(data)
}

fn emit_prompt_usage(result: &Value, emit: &mut impl FnMut(Value)) {
    let usage = &result["usage"];
    if !usage.is_object() {
        return;
    }
    let raw_input = usage["inputTokens"].as_u64();
    let cached = usage["cachedReadTokens"].as_u64();
    let output = usage["outputTokens"].as_u64();
    let total = usage["totalTokens"].as_u64();
    let thought = usage["thoughtTokens"].as_u64();
    let cached_write = usage["cachedWriteTokens"].as_u64();

    let (input, input_includes_cache) = match (raw_input, cached) {
        (Some(raw_input), Some(cached)) => {
            let already_inclusive = match (total, output) {
                (Some(total), Some(output)) if cached > 0 && cached <= raw_input => {
                    let base_sum = raw_input
                        .checked_add(output)
                        .and_then(|n| n.checked_add(thought.unwrap_or(0)))
                        .and_then(|n| n.checked_add(cached_write.unwrap_or(0)));
                    let plus_cached = base_sum.and_then(|n| n.checked_add(cached));
                    base_sum == Some(total) && plus_cached != Some(total)
                }
                _ => false,
            };
            let normalized = if already_inclusive {
                Some(raw_input)
            } else {
                raw_input.checked_add(cached)
            };
            (normalized, normalized.is_some())
        }
        (raw_input, _) => (raw_input, false),
    };

    let mut event = json!({
        "kind": "usage",
        "input": input,
        "cached": cached,
        "output": output
    });
    if input_includes_cache {
        event["inputIncludesCache"] = json!(true);
    }
    emit(event);
}

#[derive(Default)]
struct EarlySessionUpdates {
    usage_command: Option<bool>,
    usages: Vec<(u64, u64)>,
    session_titles: Vec<String>,
}

struct OpenedSession {
    id: String,
    options: SessionOptions,
    sub: Subscription,
    system_prompt_injected: bool,
    early: EarlySessionUpdates,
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

    fn into_runner<'a, E>(
        self,
        lease: &'a SessionLease,
        board_mcp: Option<BoardMcpEndpoint>,
        cancel: &'a Cancellation,
        control: Option<&'a mut TurnControl>,
        emit: E,
    ) -> (SessionRunner<'a, E>, SessionOptions, EarlySessionUpdates, bool) {
        let runner = SessionRunner {
            lease,
            id: self.id,
            sub: self.sub,
            board_mcp,
            cancel,
            control,
            watchdog: PromptWatchdog::disabled(),
            emit,
            meta: SessionMeta {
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

    async fn close(self, lease: &SessionLease) -> String {
        drop(self.sub);
        let _ = lease.client().close_session(&self.id, CLOSE_TIMEOUT).await;
        self.id
    }
}

struct TurnControl {
    channel: TaskControl,
    dir: std::path::PathBuf,
    prompt_sent: bool,
    state: ControlState,
    outstanding: Vec<InFlight>,
    missing_terminal: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlState {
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

fn prompt_stopped(result: &Value) -> bool {
    matches!(
        result["stopReason"].as_str(),
        Some("cancelled" | "end_turn")
    )
}

fn append_stopped(result: &Result<Value, Error>) -> bool {
    matches!(result, Err(Error::BoardAppendInactive)) || result.as_ref().is_ok_and(prompt_stopped)
}

async fn appends_stopped(outstanding: &mut Vec<InFlight>) -> bool {
    for mut append in outstanding.drain(..) {
        if !append_stopped(&append.recv().await) {
            return false;
        }
    }
    true
}

fn map_request_error(method: &str, err: Error) -> anyhow::Error {
    match err {
        Error::Rpc(rpc) => {
            let detail = serde_json::to_value(&rpc)
                .map(|value| value.to_string())
                .unwrap_or_else(|_| format!("{}: {}", rpc.code, rpc.message));
            anyhow::Error::new(Error::Rpc(rpc))
                .context(format!("Antigravity {method} 失败: {detail}"))
        }
        Error::Timeout => {
            anyhow::Error::new(Error::Timeout).context(format!("Antigravity {method} 请求超时"))
        }
        other => anyhow::Error::new(other),
    }
}

fn is_rpc_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| matches!(cause.downcast_ref::<Error>(), Some(Error::Rpc(_))))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Choice {
    id: String,
    label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct SessionOptions {
    models: Vec<Choice>,
    efforts: Vec<Choice>,
    #[serde(skip)]
    model_config: Option<String>,
    #[serde(skip)]
    effort_config: Option<String>,
    #[serde(skip)]
    current_model: Option<String>,
    #[serde(skip)]
    current_effort: Option<String>,
    #[serde(skip)]
    has_models: bool,
    #[serde(skip)]
    has_efforts: bool,
}

const DEFAULT_OPTIONS_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptionsCachePolicy {
    UseCache,
    Bypass,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DefaultOptionsKey {
    server: Config,
    cwd: std::path::PathBuf,
}

impl DefaultOptionsKey {
    fn new(server: &Config, cwd: &Path) -> Self {
        Self {
            server: server.normalized_for_options_cache(),
            cwd: cwd.to_owned(),
        }
    }
}

struct DefaultOptionsState {
    generation: u64,
    ttl: Duration,
    entries: HashMap<DefaultOptionsKey, (Instant, SessionOptions)>,
}

impl Default for DefaultOptionsState {
    fn default() -> Self {
        Self {
            generation: 0,
            ttl: DEFAULT_OPTIONS_TTL,
            entries: HashMap::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct DefaultOptionsCache {
    state: std::sync::Mutex<DefaultOptionsState>,
}

impl DefaultOptionsCache {
    fn generation(&self) -> u64 {
        self.state
            .lock()
            .expect("acp default options cache lock poisoned")
            .generation
    }

    fn get(&self, key: &DefaultOptionsKey) -> Option<SessionOptions> {
        let mut state = self
            .state
            .lock()
            .expect("acp default options cache lock poisoned");
        let ttl = state.ttl;
        state.entries.retain(|_, (at, _)| at.elapsed() < ttl);
        state.entries.get(key).map(|(_, options)| options.clone())
    }

    fn put_if_current(&self, generation: u64, key: DefaultOptionsKey, options: &SessionOptions) {
        if !options.is_cacheable_default_snapshot() {
            return;
        }
        let mut state = self
            .state
            .lock()
            .expect("acp default options cache lock poisoned");
        if state.generation != generation {
            return;
        }
        let ttl = state.ttl;
        state.entries.retain(|_, (at, _)| at.elapsed() < ttl);
        state.entries.insert(key, (Instant::now(), options.clone()));
    }

    fn remove(&self, key: &DefaultOptionsKey) {
        self.state
            .lock()
            .expect("acp default options cache lock poisoned")
            .entries
            .remove(key);
    }

    pub(super) fn clear(&self) {
        let mut state = self
            .state
            .lock()
            .expect("acp default options cache lock poisoned");
        state.generation = state.generation.wrapping_add(1);
        state.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn set_ttl(&self, ttl: Duration) {
        self.state
            .lock()
            .expect("acp default options cache lock poisoned")
            .ttl = ttl;
    }
}

struct DefaultOptionsContext<'a> {
    cache: &'a DefaultOptionsCache,
    key: DefaultOptionsKey,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelSelectOutcome {
    Unchanged,
    Switched { refreshed_config: bool },
}

fn ignore_event(_: Value) {}

fn snapshot_matches_target(defaults: &SessionOptions, target: Option<&str>) -> bool {
    match target {
        Some(model) => defaults.current_model.as_deref() == Some(model),
        None => defaults.models.is_empty(),
    }
}

fn apply_effort_defaults(
    options: &mut SessionOptions,
    defaults: &mut SessionOptions,
    target_known: bool,
    need_default_effort: bool,
    effort: &mut Option<String>,
) -> Result<()> {
    if need_default_effort {
        ensure!(
            target_known || defaults.models.is_empty(),
            "Antigravity 未确认原会话的模型，无法确定默认推理强度"
        );
        *effort = defaults.current_effort.clone();
        ensure!(
            effort.is_some()
                || (defaults.has_efforts
                    && defaults.efforts.is_empty()
                    && options.efforts.is_empty()),
            "Antigravity 未返回所选模型的默认推理强度"
        );
    }
    if !options.has_efforts {
        options.efforts = std::mem::take(&mut defaults.efforts);
        options.effort_config = defaults.effort_config.take();
        options.has_efforts = defaults.has_efforts && (target_known || defaults.models.is_empty());
    }
    Ok(())
}

async fn open_probe_session<'a>(
    lease: &'a SessionLease,
    cwd: &Path,
    cancel: &'a Cancellation,
    ephemeral: &mut Vec<String>,
    on_ephemeral: &Option<EphemeralCleanup>,
    allow_rpc_fallback: bool,
    options_cache: Option<&DefaultOptionsContext<'_>>,
) -> Result<Option<(SessionRunner<'a, fn(Value)>, SessionOptions)>> {
    let generation = options_cache.map(|ctx| ctx.cache.generation());
    match open_new_session(lease, cwd, None, None, cancel, on_ephemeral).await {
        Ok(opened) => {
            push_unique(ephemeral, opened.id.clone());
            let (runner, defaults, _, _) =
                opened.into_runner(lease, None, cancel, None, ignore_event as fn(Value));
            if let (Some(ctx), Some(generation)) = (options_cache, generation) {
                ctx.cache
                    .put_if_current(generation, ctx.key.clone(), &defaults);
            }
            Ok(Some((runner, defaults)))
        }
        Err(error) if is_rpc_error(&error) && allow_rpc_fallback => Ok(None),
        Err(error) => Err(error),
    }
}

fn choices(items: &Value, key: &str) -> Vec<Choice> {
    let mut choices = Vec::new();
    for item in items.as_array().into_iter().flatten() {
        let group = item["options"].as_array();
        for option in group.map_or_else(|| std::slice::from_ref(item), Vec::as_slice) {
            if let Some(id) = option[key].as_str() {
                choices.push(Choice {
                    id: id.to_owned(),
                    label: option["name"].as_str().unwrap_or(id).to_owned(),
                });
            }
        }
    }
    choices
}

impl SessionOptions {
    fn update(&mut self, response: &Value) {
        let legacy = &response["models"];
        if legacy["availableModels"].is_array() {
            self.models = choices(&legacy["availableModels"], "modelId");
            self.model_config = None;
            self.has_models = true;
        }
        if let Some(model) = legacy["currentModelId"].as_str() {
            self.current_model = Some(model.to_owned());
        }
        let Some(configs) = response["configOptions"].as_array() else {
            return;
        };
        if configs.is_empty() && self.model_config.take().is_some() {
            self.models.clear();
            self.current_model = None;
        }
        self.has_models |= configs.is_empty();
        self.has_efforts = true;
        self.efforts.clear();
        self.effort_config = None;
        self.current_effort = None;
        for option in configs {
            let Some(id) = option["id"].as_str() else {
                continue;
            };
            match option["category"].as_str().unwrap_or(id) {
                "model" => {
                    self.has_models = true;
                    self.models = choices(&option["options"], "value");
                    self.model_config = Some(id.to_owned());
                    if let Some(model) = option["currentValue"].as_str() {
                        self.current_model = Some(model.to_owned());
                    }
                }
                "thought_level" => {
                    self.efforts = choices(&option["options"], "value");
                    self.effort_config = Some(id.to_owned());
                    self.current_effort = option["currentValue"].as_str().map(str::to_owned);
                }
                _ => {}
            }
        }
    }

    fn single_model(&self) -> Option<&str> {
        match self.models.as_slice() {
            [only] => Some(only.id.as_str()),
            _ => None,
        }
    }

    fn is_cacheable_default_snapshot(&self) -> bool {
        self.has_models
            || self.has_efforts
            || self.current_model.is_some()
            || self.current_effort.is_some()
    }

    pub(crate) fn validate(&self, config: &RoleConfig) -> Result<()> {
        self.validate_model(config.model())?;
        self.validate_effort(config.effort())
    }

    fn validate_model(&self, model: Option<&str>) -> Result<()> {
        if let Some(model) = model {
            ensure!(
                self.models.iter().any(|item| item.id == model),
                "Antigravity 模型 {model} 已不可用，请重新选择模型"
            );
        }
        Ok(())
    }

    fn validate_effort(&self, effort: Option<&str>) -> Result<()> {
        if let Some(effort) = effort {
            ensure!(
                self.efforts.iter().any(|item| item.id == effort),
                "Antigravity 当前模型不支持推理强度 {effort}，请重新选择推理强度"
            );
        }
        Ok(())
    }
}

fn agent_capabilities(hello: &Value) -> Option<&Value> {
    hello
        .get("agentCapabilities")
        .or_else(|| hello.get("agent_capabilities"))
}

fn session_capability<'a>(hello: &'a Value, name: &str) -> Option<&'a Value> {
    let agent = agent_capabilities(hello)?;
    agent
        .get("sessionCapabilities")
        .and_then(|session| session.get(name))
        .or_else(|| {
            agent
                .get("session_capabilities")
                .and_then(|session| session.get(name))
        })
}

fn antigravity_meta(hello: &Value) -> Option<&Value> {
    agent_capabilities(hello)?
        .get("_meta")
        .and_then(|meta| meta.get("antigravity"))
}

fn supports_session_capability(hello: &Value, name: &str) -> bool {
    session_capability(hello, name)
        .is_some_and(|cap| cap.is_object() || cap.as_bool() == Some(true))
}

fn parse_usage_command_available(update: &Value) -> bool {
    update["availableCommands"]
        .as_array()
        .is_some_and(|commands| commands.iter().any(|cmd| cmd["name"] == "usage"))
}

const SESSION_TITLE_MAX_CHARS: usize = 80;

fn sanitize_session_title(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = 0usize;
    let mut pending_space = false;
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t') || (!ch.is_control() && ch.is_whitespace()) {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        if pending_space {
            if chars + 1 >= SESSION_TITLE_MAX_CHARS {
                break;
            }
            out.push(' ');
            chars += 1;
            pending_space = false;
        }
        if chars >= SESSION_TITLE_MAX_CHARS {
            break;
        }
        out.push(ch);
        chars += 1;
    }
    (!out.is_empty()).then_some(out)
}

fn parse_session_title(update: &Value) -> Option<String> {
    sanitize_session_title(update["title"].as_str()?)
}

fn emit_context_usage(
    emit: &mut impl FnMut(Value),
    last_usage: &mut Option<(u64, u64)>,
    used: u64,
    size: u64,
) {
    if size == 0 || *last_usage == Some((used, size)) {
        return;
    }
    *last_usage = Some((used, size));
    emit(json!({
        "kind": "context_usage",
        "used": used,
        "size": size,
    }));
}

fn emit_session_title(
    emit: &mut impl FnMut(Value),
    last_title: &mut Option<String>,
    title: String,
) {
    if last_title.as_deref() == Some(title.as_str()) {
        return;
    }
    emit(json!({
        "kind": "session_title",
        "title": &title,
    }));
    *last_title = Some(title);
}

#[derive(Default)]
struct SessionMeta {
    usage_command: Option<bool>,
    last_usage: Option<(u64, u64)>,
    last_session_title: Option<String>,
}

impl SessionMeta {
    fn emit_usage(&mut self, emit: &mut impl FnMut(Value), used: u64, size: u64) {
        emit_context_usage(emit, &mut self.last_usage, used, size);
    }

    fn emit_session_title(&mut self, emit: &mut impl FnMut(Value), title: String) {
        emit_session_title(emit, &mut self.last_session_title, title);
    }

    fn handle_update(&mut self, update: &Value, emit: &mut impl FnMut(Value)) -> bool {
        match update["sessionUpdate"].as_str() {
            Some("available_commands_update") => {
                self.usage_command = Some(parse_usage_command_available(update));
                true
            }
            Some("usage_update") => {
                if let Some((used, size)) = parse_context_usage(update) {
                    self.emit_usage(emit, used, size);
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

fn apply_open_event(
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
        Some("usage_update") => {
            if let Some(usage) = parse_context_usage(&update) {
                early.usages.push(usage);
            }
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
    let handle = super::runtime()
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
        let _ = lease.client().close_session(&sid, CLOSE_TIMEOUT).await;
        drop(lease);
        if let Some(cleanup) = cleanup {
            cleanup(sid);
        }
    });
}

async fn connect_session_cancellable(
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

async fn open_new_session(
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

async fn open_restore_session(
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
async fn open_session(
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

enum AppendOutcome {
    Sent(InFlight),
    Deferred,
    FallbackToInterrupt,
    Cancelled,
}

struct PromptEventState<'a> {
    cwd: &'a Path,
    structured: bool,
    auto_review_supported: bool,
    reply: String,
    commentary: Vec<String>,
    message_id: Option<String>,
    received: bool,
    calls: HashMap<String, ToolCall>,
    reasoning: ReasoningAccumulator,
}

impl PromptEventState<'_> {
    fn flush_commentary(&mut self, emit: &mut impl FnMut(Value)) {
        let text = std::mem::take(&mut self.reply);
        self.message_id = None;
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

    fn handle(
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
            SessionEvent::Update(update) => {
                if meta.handle_update(&update, emit) {
                    return;
                }
                let kind = update["sessionUpdate"].as_str();
                if !self.received
                    && matches!(
                        kind,
                        Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call")
                    )
                {
                    self.received = true;
                    emit(json!({"kind": "turn_received"}));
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
                        if !self.structured {
                            return;
                        }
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

struct SessionRunner<'a, E> {
    lease: &'a SessionLease,
    id: String,
    sub: Subscription,
    board_mcp: Option<BoardMcpEndpoint>,
    cancel: &'a Cancellation,
    control: Option<&'a mut TurnControl>,
    watchdog: PromptWatchdog,
    emit: E,
    meta: SessionMeta,
    closed: bool,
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

    async fn close(self) {
        if self.close_attempted() {
            return;
        }
        drop(self.sub);
        let _ = self
            .lease
            .client()
            .close_session(&self.id, CLOSE_TIMEOUT)
            .await;
    }
}

impl<E: FnMut(Value)> SessionRunner<'_, E> {
    fn emit_usage(&mut self, used: u64, size: u64) {
        self.meta.emit_usage(&mut self.emit, used, size);
    }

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

    async fn cancel_prompt_silent(&self, pending: &mut InFlight) {
        if pending.try_cancel() {
            return;
        }
        let _ = self
            .client()
            .notify("session/cancel", json!({"sessionId": self.id}))
            .await;
        let _ = pending.wait(GRACE).await;
    }

    async fn query_usage(&mut self, limit: Duration) -> Result<Value> {
        ensure!(!self.cancel.is_cancelled(), "已停止");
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
                res = timeout(limit, &mut send) => Some(res),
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
        let mut context = None;
        let cancel = self.cancel;
        let cancelled = cancel.cancelled();
        tokio::pin!(cancelled);
        let deadline = tokio::time::sleep_until(tokio::time::Instant::now() + limit);
        tokio::pin!(deadline);
        let mut sub_open = true;
        let mut handle = |meta: &mut SessionMeta, emit: &mut E, event: SessionEvent| {
            let SessionEvent::Update(update) = event else {
                return;
            };
            if update["sessionUpdate"] == "usage_update" {
                context = parse_context_usage(&update);
            } else if meta.handle_update(&update, emit) {
            } else if update["sessionUpdate"] == "agent_message_chunk"
                && update["content"]["type"] == "text"
                && let Some(chunk) = update["content"]["text"].as_str()
                && text.len() < FRAME_LIMIT
            {
                text.push_str(chunk);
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
        if let Some((used, size)) = parse_context_usage(&data["context"]).or(context) {
            (self.emit)(json!({
                "kind": "context_usage",
                "used": used,
                "size": size,
                "threadTotal": data["threadTotal"],
            }));
        }
        Ok(data)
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

    async fn select_model(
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
        emit_prompt_usage(&result, &mut self.emit);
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
                emit_prompt_usage(&value, &mut self.emit);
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
        let result = result.inspect(|result| emit_prompt_usage(result, &mut self.emit));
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
            options.update(&json!({"configOptions": updated}));
        }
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
                    emit_prompt_usage(&result, &mut self.emit);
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
            partial_reply: events.partial_reply(),
            confirmed,
        })
    }

    async fn prompt_native(
        &mut self,
        prompt: Vec<Value>,
        cwd: &Path,
        ephemeral: bool,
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
            structured: false,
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
        let result = result.inspect(|result| emit_prompt_usage(result, &mut self.emit));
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
        (self.emit)(json!({
            "kind": "final_answer",
            "op": format!("acp-final-{}", uuid::Uuid::new_v4()),
            "text": &events.reply,
        }));
        if !ephemeral
            && let Some(ref message_id) = events.message_id
        {
            (self.emit)(json!({
                "kind": "turn_status",
                "thread": self.id,
                "messageId": message_id,
                "status": "completed",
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
                .is_some_and(super::instance_stopped)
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
    async fn execute_with_watchdog(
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
                for (used, size) in early.usages {
                    runner.emit_usage(used, size);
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
                                (runner.emit)(json!({
                                    "kind": "usage_request",
                                    "correctionBytes": correction.len(),
                                }));
                                runner.meta.last_usage = None;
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
                if let Some(cache) = quota
                    && !cancel.is_cancelled()
                    && !runner.close_attempted()
                    && runner.meta.usage_command == Some(true)
                    && let Some(_refresh) = cache.begin_acp_refresh()
                    && let Ok(data) = runner.query_usage(TURN_USAGE_TIMEOUT).await
                {
                    let _ = cache.update(&data);
                }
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
        self.execute_native_loop_with_watchdog(
            server,
            dir,
            initial,
            session,
            board_mcp,
            control,
            cancel,
            quota,
            on_ephemeral,
            PromptWatchdog::for_session(SessionPurpose::Standard(CodexPolicy::NativeDirect)),
            event,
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
        server: Config,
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
            let initial_images = initial.images;
            let initial_has_images = !initial_images.is_empty();
            let prompt = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("已停止"),
                prepared = tokio::task::spawn_blocking(move || {
                    prepare_prompt(
                        &Invocation {
                            dir: &prepare_dir,
                            system_prompt: initial_system_prompt.as_deref(),
                            prompt: &initial_prompt_text,
                            schema: None,
                            images: &initial_images,
                        },
                        SchemaInstructionMode::Inline,
                    )
                }) => prepared.context("准备 Antigravity 提示词任务异常退出")??,
            };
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
                board_mcp,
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
            let (mut runner, mut options, early, system_prompt_injected) =
                opened.into_runner(&lease, board_mcp.cloned(), cancel, None, event);
            runner.watchdog = watchdog;
            let loop_result: Result<bool> = async {
                if !is_ephemeral {
                    (runner.emit)(json!({"kind": "thread", "thread": runner.id}));
                }
                for (used, size) in early.usages {
                    runner.emit_usage(used, size);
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
                let (mut prompt_blocks, _) = prompt.into_parts(system_prompt_injected);
                let session_id = runner.id.clone();
                loop {
                    ensure!(!cancel.is_cancelled(), "已停止");
                    let outcome = runner
                        .prompt_native(prompt_blocks, &cwd, is_ephemeral, &mut control)
                        .await?;
                    control.clear_pending();
                    let confirmed = !matches!(
                        outcome,
                        NativeTurnOutcome::Interrupted {
                            confirmed: false,
                            ..
                        }
                    );
                    let completed = matches!(outcome, NativeTurnOutcome::Completed { .. });
                    match on_turn_done(outcome).await? {
                        NativeNextTurn::Stop => break Ok(completed),
                        NativeNextTurn::Continue(next_req) => {
                            ensure!(
                                confirmed,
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
                            let next_images = next_req.images;
                            let next_prompt = tokio::select! {
                                biased;
                                _ = cancel.cancelled() => bail!("已停止"),
                                prepared = tokio::task::spawn_blocking(move || {
                                    prepare_prompt(
                                        &Invocation {
                                            dir: &prepare_dir,
                                            system_prompt: next_system_prompt.as_deref(),
                                            prompt: &next_prompt_text,
                                            schema: None,
                                            images: &next_images,
                                        },
                                        SchemaInstructionMode::Inline,
                                    )
                                }) => prepared.context("准备 Antigravity 提示词任务异常退出")??,
                            };
                            runner.meta.last_usage = None;
                            (prompt_blocks, _) = next_prompt.into_parts(false);
                        }
                    }
                }
            }
            .await;
            if matches!(loop_result, Ok(true))
                && let Some(cache) = quota
                && !cancel.is_cancelled()
                && !runner.close_attempted()
                && runner.meta.usage_command == Some(true)
                && let Some(_refresh) = cache.begin_acp_refresh()
                && let Ok(data) = runner.query_usage(TURN_USAGE_TIMEOUT).await
            {
                let _ = cache.update(&data);
            }
            runner.close().await;
            drop(lease);
            ensure!(!cancel.is_cancelled(), "已停止");
            loop_result?;
            Ok(())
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
                runner.query_usage(OPTIONS_TIMEOUT).await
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

async fn clean_validated_conversations_with_timeout(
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

fn user_blocks(dir: &Path, text: &str, images: &[String]) -> Result<Vec<Value>> {
    let mut user_blocks = vec![json!({"type":"text","text":text})];
    for image in images {
        let (mime, data) = encode_image(&dir.join(image), "Antigravity")?;
        let mut image = json!({"type":"image","mimeType":mime});
        image["data"] = data.into();
        user_blocks.push(image);
    }
    Ok(user_blocks)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SchemaInstructionMode {
    Inline,
    OmitOnUnchangedResume,
}

fn prepare_prompt(
    args: &Invocation<'_>,
    schema_mode: SchemaInstructionMode,
) -> Result<Prompt> {
    let user_blocks = user_blocks(args.dir, args.prompt, args.images)?;
    let system_prompt = args
        .system_prompt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (schema_instruction, validator) = if let Some(schema) = args.schema {
        let document: Value =
            serde_json::from_str(schema).context("Antigravity JSON Schema 无效")?;
        let validator =
            jsonschema::validator_for(&document).context("Antigravity JSON Schema 无效")?;
        let instruction = match schema_mode {
            SchemaInstructionMode::Inline => Some(prompts::acp_schema_instruction(schema)),
            SchemaInstructionMode::OmitOnUnchangedResume => None,
        };
        (instruction, Some(validator))
    } else {
        (None, None)
    };
    Ok(Prompt {
        session_prefix: None,
        system_prompt,
        schema_instruction,
        user_blocks,
        validator,
    })
}

mod server;

#[cfg(test)]
mod command_output_tests {
    use super::*;
    use crate::process::MAX_CAPTURED_COMMAND_OUTPUT_CHARS;

    #[test]
    fn command_large_raw_output_stdout_preserves_full_output_and_inline_tail() {
        let cwd = Path::new(".");
        let mut calls = HashMap::new();
        let stdout = format!("STDOUT_HEAD_{}_STDOUT_TAIL", "s".repeat(1200));

        let events = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-stdout",
                "kind": "execute",
                "title": "Run tests",
                "rawInput": {"command": "cargo test"},
                "status": "completed",
                "rawOutput": {"exitCode": 0, "stdout": stdout}
            }),
            cwd,
        );
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event["kind"], "command");
        assert_eq!(event["exit"], 0);
        let inline = event["output"].as_str().expect("inline stdout tail");
        assert_eq!(inline.chars().count(), COMMAND_ERROR_TAIL_CHARS);
        assert_eq!(inline, command_error_tail(&stdout));
        assert_eq!(event["_fullOutput"].as_str(), Some(stdout.as_str()));
        assert_eq!(
            event["fullOutputChars"].as_u64(),
            Some(stdout.chars().count() as u64)
        );
    }

    #[test]
    fn command_large_raw_output_stderr_and_error_preserve_full_output_and_cap_overflow() {
        let cwd = Path::new(".");

        // 1. Large stderr on failed command.
        let mut calls = HashMap::new();
        let stderr = format!("STDERR_HEAD_{}_STDERR_TAIL", "e".repeat(1000));
        let stderr_events = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-stderr",
                "kind": "execute",
                "rawInput": {"command": "cargo check"},
                "status": "failed",
                "rawOutput": {"exitCode": 1, "stderr": stderr}
            }),
            cwd,
        );
        let stderr_event = &stderr_events[0];
        assert_eq!(
            stderr_event["error"].as_str(),
            Some(command_error_tail(&stderr))
        );
        assert_eq!(stderr_event["_fullOutput"].as_str(), Some(stderr.as_str()));
        assert_eq!(
            stderr_event["fullOutputChars"].as_u64(),
            Some(stderr.chars().count() as u64)
        );

        // 2. Large rawOutput.error plus stdout and stderr combined.
        let mut combined_calls = HashMap::new();
        let stdout = format!("OUT_HEAD_{}_OUT_TAIL", "o".repeat(700));
        let err_detail = format!("ERR_HEAD_{}_ERR_TAIL", "d".repeat(700));
        let combined_events = tool_progress(
            &mut combined_calls,
            &json!({
                "toolCallId": "tc-combined",
                "kind": "execute",
                "rawInput": {"command": "npm test"},
                "status": "failed",
                "rawOutput": {
                    "exitCode": 1,
                    "stdout": stdout,
                    "stderr": stderr,
                    "error": {"message": err_detail}
                }
            }),
            cwd,
        );
        let combined = &combined_events[0];
        assert_eq!(
            combined["output"].as_str(),
            Some(command_error_tail(&stdout))
        );
        assert_eq!(
            combined["error"].as_str(),
            Some(command_error_tail(&err_detail))
        );
        let expected_full = format!("{stdout}\n{stderr}\n{err_detail}");
        assert_eq!(
            combined["_fullOutput"].as_str(),
            Some(expected_full.as_str())
        );
        assert_eq!(
            combined["fullOutputChars"].as_u64(),
            Some(expected_full.chars().count() as u64)
        );

        // 3. Huge stdout exceeding MAX_CAPTURED_COMMAND_OUTPUT_CHARS is capped cleanly.
        let mut huge_calls = HashMap::new();
        let huge = format!(
            "HUGE_HEAD_{}_HUGE_TAIL",
            "x".repeat(MAX_CAPTURED_COMMAND_OUTPUT_CHARS + 2048)
        );
        let huge_events = tool_progress(
            &mut huge_calls,
            &json!({
                "toolCallId": "tc-huge",
                "kind": "execute",
                "rawInput": {"command": "cat huge.log"},
                "status": "completed",
                "rawOutput": {"exitCode": 0, "stdout": huge}
            }),
            cwd,
        );
        let huge_event = &huge_events[0];
        let huge_inline = huge_event["output"].as_str().expect("inline tail");
        assert_eq!(huge_inline.chars().count(), COMMAND_ERROR_TAIL_CHARS);
        assert!(huge_inline.ends_with("_HUGE_TAIL"));
        let huge_full = huge_event["_fullOutput"]
            .as_str()
            .expect("capped _fullOutput");
        assert!(huge_full.starts_with("HUGE_HEAD_"));
        assert!(huge_full.contains("\n...[已截断]...\n"));
        assert!(huge_full.ends_with("_HUGE_TAIL"));
        assert_eq!(huge_full.chars().count(), MAX_CAPTURED_COMMAND_OUTPUT_CHARS);
        assert_eq!(
            huge_event["fullOutputChars"].as_u64(),
            Some(MAX_CAPTURED_COMMAND_OUTPUT_CHARS as u64)
        );
    }

    #[test]
    fn command_short_raw_output_omits_full_output_and_tool_errors_stay_bounded() {
        let cwd = Path::new(".");
        let mut calls = HashMap::new();
        let exact_600 = "a".repeat(COMMAND_ERROR_TAIL_CHARS);
        let short_events = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-short",
                "kind": "execute",
                "rawInput": {"command": "echo ok"},
                "status": "completed",
                "rawOutput": {"exitCode": 0, "stdout": exact_600}
            }),
            cwd,
        );
        assert_eq!(short_events[0]["output"].as_str(), Some(exact_600.as_str()));
        assert!(short_events[0].get("_fullOutput").is_none());
        assert!(short_events[0].get("fullOutputChars").is_none());

        let long_tool_error = format!("TOOL_HEAD_{}_TOOL_TAIL", "z".repeat(900));
        let tool_events = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-tool",
                "kind": "other",
                "title": "custom_tool",
                "status": "failed",
                "rawOutput": {"error": long_tool_error}
            }),
            cwd,
        );
        assert_eq!(tool_events[0]["kind"], "tool");
        assert_eq!(
            tool_events[0]["error"].as_str(),
            Some(command_error_tail(&long_tool_error))
        );
        assert!(tool_events[0].get("_fullOutput").is_none());
    }
}

#[cfg(test)]
mod tests;
