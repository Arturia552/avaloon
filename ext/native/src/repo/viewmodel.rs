use super::{COMPACT_TIMELINE_FILTER, board, reply_excerpt};
use anyhow::Result;
use dashmap::DashMap;
use regex::Regex;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

static WORKTREE_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)/\.worktrees/[^/]+/[^/]+/(.+)$").expect("valid worktree path regex")
});

static SHELL_WRAPPER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)^(?:"[^"]*(?:pwsh|powershell|cmd|bash|sh)(?:\.exe)?"|(?:pwsh|powershell|cmd|bash|sh)(?:\.exe)?)\s+(?:(?:-\w+|/c)\s+)+(.+)$"#,
    )
    .expect("valid shell wrapper regex")
});

static UNIX_SHELL_PREFIX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:/(?:usr/)?bin/)?(?:ba|z)?sh\s").expect("valid unix shell prefix regex")
});

static COMMAND_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""[^"]*"|'[^']*'|[^\s|;&]+|[|;&]"#).expect("valid command token regex")
});

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChangedFile {
    path: String,
    repo_path: String,
    kind: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct TaskFileChanges {
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<usize>,
    inherited: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ContextUsage {
    used: u64,
    size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskAutoReview {
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    escalated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trigger: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskCommand {
    key: String,
    label: String,
    raw: String,
    running: bool,
    failed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raw_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raw_exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_review: Option<TaskAutoReview>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskSleepView {
    reason: String,
    wait_for: Vec<String>,
    since_post_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskDirectSafetyView {
    can_rollback: bool,
    can_promote: bool,
    rolled_back: bool,
    promoted: bool,
    changed_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum CanvasBuildItemStatus {
    Waiting,
    Writing,
    Ready,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct CanvasBuildFileItem {
    path: String,
    task_id: String,
    task_key: String,
    task_title: String,
    status: CanvasBuildItemStatus,
    stage: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct CanvasBuildView {
    canvas_slug: String,
    canvas_id: Option<String>,
    total_modules: usize,
    done_modules: usize,
    active_label: Option<String>,
    pending_paths: Vec<String>,
    items: Vec<CanvasBuildFileItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskView<'a> {
    duration_sum: i64,
    started_at: i64,
    ended_at: i64,
    stages: &'a [String],
    summary: &'a str,
    latest_reasoning: &'a str,
    #[serde(skip_serializing_if = "<[AnalysisStep]>::is_empty")]
    activity: &'a [AnalysisStep],
    changed_files: &'a [ChangedFile],
    #[serde(skip_serializing_if = "Option::is_none")]
    file_changes: Option<TaskFileChanges>,
    commands: &'a [TaskCommand],
    failed_command_count: usize,
    live_change_seq: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_usage: Option<ContextUsage>,
    sleep: Option<TaskSleepView>,
    unread_mentions: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    direct_safety: Option<TaskDirectSafetyView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnalysisStep {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(default)]
    running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnalysisDetail {
    kind: String,
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    key: String,
    index: usize,
    summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AnalysisGroup {
    key: String,
    index: usize,
    kind: String,
    summary: String,
    running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    details: Vec<AnalysisDetail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnalysisAction {
    Read,
    List,
    Search,
    Web,
    Status,
    Diff,
    Log,
    Check,
    Test,
    Build,
    Edit,
    Agent,
}

impl AnalysisAction {
    const fn kind(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::List => "list",
            Self::Search => "search",
            Self::Web => "web",
            Self::Status => "status",
            Self::Diff => "diff",
            Self::Log => "log",
            Self::Check => "check",
            Self::Test => "test",
            Self::Build => "build",
            Self::Edit => "edit",
            Self::Agent => "agent",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Read => "读取文件",
            Self::List => "查看目录",
            Self::Search => "搜索代码",
            Self::Web => "搜索网页",
            Self::Status => "查看仓库状态",
            Self::Diff => "查看代码差异",
            Self::Log => "查看提交历史",
            Self::Check => "检查代码",
            Self::Test => "运行测试",
            Self::Build => "构建项目",
            Self::Edit => "修改文件",
            Self::Agent => "调用子代理",
        }
    }
}

fn activity_title(kind: &str) -> &'static str {
    match kind {
        "commentary" => "进度",
        "partial_answer" => "阶段答复",
        "final_answer" => "最终答复",
        "plan" => "计划",
        "subagent" => "子代理",
        "warning" => "警告",
        _ => "",
    }
}

fn command_action(parts: &[&str]) -> Option<AnalysisAction> {
    let cmd = parts.first()?.to_ascii_lowercase();
    let sub = parts.get(1).map(|s| s.to_ascii_lowercase());
    match cmd.as_str() {
        "cat" | "head" | "tail" | "get-content" | "gc" | "type" | "bat" => {
            Some(AnalysisAction::Read)
        }
        "sed" => (sub.as_deref() == Some("-n")).then_some(AnalysisAction::Read),
        "ls" | "dir" | "get-childitem" | "gci" | "tree" | "find" | "fd" => {
            Some(AnalysisAction::List)
        }
        "rg" => Some(if parts.contains(&"--files") {
            AnalysisAction::List
        } else {
            AnalysisAction::Search
        }),
        "grep" | "select-string" | "findstr" => Some(AnalysisAction::Search),
        "apply_patch" | "set-content" | "add-content" => Some(AnalysisAction::Edit),
        "git" => match sub.as_deref() {
            Some("grep") => Some(AnalysisAction::Search),
            Some("show") => Some(AnalysisAction::Diff),
            Some("status") => Some(AnalysisAction::Status),
            Some("diff") => Some(AnalysisAction::Diff),
            Some("log") => Some(AnalysisAction::Log),
            _ => None,
        },
        "cargo" | "nsh" | "npm" | "pnpm" | "yarn" | "go" => {
            let target = if sub.as_deref() == Some("run") {
                parts.get(2).copied()
            } else {
                sub.as_deref()
            };
            match target {
                Some("check" | "typecheck" | "lint" | "clippy") => Some(AnalysisAction::Check),
                Some("test") => Some(AnalysisAction::Test),
                Some("build") => Some(AnalysisAction::Build),
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_flag_with_value(cmd_name: &str, arg: &str) -> bool {
    if matches!(
        arg,
        "-g" | "-t" | "-A" | "-B" | "-C" | "-m" | "--glob" | "--type" | "--max-count"
    ) {
        return true;
    }
    if matches!(cmd_name, "head" | "tail") && arg == "-n" {
        return true;
    }
    arg.eq_ignore_ascii_case("-encoding")
        || arg.eq_ignore_ascii_case("-totalcount")
        || arg.eq_ignore_ascii_case("-tail")
        || arg.eq_ignore_ascii_case("-filter")
}

fn truncate_target(target: &str) -> String {
    const MAX_TARGET_CHARS: usize = 60;
    const KEEP_TARGET_CHARS: usize = 57;
    if target.char_indices().nth(MAX_TARGET_CHARS).is_none() {
        return target.to_owned();
    }
    let keep_end = target
        .char_indices()
        .nth(KEEP_TARGET_CHARS)
        .map_or(target.len(), |(idx, _)| idx);
    format!("{}...", &target[..keep_end])
}

fn command_target(parts: &[&str], action: AnalysisAction) -> String {
    if !matches!(
        action,
        AnalysisAction::Read
            | AnalysisAction::Search
            | AnalysisAction::List
            | AnalysisAction::Diff
    ) {
        return String::new();
    }
    let Some(first) = parts.first() else {
        return String::new();
    };
    let name = first.to_ascii_lowercase();
    let mut i = match name.as_str() {
        "git" => 2,
        "sed" => 3,
        _ => 1,
    };
    while i < parts.len() {
        let arg = parts[i];
        if arg.starts_with(['|', ';', '&']) {
            break;
        }
        if is_flag_with_value(&name, arg) {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        let target = arg.strip_prefix(['"', '\'']).unwrap_or(arg);
        let target = target.strip_suffix(['"', '\'']).unwrap_or(target);
        return truncate_target(target);
    }
    String::new()
}

fn describe_analysis_step(step: &AnalysisStep) -> (Option<AnalysisAction>, String) {
    let mut action: Option<AnalysisAction> = None;
    let mut label = step.label.trim().to_owned();
    let mut title = activity_title(&step.kind);

    match step.kind.as_str() {
        "command" => {
            let raw = step
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(label.as_str());
            let normalized = UNIX_SHELL_PREFIX_RE.replace(raw, "sh ");
            let text = strip_shell_wrapper(&normalized);
            let mut parts: Vec<&str> = COMMAND_TOKEN_RE
                .find_iter(&text)
                .map(|m| m.as_str())
                .collect();
            if parts.first() == Some(&"git") && parts.get(1) == Some(&"-C") {
                let end = parts.len().min(3);
                parts.drain(1..end);
            }
            action = command_action(&parts);
            title = "执行命令";
            if let Some(act) = action {
                label = command_target(&parts, act);
            }
        }
        "search" => {
            action = Some(AnalysisAction::Web);
        }
        "subagent_call" => {
            action = Some(AnalysisAction::Agent);
            if let Some(rest) = label.strip_prefix("子代理") {
                label = rest.trim_start().to_owned();
            }
        }
        "tool" => {
            title = "调用工具";
            let name = label.split(char::is_whitespace).next().unwrap_or("");
            let suffix = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            action = match suffix.as_str() {
                "read_file" | "view_file" | "read" => Some(AnalysisAction::Read),
                "list_dir" | "list_directory" => Some(AnalysisAction::List),
                "grep_search" | "search_code" => Some(AnalysisAction::Search),
                "apply_patch" | "edit_file" | "edit" => Some(AnalysisAction::Edit),
                _ => None,
            };
            if action.is_some() {
                label = label[name.len()..].trim().to_owned();
            }
        }
        _ => {}
    }

    let head = action.map_or(title, AnalysisAction::label);
    let text = match (head.is_empty(), label.is_empty()) {
        (false, false) => format!("{head} {label}"),
        (false, true) => head.to_owned(),
        (true, false) => label,
        (true, true) => String::new(),
    };
    let summary = match step.error.as_deref().filter(|e| !e.is_empty()) {
        Some(err) => format!("{text}失败，{err}"),
        None if step.running => format!("正在{text}"),
        None => text,
    };
    (action, summary)
}

pub(crate) fn group_analysis_steps(steps: &[AnalysisStep]) -> Vec<AnalysisGroup> {
    let mut groups: Vec<AnalysisGroup> = Vec::new();
    let mut previous_action: Option<AnalysisAction> = None;

    for (index, step) in steps.iter().enumerate() {
        let (action, summary) = describe_analysis_step(step);
        let detail = AnalysisDetail {
            kind: step.kind.clone(),
            label: step.label.clone(),
            command: step.command.clone(),
            running: step.running,
            error: step.error.clone(),
            key: format!("step:{index}"),
            index,
            summary: summary.clone(),
        };
        if let Some(act) = action
            && previous_action == Some(act)
            && let Some(last) = groups.last_mut()
        {
            last.details.push(detail);
            last.running |= step.running;
            if last.error.as_deref().is_none_or(str::is_empty)
                && let Some(err) = step.error.as_deref().filter(|e| !e.is_empty())
            {
                last.error = Some(err.to_owned());
            }
            let prefix = if last.running { "正在" } else { "" };
            let action_label = act.label();
            let count = last.details.len();
            last.summary = match last.error.as_deref().filter(|e| !e.is_empty()) {
                Some(err) => format!("{prefix}{action_label} {count} 次，有操作失败，{err}"),
                None => format!("{prefix}{action_label} {count} 次"),
            };
        } else {
            let kind = action.map_or_else(|| step.kind.clone(), |act| act.kind().to_owned());
            groups.push(AnalysisGroup {
                key: format!("group:{kind}:{index}"),
                index,
                kind,
                summary,
                running: step.running,
                error: step.error.clone(),
                details: vec![detail],
            });
        }
        previous_action = action;
    }

    groups
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildLastEvent {
    at: i64,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildProgress {
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    round: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildStep {
    #[serde(flatten)]
    progress: BuildProgress,
    id: i64,
    at: i64,
    text: String,
    kind: &'static str,
    event_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit: Option<Option<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildView<'a> {
    started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<i64>,
    #[serde(flatten)]
    progress: BuildProgress,
    stage: Option<&'a str>,
    last_event: Option<&'a BuildLastEvent>,
    steps: &'a [BuildStep],
}

#[derive(Default)]
struct DirectSafetyAcc {
    has_snapshot: bool,
    before_tree: Option<String>,
    after_tree: Option<String>,
    snapshot_paths: Option<Vec<String>>,
    post_snapshot_files: Option<Vec<String>>,
    saw_summary_after_snapshot: bool,
    rolled_back: bool,
    rolled_back_paths: Option<Vec<String>>,
    promoted: bool,
    promoted_paths: Option<Vec<String>>,
}

fn parse_direct_paths(value: Option<&Value>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(raw) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let norm = normalize_repo_path(raw);
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[derive(Default)]
struct TaskViewAcc {
    has_events: bool,
    duration_sum: i64,
    started_at: i64,
    ended_at: i64,
    stages: Vec<String>,
    summary: String,
    latest_reasoning: String,
    activity: AnalysisAcc,
    changed_files: Vec<ChangedFile>,
    file_changes: Option<TaskFileChanges>,
    changed_file_idx: HashMap<String, usize>,
    commands: Vec<TaskCommand>,
    command_by_op: HashMap<String, usize>,
    live_change_seq: usize,
    context_usage: Option<ContextUsage>,
    direct: DirectSafetyAcc,
}

impl TaskViewAcc {
    fn push(&mut self, row_id: i64, at: i64, ev: &Value) {
        if !self.has_events {
            self.has_events = true;
            self.started_at = at;
        }
        self.ended_at = at;

        let kind = ev.get("kind").and_then(Value::as_str).unwrap_or("");
        if kind == "context_usage" {
            if let (Some(used), Some(size)) = (
                ev.get("used").and_then(Value::as_u64),
                ev.get("size")
                    .and_then(Value::as_u64)
                    .filter(|&size| size > 0),
            ) {
                self.context_usage = Some(ContextUsage { used, size });
            }
            return;
        }
        let duration = ev.get("duration").and_then(json_i64);
        if let Some(d) = duration {
            self.duration_sum += d;
        }

        let text = ev
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let command = ev
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let has_exit = ev.get("exit").is_some_and(|v| !v.is_null());
        let outcome = ev["outcome"].as_str();
        let finished = outcome.is_some() || has_exit;

        match kind {
            "stage" => {
                if let Some(t) = text
                    && self.stages.last().map(String::as_str) != Some(t)
                {
                    self.stages.push(t.to_owned());
                }
            }
            "summary" => {
                if let Some(t) = text {
                    self.summary = t.trim().to_owned();
                }
                if self.direct.after_tree.is_some() {
                    self.direct.saw_summary_after_snapshot = true;
                }
            }
            "direct_snapshot" => {
                self.direct.has_snapshot = true;
                self.direct.before_tree = ev
                    .get("beforeTree")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.direct.after_tree = ev
                    .get("afterTree")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.direct.snapshot_paths = parse_direct_paths(ev.get("paths"));
                if self.direct.after_tree.is_some() {
                    self.direct.post_snapshot_files = None;
                    self.direct.saw_summary_after_snapshot = false;
                    self.direct.rolled_back = false;
                    self.direct.rolled_back_paths = None;
                    self.direct.promoted = false;
                    self.direct.promoted_paths = None;
                }
            }
            "direct_rollback" => {
                self.direct.rolled_back = true;
                if let Some(paths) = parse_direct_paths(ev.get("paths")) {
                    self.direct.rolled_back_paths = Some(paths);
                }
            }
            "direct_promoted" => {
                self.direct.promoted = true;
                if let Some(paths) = parse_direct_paths(ev.get("paths")) {
                    self.direct.promoted_paths = Some(paths);
                }
            }
            "reasoning" => {
                if let Some(t) = text {
                    self.latest_reasoning = collapse_whitespace(t);
                }
            }
            "commentary" | "partial_answer" | "final_answer" | "subagent" | "plan" | "warning" => {
                if let Some(t) = text {
                    let error = ev["error"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    self.activity.record(ev, t.trim().to_owned(), error);
                }
            }
            _ => {}
        }

        if matches!(kind, "summary" | "files") {
            self.file_changes = TaskFileChanges::deserialize(&ev["fileChanges"]).ok();
        }
        if kind == "files" && ev.get("replace").and_then(Value::as_bool) == Some(true) {
            self.changed_files.clear();
            self.changed_file_idx.clear();
        }
        if let Some(files) = ev.get("files").and_then(Value::as_array) {
            let mut snapshot_file_paths = if kind == "files"
                && self.direct.after_tree.is_some()
                && !self.direct.saw_summary_after_snapshot
            {
                Some(Vec::with_capacity(files.len()))
            } else {
                None
            };
            for f in files {
                let Some(path) = f
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let file_kind = f.get("kind").and_then(Value::as_str).unwrap_or("");
                if let Some(&idx) = self.changed_file_idx.get(path) {
                    self.changed_files[idx].kind = file_kind.to_owned();
                    if let Some(ref mut collected) = snapshot_file_paths {
                        collected.push(self.changed_files[idx].repo_path.clone());
                    }
                } else {
                    let repo_path = normalize_repo_path(path);
                    if let Some(ref mut collected) = snapshot_file_paths {
                        collected.push(repo_path.clone());
                    }
                    let idx = self.changed_files.len();
                    self.changed_file_idx.insert(path.to_owned(), idx);
                    self.changed_files.push(ChangedFile {
                        path: path.to_owned(),
                        repo_path,
                        kind: file_kind.to_owned(),
                    });
                }
            }
            if let Some(collected) = snapshot_file_paths
                && !collected.is_empty()
            {
                self.direct.post_snapshot_files = Some(collected);
            }
        }

        if kind == "files" || (kind == "command" && finished) {
            self.live_change_seq += 1;
        }

        if matches!(kind, "command" | "tool" | "search" | "subagent_call")
            || command.is_some()
            || has_exit
        {
            let raw = command.or(text).unwrap_or("");
            let op = ev
                .get("op")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let detail = |key: &str| {
                ev[key]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            };
            let auto_review = parse_task_auto_review(ev.get("autoReview"));
            let mut item = TaskCommand {
                key: op.map(str::to_owned).unwrap_or_else(|| row_id.to_string()),
                label: strip_shell_wrapper(raw),
                raw: raw.to_owned(),
                running: !finished,
                failed: match outcome {
                    Some(result) => result == "failed",
                    None => json_i64(&ev["exit"]).is_some_and(|code| code != 0),
                },
                outcome: outcome.map(str::to_owned),
                raw_status: ev["rawStatus"].as_str().map(str::to_owned),
                raw_exit_code: json_i64(&ev["rawExitCode"]),
                duration,
                error: detail("error"),
                output: detail("output"),
                auto_review,
            };
            if let Some(op_key) = op {
                if let Some(&idx) = self.command_by_op.get(op_key) {
                    if item.auto_review.is_none() {
                        item.auto_review = self.commands[idx].auto_review.take();
                    }
                    self.commands[idx] = item;
                } else {
                    let idx = self.commands.len();
                    self.command_by_op.insert(op_key.to_owned(), idx);
                    self.commands.push(item);
                }
            } else {
                self.commands.push(item);
            }
        }
    }

    fn direct_safety(
        &self,
        task: &Value,
        req: Option<&Value>,
        session_has_active_tasks: bool,
        session_has_running_direct: bool,
    ) -> Option<TaskDirectSafetyView> {
        if task["spec"]["workspace"].as_str() != Some("direct") {
            return None;
        }
        if !self.direct.has_snapshot && !self.direct.rolled_back && !self.direct.promoted {
            return None;
        }
        let has_completed_snapshot =
            self.direct.before_tree.is_some() && self.direct.after_tree.is_some();
        let (changed_count, paths) = if let (Some(before), Some(after)) = (
            self.direct.before_tree.as_deref(),
            self.direct.after_tree.as_deref(),
        ) {
            if before == after {
                (0, None)
            } else if let Some(files) = self
                .direct
                .post_snapshot_files
                .as_ref()
                .or(self.direct.rolled_back_paths.as_ref())
                .or(self.direct.promoted_paths.as_ref())
            {
                (files.len(), Some(files.clone()))
            } else if self.direct.saw_summary_after_snapshot {
                (0, None)
            } else if !self.changed_files.is_empty() {
                let files: Vec<String> = self
                    .changed_files
                    .iter()
                    .map(|f| f.repo_path.clone())
                    .collect();
                (files.len(), Some(files))
            } else if let Some(scope) = self.direct.snapshot_paths.as_ref() {
                (scope.len(), Some(scope.clone()))
            } else {
                (1, None)
            }
        } else {
            let files: Vec<String> = self
                .changed_files
                .iter()
                .map(|f| f.repo_path.clone())
                .collect();
            let count = files.len();
            let listed = if !files.is_empty() {
                Some(files)
            } else {
                self.direct.snapshot_paths.clone()
            };
            (count, listed)
        };

        let enabled = task["enabled"].as_i64().unwrap_or(1) != 0;
        let task_ready = task["state"].as_str() == Some("artifact_ready");
        let exec_state = req.and_then(execution_state).unwrap_or("");
        let display_state = req.and_then(|r| r["state"].as_str()).unwrap_or("");
        let has_base = req
            .and_then(|r| r["base"].as_str())
            .is_some_and(|b| !b.trim().is_empty());
        let blocked_terminal_or_busy =
            req.is_none() || super::direct_ops::is_direct_op_blocked_state(exec_state);
        let can_operate = enabled
            && task_ready
            && has_completed_snapshot
            && changed_count > 0
            && !self.direct.rolled_back
            && !blocked_terminal_or_busy;
        let can_rollback = can_operate && !session_has_running_direct;
        let can_promote = can_operate
            && !self.direct.promoted
            && has_base
            && exec_state != "running"
            && !matches!(display_state, "planning" | "ready")
            && !session_has_active_tasks;

        Some(TaskDirectSafetyView {
            can_rollback,
            can_promote,
            rolled_back: self.direct.rolled_back,
            promoted: self.direct.promoted,
            changed_count,
            paths,
        })
    }

    fn finish(
        &self,
        sleep: Option<TaskSleepView>,
        unread_mentions: usize,
        direct_safety: Option<TaskDirectSafetyView>,
    ) -> TaskView<'_> {
        let failed_command_count = self.commands.iter().filter(|c| c.failed).count();
        TaskView {
            duration_sum: self.duration_sum,
            started_at: self.started_at,
            ended_at: self.ended_at,
            stages: &self.stages,
            summary: &self.summary,
            latest_reasoning: &self.latest_reasoning,
            activity: &self.activity.steps,
            changed_files: &self.changed_files,
            file_changes: self.file_changes,
            commands: &self.commands,
            failed_command_count,
            live_change_seq: self.live_change_seq,
            context_usage: self.context_usage,
            sleep,
            unread_mentions,
            direct_safety,
        }
    }
}

struct TaskAcc {
    current_attempt: Option<String>,
    current: TaskViewAcc,
}

impl TaskAcc {
    fn new(current_attempt: Option<String>) -> Self {
        Self {
            current_attempt,
            current: TaskViewAcc::default(),
        }
    }

    fn push(&mut self, row_id: i64, at: i64, attempt: Option<&str>, raw: &str) {
        if (self.current_attempt.is_none() || attempt == self.current_attempt.as_deref())
            && let Ok(ev) = serde_json::from_str::<Value>(raw)
            && !is_ignored_kind(ev["kind"].as_str())
        {
            self.current.push(row_id, at, &ev);
        }
    }

    fn finish(
        &self,
        sleep: Option<TaskSleepView>,
        unread_mentions: usize,
        direct_safety: Option<TaskDirectSafetyView>,
    ) -> TaskView<'_> {
        self.current.finish(sleep, unread_mentions, direct_safety)
    }
}

#[derive(Clone, Default)]
struct AnalysisAcc {
    steps: Vec<AnalysisStep>,
    by_op: HashMap<String, usize>,
}

impl AnalysisAcc {
    fn push_coordinator(&mut self, ev: &Value) {
        let label = match ev["kind"].as_str() {
            Some("command") => ev["command"]
                .as_str()
                .and_then(|s| reply_excerpt(&strip_shell_wrapper(s))),
            Some(
                "tool" | "search" | "subagent_call" | "subagent" | "reasoning" | "commentary"
                | "partial_answer" | "plan" | "warning" | "stage",
            ) => ev["text"].as_str().and_then(reply_excerpt),
            _ => None,
        };
        if let Some(label) = label {
            self.record(ev, label, ev["error"].as_str().and_then(reply_excerpt));
        }
    }

    fn record(&mut self, ev: &Value, label: String, error: Option<String>) {
        let kind = ev["kind"].as_str().unwrap_or_default();
        let finished = ev.get("outcome").is_some_and(|v| !v.is_null())
            || ev.get("exit").is_some_and(|v| !v.is_null());
        let item = AnalysisStep {
            kind: kind.to_owned(),
            label,
            command: if kind == "command" {
                ev["command"].as_str().map(str::to_owned)
            } else {
                None
            },
            running: matches!(kind, "command" | "tool" | "search" | "subagent_call") && !finished,
            error,
        };
        if let Some(op) = ev
            .get("op")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if let Some(&idx) = self.by_op.get(op) {
                self.steps[idx] = item;
            } else {
                let idx = self.steps.len();
                self.by_op.insert(op.to_owned(), idx);
                self.steps.push(item);
            }
        } else {
            self.steps.push(item);
        }
    }
}

pub(crate) fn completed_analysis_steps(
    db: &Connection,
    session: &str,
    attempt: Option<&str>,
) -> Result<Option<String>> {
    let Some(attempt) = attempt.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let mut acc = AnalysisAcc::default();
    let mut stmt = db.prepare_cached(
        "SELECT event FROM timeline WHERE requirement=? AND task IS NULL AND attempt=? ORDER BY id",
    )?;
    let mut rows = stmt.query([session, attempt])?;
    while let Some(row) = rows.next()? {
        if let Ok(ev) = serde_json::from_str(row.get_ref(0)?.as_str()?) {
            acc.push_coordinator(&ev);
        }
    }
    if acc.steps.is_empty() {
        return Ok(None);
    }
    for step in &mut acc.steps {
        step.running = false;
    }
    Ok(Some(serde_json::to_string(&acc.steps)?))
}

#[derive(Clone, Default)]
struct BuildViewAcc {
    has_events: bool,
    started_at: i64,
    last_event: Option<BuildLastEvent>,
    steps: Vec<BuildStep>,
}

impl BuildViewAcc {
    fn push(&mut self, row_id: i64, at: i64, ev: &Value) {
        if !self.has_events {
            self.has_events = true;
            self.started_at = at;
        }
        let field = |key: &str| {
            ev.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let kind = field("kind").unwrap_or("");
        let text = field("text");
        let mut command = field("command");
        let mut exit = ev.get("exit");

        self.last_event = Some(BuildLastEvent {
            at,
            kind: kind.to_owned(),
            text: text.map(str::to_owned),
            command: command.map(str::to_owned),
            exit: exit.and_then(json_i64),
        });

        let status = field("status");
        let phase = field("phase").or(match kind {
            "verification" | "verification_phase" | "verification_decision" => Some("verify"),
            "integration_conflict" | "merge_rejected" | "conflict_resolved" => Some(kind),
            "delivery_finished" if matches!(field("state"), Some("merged" | "applied")) => {
                Some("delivered")
            }
            _ => None,
        });
        let (step_kind, step_text) = match (kind, text) {
            ("stage" | "delivery_reason", Some(t)) => ("stage", t),
            ("merge_rejected", _) => ("stage", text.unwrap_or("冲突解决未通过")),
            ("integration_conflict", _) => ("stage", text.unwrap_or("整合冲突待处理")),
            ("conflict_resolved", _) => ("stage", text.unwrap_or("已解决冲突")),
            ("delivery_finished", _) if phase == Some("delivered") => ("stage", "已交付"),
            ("delivery_finished", Some(t)) if phase.is_some() => ("stage", t),
            ("verification_decision" | "verification_phase", Some(t)) => ("note", t),
            ("verification", _) => {
                let (label, completion) = match status {
                    Some("passed") => ("候选验证通过", Some("候选合成完成")),
                    Some("unverified") => ("候选尚未验证", Some("候选合成完成，尚未验证")),
                    Some("failed") => {
                        command = field("failedCommand").or(command);
                        exit = ev.get("exitCode").or(exit);
                        ("候选验证失败", None)
                    }
                    _ => return,
                };
                if let Some(completion) = completion
                    && let Some(prev) = self.steps.last_mut()
                    && prev.event_kind == "stage"
                    && (prev.progress.phase.as_deref() == Some("candidate_ready")
                        || (prev.progress.phase.is_none() && prev.text == completion))
                {
                    prev.status = status.map(str::to_owned);
                    prev.command = command.map(str::to_owned);
                    prev.event_kind = kind.to_owned();
                    return;
                }
                ("note", label)
            }
            ("error", _) => {
                let Some(error) = field("error") else { return };
                ("note", error)
            }
            _ => return,
        };
        let mut progress = BuildProgress {
            phase: phase.map(str::to_owned),
            target_branch: field("targetBranch").map(str::to_owned),
            source: field("source").map(str::to_owned),
            paths: ev["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect(),
            round: ev["round"].as_u64(),
            current: ev["current"].as_u64(),
            total: ev["total"].as_u64(),
            reason: field("reason").map(str::to_owned),
            next: field("next").map(str::to_owned),
        };
        if let Some(prev) = self.steps.last_mut() {
            // A changed target is announced before integration starts on the new HEAD.
            if phase == Some("integrate_target")
                && prev.progress.phase.as_deref() == phase
                && prev.progress.reason.is_some()
                && progress.reason.is_none()
            {
                prev.progress.source = progress.source.or(prev.progress.source.take());
                prev.progress.target_branch = progress
                    .target_branch
                    .or(prev.progress.target_branch.take());
                return;
            }
            if phase == Some("merge_correct")
                && prev.progress.phase.as_deref() == Some("merge_rejected")
                && progress.reason.is_none()
            {
                progress.reason.clone_from(&prev.progress.reason);
            }
            if prev.kind == "stage" && prev.duration.is_none() {
                if step_kind == "stage"
                    && prev.text == step_text
                    && prev.progress == progress
                    && prev.status.as_deref() == status
                {
                    return;
                }
                if prev.progress.phase.as_deref().is_some_and(|p| p != "verify") {
                    prev.duration = Some((at - prev.at).max(0));
                }
            }
        }
        self.steps.push(BuildStep {
            progress,
            id: row_id,
            at,
            text: step_text.to_owned(),
            kind: step_kind,
            event_kind: kind.to_owned(),
            status: status.map(str::to_owned),
            command: command.map(str::to_owned),
            exit: exit.map(json_i64),
            // Older await_write events carried the preceding queue's duration.
            duration: if phase == Some("await_write") {
                None
            } else {
                ev.get("duration").and_then(json_i64)
            },
        });
    }

    fn finish(&self, req: &Value) -> Option<BuildView<'_>> {
        if !self.has_events {
            return None;
        }
        let stage = self.steps.iter().rev().find(|s| s.kind == "stage");
        let mut progress = stage.map(|s| s.progress.clone()).unwrap_or_default();
        if progress.target_branch.is_none() {
            progress.target_branch = req["branch"].as_str().map(str::to_owned);
        }
        let duration = match execution_state(req) {
            Some("building" | "delivering") => None,
            _ => self
                .last_event
                .as_ref()
                .map(|e| (e.at - self.started_at).max(0)),
        };
        Some(BuildView {
            started_at: self.started_at,
            duration,
            progress,
            stage: stage.map(|s| s.text.as_str()),
            last_event: self.last_event.as_ref(),
            steps: &self.steps,
        })
    }
}

struct ReqAcc {
    analysis: Option<String>,
    candidate: Option<String>,
    target_build_attempt: Option<String>,
    wants_build_view: bool,
    analysis_acc: AnalysisAcc,
    latest_build_attempt: Option<String>,
    builds: HashMap<String, BuildViewAcc>,
}

fn execution_state(req: &Value) -> Option<&str> {
    req["executionState"]
        .as_str()
        .or_else(|| req["state"].as_str())
}

fn wants_build_view(req: &Value) -> bool {
    req["candidate"].is_string()
        || matches!(
            execution_state(req),
            Some("building" | "delivering" | "failed" | "integration_conflict")
        )
        || (execution_state(req) == Some("stopped") && req["buildRun"].is_string())
}

impl ReqAcc {
    fn from_row(req: &Value) -> Self {
        let analysis = req
            .get("analysis")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let candidate = req
            .get("candidate")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let candidate_run = req
            .get("candidateRun")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let target_build_attempt = candidate_run.map(|run| format!("build:{run}"));
        Self {
            analysis,
            candidate,
            target_build_attempt,
            wants_build_view: wants_build_view(req),
            analysis_acc: AnalysisAcc::default(),
            latest_build_attempt: None,
            builds: HashMap::new(),
        }
    }

    fn matches_analysis(&self, attempt: Option<&str>) -> bool {
        self.analysis.as_deref().is_some() && attempt == self.analysis.as_deref()
    }

    fn matches_build(&self, attempt: Option<&str>) -> bool {
        if !self.wants_build_view {
            return false;
        }
        let Some(att) = attempt else {
            return false;
        };
        if let Some(target) = self.target_build_attempt.as_deref() {
            att == target
        } else {
            att.starts_with("build:") || self.candidate.as_deref() == Some(att)
        }
    }

    fn finish_build(&self, req: &Value) -> Option<BuildView<'_>> {
        let build = if let Some(key) = &self.target_build_attempt {
            self.builds.get(key)?
        } else {
            req["buildRun"]
                .as_str()
                .and_then(|run| self.builds.get(&format!("build:{run}")))
                .or_else(|| self.builds.get(self.latest_build_attempt.as_ref()?))?
        };
        // A failed task can leave a previous build in the same session.
        if self.candidate.is_none()
            && self.target_build_attempt.is_none()
            && execution_state(req) == Some("failed")
            && !build
                .steps
                .last()
                .is_some_and(|step| step.event_kind == "error" && req["error"] == step.text)
        {
            return None;
        }
        build.finish(req)
    }
}

pub(crate) fn normalize_repo_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    if let Some(caps) = WORKTREE_PATH_RE.captures(&normalized)
        && let Some(rel) = caps.get(1)
    {
        return rel.as_str().to_owned();
    }
    normalized
}

pub(crate) fn strip_shell_wrapper(raw: &str) -> String {
    let clean = collapse_whitespace(raw);
    let Some(caps) = SHELL_WRAPPER_RE.captures(&clean) else {
        return clean;
    };
    let Some(m) = caps.get(1) else {
        return clean;
    };
    let inner = m.as_str().trim();
    if let Some(unquoted) = inner
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
    {
        return unquoted.trim().to_owned();
    }
    inner.to_owned()
}

const MAX_CACHED_REPOS: usize = 8;

#[derive(Default)]
pub(crate) struct SnapshotCache {
    entries: DashMap<String, Arc<RepoViews>>,
    clock: AtomicU64,
}

#[derive(Default)]
struct RepoViews {
    touched: AtomicU64,
    views: Mutex<Option<SnapshotViews>>,
}

impl SnapshotCache {
    fn for_root(&self, root: &str) -> Arc<RepoViews> {
        let stamp = self.clock.fetch_add(1, Ordering::Relaxed);
        if let Some(slot) = self.entries.get(root) {
            slot.touched.fetch_max(stamp, Ordering::Relaxed);
            return slot.clone();
        }
        let slot = self.entries.entry(root.to_owned()).or_default().clone();
        slot.touched.fetch_max(stamp, Ordering::Relaxed);
        while self.entries.len() > MAX_CACHED_REPOS {
            let oldest = self
                .entries
                .iter()
                .map(|entry| (entry.key().clone(), entry.touched.load(Ordering::Relaxed)))
                .min_by_key(|&(_, age)| age);
            let Some((key, age)) = oldest else { break };
            self.entries.remove_if(&key, |_, entry| {
                entry.touched.load(Ordering::Relaxed) == age
            });
        }
        slot
    }
}

struct SnapshotViews {
    seq: i64,
    cursor: i64,
    selection: Value,
    req_idx: HashMap<String, usize>,
    task_idx: HashMap<String, usize>,
    requirements: Vec<ReqAcc>,
    tasks: Vec<TaskAcc>,
}

struct TaskBoardCursorRow {
    last_read_post_id: i64,
    sleep_after_post_id: Option<i64>,
    sleep_reason: Option<String>,
    sleep_wait_for: Vec<String>,
}

struct BoardPostMeta {
    id: i64,
    author_task_id: Option<String>,
    author_key: String,
    mentions: Vec<String>,
    reply_to: Option<i64>,
}

struct ReqBoardIndex {
    posts: Vec<BoardPostMeta>,
    superseded_ids: HashSet<i64>,
    post_idx: HashMap<i64, usize>,
}

fn load_task_board_meta(
    db: &Connection,
    root: &str,
    tasks: &[Value],
) -> Result<Vec<(Option<TaskSleepView>, usize)>> {
    if tasks.is_empty() {
        return Ok(Vec::new());
    }

    let mut cursors: HashMap<(String, String), TaskBoardCursorRow> = HashMap::new();
    {
        let mut stmt = db.prepare_cached(
            "SELECT c.requirement, c.task_id, max(c.last_read_post_id,c.last_delivered_post_id),
                    c.sleep_after_post_id, c.sleep_reason, c.sleep_wait_for
             FROM board_cursors c
             JOIN sessions s ON s.id = c.requirement
             WHERE s.root = ?",
        )?;
        let mut rows = stmt.query([root])?;
        while let Some(row) = rows.next()? {
            let requirement: String = row.get(0)?;
            let task_id: String = row.get(1)?;
            let wait_for_raw: String = row.get(5)?;
            let sleep_wait_for = serde_json::from_str(&wait_for_raw).unwrap_or_default();
            cursors.insert(
                (requirement, task_id),
                TaskBoardCursorRow {
                    last_read_post_id: row.get(2)?,
                    sleep_after_post_id: row.get(3)?,
                    sleep_reason: row.get(4)?,
                    sleep_wait_for,
                },
            );
        }
    }

    let mut by_req: HashMap<String, ReqBoardIndex> = HashMap::new();
    {
        let mut stmt = db.prepare_cached(
            "SELECT p.id, p.requirement, p.author_task_id, p.author_key,
                    p.mentions, p.reply_to, p.supersedes
             FROM board_posts p
             JOIN sessions s ON s.id = p.requirement
             WHERE s.root = ?
             ORDER BY p.id ASC",
        )?;
        let mut rows = stmt.query([root])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let requirement: String = row.get(1)?;
            let author_task_id: Option<String> = row.get(2)?;
            let author_key: String = row.get(3)?;
            let mentions_raw: String = row.get(4)?;
            let mentions: Vec<String> = serde_json::from_str(&mentions_raw).unwrap_or_default();
            let reply_to: Option<i64> = row.get(5)?;
            let supersedes: Option<i64> = row.get(6)?;
            let entry = by_req.entry(requirement).or_insert_with(|| ReqBoardIndex {
                posts: Vec::new(),
                superseded_ids: HashSet::new(),
                post_idx: HashMap::new(),
            });
            if let Some(sup) = supersedes {
                entry.superseded_ids.insert(sup);
            }
            let idx = entry.posts.len();
            entry.post_idx.insert(id, idx);
            entry.posts.push(BoardPostMeta {
                id,
                author_task_id,
                author_key,
                mentions,
                reply_to,
            });
        }
    }

    let mut out = Vec::with_capacity(tasks.len());
    for task in tasks {
        if task["enabled"].as_i64().unwrap_or(1) == 0 {
            out.push((None, 0));
            continue;
        }
        let requirement = task["requirement"].as_str().unwrap_or_default();
        let task_id = task["id"].as_str().unwrap_or_default();
        let plan_key = task["plan_key"].as_str().unwrap_or_default();
        let task_key = board::normalize_key(plan_key)
            .ok()
            .flatten()
            .unwrap_or_else(|| plan_key.trim().to_owned());
        let cursor = cursors.remove(&(requirement.to_owned(), task_id.to_owned()));
        let last_read = cursor.as_ref().map_or(0, |c| c.last_read_post_id);
        let sleep = if task["state"].as_str() == Some("sleeping") {
            cursor.and_then(|c| {
                let since_post_id = c.sleep_after_post_id?;
                Some(TaskSleepView {
                    reason: c.sleep_reason.unwrap_or_default(),
                    wait_for: c.sleep_wait_for,
                    since_post_id,
                })
            })
        } else {
            None
        };

        let unread_mentions = match by_req.get(requirement) {
            Some(index) if !task_key.is_empty() => {
                let start = index.posts.partition_point(|post| post.id <= last_read);
                index.posts[start..]
                    .iter()
                    .filter(|post| {
                        if index.superseded_ids.contains(&post.id)
                            || post.author_task_id.as_deref() == Some(task_id)
                            || post.author_key == task_key
                        {
                            return false;
                        }
                        if post.mentions.iter().any(|m| m == &task_key) {
                            return true;
                        }
                        post.reply_to
                            .and_then(|parent_id| index.post_idx.get(&parent_id))
                            .and_then(|&idx| index.posts.get(idx))
                            .is_some_and(|parent| {
                                parent.author_task_id.as_deref() == Some(task_id)
                                    || parent.author_key == task_key
                            })
                    })
                    .count()
            }
            _ => 0,
        };
        out.push((sleep, unread_mentions));
    }
    Ok(out)
}

fn row_indexes(rows: &[Value]) -> HashMap<String, usize> {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| Some((row["id"].as_str()?.to_owned(), index)))
        .collect()
}

pub(super) fn attach_snapshot_views(
    cache: &SnapshotCache,
    db: &Connection,
    root: &str,
    seq: i64,
    requirements: &mut [Value],
    tasks: &mut [Value],
) -> Result<()> {
    for req in requirements.iter_mut() {
        let (plan_tasks, discussion_plan) =
            parse_plan_summary(req.get("plan").and_then(Value::as_str));
        req["planTasks"] = Value::Array(plan_tasks);
        req["discussionPlan"] = Value::Bool(discussion_plan);
    }

    for task in tasks.iter_mut() {
        let plan_key = task
            .get("plan_key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        task["spec"] = parse_task_spec(task.get("definition").and_then(Value::as_str), plan_key);
    }

    // Attempt changes alter which historical events contribute to each view.
    let selection = json!([
        requirements
            .iter()
            .map(|r| (
                &r["id"],
                &r["analysis"],
                &r["candidate"],
                &r["candidateRun"],
                wants_build_view(r)
            ))
            .collect::<Vec<_>>(),
        tasks
            .iter()
            .map(|t| (&t["id"], &t["current_attempt"]))
            .collect::<Vec<_>>(),
    ]);
    let slot = cache.for_root(root);
    let mut guard = slot.views.lock().expect("snapshot view lock poisoned");
    // An older read transaction can reach the cache after a newer one.
    let stale = guard.as_ref().is_some_and(|previous| previous.seq > seq);
    let mut views = if !stale
        && let Some(previous) = guard.take()
        && previous.selection == selection
    {
        previous
    } else {
        SnapshotViews {
            seq,
            selection,
            cursor: 0,
            req_idx: row_indexes(requirements),
            task_idx: row_indexes(tasks),
            requirements: requirements.iter().map(ReqAcc::from_row).collect(),
            tasks: tasks
                .iter()
                .map(|task| {
                    let attempt = task["current_attempt"].as_str().filter(|s| !s.is_empty());
                    TaskAcc::new(attempt.map(str::to_owned))
                })
                .collect(),
        }
    };
    if !requirements.is_empty() || !tasks.is_empty() {
        let sql = format!(
            "SELECT e.id,e.requirement,e.task,e.at,e.attempt,e.event
             FROM timeline e
             JOIN sessions s ON s.id=e.requirement
             WHERE s.root=? AND e.id>? AND {COMPACT_TIMELINE_FILTER}
             ORDER BY e.id"
        );
        let mut stmt = db.prepare_cached(&sql)?;
        let mut rows = stmt.query(rusqlite::params![root, views.cursor])?;
        while let Some(row) = rows.next()? {
            let row_id: i64 = row.get(0)?;
            views.cursor = row_id;
            let task = row.get_ref(2)?.as_str_or_null()?;
            let at: i64 = row.get(3)?;
            let attempt = row.get_ref(4)?.as_str_or_null()?;

            if let Some(tid) = task {
                if let Some(&idx) = views.task_idx.get(tid) {
                    views.tasks[idx].push(row_id, at, attempt, row.get_ref(5)?.as_str()?);
                }
                continue;
            }

            let Some(&idx) = views.req_idx.get(row.get_ref(1)?.as_str()?) else {
                continue;
            };
            let acc = &mut views.requirements[idx];
            let matches_analysis = acc.matches_analysis(attempt);
            let matches_build = acc.matches_build(attempt);
            if !matches_analysis && !matches_build {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(row.get_ref(5)?.as_str()?) else {
                continue;
            };
            let kind = ev.get("kind").and_then(Value::as_str);
            if is_ignored_kind(kind) || kind == Some("context_usage") {
                continue;
            }
            if matches_analysis {
                acc.analysis_acc.push_coordinator(&ev);
            }
            if matches_build && let Some(att) = attempt {
                acc.latest_build_attempt = Some(att.to_owned());
                acc.builds
                    .entry(att.to_owned())
                    .or_default()
                    .push(row_id, at, &ev);
            }
        }
    }

    let board_meta = load_task_board_meta(db, root, tasks)?;
    let mut req_has_active_tasks = vec![false; requirements.len()];
    let mut req_has_running_direct = vec![false; requirements.len()];
    for task in tasks.iter() {
        if task["enabled"].as_i64().unwrap_or(1) == 0 {
            continue;
        }
        let Some(rid) = task["requirement"].as_str() else {
            continue;
        };
        let Some(&req_idx) = views.req_idx.get(rid) else {
            continue;
        };
        let state = task["state"].as_str().unwrap_or("");
        if matches!(state, "running" | "waiting" | "sleeping") {
            req_has_active_tasks[req_idx] = true;
        }
        if state == "running" && task["spec"]["workspace"].as_str() == Some("direct") {
            req_has_running_direct[req_idx] = true;
        }
    }
    for ((task, acc), (sleep, unread_mentions)) in
        tasks.iter_mut().zip(&views.tasks).zip(board_meta)
    {
        let rid = task["requirement"].as_str().unwrap_or_default();
        let req_idx = views.req_idx.get(rid).copied();
        let req = req_idx.and_then(|idx| requirements.get(idx));
        let direct_safety = acc.current.direct_safety(
            task,
            req,
            req_idx.is_some_and(|idx| req_has_active_tasks[idx]),
            req_idx.is_some_and(|idx| req_has_running_direct[idx]),
        );
        task["view"] = serde_json::to_value(acc.finish(sleep, unread_mentions, direct_safety))?;
    }
    for (req, acc) in requirements.iter_mut().zip(&views.requirements) {
        req["analysisSteps"] = serde_json::to_value(&acc.analysis_acc.steps)?;
        req["analysisGroups"] =
            serde_json::to_value(group_analysis_steps(&acc.analysis_acc.steps))?;
        req["buildView"] = serde_json::to_value(acc.finish_build(req))?;
        if let Some(obj) = req.as_object_mut() {
            obj.remove("buildRun");
        }
    }
    attach_canvas_build_views(db, root, requirements, tasks)?;
    if !stale {
        views.seq = seq;
        *guard = Some(views);
    }
    Ok(())
}

struct CanvasMetaRow {
    id: String,
    slug: String,
    entry_file: Option<String>,
}

struct CanvasFileStateRow {
    is_stub: bool,
    author_attempt: Option<String>,
}

fn format_canvas_build_task_names(titles: &[&str]) -> String {
    match titles {
        [] => String::new(),
        [a] => (*a).to_owned(),
        [a, b] => format!("{a}、{b}"),
        [a, b, rest @ ..] => format!("{a}、{b} 等 {} 项", rest.len() + 2),
    }
}

fn canvas_item_priority(status: CanvasBuildItemStatus) -> u8 {
    match status {
        CanvasBuildItemStatus::Error => 3,
        CanvasBuildItemStatus::Writing => 2,
        CanvasBuildItemStatus::Waiting => 1,
        CanvasBuildItemStatus::Ready => 0,
    }
}

fn attach_canvas_build_views(
    db: &Connection,
    root: &str,
    requirements: &mut [Value],
    tasks: &[Value],
) -> Result<()> {
    let has_canvas_tasks = tasks.iter().any(|t| {
        t["enabled"].as_i64().unwrap_or(1) != 0
            && t["spec"]["workspace"].as_str() == Some("canvas")
    });
    if !has_canvas_tasks {
        for req in requirements.iter_mut() {
            req["canvasBuildViews"] = Value::Array(Vec::new());
        }
        return Ok(());
    }

    let mut by_req_slug: HashMap<(String, String), CanvasMetaRow> = HashMap::new();
    let mut primary_by_req: HashMap<String, CanvasMetaRow> = HashMap::new();
    {
        let mut stmt = db.prepare_cached(
            "SELECT id, requirement, slug, entry_file
             FROM session_canvases
             WHERE root = ?1
             ORDER BY archived ASC, pinned DESC, updated_at DESC, id ASC",
        )?;
        let mut rows = stmt.query([root])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let requirement: String = row.get(1)?;
            let slug: String = row.get(2)?;
            let entry_file: Option<String> = row.get(3)?;
            primary_by_req
                .entry(requirement.clone())
                .or_insert_with(|| CanvasMetaRow {
                    id: id.clone(),
                    slug: slug.clone(),
                    entry_file: entry_file.clone(),
                });
            by_req_slug.entry((requirement, slug.clone())).or_insert(CanvasMetaRow {
                id,
                slug,
                entry_file,
            });
        }
    }

    let mut files_by_canvas: HashMap<String, HashMap<String, CanvasFileStateRow>> = HashMap::new();
    {
        let mut stmt = db.prepare_cached(
            "SELECT f.canvas_id, f.path, f.is_stub, f.author_attempt
             FROM session_canvas_version_files f
             JOIN session_canvases c ON c.id = f.canvas_id AND c.current_version = f.version
             WHERE c.root = ?1",
        )?;
        let mut rows = stmt.query([root])?;
        while let Some(row) = rows.next()? {
            let canvas_id: String = row.get(0)?;
            let path: String = row.get(1)?;
            let is_stub = row.get::<_, i64>(2)? != 0;
            let author_attempt: Option<String> = row.get(3)?;
            files_by_canvas.entry(canvas_id).or_default().insert(
                path,
                CanvasFileStateRow {
                    is_stub,
                    author_attempt,
                },
            );
        }
    }

    let mut tasks_by_req: HashMap<&str, Vec<(i64, usize, &Value)>> = HashMap::new();
    for (idx, task) in tasks.iter().enumerate() {
        if task["enabled"].as_i64().unwrap_or(1) == 0
            || task["spec"]["workspace"].as_str() != Some("canvas")
        {
            continue;
        }
        let Some(rid) = task["requirement"].as_str() else {
            continue;
        };
        let ordinal = task["ordinal"].as_i64().unwrap_or(idx as i64);
        tasks_by_req
            .entry(rid)
            .or_default()
            .push((ordinal, idx, task));
    }

    for req in requirements.iter_mut() {
        let Some(rid) = req["id"].as_str() else {
            req["canvasBuildViews"] = Value::Array(Vec::new());
            continue;
        };
        let Some(mut req_tasks) = tasks_by_req.remove(rid) else {
            req["canvasBuildViews"] = Value::Array(Vec::new());
            continue;
        };
        req_tasks.sort_by_key(|(ordinal, idx, _)| (*ordinal, *idx));
        let req_exec_state = execution_state(req).unwrap_or("");
        let fallback_slug = primary_by_req
            .get(rid)
            .map(|c| c.slug.as_str())
            .unwrap_or("");

        let mut slug_order: Vec<String> = Vec::new();
        let mut grouped: HashMap<String, Vec<&Value>> = HashMap::new();
        for (_, _, task) in req_tasks {
            let slug = task["spec"]["canvasSlug"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback_slug)
                .to_owned();
            if !grouped.contains_key(&slug) {
                slug_order.push(slug.clone());
            }
            grouped.entry(slug).or_default().push(task);
        }

        let mut views = Vec::with_capacity(slug_order.len());
        for slug in slug_order {
            let Some(group_tasks) = grouped.remove(&slug) else {
                continue;
            };
            let canvas_meta = by_req_slug.get(&(rid.to_owned(), slug.clone()));
            let canvas_id = canvas_meta.map(|c| c.id.clone());
            let entry_file = canvas_meta.and_then(|c| c.entry_file.as_deref());
            let file_states = canvas_id.as_deref().and_then(|id| files_by_canvas.get(id));
            let has_multi_files = file_states.is_some_and(|m| !m.is_empty());

            let mut items: Vec<CanvasBuildFileItem> = Vec::new();
            let mut item_idx_by_path: HashMap<String, usize> = HashMap::new();
            let mut pending_set: HashSet<String> = HashSet::new();

            for task in &group_tasks {
                let task_id = task["id"].as_str().unwrap_or_default().to_owned();
                let task_key = task["plan_key"].as_str().unwrap_or_default().to_owned();
                let task_title = task["spec"]["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&task_key)
                    .to_owned();
                let task_state = task["state"].as_str().unwrap_or("waiting");
                let task_stage = task["stage"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let task_error = task["error"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let current_attempt = task["current_attempt"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                for raw_path in task["spec"]["paths"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    let trimmed = raw_path.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let (path, valid_vpath) =
                        match avaloon_canvas::normalize_canvas_virtual_path(trimmed) {
                            Ok(norm) => (norm, true),
                            Err(_) => {
                                let fallback = trimmed
                                    .replace('\\', "/")
                                    .trim_start_matches("./")
                                    .to_owned();
                                if fallback.is_empty() {
                                    continue;
                                }
                                (fallback, false)
                            }
                        };
                    let file_state = file_states.and_then(|m| m.get(&path));
                    let status = match task_state {
                        "failed" | "resume_failed" => CanvasBuildItemStatus::Error,
                        "artifact_ready" => match file_state {
                            Some(fs) if !fs.is_stub => CanvasBuildItemStatus::Ready,
                            Some(_) => CanvasBuildItemStatus::Waiting,
                            None if !has_multi_files || req_exec_state == "completed" => {
                                CanvasBuildItemStatus::Ready
                            }
                            None => CanvasBuildItemStatus::Waiting,
                        },
                        "running" => match file_state {
                            Some(fs)
                                if !fs.is_stub
                                    && current_attempt.is_some()
                                    && fs.author_attempt.as_deref() == current_attempt =>
                            {
                                CanvasBuildItemStatus::Ready
                            }
                            _ => CanvasBuildItemStatus::Writing,
                        },
                        _ => CanvasBuildItemStatus::Waiting,
                    };

                    if valid_vpath {
                        let is_pending = matches!(
                            status,
                            CanvasBuildItemStatus::Waiting | CanvasBuildItemStatus::Writing
                        ) || (status == CanvasBuildItemStatus::Error
                            && file_state.is_none_or(|fs| fs.is_stub));
                        if is_pending {
                            pending_set.insert(path.clone());
                        }
                    }

                    let candidate = CanvasBuildFileItem {
                        path: path.clone(),
                        task_id: task_id.clone(),
                        task_key: task_key.clone(),
                        task_title: task_title.clone(),
                        status,
                        stage: task_stage.clone(),
                        error: task_error.clone(),
                    };
                    if let Some(&existing_idx) = item_idx_by_path.get(&path) {
                        if canvas_item_priority(candidate.status)
                            >= canvas_item_priority(items[existing_idx].status)
                        {
                            items[existing_idx] = candidate;
                        }
                    } else {
                        let idx = items.len();
                        item_idx_by_path.insert(path, idx);
                        items.push(candidate);
                    }
                }
            }

            if req_exec_state != "failed"
                && let Some(states) = file_states
            {
                for (path, fs) in states {
                    if fs.is_stub
                        && let Ok(norm) = avaloon_canvas::normalize_canvas_virtual_path(path)
                    {
                        pending_set.insert(norm);
                    }
                }
            }

            items.sort_by(|a, b| {
                avaloon_canvas::compare_canvas_file_paths(&a.path, &b.path, entry_file)
            });
            let mut pending_paths: Vec<String> = pending_set.into_iter().collect();
            pending_paths.sort_by(|a, b| {
                avaloon_canvas::compare_canvas_file_paths(a, b, entry_file)
            });

            let (total_modules, done_modules) = if !items.is_empty() {
                let done = items
                    .iter()
                    .filter(|item| item.status == CanvasBuildItemStatus::Ready)
                    .count();
                (items.len(), done)
            } else {
                let done = group_tasks
                    .iter()
                    .filter(|t| t["state"].as_str() == Some("artifact_ready"))
                    .count();
                (group_tasks.len(), done)
            };

            let verifying = req_exec_state == "running"
                && group_tasks
                    .iter()
                    .any(|t| t["stage"].as_str() == Some("画布自检中"));
            let active_label = if verifying {
                Some("画布自检中".to_owned())
            } else {
                let mut running_titles: Vec<&str> = Vec::new();
                let mut all_repairing = true;
                for task in &group_tasks {
                    if task["state"].as_str() != Some("running") {
                        continue;
                    }
                    if task["stage"].as_str() != Some("画布自检返修中") {
                        all_repairing = false;
                    }
                    let title = task["spec"]["title"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or_else(|| task["plan_key"].as_str())
                        .unwrap_or("画布模块");
                    if !running_titles.contains(&title) {
                        running_titles.push(title);
                    }
                }
                if !running_titles.is_empty() {
                    let prefix = if all_repairing {
                        "画布自检返修中"
                    } else {
                        "构建中"
                    };
                    Some(format!(
                        "{prefix}：{}",
                        format_canvas_build_task_names(&running_titles)
                    ))
                } else if req_exec_state == "running" {
                    let waiting = group_tasks.iter().find(|t| {
                        matches!(t["state"].as_str(), Some("waiting" | "sleeping"))
                    });
                    waiting.map(|task| {
                        let title = task["spec"]["title"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .or_else(|| task["plan_key"].as_str())
                            .unwrap_or("画布模块");
                        if task["stage"].as_str() == Some("等待画布自检返修") {
                            format!("等待画布自检返修：{title}")
                        } else {
                            format!("等待构建：{title}")
                        }
                    })
                } else {
                    None
                }
            };

            views.push(CanvasBuildView {
                canvas_slug: slug,
                canvas_id,
                total_modules,
                done_modules,
                active_label,
                pending_paths,
                items,
            });
        }

        req["canvasBuildViews"] = serde_json::to_value(views)?;
    }
    Ok(())
}

pub(super) fn attach_message_views(messages: &mut [Value]) {
    for msg in messages {
        if msg.get("interrupted") == Some(&json!(1)) || msg.get("interrupted") == Some(&json!(true))
        {
            msg["interrupted"] = json!(true);
        } else if let Some(obj) = msg.as_object_mut() {
            obj.remove("interrupted");
        }
        if msg["analysisSteps"].is_null() {
            if let Some(obj) = msg.as_object_mut() {
                obj.remove("analysisSteps");
                obj.remove("analysisGroups");
            }
        } else if let Some(steps_val) = msg.get("analysisSteps")
            && steps_val.is_array()
            && let Ok(mut steps) = serde_json::from_value::<Vec<AnalysisStep>>(steps_val.clone())
        {
            if steps.iter().any(|step| step.running) {
                for step in &mut steps {
                    step.running = false;
                }
                if let Ok(normalized) = serde_json::to_value(&steps) {
                    msg["analysisSteps"] = normalized;
                }
            }
            if let Ok(groups) = serde_json::to_value(group_analysis_steps(&steps)) {
                msg["analysisGroups"] = groups;
            }
        }
        let parsed = parse_attachments(msg.get("attachments").and_then(Value::as_str));
        msg["parsedAttachments"] = Value::Array(parsed);
    }
}

fn is_ignored_kind(kind: Option<&str>) -> bool {
    matches!(
        kind,
        Some("usage" | "acp" | "thread" | "codex_fork" | "turn_status")
    )
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn json_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
        .or_else(|| value.as_f64().map(|v| v as i64))
}

fn parse_task_auto_review(value: Option<&Value>) -> Option<TaskAutoReview> {
    let obj = value?.as_object()?;
    let read_str = |key: &str| {
        obj.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let status = read_str("status");
    let escalated = obj.get("escalated").and_then(Value::as_bool);
    let trigger = read_str("trigger");
    let reason = read_str("reason");
    if status.is_none() && escalated.is_none() && trigger.is_none() && reason.is_none() {
        return None;
    }
    Some(TaskAutoReview {
        status,
        escalated,
        trigger,
        reason,
    })
}

fn parse_task_spec(definition: Option<&str>, plan_key: &str) -> Value {
    let parsed = definition
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        });
    let Some(mut map) = parsed else {
        return json!({
            "key": plan_key,
            "title": "未命名任务",
            "delivery": "",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
        });
    };
    if !map
        .get("key")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        map.insert("key".into(), json!(plan_key));
    }
    if !map
        .get("title")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        map.insert("title".into(), json!("未命名任务"));
    }
    if !map.get("delivery").is_some_and(Value::is_string) {
        map.insert("delivery".into(), json!(""));
    }
    if !map.get("dependsOn").is_some_and(Value::is_array) {
        map.insert("dependsOn".into(), json!([]));
    }
    if !map.get("paths").is_some_and(Value::is_array) {
        map.insert("paths".into(), json!([]));
    }
    if !map.get("reusePaths").is_some_and(Value::is_array) {
        map.insert("reusePaths".into(), json!([]));
    }
    Value::Object(map)
}

fn json_is_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

fn parse_plan_summary(plan: Option<&str>) -> (Vec<Value>, bool) {
    let Some(raw) = plan.filter(|s| !s.is_empty()) else {
        return (Vec::new(), false);
    };
    let Ok(Value::Object(mut parsed)) = serde_json::from_str::<Value>(raw) else {
        return (Vec::new(), false);
    };
    let discussion_plan = json_is_truthy(parsed.get("discussion"));
    let tasks = match parsed.remove("tasks") {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    (tasks, discussion_plan)
}

pub(crate) fn parse_attachments(raw: Option<&str>) -> Vec<Value> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    if raw.is_empty() || raw == "[]" {
        return Vec::new();
    }
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let name = obj.get("name")?.as_str()?;
            let path = obj.get("path")?.as_str()?;
            let mut out = serde_json::Map::with_capacity(4);
            out.insert("name".into(), json!(name));
            out.insert("path".into(), json!(path));
            if let Some(mime) = obj.get("mime").and_then(Value::as_str) {
                out.insert("mime".into(), json!(mime));
            }
            if let Some(bytes) = obj.get("bytes").and_then(Value::as_u64) {
                out.insert("bytes".into(), json!(bytes));
            }
            Some(Value::Object(out))
        })
        .collect()
}
