//! ACP tool call state machine, file path normalization, and auto-review metadata parsing.

use super::super::{
    COMMAND_ERROR_TAIL_CHARS, bound_command_output, command_error_tail,
    command_event::{CommandEvent, CommandOutcome},
};
use crate::prompts;
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path, time::Instant};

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

pub(super) fn push_unique(paths: &mut Vec<String>, path: String) {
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

pub(super) fn non_empty_str(value: &Value) -> Option<&str> {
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

pub(super) struct ToolCall {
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

    pub(super) fn event(&self, id: &str, outcome: Option<CommandOutcome>, fallback: Option<&str>) -> Value {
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

pub(super) fn update_tool_call_fields(call: &mut ToolCall, payload: &Value, cwd: &Path) -> bool {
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

pub(super) fn new_tool_call(id: &str) -> ToolCall {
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

pub(super) fn record_permission_cancelled(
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

pub(super) fn tool_progress(calls: &mut HashMap<String, ToolCall>, update: &Value, cwd: &Path) -> Vec<Value> {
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
