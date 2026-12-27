use crate::{
    repo,
    state::{State, field, one, rows},
};
use anyhow::{Result, ensure};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
};

mod tokens;

const WORKSPACE_KINDS: [&str; 3] = ["readonly", "direct", "worktree"];
const ACTIVE_STALL_INCIDENTS: [&str; 3] = [
    "repeated_command_failure_loop",
    "active_worker_stall",
    "excessive_context_rollover",
];

fn normalize_workspace(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim) {
        Some("readonly") => "readonly",
        Some("direct") => "direct",
        _ => "worktree",
    }
}

fn is_sleep_start_event(event: &Value) -> bool {
    match event["kind"].as_str() {
        Some("sleep" | "board_sleep") => true,
        Some("stage") => {
            event
                .get("sleepAfterPostId")
                .is_some_and(|v| !v.is_null())
                || event["text"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("休眠中"))
        }
        _ => false,
    }
}

fn is_wake_event(event: &Value) -> bool {
    match event["kind"].as_str() {
        Some("wake" | "board_wake") => true,
        Some("stage") => event["text"].as_str().is_some_and(|t| {
            t.starts_with("等待公告板唤醒")
                || t.starts_with("等待人工唤醒")
                || t.starts_with("Watchdog L1 唤醒")
        }),
        _ => false,
    }
}

fn event_task_id(row: &Value) -> Option<&str> {
    row["task"].as_str().or_else(|| {
        let ev = &row["event"];
        if is_sleep_start_event(ev) || is_wake_event(ev) {
            ev["taskId"].as_str().or_else(|| ev["task"].as_str())
        } else {
            None
        }
    })
}

fn rate_3dp(part: usize, total: usize) -> Option<f64> {
    (total > 0).then(|| (part as f64 / total as f64 * 1000.0).round() / 1000.0)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TimelineSpan {
    id: String,
    role: &'static str,
    label: String,
    state: String,
    start_ms: i64,
    wait_ms: i64,
    exec_start_ms: i64,
    end_ms: i64,
    duration_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    sleep_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<&'static str>,
    #[serde(flatten)]
    commands: CommandCounts,
    critical: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    phases: Vec<VerificationPhase>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    decisions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<BuildFailure>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceBreakdownItem {
    workspace: &'static str,
    task_count: usize,
    succeeded_tasks: usize,
    failed_tasks: usize,
    success_rate: Option<f64>,
    active_ms: i64,
    active_wall_ms: i64,
    sleep_ms: i64,
    tokens: Value,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct BoardMetrics {
    post_count: usize,
    posts_by_kind: BTreeMap<String, usize>,
    posts_by_author_kind: BTreeMap<String, usize>,
    wake_count: usize,
    rework_wake_count: usize,
    sleep_count: usize,
    total_sleep_ms: i64,
    sleep_wall_ms: i64,
    circuit_breaker_count: usize,
    circuit_breakers_by_reason: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct WatchdogMetrics {
    total_events: usize,
    by_incident: BTreeMap<String, usize>,
    by_level: BTreeMap<String, usize>,
    active_stall_events: usize,
    l3_pause_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RolloverMetrics {
    total_count: usize,
    proactive_count: usize,
    worker_proactive_count: usize,
    coordinator_capsule_count: usize,
    compact_recovery_count: usize,
    hot_extract_count: usize,
    deterministic_count: usize,
    fork_count: usize,
    tokens: Value,
    proactive_tokens: Value,
    compact_recovery_tokens: Value,
    fork_tokens: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct VerificationPhase {
    text: String,
    duration_ms: i64,
    passed: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildFailure {
    phase: Option<String>,
    first_failed_case: Option<String>,
    last_observed_state: Option<String>,
}

fn build_failure(rows: &[&Value]) -> Option<BuildFailure> {
    let mut last_stage = None;
    for row in rows {
        let e = &row["event"];
        let kind = e["kind"].as_str();
        if kind == Some("stage") {
            last_stage = e["text"].as_str();
        }
        let error = e["error"].as_str().unwrap_or("");
        if !(matches!(kind, Some("verification" | "verification_phase")) && e["status"] == "failed"
            || kind == Some("error") && error.contains("候选验证失败"))
        {
            continue;
        }
        let (observed_case, observed_state) = repo::failure_observations(error);
        let first_failed_case = e["firstFailedCase"]
            .as_str()
            .map(str::to_owned)
            .or(observed_case);
        let last_observed_state = e["lastObservedState"]
            .as_str()
            .map(str::to_owned)
            .or(observed_state);
        if first_failed_case.is_none()
            && last_observed_state.is_none()
            && kind == Some("verification_phase")
        {
            continue;
        }
        let phase = e["failedPhase"].as_str().or_else(|| {
            if kind == Some("verification_phase") {
                e["text"].as_str()
            } else {
                last_stage
            }
        });
        return Some(BuildFailure {
            phase: phase.map(str::to_owned),
            first_failed_case,
            last_observed_state,
        });
    }
    None
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandCounts {
    command_count: usize,
    failed_commands: usize,
    declined_commands: usize,
}

impl CommandCounts {
    fn record(&mut self, command: &CommandStat) {
        self.command_count += 1;
        self.failed_commands += usize::from(command.failed());
        self.declined_commands += usize::from(command.outcome.as_deref() == Some("declined"));
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CommandStat {
    owner: String,
    command: String,
    duration_ms: i64,
    outcome: Option<String>,
    exit: Option<i64>,
    raw_exit_code: Option<i64>,
    error: Option<String>,
}

impl CommandStat {
    fn failed(&self) -> bool {
        self.outcome.as_deref() == Some("failed")
    }
}

fn command_outcome(event: &Value) -> Option<&str> {
    if let Some(outcome) = event["outcome"].as_str() {
        return Some(outcome);
    }
    if event["kind"] == "verification_phase" {
        match event["status"].as_str() {
            Some("passed") => return Some("success"),
            Some("failed") => return Some("failed"),
            _ => {}
        }
    }
    event["exit"]
        .as_i64()
        .map(|code| if code == 0 { "success" } else { "failed" })
}

struct RetroDraft {
    kind: &'static str,
    id: String,
    root: Option<String>,
    title: String,
    state: String,
    error: Option<String>,
    wall_ms: i64,
    active_wall_ms: i64,
    active_or_sleep_wall_ms: i64,
    sleep_ms: i64,
    sleep_wall_ms: i64,
    sleep_rel_intervals: Vec<(i64, i64)>,
    lead_ms: i64,
    worker_sum_ms: i64,
    worker_wall_ms: i64,
    worker_run_count: usize,
    wait_ms: i64,
    build_ms: i64,
    task_count: usize,
    succeeded_tasks: usize,
    failed_tasks: usize,
    retry_count: usize,
    conflict_count: usize,
    tokens: Value,
    workspace_breakdown: Vec<WorkspaceBreakdownItem>,
    board_metrics: BoardMetrics,
    watchdog_metrics: WatchdogMetrics,
    rollover_metrics: RolloverMetrics,
    spans: Vec<TimelineSpan>,
    commands: Vec<CommandStat>,
}

struct AttemptWindow {
    first_at: i64,
    end_at: i64,
    active_dur: i64,
    sleep_dur: i64,
    active_segments: Vec<(i64, i64)>,
    sleep_segments: Vec<(i64, i64)>,
    open_sleep_start: Option<i64>,
    trailing_wake_at: Option<i64>,
}

fn analyze_attempt_window(group: &[&Value], origin: i64) -> AttemptWindow {
    let first_at = group
        .first()
        .and_then(|r| r["at"].as_i64())
        .unwrap_or(origin);
    let mut active_segments: Vec<(i64, i64)> = Vec::new();
    let mut sleep_segments: Vec<(i64, i64)> = Vec::new();
    let mut active_start: Option<i64> = None;
    let mut active_end: Option<i64> = None;
    let mut active_cmd_sum = 0_i64;
    let mut sleep_start: Option<i64> = None;
    let mut last_event_at = first_at;
    let mut trailing_wake_at: Option<i64> = None;

    for row in group {
        let at = row["at"].as_i64().unwrap_or(first_at);
        last_event_at = last_event_at.max(at);
        let ev = &row["event"];
        if is_sleep_start_event(ev) {
            if let Some(s) = active_start.take() {
                let e = at.max(active_end.take().unwrap_or(s));
                if e > s {
                    active_segments.push((s, e));
                }
                active_cmd_sum = 0;
            }
            if sleep_start.is_none() {
                sleep_start = Some(at);
            }
            trailing_wake_at = None;
        } else if is_wake_event(ev) {
            if let Some(ss) = sleep_start.take()
                && at > ss
            {
                sleep_segments.push((ss, at));
            }
            if active_start.is_none() {
                active_start = Some(at);
                active_end = Some(at);
                active_cmd_sum = 0;
            }
            trailing_wake_at = Some(at);
        } else {
            if let Some(ss) = sleep_start.take()
                && at > ss
            {
                sleep_segments.push((ss, at));
            }
            if active_start.is_none() {
                active_start = Some(at);
                active_cmd_sum = 0;
            }
            active_end = Some(active_end.map_or(at, |prev| prev.max(at)));
            if ev["kind"] != "verification_phase"
                && let Some(dur) = ev["duration"].as_i64()
            {
                active_cmd_sum += dur.max(0);
            }
            trailing_wake_at = None;
        }
    }

    if let Some(s) = active_start.take() {
        let raw_end = active_end.take().unwrap_or(s);
        let dur = (raw_end - s).max(active_cmd_sum);
        let seg_end = s + dur;
        last_event_at = last_event_at.max(seg_end);
        if seg_end > s {
            active_segments.push((s, seg_end));
        }
    }

    let active_dur = union_span_ms(&active_segments);
    let sleep_dur = union_span_ms(&sleep_segments);
    AttemptWindow {
        first_at,
        end_at: last_event_at,
        active_dur,
        sleep_dur,
        active_segments,
        sleep_segments,
        open_sleep_start: sleep_start,
        trailing_wake_at,
    }
}

fn union_span_ms(intervals: &[(i64, i64)]) -> i64 {
    let mut positive: Vec<(i64, i64)> = intervals
        .iter()
        .copied()
        .filter(|(s, e)| e > s)
        .collect();
    if positive.is_empty() {
        return 0;
    }
    positive.sort_by_key(|(s, _)| *s);
    let mut total = 0_i64;
    let (mut cur_s, mut cur_e) = positive[0];
    for (s, e) in positive.into_iter().skip(1) {
        if s <= cur_e {
            cur_e = cur_e.max(e);
        } else {
            total += cur_e - cur_s;
            cur_s = s;
            cur_e = e;
        }
    }
    total + (cur_e - cur_s)
}

fn close_open_sleep(
    ss: i64,
    next_start: Option<i64>,
    is_sleeping: bool,
    cur_updated_at: i64,
    last_at: i64,
) -> Option<(i64, i64)> {
    let close_at = if let Some(ns) = next_start {
        ns
    } else if is_sleeping {
        last_at.max(cur_updated_at)
    } else if cur_updated_at > ss && cur_updated_at <= last_at {
        cur_updated_at
    } else {
        ss
    };
    (close_at > ss).then_some((ss, close_at))
}

fn span_window(group: &[&Value], origin: i64) -> (i64, i64, i64) {
    let first_at = group
        .first()
        .and_then(|r| r["at"].as_i64())
        .unwrap_or(origin);
    let last_row_at = group
        .last()
        .and_then(|r| r["at"].as_i64())
        .unwrap_or(first_at);
    let cmd_sum: i64 = group
        .iter()
        .filter(|r| r["event"]["kind"] != "verification_phase")
        .filter_map(|r| r["event"]["duration"].as_i64())
        .sum();
    let dur = (last_row_at - first_at).max(cmd_sum);
    (first_at, first_at + dur, dur)
}

fn finalize_retro(mut d: RetroDraft) -> Value {
    d.spans.sort_by_key(|s| (s.start_ms, s.exec_start_ms));
    let mut observed_intervals: Vec<(i64, i64)> = d
        .spans
        .iter()
        .map(|s| (s.start_ms, s.end_ms))
        .collect();
    observed_intervals.extend_from_slice(&d.sleep_rel_intervals);
    let observed = union_span_ms(&observed_intervals);
    let role_wall = |role| {
        let intervals: Vec<(i64, i64)> = d
            .spans
            .iter()
            .filter(|s| s.role == role)
            .map(|s| (s.exec_start_ms, s.end_ms))
            .collect();
        union_span_ms(&intervals)
    };
    let speedup = if d.worker_wall_ms > 0 && d.worker_run_count > 1 {
        ((d.worker_sum_ms as f64 / d.worker_wall_ms as f64) * 100.0).round() / 100.0
    } else {
        1.0
    };
    let mut failed_commands = Vec::new();
    let mut counts = CommandCounts::default();
    for command in &d.commands {
        counts.record(command);
        if command.failed() && failed_commands.len() < 12 {
            failed_commands.push(command);
        }
    }

    let mut slow_commands: Vec<_> = d
        .commands
        .iter()
        .filter(|c| c.duration_ms > 0)
        .collect();
    slow_commands.sort_by_key(|a| Reverse(a.duration_ms));
    slow_commands.truncate(12);

    let sleep_only_wall_ms = (d.active_or_sleep_wall_ms - d.active_wall_ms).max(0);
    let wait_only_wall_ms = (observed - d.active_or_sleep_wall_ms).max(0);

    let mut payload = json!({
        "kind": d.kind,
        "id": d.id,
        "title": d.title,
        "state": d.state,
        "error": d.error,
        "metrics": {
            "wallMs": d.wall_ms,
            "activeWallMs": d.active_wall_ms,
            "leadWallMs": role_wall("lead"),
            "buildWallMs": role_wall("build"),
            "waitOnlyWallMs": wait_only_wall_ms,
            "sleepOnlyWallMs": sleep_only_wall_ms,
            "sleepMs": d.sleep_ms,
            "sleepWallMs": d.sleep_wall_ms,
            "unobservedMs": (d.wall_ms - observed).max(0),
            "leadMs": d.lead_ms,
            "workerSumMs": d.worker_sum_ms,
            "workerWallMs": d.worker_wall_ms,
            "waitMs": d.wait_ms,
            "buildMs": d.build_ms,
            "speedup": speedup,
            "taskCount": d.task_count,
            "succeededTasks": d.succeeded_tasks,
            "failedTasks": d.failed_tasks,
            "retryCount": d.retry_count,
            "commandCount": counts.command_count,
            "failedCommandCount": counts.failed_commands,
            "declinedCommandCount": counts.declined_commands,
            "conflictCount": d.conflict_count
        },
        "sleepMs": d.sleep_ms,
        "workspaceBreakdown": d.workspace_breakdown,
        "boardMetrics": d.board_metrics,
        "watchdogMetrics": d.watchdog_metrics,
        "rolloverMetrics": d.rollover_metrics,
        "spans": d.spans,
        "slowCommands": slow_commands,
        "failedCommands": failed_commands
    });
    payload["metrics"]["tokens"] = d.tokens;
    if let Some(root) = d.root {
        payload["root"] = json!(root);
    }
    payload
}

fn solve_critical_path(
    tid: &str,
    deps: &HashMap<String, Vec<String>>,
    key_to_id: &HashMap<String, String>,
    times: &HashMap<String, (i64, i64, i64)>,
    memo: &mut HashMap<String, (i64, Option<String>)>,
    visiting: &mut HashSet<String>,
) -> i64 {
    if let Some((v, _)) = memo.get(tid) {
        return *v;
    }
    if !visiting.insert(tid.to_owned()) {
        return 0;
    }
    let dur = times.get(tid).map(|t| t.2).unwrap_or(0);
    let mut best_prev = 0_i64;
    let mut best_parent = None;
    if let Some(list) = deps.get(tid) {
        for dep_key in list {
            if let Some(dep_id) = key_to_id.get(dep_key) {
                let cand = solve_critical_path(dep_id, deps, key_to_id, times, memo, visiting);
                if cand > best_prev {
                    best_prev = cand;
                    best_parent = Some(dep_id.clone());
                }
            }
        }
    }
    visiting.remove(tid);
    let total = dur + best_prev;
    memo.insert(tid.to_owned(), (total, best_parent));
    total
}

fn collect_repo(db: &Connection, session_id: &str) -> Result<Value> {
    let session = one(
        db,
        "SELECT id,root,goal,state,error,candidate,branch FROM sessions WHERE id=?",
        [session_id],
    )?;
    let root = field(&session, "root")?.to_owned();
    let goal = field(&session, "goal")?.to_owned();
    let state = field(&session, "state")?.to_owned();
    let candidate = session["candidate"].as_str().map(str::to_owned);
    let session_error = session["error"].as_str().map(str::to_owned);

    let all_tasks = rows(
        db,
        "SELECT id,plan_key,definition AS 'definition:json',ordinal,source,created_at,state,enabled,current_attempt,error FROM tasks WHERE requirement=? ORDER BY ordinal,rowid",
        [session_id],
    )?;
    let timeline = rows(
        db,
        "SELECT e.id,e.task,e.attempt,e.at,e.event AS 'event:json',r.provider,r.session_model AS model
         FROM timeline e LEFT JOIN task_runs r ON r.attempt=e.attempt AND r.task=e.task
         WHERE e.requirement=? ORDER BY e.at,e.id",
        [session_id],
    )?;
    let board_posts = rows(
        db,
        "SELECT id,author_kind,author_task_id,author_key,kind,pinned,created_at
         FROM board_posts WHERE requirement=? ORDER BY id",
        [session_id],
    )?;
    let board_cursors = rows(
        db,
        "SELECT task_id,sleep_after_post_id,wake_count,rework_wake_count,ping_pong_count,updated_at
         FROM board_cursors WHERE requirement=? ORDER BY task_id",
        [session_id],
    )?;

    let enabled_tasks: Vec<&Value> = all_tasks
        .iter()
        .filter(|t| t["enabled"].as_i64().unwrap_or(0) == 1)
        .collect();
    let replaced_count = all_tasks.len().saturating_sub(enabled_tasks.len());

    let mut task_titles: HashMap<String, String> = HashMap::new();
    let mut task_workspaces: HashMap<String, &'static str> = HashMap::new();
    let mut task_deps: HashMap<String, Vec<String>> = HashMap::new();
    let mut key_to_id: HashMap<String, String> = HashMap::new();
    for (idx, t) in all_tasks.iter().enumerate() {
        let tid = t["id"].as_str().unwrap_or_default().to_owned();
        let def = &t["definition"];
        let title = def["title"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("任务 {}", idx + 1));
        task_titles.insert(tid.clone(), title);
        task_workspaces.insert(
            tid.clone(),
            normalize_workspace(def["workspace"].as_str()),
        );
        if t["enabled"].as_i64().unwrap_or(0) == 1 {
            if let Some(pk) = t["plan_key"].as_str() {
                key_to_id.insert(pk.to_owned(), tid.clone());
            }
            let deps = def["dependsOn"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            task_deps.insert(tid, deps);
        }
    }

    let mut cursor_by_task: HashMap<&str, &Value> = HashMap::new();
    for cur in &board_cursors {
        if let Some(tid) = cur["task_id"].as_str() {
            cursor_by_task.insert(tid, cur);
        }
    }

    let mut origin = i64::MAX;
    let mut last_at = 0_i64;
    let mut aux_origin = i64::MAX;
    let mut aux_last_at = 0_i64;
    let mut cmd_map: BTreeMap<(String, String, String), CommandStat> = BTreeMap::new();
    let mut cmd_seq = 0_usize;
    let mut sys_groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    let mut task_rows: HashMap<&str, BTreeMap<String, Vec<&Value>>> = HashMap::new();
    let mut task_unscoped_lifecycle: HashMap<&str, Vec<&Value>> = HashMap::new();
    let mut legacy_attempts: HashMap<&str, i64> = HashMap::new();
    let mut timeline_wake_counts: HashMap<&str, usize> = HashMap::new();
    let mut timeline_rework_wake_counts: HashMap<&str, usize> = HashMap::new();
    let mut unscoped_wake_count = 0_usize;
    let mut unscoped_rework_wake_count = 0_usize;
    let mut watchdog_metrics = WatchdogMetrics::default();
    let mut circuit_breaker_count = 0_usize;
    let mut circuit_breakers_by_reason: BTreeMap<String, usize> = BTreeMap::new();
    let mut worker_proactive_count = 0_usize;
    let mut coordinator_capsule_count = 0_usize;
    let mut compact_recovery_count = 0_usize;
    let mut hot_extract_count = 0_usize;
    let mut deterministic_count = 0_usize;

    for row in &timeline {
        let at = row["at"].as_i64().unwrap_or(0);
        let is_aux = row["task"].is_null()
            && row["attempt"]
                .as_str()
                .is_some_and(|att| tokens::auxiliary_role(att).is_some());
        if at > 0 {
            if is_aux {
                aux_origin = aux_origin.min(at);
                aux_last_at = aux_last_at.max(at);
            } else {
                origin = origin.min(at);
                last_at = last_at.max(at);
            }
        }
        let ev = &row["event"];
        let kind = ev["kind"].as_str();
        let tid = event_task_id(row);

        if kind == Some("watchdog") {
            watchdog_metrics.total_events += 1;
            let incident = ev["incident"]
                .as_str()
                .or_else(|| ev["issue"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown");
            *watchdog_metrics
                .by_incident
                .entry(incident.to_owned())
                .or_default() += 1;
            if ACTIVE_STALL_INCIDENTS.contains(&incident) {
                watchdog_metrics.active_stall_events += 1;
            }
            if let Some(level) = ev["level"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                *watchdog_metrics
                    .by_level
                    .entry(level.to_owned())
                    .or_default() += 1;
                if level == "L3" {
                    watchdog_metrics.l3_pause_count += 1;
                }
            }
        } else if matches!(kind, Some("board_breaker" | "board_circuit_breaker")) {
            circuit_breaker_count += 1;
            let reason = ev["reason"]["reason"]
                .as_str()
                .or_else(|| ev["reason"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown");
            *circuit_breakers_by_reason
                .entry(reason.to_owned())
                .or_default() += 1;
        } else if kind == Some("worker_context_rollover") {
            if ev["trigger"].as_str() == Some("compact_recovery") {
                compact_recovery_count += 1;
            } else {
                worker_proactive_count += 1;
            }
            match ev["source"].as_str() {
                Some("hot_extract") => hot_extract_count += 1,
                Some("deterministic") => deterministic_count += 1,
                _ => {}
            }
        } else if kind == Some("coordinator_context_rollover") {
            if ev["trigger"].as_str() == Some("compact_recovery") {
                compact_recovery_count += 1;
            } else {
                coordinator_capsule_count += 1;
            }
            match ev["source"].as_str() {
                Some("hot_extract") => hot_extract_count += 1,
                Some("deterministic") => deterministic_count += 1,
                _ => {}
            }
        }

        if is_wake_event(ev) {
            let rework = ev["rework"] == true;
            if let Some(tid) = tid {
                *timeline_wake_counts.entry(tid).or_default() += 1;
                if rework {
                    *timeline_rework_wake_counts.entry(tid).or_default() += 1;
                }
            } else {
                unscoped_wake_count += 1;
                if rework {
                    unscoped_rework_wake_count += 1;
                }
            }
        }

        if row["attempt"].is_null()
            && let Some(tid) = tid
            && (is_sleep_start_event(ev) || is_wake_event(ev))
        {
            task_unscoped_lifecycle.entry(tid).or_default().push(row);
            continue;
        }

        let attempt = match (row["task"].as_str(), row["attempt"].as_str()) {
            (_, Some(attempt)) => attempt.to_owned(),
            (Some(tid), None) => {
                if !matches!(
                    kind,
                    Some(
                        "stage" | "command" | "verification_phase" | "summary" | "file_change"
                            | "error"
                    )
                ) {
                    continue;
                }
                let start = legacy_attempts.entry(tid).or_insert(at);
                if ev["kind"] == "stage" && ev["text"] == "准备工作区" {
                    *start = at;
                }
                format!("legacy:{start}")
            }
            (None, None) => String::new(),
        };
        if (ev["kind"] == "command" || ev["kind"] == "verification_phase")
            && let Some(command) = ev["command"].as_str().filter(|c| !c.is_empty())
        {
            let op = ev["op"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    cmd_seq += 1;
                    format!("seq-{cmd_seq}")
                });
            let exit = ev["exit"].as_i64();
            cmd_map.insert(
                (row["task"].as_str().unwrap_or_default().to_owned(), attempt.clone(), op),
                CommandStat {
                    owner: String::new(),
                    command: command.to_owned(),
                    duration_ms: ev["duration"].as_i64().unwrap_or(0),
                    outcome: command_outcome(ev).map(str::to_owned),
                    exit,
                    raw_exit_code: ev["rawExitCode"]
                        .as_i64()
                        .or(exit.filter(|_| ev["outcome"].is_null())),
                    error: ev["error"].as_str().map(str::to_owned),
                },
            );
        }
        if let Some(tid) = row["task"].as_str() {
            task_rows
                .entry(tid)
                .or_default()
                .entry(attempt)
                .or_default()
                .push(row);
        } else if let Some(att) = row["attempt"].as_str()
            && tokens::auxiliary_role(att).is_none()
        {
            sys_groups.entry(attempt).or_default().push(row);
        }
    }
    if origin == i64::MAX {
        origin = if aux_origin == i64::MAX { 0 } else { aux_origin };
    }
    if last_at == 0 && aux_last_at > 0 {
        last_at = aux_last_at;
    }

    let build_attempts: HashSet<String> = sys_groups
        .iter()
        .filter(|(attempt, group)| {
            attempt.starts_with("build:")
                || candidate.as_deref() == Some(attempt.as_str())
                || group.iter().any(|r| r["event"]["kind"] == "stage")
        })
        .map(|(attempt, _)| attempt.clone())
        .collect();

    for ((tid, attempt, _), stat) in &mut cmd_map {
        stat.owner = if tid.is_empty() {
            match tokens::system_attempt_role(Some(attempt), &build_attempts) {
                "build" => "候选合成".to_owned(),
                "review" => "候选审查".to_owned(),
                "predict" => "输入预测".to_owned(),
                "pet" => "共生猫灵".to_owned(),
                "router" => "意图路由".to_owned(),
                _ => "协调员".to_owned(),
            }
        } else {
            task_titles
                .get(tid)
                .cloned()
                .unwrap_or_else(|| "子任务".to_owned())
        };
    }

    let mut cmd_counts: HashMap<_, CommandCounts> = HashMap::new();
    for ((tid, attempt, _), stat) in &cmd_map {
        cmd_counts
            .entry((tid.as_str(), attempt.as_str()))
            .or_default()
            .record(stat);
    }

    let mut spans: Vec<TimelineSpan> = Vec::new();
    let mut active_intervals: Vec<(i64, i64)> = Vec::new();
    let mut lead_ms = 0_i64;
    let mut build_ms = 0_i64;
    let mut analysis_round = 0_usize;
    let mut build_round = 0_usize;

    let mut sys_ordered: Vec<(String, Vec<&Value>, i64, i64, i64)> = sys_groups
        .into_iter()
        .map(|(attempt, group)| {
            let (first_at, end_at, dur) = span_window(&group, origin);
            (attempt, group, first_at, end_at, dur)
        })
        .collect();
    sys_ordered.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

    for (attempt, group, first_at, end_at, dur) in sys_ordered {
        last_at = last_at.max(end_at);
        let reason = group
            .iter()
            .map(|row| &row["event"])
            .find(|e| e["kind"] == "delivery_reason");
        let exec_start = if reason.is_some_and(|e| e["queued"] == true) {
            group
                .iter()
                .find(|row| row["event"]["phase"] == "delivery_start")
                .and_then(|row| row["at"].as_i64())
                .unwrap_or(end_at)
        } else {
            first_at
        };
        let queue_wait = (exec_start - first_at).clamp(0, dur);
        let dur = dur - queue_wait;
        active_intervals.push((exec_start, end_at));
        let is_build = build_attempts.contains(&attempt);
        let (id, role, label, span_state) = if is_build {
            build_round += 1;
            build_ms += dur;
            let failed_build = group.iter().any(|r| {
                r["event"]["kind"] == "error"
                    || r["event"]["kind"] == "delivery_finished"
                        && matches!(
                            r["event"]["state"].as_str(),
                            Some("failed" | "integration_conflict")
                        )
            }) || (reason.is_none()
                && state == "failed"
                && !group.iter().any(|r| {
                    r["event"]["kind"] == "stage" && r["event"]["text"] == "候选合成完成"
                }));
            (
                format!("build-{attempt}"),
                "build",
                if build_round == 1 {
                    "候选合成与验证".to_owned()
                } else {
                    format!("候选合成与验证 #{build_round}")
                },
                if failed_build { "failed" } else { "done" }.to_owned(),
            )
        } else {
            analysis_round += 1;
            lead_ms += dur;
            (
                format!("lead-{attempt}"),
                "lead",
                if analysis_round == 1 {
                    "协调员分析".to_owned()
                } else {
                    format!("协调员分析 #{analysis_round}")
                },
                "done".to_owned(),
            )
        };
        spans.push(TimelineSpan {
            id,
            role,
            label,
            state: span_state,
            start_ms: (first_at - origin).max(0),
            wait_ms: queue_wait,
            exec_start_ms: (exec_start - origin).max(0),
            end_ms: (end_at - origin).max(0),
            duration_ms: dur,
            sleep_ms: None,
            workspace: None,
            commands: cmd_counts
                .get(&("", attempt.as_str()))
                .copied()
                .unwrap_or_default(),
            critical: false,
            reason: if group
                .iter()
                .any(|r| r["event"]["phase"] == "integrate_target")
            {
                Some("目标分支已分叉，整合后交付".into())
            } else {
                reason
                    .and_then(|e| e["text"].as_str())
                    .or_else(|| {
                        group
                            .iter()
                            .filter(|r| r["event"]["kind"] == "stage")
                            .filter_map(|r| r["event"]["text"].as_str())
                            .find(|t| {
                                t.contains("基于最新 HEAD 重建")
                                    || t.contains("正在解决合并冲突")
                                    || *t == "重新验证候选"
                            })
                    })
                    .map(str::to_owned)
            },
            decisions: group
                .iter()
                .filter(|r| r["event"]["kind"] == "verification_decision")
                .filter_map(|r| r["event"]["text"].as_str().map(str::to_owned))
                .collect(),
            failure: if is_build {
                build_failure(&group)
            } else {
                None
            },
            phases: group
                .iter()
                .filter(|r| r["event"]["kind"] == "verification_phase")
                .filter_map(|r| {
                    let e = &r["event"];
                    Some(VerificationPhase {
                        text: e["text"].as_str()?.to_owned(),
                        duration_ms: e["duration"].as_i64()?,
                        passed: match command_outcome(e) {
                            Some("success") => Some(true),
                            Some("failed") => Some(false),
                            _ => None,
                        },
                    })
                })
                .collect(),
        });
    }

    let mut worker_times: HashMap<String, (i64, i64, i64)> = HashMap::new();
    let mut round_earliest_worker_at: HashMap<i64, i64> = HashMap::new();
    let mut task_retries = 0_usize;
    let mut extra_sleep_intervals: Vec<(i64, i64)> = Vec::new();
    let mut extra_sleep_count = 0_usize;
    let mut extra_sleep_by_ws: HashMap<&'static str, i64> = HashMap::new();

    struct ResolvedRun<'a> {
        attempt: &'a str,
        window: AttemptWindow,
        wake_ready_at: Option<i64>,
    }

    let mut worker_runs: HashMap<&str, Vec<ResolvedRun<'_>>> = HashMap::new();
    for t in &all_tasks {
        let tid = t["id"].as_str().unwrap_or_default();
        let t_state = t["state"].as_str().unwrap_or("waiting");
        let ws = task_workspaces.get(tid).copied().unwrap_or("worktree");
        let cur = cursor_by_task.get(tid).copied();
        let cur_is_sleeping = cur.is_some_and(|c| !c["sleep_after_post_id"].is_null());
        let cur_updated_at = cur.and_then(|c| c["updated_at"].as_i64()).unwrap_or(0);
        let unscoped = task_unscoped_lifecycle
            .get(tid)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let is_sleeping = t_state == "sleeping" || cur_is_sleeping;
        let Some(attempts) = task_rows.get(tid) else {
            // Task has no attempt rows in timeline; check unscoped sleep/wake or cursor sleep.
            let mut open: Option<i64> = None;
            let mut had_sleep = false;
            for row in unscoped {
                let at = row["at"].as_i64().unwrap_or(origin);
                if is_sleep_start_event(&row["event"]) {
                    if open.is_none() {
                        open = Some(at);
                    }
                } else if is_wake_event(&row["event"])
                    && let Some(ss) = open.take()
                    && at > ss
                {
                    had_sleep = true;
                    extra_sleep_count += 1;
                    extra_sleep_intervals.push((ss, at));
                    *extra_sleep_by_ws.entry(ws).or_default() += at - ss;
                }
            }
            if let Some(ss) = open {
                if let Some((start, end)) =
                    close_open_sleep(ss, None, is_sleeping, cur_updated_at, last_at)
                {
                    extra_sleep_count += 1;
                    extra_sleep_intervals.push((start, end));
                    *extra_sleep_by_ws.entry(ws).or_default() += end - start;
                }
            } else if !had_sleep && is_sleeping && cur_updated_at > 0 && last_at > cur_updated_at {
                extra_sleep_count += 1;
                extra_sleep_intervals.push((cur_updated_at, last_at));
                *extra_sleep_by_ws.entry(ws).or_default() += last_at - cur_updated_at;
            }
            continue;
        };

        let mut ordered_attempts: Vec<(&str, Vec<&Value>, i64, i64, bool)> = attempts
            .iter()
            .map(|(attempt, rows)| {
                let (first, last, _) = span_window(rows, origin);
                (attempt.as_str(), rows.clone(), first, last, false)
            })
            .collect();
        ordered_attempts.sort_by_key(|(id, _, first, _, _)| (*first, *id));

        // Attach unscoped sleep/wake events that fall strictly inside an attempt's span.
        let mut inter_events: Vec<&Value> = Vec::new();
        for &ev_row in unscoped {
            let at = ev_row["at"].as_i64().unwrap_or(origin);
            if let Some((_, rows, _, _, dirty)) = ordered_attempts
                .iter_mut()
                .find(|(_, _, first, last, _)| at >= *first && at <= *last)
            {
                rows.push(ev_row);
                *dirty = true;
            } else {
                inter_events.push(ev_row);
            }
        }
        for (_, rows, _, _, dirty) in &mut ordered_attempts {
            if *dirty {
                rows.sort_by_key(|r| (r["at"].as_i64().unwrap_or(0), r["id"].as_i64().unwrap_or(0)));
            }
        }

        let mut runs: Vec<ResolvedRun<'_>> = ordered_attempts
            .into_iter()
            .map(|(attempt, rows, _, _, _)| ResolvedRun {
                attempt,
                window: analyze_attempt_window(&rows, origin),
                wake_ready_at: None,
            })
            .collect();

        // Reconcile cross-attempt sleep intervals and trailing ongoing sleeps.
        for i in 0..runs.len() {
            let cur_end = runs[i].window.end_at;
            let next_start = runs.get(i + 1).map(|r| r.window.first_at);
            let mut open_sleep = runs[i].window.open_sleep_start.take();
            let mut last_wake = runs[i].window.trailing_wake_at;
            let initial_sleep_segments = runs[i].window.sleep_segments.len();

            for &ev_row in &inter_events {
                let at = ev_row["at"].as_i64().unwrap_or(origin);
                if at < cur_end {
                    continue;
                }
                if next_start.is_some_and(|ns| at > ns) {
                    continue;
                }
                if is_sleep_start_event(&ev_row["event"]) {
                    if open_sleep.is_none() {
                        open_sleep = Some(at);
                    }
                } else if is_wake_event(&ev_row["event"]) {
                    if let Some(ss) = open_sleep.take()
                        && at > ss
                    {
                        runs[i].window.sleep_segments.push((ss, at));
                        runs[i].window.end_at = runs[i].window.end_at.max(at);
                    }
                    last_wake = Some(at);
                }
            }

            if let Some(ss) = open_sleep.take() {
                if let Some((start, end)) =
                    close_open_sleep(ss, next_start, is_sleeping, cur_updated_at, last_at)
                {
                    runs[i].window.sleep_segments.push((start, end));
                    runs[i].window.end_at = runs[i].window.end_at.max(end);
                }
            } else if i + 1 == runs.len()
                && runs[i].window.sleep_segments.is_empty()
                && is_sleeping
                && cur_updated_at >= runs[i].window.end_at
                && last_at > cur_updated_at
            {
                runs[i].window.sleep_segments.push((cur_updated_at, last_at));
                runs[i].window.end_at = runs[i].window.end_at.max(last_at);
            }

            if runs[i].window.sleep_segments.len() != initial_sleep_segments {
                runs[i].window.sleep_dur = union_span_ms(&runs[i].window.sleep_segments);
            }
            if let Some(wake_at) = last_wake
                && let Some(next_run) = runs.get_mut(i + 1)
                && wake_at <= next_run.window.first_at
            {
                next_run.wake_ready_at = Some(wake_at);
            }
        }

        task_retries += runs.len().saturating_sub(1);
        let first_at = runs[0].window.first_at;
        let end_at = runs
            .iter()
            .map(|r| r.window.end_at)
            .max()
            .unwrap_or(first_at);
        let active_dur = runs.iter().map(|r| r.window.active_dur).sum();
        if let Some(src) = t["source"].as_i64() {
            round_earliest_worker_at
                .entry(src)
                .and_modify(|earliest| *earliest = (*earliest).min(first_at))
                .or_insert(first_at);
        }
        last_at = last_at.max(end_at);
        worker_times.insert(tid.to_owned(), (first_at, end_at, active_dur));
        worker_runs.insert(tid, runs);
    }

    let mut dp: HashMap<String, (i64, Option<String>)> = HashMap::new();
    let mut visiting = HashSet::new();
    let mut best_end_id: Option<String> = None;
    let mut best_end_score = -1_i64;
    for t in &enabled_tasks {
        let tid = t["id"].as_str().unwrap_or_default();
        if !worker_times.contains_key(tid) {
            continue;
        }
        let score = solve_critical_path(
            tid,
            &task_deps,
            &key_to_id,
            &worker_times,
            &mut dp,
            &mut visiting,
        );
        if score > best_end_score {
            best_end_score = score;
            best_end_id = Some(tid.to_owned());
        }
    }
    let mut critical_ids = HashSet::new();
    let mut cursor = best_end_id;
    while let Some(id) = cursor {
        critical_ids.insert(id.clone());
        cursor = dp.get(&id).and_then(|(_, parent)| parent.clone());
    }

    let mut worker_sum_ms = 0_i64;
    let mut wait_ms_total = 0_i64;
    let mut sleep_ms_total: i64 = extra_sleep_intervals.iter().map(|(s, e)| (e - s).max(0)).sum();
    let mut sleep_count = extra_sleep_count;
    let mut worker_intervals = Vec::new();
    let mut all_sleep_intervals = extra_sleep_intervals;
    let mut succeeded_tasks = 0_usize;
    let mut failed_tasks = 0_usize;
    let mut ws_task_counts: HashMap<&'static str, (usize, usize, usize)> = HashMap::new();
    let mut ws_active_ms: HashMap<&'static str, i64> = HashMap::new();
    let mut ws_active_intervals: HashMap<&'static str, Vec<(i64, i64)>> = HashMap::new();
    let mut ws_sleep_ms: HashMap<&'static str, i64> = extra_sleep_by_ws;

    let mut run_count = 0;
    for (idx, t) in all_tasks.iter().enumerate() {
        let tid = t["id"].as_str().unwrap_or_default().to_owned();
        let t_state = t["state"].as_str().unwrap_or("waiting");
        let ws = task_workspaces.get(&tid).copied().unwrap_or("worktree");
        if t["enabled"] == 1 {
            let entry = ws_task_counts.entry(ws).or_default();
            entry.0 += 1;
            if t_state == "artifact_ready" {
                succeeded_tasks += 1;
                entry.1 += 1;
            } else if t_state == "failed" {
                failed_tasks += 1;
                entry.2 += 1;
            }
        }
        let Some(runs) = worker_runs.get(tid.as_str()) else {
            continue;
        };
        run_count += runs.len();
        let first_exec_start = runs[0].window.first_at;
        let created_at = t["created_at"].as_i64().unwrap_or(0);
        let mut ready_at = if created_at > 0 {
            created_at
        } else {
            t["source"]
                .as_i64()
                .and_then(|src| round_earliest_worker_at.get(&src).copied())
                .unwrap_or(first_exec_start)
        };
        if let Some(deps) = task_deps.get(&tid) {
            let mut dep_end = 0_i64;
            for dep_key in deps {
                if let Some(dep_id) = key_to_id.get(dep_key)
                    && let Some(&(_, e, _)) = worker_times.get(dep_id)
                {
                    dep_end = dep_end.max(e);
                }
            }
            if dep_end > 0 {
                ready_at = ready_at.max(dep_end);
            }
        }
        for (i, run) in runs.iter().enumerate() {
            let attempt = run.attempt;
            let exec_start = run.window.first_at;
            let end_at = run.window.end_at;
            let dur = run.window.active_dur;
            let sleep_dur = run.window.sleep_dur;
            let wait_ms = if i == 0 {
                (exec_start - ready_at.max(origin)).max(0)
            } else if let Some(wake_at) = run.wake_ready_at {
                (exec_start - wake_at.max(origin)).max(0)
            } else {
                0
            };
            let start_at = exec_start - wait_ms;
            worker_sum_ms += dur;
            wait_ms_total += wait_ms;
            sleep_ms_total += sleep_dur;
            sleep_count += run.window.sleep_segments.len();
            worker_intervals.extend_from_slice(&run.window.active_segments);
            active_intervals.extend_from_slice(&run.window.active_segments);
            all_sleep_intervals.extend_from_slice(&run.window.sleep_segments);
            *ws_active_ms.entry(ws).or_default() += dur;
            ws_active_intervals
                .entry(ws)
                .or_default()
                .extend_from_slice(&run.window.active_segments);
            *ws_sleep_ms.entry(ws).or_default() += sleep_dur;
            let title = task_titles
                .get(&tid)
                .cloned()
                .unwrap_or_else(|| format!("任务 {}", idx + 1));
            spans.push(TimelineSpan {
                id: if runs.len() == 1 {
                    tid.clone()
                } else {
                    format!("{tid}:{attempt}")
                },
                reason: None,
                phases: Vec::new(),
                decisions: Vec::new(),
                failure: None,
                role: "worker",
                label: if runs.len() == 1 {
                    format!("{}. {}", idx + 1, title)
                } else {
                    format!("{}. {} #{}", idx + 1, title, i + 1)
                },
                state: if i + 1 < runs.len() {
                    "finished"
                } else {
                    match t_state {
                        "artifact_ready" => "done",
                        "failed" => "failed",
                        "stopped" => "stopped",
                        "sleeping" => "sleeping",
                        "superseded" => "superseded",
                        _ => "running",
                    }
                }
                .to_owned(),
                start_ms: (start_at - origin).max(0),
                wait_ms,
                exec_start_ms: (exec_start - origin).max(0),
                end_ms: (end_at - origin).max(0),
                duration_ms: dur,
                sleep_ms: (sleep_dur > 0).then_some(sleep_dur),
                workspace: Some(ws),
                commands: cmd_counts
                    .get(&(tid.as_str(), attempt))
                    .copied()
                    .unwrap_or_default(),
                critical: critical_ids.contains(&tid),
            });
        }
    }

    let worker_wall_ms = union_span_ms(&worker_intervals);
    let active_wall_ms = union_span_ms(&active_intervals);
    let sleep_wall_ms = union_span_ms(&all_sleep_intervals);
    let mut active_and_sleep = active_intervals;
    active_and_sleep.extend_from_slice(&all_sleep_intervals);
    let active_or_sleep_wall_ms = union_span_ms(&active_and_sleep);
    let wall_ms = (last_at - origin).max(0);
    let structured_conflicts = timeline
        .iter()
        .filter(|row| {
            matches!(
                row["event"]["kind"].as_str(),
                Some("integration_conflict" | "conflict_resolved")
            )
        })
        .count();
    let conflict_count = if structured_conflicts > 0 {
        structured_conflicts
    } else {
        usize::from(
            session_error
                .as_deref()
                .is_some_and(|e| e.contains("冲突") || e.contains("合并失败")),
        )
    };

    let mut token_collection = tokens::collect(
        &timeline,
        &task_titles,
        &task_workspaces,
        &build_attempts,
        origin,
    );

    let workspace_breakdown: Vec<WorkspaceBreakdownItem> = WORKSPACE_KINDS
        .iter()
        .map(|&ws| {
            let (task_count, succeeded, failed) = ws_task_counts.get(ws).copied().unwrap_or_default();
            let active_wall = ws_active_intervals
                .remove(ws)
                .map(|intervals| union_span_ms(&intervals))
                .unwrap_or(0);
            WorkspaceBreakdownItem {
                workspace: ws,
                task_count,
                succeeded_tasks: succeeded,
                failed_tasks: failed,
                success_rate: rate_3dp(succeeded, task_count),
                active_ms: ws_active_ms.get(ws).copied().unwrap_or(0),
                active_wall_ms: active_wall,
                sleep_ms: ws_sleep_ms.get(ws).copied().unwrap_or(0),
                tokens: token_collection
                    .by_workspace
                    .remove(ws)
                    .unwrap_or_else(tokens::empty_bucket),
            }
        })
        .collect();

    let mut posts_by_kind: BTreeMap<String, usize> = BTreeMap::new();
    let mut posts_by_author_kind: BTreeMap<String, usize> = BTreeMap::new();
    for post in &board_posts {
        if let Some(kind) = post["kind"].as_str() {
            *posts_by_kind.entry(kind.to_owned()).or_default() += 1;
        }
        if let Some(author_kind) = post["author_kind"].as_str() {
            *posts_by_author_kind.entry(author_kind.to_owned()).or_default() += 1;
        }
    }

    let mut wake_task_ids: HashSet<&str> = cursor_by_task.keys().copied().collect();
    wake_task_ids.extend(timeline_wake_counts.keys().copied());
    wake_task_ids.extend(timeline_rework_wake_counts.keys().copied());
    let mut wake_count = unscoped_wake_count;
    let mut rework_wake_count = unscoped_rework_wake_count;
    for tid in wake_task_ids {
        let cur_wake = cursor_by_task
            .get(tid)
            .and_then(|c| c["wake_count"].as_i64())
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        let cur_rework = cursor_by_task
            .get(tid)
            .and_then(|c| c["rework_wake_count"].as_i64())
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        wake_count += cur_wake.max(timeline_wake_counts.get(tid).copied().unwrap_or(0));
        rework_wake_count += cur_rework.max(timeline_rework_wake_counts.get(tid).copied().unwrap_or(0));
    }

    let board_metrics = BoardMetrics {
        post_count: board_posts.len(),
        posts_by_kind,
        posts_by_author_kind,
        wake_count,
        rework_wake_count,
        sleep_count,
        total_sleep_ms: sleep_ms_total,
        sleep_wall_ms,
        circuit_breaker_count,
        circuit_breakers_by_reason,
    };

    coordinator_capsule_count += token_collection.legacy_coordinator_capsule_count;
    let proactive_count = worker_proactive_count + coordinator_capsule_count;
    hot_extract_count += token_collection.legacy_coordinator_capsule_count;
    let rollover_metrics = RolloverMetrics {
        total_count: proactive_count + compact_recovery_count,
        proactive_count,
        worker_proactive_count,
        coordinator_capsule_count,
        compact_recovery_count,
        hot_extract_count,
        deterministic_count,
        fork_count: token_collection.fork_count,
        tokens: token_collection.rollover_tokens,
        proactive_tokens: token_collection.proactive_tokens,
        compact_recovery_tokens: token_collection.compact_recovery_tokens,
        fork_tokens: token_collection.fork_tokens,
    };

    let sleep_rel_intervals: Vec<(i64, i64)> = all_sleep_intervals
        .iter()
        .map(|&(s, e)| ((s - origin).max(0), (e - origin).max(0)))
        .collect();
    Ok(finalize_retro(RetroDraft {
        kind: "repo",
        id: session_id.to_owned(),
        root: Some(root),
        title: goal,
        state,
        error: session_error,
        wall_ms,
        active_wall_ms,
        active_or_sleep_wall_ms,
        sleep_ms: sleep_ms_total,
        sleep_wall_ms,
        sleep_rel_intervals,
        lead_ms,
        worker_sum_ms,
        worker_wall_ms,
        worker_run_count: run_count,
        wait_ms: wait_ms_total,
        build_ms,
        task_count: enabled_tasks.len(),
        succeeded_tasks,
        failed_tasks,
        retry_count: replaced_count + task_retries,
        conflict_count,
        tokens: token_collection.tokens,
        workspace_breakdown,
        board_metrics,
        watchdog_metrics,
        rollover_metrics,
        spans,
        commands: cmd_map.into_values().collect(),
    }))
}

fn collect(st: &State, kind: &str, session_id: &str) -> Result<Value> {
    ensure!(kind == "repo", "未知复盘类型 {kind}");
    st.read_snapshot(|db| collect_repo(db, session_id))
}

pub fn request(st: &State, route: &str, b: &Value) -> Result<Value> {
    ensure!(route == "/retrospective", "未知复盘路由 {route}");
    let kind = field(b, "kind")?;
    let session_id = field(b, "id")?;
    ensure!(!session_id.trim().is_empty(), "缺少会话 ID");
    collect(st, kind, session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn seed_session(st: &State, session_id: &str, state: &str, error: Option<&str>) -> Result<()> {
        st.write_silent(|db| {
            db.execute("INSERT OR IGNORE INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, error, branch, base)
                 VALUES(?, '/repo', '复盘测试目标', ?, ?, 'main', 'base-sha')",
                params![session_id, state, error],
            )?;
            Ok(())
        })
    }

    fn push_event(
        st: &State,
        session_id: &str,
        task: Option<&str>,
        attempt: Option<&str>,
        at: i64,
        event: &Value,
    ) -> Result<()> {
        let raw = serde_json::to_string(event)?;
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event)
                 VALUES(?, ?, ?, ?, ?)",
                params![session_id, task, attempt, at, raw],
            )?;
            Ok(())
        })
    }

    #[test]
    fn retrospective_returns_objective_metrics_without_ai_field() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_session(&st, "s-full", "merged", None)?;

        st.write_silent(|db| {
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t1', 's-full', 'backend', ?, 0, 'artifact_ready', 1, 1500)",
                [json!({"title": "清理后端复盘", "dependsOn": []}).to_string()],
            )?;
            db.execute(
                "INSERT INTO task_runs(attempt, task, thread, untracked, inputs, provider, session_model)
                 VALUES('a1', 't1', 'th-1', '[]', '[]', 'codex', 'gpt-5')",
                [],
            )?;
            Ok(())
        })?;

        push_event(
            &st,
            "s-full",
            None,
            Some("lead-1"),
            1000,
            &json!({
                "kind": "coordinator_call",
                "input": 1000,
                "cached": 400,
                "output": 200,
                "provider": "codex",
                "model": "gpt-5"
            }),
        )?;
        push_event(
            &st,
            "s-full",
            None,
            Some("lead-1"),
            1500,
            &json!({"kind": "coordinator_analysis"}),
        )?;
        push_event(
            &st,
            "s-full",
            Some("t1"),
            Some("a1"),
            2000,
            &json!({
                "kind": "command",
                "op": "cmd-1",
                "command": "cargo check",
                "duration": 800,
                "outcome": "success",
                "exit": 0
            }),
        )?;
        push_event(
            &st,
            "s-full",
            Some("t1"),
            Some("a1"),
            2900,
            &json!({
                "kind": "command",
                "op": "cmd-2",
                "command": "cargo clippy",
                "duration": 300,
                "outcome": "failed",
                "exit": 1,
                "error": "lint error"
            }),
        )?;
        push_event(
            &st,
            "s-full",
            Some("t1"),
            Some("a1"),
            3200,
            &json!({
                "kind": "usage",
                "input": 2000,
                "cached": 600,
                "output": 300
            }),
        )?;
        push_event(
            &st,
            "s-full",
            None,
            Some("build:1"),
            3200,
            &json!({"kind": "stage", "text": "合成候选"}),
        )?;
        push_event(
            &st,
            "s-full",
            None,
            Some("build:1"),
            3800,
            &json!({
                "kind": "verification_phase",
                "op": "vp-1",
                "text": "Rust 检查",
                "command": "cargo check --tests",
                "duration": 600,
                "status": "passed"
            }),
        )?;

        let payload = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-full"}),
        )?;
        assert!(
            payload.get("ai").is_none(),
            "payload must not contain ai field"
        );
        assert_eq!(payload["kind"], "repo");
        assert_eq!(payload["id"], "s-full");
        assert_eq!(payload["root"], "/repo");
        assert_eq!(payload["title"], "复盘测试目标");
        assert_eq!(payload["state"], "merged");
        assert!(payload["error"].is_null());

        let metrics = &payload["metrics"];
        assert_eq!(metrics["wallMs"], 2800);
        assert_eq!(metrics["activeWallMs"], 2300);
        assert_eq!(metrics["leadWallMs"], 500);
        assert_eq!(metrics["buildWallMs"], 600);
        assert_eq!(metrics["waitOnlyWallMs"], 500);
        assert_eq!(metrics["unobservedMs"], 0);
        assert_eq!(metrics["leadMs"], 500);
        assert_eq!(metrics["workerSumMs"], 1200);
        assert_eq!(metrics["workerWallMs"], 1200);
        assert_eq!(metrics["waitMs"], 500);
        assert_eq!(metrics["buildMs"], 600);
        assert_eq!(metrics["speedup"], 1.0);
        assert_eq!(metrics["taskCount"], 1);
        assert_eq!(metrics["succeededTasks"], 1);
        assert_eq!(metrics["failedTasks"], 0);
        assert_eq!(metrics["retryCount"], 0);
        assert_eq!(metrics["commandCount"], 3);
        assert_eq!(metrics["failedCommandCount"], 1);
        assert_eq!(metrics["declinedCommandCount"], 0);
        assert_eq!(metrics["conflictCount"], 0);
        assert_eq!(metrics["tokens"]["recorded"], true);
        assert_eq!(metrics["tokens"]["input"], 3000);
        assert_eq!(metrics["tokens"]["cached"], 1000);
        assert_eq!(metrics["tokens"]["output"], 500);
        assert!(metrics["tokens"]["breakdown"]["summary"].is_object());

        let spans = payload["spans"].as_array().expect("spans array");
        assert_eq!(spans.len(), 3);
        let slow = payload["slowCommands"]
            .as_array()
            .expect("slowCommands array");
        assert_eq!(slow.len(), 3);
        assert_eq!(slow[0]["command"], "cargo check");
        assert_eq!(slow[1]["command"], "cargo check --tests");
        assert_eq!(slow[2]["command"], "cargo clippy");
        let failed = payload["failedCommands"]
            .as_array()
            .expect("failedCommands array");
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0]["command"], "cargo clippy");
        Ok(())
    }

    #[test]
    fn conflict_count_prefers_structured_events_and_falls_back_to_error_text() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;

        // Auto-resolved conflict with no session error.
        seed_session(&st, "s-resolved", "merged", None)?;
        push_event(
            &st,
            "s-resolved",
            None,
            Some("build:1"),
            1000,
            &json!({"kind": "conflict_resolved", "paths": ["src/a.rs"]}),
        )?;
        let res = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-resolved"}),
        )?;
        assert_eq!(res["metrics"]["conflictCount"], 1);

        // Integration conflict structured event takes precedence over error text (no double count).
        seed_session(
            &st,
            "s-integration",
            "integration_conflict",
            Some("合并冲突"),
        )?;
        push_event(
            &st,
            "s-integration",
            None,
            Some("build:1"),
            1000,
            &json!({"kind": "integration_conflict", "paths": ["src/b.rs"]}),
        )?;
        let res = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-integration"}),
        )?;
        assert_eq!(res["metrics"]["conflictCount"], 1);

        // Multiple structured conflict events accumulate.
        seed_session(&st, "s-multi", "merged", None)?;
        push_event(
            &st,
            "s-multi",
            None,
            Some("build:1"),
            1000,
            &json!({"kind": "integration_conflict", "paths": ["src/a.rs"]}),
        )?;
        push_event(
            &st,
            "s-multi",
            None,
            Some("build:2"),
            2000,
            &json!({"kind": "conflict_resolved", "paths": ["src/a.rs"]}),
        )?;
        let res = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-multi"}),
        )?;
        assert_eq!(res["metrics"]["conflictCount"], 2);

        // Text fallback when structured conflict count is zero.
        seed_session(
            &st,
            "s-fallback-conflict",
            "failed",
            Some("自动合并发生冲突"),
        )?;
        let res = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-fallback-conflict"}),
        )?;
        assert_eq!(res["metrics"]["conflictCount"], 1);

        seed_session(&st, "s-fallback-merge", "failed", Some("候选合并失败"))?;
        let res = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-fallback-merge"}),
        )?;
        assert_eq!(res["metrics"]["conflictCount"], 1);

        // No conflict when neither structured events nor conflict error text exist.
        seed_session(&st, "s-clean", "merged", None)?;
        push_event(
            &st,
            "s-clean",
            None,
            Some("build:1"),
            1000,
            &json!({"kind": "stage", "text": "候选合成完成"}),
        )?;
        let res = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-clean"}),
        )?;
        assert_eq!(res["metrics"]["conflictCount"], 0);

        seed_session(&st, "s-other-err", "failed", Some("候选验证失败"))?;
        let res = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-other-err"}),
        )?;
        assert_eq!(res["metrics"]["conflictCount"], 0);

        Ok(())
    }

    #[test]
    fn retrospective_analyze_route_returns_error() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_session(&st, "s-analyze", "merged", None)?;

        let err = request(
            &st,
            "/retrospective/analyze",
            &json!({"kind": "repo", "id": "s-analyze"}),
        )
        .expect_err("/retrospective/analyze should be rejected");
        assert!(
            err.to_string().contains("未知复盘路由"),
            "unexpected error: {err}"
        );

        let dispatched = crate::bridge::dispatch(
            &st,
            "/retrospective/analyze",
            &json!({"kind": "repo", "id": "s-analyze"}),
            None,
        );
        assert!(
            dispatched.is_err(),
            "bridge dispatch should reject /retrospective/analyze"
        );
        Ok(())
    }

    #[test]
    fn retrospective_normalizes_mixed_codex_and_antigravity_history_and_new_usage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_session(&st, "s-mixed-agy", "merged", None)?;

        st.write_silent(|db| {
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t-legacy', 's-mixed-agy', 'legacy', ?, 0, 'artifact_ready', 1, 1200)",
                [json!({"title": "历史 Antigravity 任务", "dependsOn": []}).to_string()],
            )?;
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t-new', 's-mixed-agy', 'new', ?, 1, 'artifact_ready', 1, 1800)",
                [json!({"title": "新版 Antigravity 任务", "dependsOn": []}).to_string()],
            )?;
            db.execute(
                "INSERT INTO task_runs(attempt, task, thread, untracked, inputs, provider, session_model)
                 VALUES('a-legacy', 't-legacy', 'th-agy-1', '[]', '[]', 'antigravity', 'gemini-3-pro')",
                [],
            )?;
            db.execute(
                "INSERT INTO task_runs(attempt, task, thread, untracked, inputs, provider, session_model)
                 VALUES('a-new', 't-new', 'th-agy-2', '[]', '[]', 'antigravity', 'gemini-3-pro')",
                [],
            )?;
            Ok(())
        })?;

        // Codex coordinator call (inclusive input).
        push_event(
            &st,
            "s-mixed-agy",
            None,
            Some("lead-1"),
            1_000,
            &json!({
                "kind": "coordinator_call",
                "provider": "codex",
                "model": "gpt-5",
                "tokenSource": "thread_delta",
                "input": 2_000,
                "cached": 800,
                "output": 300
            }),
        )?;
        // Legacy Antigravity worker usage (non-inclusive, cached > input).
        push_event(
            &st,
            "s-mixed-agy",
            Some("t-legacy"),
            Some("a-legacy"),
            1_500,
            &json!({
                "kind": "usage",
                "input": 86_082,
                "cached": 775_969,
                "output": 8_633
            }),
        )?;
        // New Antigravity worker usage (inputIncludesCache: true).
        push_event(
            &st,
            "s-mixed-agy",
            Some("t-new"),
            Some("a-new"),
            2_000,
            &json!({
                "kind": "usage",
                "input": 10_000,
                "cached": 7_500,
                "output": 500,
                "inputIncludesCache": true
            }),
        )?;

        let payload = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-mixed-agy"}),
        )?;
        let tokens = &payload["metrics"]["tokens"];
        assert_eq!(tokens["recorded"], true);
        assert_eq!(tokens["input"], 874_051);
        assert_eq!(tokens["cached"], 784_269);
        assert_eq!(tokens["output"], 9_433);

        let summary = &tokens["breakdown"]["summary"];
        assert_eq!(summary["input"], 874_051);
        assert_eq!(summary["cached"], 784_269);
        assert_eq!(summary["output"], 9_433);
        assert_eq!(summary["uncached"], 89_782);
        assert_eq!(summary["total"], 883_484);

        let by_model = tokens["breakdown"]["byModel"].as_array().expect("byModel");
        assert_eq!(by_model.len(), 2);
        assert_eq!(by_model[0]["provider"], "antigravity");
        assert_eq!(by_model[0]["model"], "gemini-3-pro");
        assert_eq!(by_model[0]["input"], 872_051);
        assert_eq!(by_model[0]["cached"], 783_469);
        assert_eq!(by_model[0]["uncached"], 88_582);
        assert_eq!(by_model[1]["provider"], "codex");
        assert_eq!(by_model[1]["model"], "gpt-5");
        assert_eq!(by_model[1]["input"], 2_000);
        assert_eq!(by_model[1]["cached"], 800);
        assert_eq!(by_model[1]["uncached"], 1_200);
        Ok(())
    }

    #[test]
    fn sleep_intervals_are_excluded_from_active_metrics_critical_path_and_speedup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_session(&st, "s-sleep", "completed", None)?;

        st.write_silent(|db| {
            // t1 sleeps across attempts (1000 active + 3000 sleep + 200 wait + 800 active = 1800 active).
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t1', 's-sleep', 'api', ?, 0, 'artifact_ready', 1, 1000)",
                [json!({"title": "接口实现", "dependsOn": [], "workspace": "worktree"}).to_string()],
            )?;
            // t2 runs concurrently with 2500 active and 0 sleep -> must win critical path over t1!
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t2', 's-sleep', 'docs', ?, 1, 'artifact_ready', 1, 1000)",
                [json!({"title": "只读调研", "dependsOn": [], "workspace": "readonly"}).to_string()],
            )?;
            // t3 sleeps inside a single attempt (500 active + 2000 sleep + 500 active = 1000 active).
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t3', 's-sleep', 'direct-fix', ?, 2, 'artifact_ready', 1, 1000)",
                [json!({"title": "原地修订", "dependsOn": [], "workspace": "direct"}).to_string()],
            )?;
            db.execute(
                "INSERT INTO board_cursors(requirement, task_id, wake_count, rework_wake_count, updated_at)
                 VALUES('s-sleep', 't1', 1, 0, 5000)",
                [],
            )?;
            Ok(())
        })?;

        // t1 attempt 1: active [1000, 2000], enters sleep at 2000.
        push_event(&st, "s-sleep", Some("t1"), Some("a1"), 1000, &json!({"kind": "stage", "text": "准备工作区"}))?;
        push_event(
            &st,
            "s-sleep",
            Some("t1"),
            Some("a1"),
            2000,
            &json!({"kind": "stage", "text": "休眠中：等待契约", "sleepAfterPostId": 1, "sleepWaitFor": ["docs"]}),
        )?;
        // Explicit wake event for t1 at 5000 (unscoped attempt), then attempt 2 runs [5200, 6000].
        push_event(&st, "s-sleep", Some("t1"), None, 5000, &json!({"kind": "wake"}))?;
        push_event(&st, "s-sleep", Some("t1"), Some("a2"), 5200, &json!({"kind": "stage", "text": "继续开发"}))?;
        push_event(&st, "s-sleep", Some("t1"), Some("a2"), 6000, &json!({"kind": "summary", "text": "完成"}))?;

        // t2: active [1000, 3500] = 2500ms.
        push_event(&st, "s-sleep", Some("t2"), Some("b1"), 1000, &json!({"kind": "stage", "text": "只读分析中"}))?;
        push_event(&st, "s-sleep", Some("t2"), Some("b1"), 3500, &json!({"kind": "summary", "text": "调研完成"}))?;

        // t3: single attempt with in-attempt sleep [1500, 3500], active [1000, 1500] + [3500, 4000] = 1000ms.
        push_event(&st, "s-sleep", Some("t3"), Some("c1"), 1000, &json!({"kind": "stage", "text": "捕获主工作区快照"}))?;
        push_event(&st, "s-sleep", Some("t3"), Some("c1"), 1500, &json!({"kind": "sleep", "reason": "等待确认"}))?;
        push_event(&st, "s-sleep", Some("t3"), Some("c1"), 3500, &json!({"kind": "wake"}))?;
        push_event(&st, "s-sleep", Some("t3"), Some("c1"), 4000, &json!({"kind": "summary", "text": "已直改"}))?;

        let payload = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-sleep"}),
        )?;

        // Total wall: [1000, 6000] = 5000ms.
        // Active intervals: [1000, 2000], [5200, 6000], [1000, 3500], [1000, 1500], [3500, 4000]
        // -> union = [1000, 4000] (3000) + [5200, 6000] (800) = 3800ms.
        // Sleep intervals: [2000, 5000] (3000) and [1500, 3500] (2000)
        // -> sum = 5000ms, union = [1500, 5000] = 3500ms.
        // Active U Sleep = [1000, 5000] + [5200, 6000] = 4800ms -> sleepOnlyWallMs = 1000ms ([4000, 5000]).
        // Wait: [5000, 5200] = 200ms -> waitOnlyWallMs = 200ms, unobservedMs = 0.
        assert_eq!(payload["sleepMs"], 5000);
        let m = &payload["metrics"];
        assert_eq!(m["wallMs"], 5000);
        assert_eq!(m["activeWallMs"], 3800);
        assert_eq!(m["workerSumMs"], 1800 + 2500 + 1000);
        assert_eq!(m["workerWallMs"], 3800);
        assert_eq!(m["sleepMs"], 5000);
        assert_eq!(m["sleepWallMs"], 3500);
        assert_eq!(m["sleepOnlyWallMs"], 1000);
        assert_eq!(m["waitMs"], 200);
        assert_eq!(m["waitOnlyWallMs"], 200);
        assert_eq!(m["unobservedMs"], 0);
        // speedup = round(5300 / 3800 * 100) / 100 = 1.39
        assert_eq!(m["speedup"], 1.39);

        let spans = payload["spans"].as_array().expect("spans");
        let t1_a1 = spans.iter().find(|s| s["id"] == "t1:a1").expect("t1:a1");
        let t1_a2 = spans.iter().find(|s| s["id"] == "t1:a2").expect("t1:a2");
        let t2 = spans.iter().find(|s| s["id"] == "t2").expect("t2");
        let t3 = spans.iter().find(|s| s["id"] == "t3").expect("t3");

        assert_eq!(t1_a1["durationMs"], 1000);
        assert_eq!(t1_a1["sleepMs"], 3000);
        assert_eq!(t1_a1["workspace"], "worktree");
        assert_eq!(t1_a1["critical"], false);

        assert_eq!(t1_a2["durationMs"], 800);
        assert_eq!(t1_a2["waitMs"], 200);
        assert!(t1_a2.get("sleepMs").is_none());
        assert_eq!(t1_a2["critical"], false);

        // t2 has active 2500 > t1 active 1800, so t2 must be the critical path!
        assert_eq!(t2["durationMs"], 2500);
        assert_eq!(t2["workspace"], "readonly");
        assert!(t2.get("sleepMs").is_none());
        assert_eq!(t2["critical"], true);

        assert_eq!(t3["durationMs"], 1000);
        assert_eq!(t3["sleepMs"], 2000);
        assert_eq!(t3["workspace"], "direct");
        assert_eq!(t3["critical"], false);

        assert_eq!(payload["boardMetrics"]["wakeCount"], 2);
        assert_eq!(payload["boardMetrics"]["sleepCount"], 2);
        assert_eq!(payload["boardMetrics"]["totalSleepMs"], 5000);
        assert_eq!(payload["boardMetrics"]["sleepWallMs"], 3500);
        Ok(())
    }

    #[test]
    fn workspace_breakdown_board_watchdog_and_rollover_metrics_aggregate_new_architecture_data()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_session(&st, "s-arch", "merged", None)?;

        st.write_silent(|db| {
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t-ro', 's-arch', 'ro', ?, 0, 'artifact_ready', 1, 1000)",
                [json!({"title": "只读排查", "dependsOn": [], "workspace": "readonly"}).to_string()],
            )?;
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t-dir-ok', 's-arch', 'dir-ok', ?, 1, 'artifact_ready', 1, 1000)",
                [json!({"title": "直改成功", "dependsOn": [], "workspace": "direct"}).to_string()],
            )?;
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t-dir-fail', 's-arch', 'dir-fail', ?, 2, 'failed', 1, 1000)",
                [json!({"title": "直改失败", "dependsOn": [], "workspace": "direct"}).to_string()],
            )?;
            // Omit workspace -> defaults to "worktree".
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t-wt', 's-arch', 'wt', ?, 3, 'artifact_ready', 1, 1000)",
                [json!({"title": "默认隔离任务", "dependsOn": []}).to_string()],
            )?;

            db.execute(
                "INSERT INTO task_runs(attempt, task, thread, untracked, inputs, provider, session_model)
                 VALUES('a-ro', 't-ro', 'th-ro', '[]', '[]', 'codex', 'gpt-5')",
                [],
            )?;
            db.execute(
                "INSERT INTO task_runs(attempt, task, thread, untracked, inputs, provider, session_model)
                 VALUES('a-dir', 't-dir-ok', 'th-dir-2', '[]', '[]', 'codex', 'gpt-5')",
                [],
            )?;
            db.execute(
                "INSERT INTO task_runs(attempt, task, thread, untracked, inputs, provider, session_model)
                 VALUES('a-wt', 't-wt', 'th-wt-child', '[]', '[]', 'antigravity', 'gemini-pro')",
                [],
            )?;

            // Seed board_posts across kinds and authors.
            db.execute(
                "INSERT INTO board_posts(requirement, rev, author_kind, author_task_id, author_key, kind, body, pinned, created_at)
                 VALUES('s-arch', 1, 'coordinator', NULL, 'coordinator', 'contract', '共享契约', 1, 1050)",
                [],
            )?;
            db.execute(
                "INSERT INTO board_posts(requirement, rev, author_kind, author_task_id, author_key, kind, body, pinned, created_at)
                 VALUES('s-arch', 1, 'worker', 't-ro', 'ro', 'handoff', '调研结论', 0, 1400)",
                [],
            )?;
            db.execute(
                "INSERT INTO board_posts(requirement, rev, author_kind, author_task_id, author_key, kind, body, pinned, created_at)
                 VALUES('s-arch', 1, 'worker', 't-dir-ok', 'dir-ok', 'question', '确认路径', 0, 1500)",
                [],
            )?;
            db.execute(
                "INSERT INTO board_posts(requirement, rev, author_kind, author_task_id, author_key, kind, body, pinned, created_at)
                 VALUES('s-arch', 1, 'system', NULL, 'system', 'blocker', '熔断通知', 0, 2200)",
                [],
            )?;

            // Seed board_cursors with wake & rework counts.
            db.execute(
                "INSERT INTO board_cursors(requirement, task_id, wake_count, rework_wake_count, updated_at)
                 VALUES('s-arch', 't-dir-ok', 2, 1, 2000)",
                [],
            )?;
            db.execute(
                "INSERT INTO board_cursors(requirement, task_id, wake_count, rework_wake_count, updated_at)
                 VALUES('s-arch', 't-wt', 1, 0, 2100)",
                [],
            )?;
            Ok(())
        })?;

        // Coordinator capsule proactive rollover call.
        push_event(
            &st,
            "s-arch",
            None,
            Some("lead-1"),
            1000,
            &json!({
                "kind": "coordinator_call",
                "syncMode": "capsule",
                "purpose": "capsule",
                "provider": "codex",
                "model": "gpt-5",
                "input": 4000,
                "cached": 3000,
                "output": 400
            }),
        )?;

        // Readonly task: 1000..1600, 1000 input / 200 cached / 100 output.
        push_event(&st, "s-arch", Some("t-ro"), Some("a-ro"), 1000, &json!({"kind": "stage", "text": "只读分析中"}))?;
        push_event(&st, "s-arch", Some("t-ro"), Some("a-ro"), 1600, &json!({"kind": "usage", "input": 1000, "cached": 200, "output": 100}))?;

        // Direct task: pre-rollover usage + turn_status, then compact_recovery rollover, then post-rollover usage + turn_status.
        push_event(&st, "s-arch", Some("t-dir-ok"), Some("a-dir"), 1200, &json!({"kind": "stage", "text": "捕获主工作区快照"}))?;
        push_event(&st, "s-arch", Some("t-dir-ok"), Some("a-dir"), 1500, &json!({"kind": "usage", "input": 5000, "cached": 1000, "output": 500}))?;
        push_event(&st, "s-arch", Some("t-dir-ok"), Some("a-dir"), 1510, &json!({"kind": "turn_status", "thread": "th-dir-1", "turnId": "turn-1"}))?;
        push_event(
            &st,
            "s-arch",
            Some("t-dir-ok"),
            Some("a-dir"),
            1700,
            &json!({
                "kind": "worker_context_rollover",
                "trigger": "compact_recovery",
                "source": "deterministic",
                "reason": "context_overflow",
                "workspace": "direct",
                "recoveryCount": 1
            }),
        )?;
        push_event(&st, "s-arch", Some("t-dir-ok"), Some("a-dir"), 2200, &json!({"kind": "usage", "input": 2000, "cached": 500, "output": 300}))?;
        push_event(&st, "s-arch", Some("t-dir-ok"), Some("a-dir"), 2210, &json!({"kind": "turn_status", "thread": "th-dir-2", "turnId": "turn-2"}))?;

        // Worktree task: codex_fork + proactive 75% rollover (hot_extract) + post-rollover usage.
        push_event(
            &st,
            "s-arch",
            Some("t-wt"),
            Some("a-wt"),
            1300,
            &json!({
                "kind": "codex_fork",
                "forkFrom": "a-ro",
                "parentThread": "th-ro",
                "lastTurnId": "turn-ro",
                "thread": "th-wt-child",
                "inheritedUsage": {"input": 9999, "cached": 4000, "output": 800}
            }),
        )?;
        push_event(
            &st,
            "s-arch",
            Some("t-wt"),
            Some("a-wt"),
            1400,
            &json!({
                "kind": "worker_context_rollover",
                "trigger": "proactive",
                "source": "hot_extract",
                "reason": "proactive_threshold",
                "workspace": "worktree",
                "used": 160000,
                "size": 200000,
                "recoveryCount": 0
            }),
        )?;
        push_event(&st, "s-arch", Some("t-wt"), Some("a-wt"), 2500, &json!({"kind": "usage", "input": 3000, "cached": 1200, "output": 600, "inputIncludesCache": true}))?;

        // Circuit breaker event.
        push_event(
            &st,
            "s-arch",
            None,
            None,
            2200,
            &json!({
                "kind": "board_breaker",
                "rev": 1,
                "key": "wake:t-dir-ok",
                "reason": {"reason": "wakeLimit", "taskId": "t-dir-ok", "targetKey": "dir-ok", "wakeCount": 6, "limit": 6}
            }),
        )?;

        // Watchdog events: existing `issue` + all 3 new Contract #136 `incident` strings.
        push_event(
            &st,
            "s-arch",
            None,
            None,
            2300,
            &json!({"kind": "watchdog", "level": "L1", "issue": "sleep_timeout"}),
        )?;
        push_event(
            &st,
            "s-arch",
            None,
            None,
            2350,
            &json!({"kind": "watchdog", "level": "L1", "incident": "repeated_command_failure_loop"}),
        )?;
        push_event(
            &st,
            "s-arch",
            None,
            None,
            2400,
            &json!({"kind": "watchdog", "level": "L2", "incident": "active_worker_stall"}),
        )?;
        push_event(
            &st,
            "s-arch",
            None,
            None,
            2450,
            &json!({"kind": "watchdog", "level": "L3", "incident": "excessive_context_rollover"}),
        )?;

        let payload = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-arch"}),
        )?;

        // Total session tokens: 4000(lead) + 1000(ro) + 5000(dir pre) + 2000(dir compact) + 3000(wt) = 15000 input
        // Proves codex_fork inheritedUsage (9999) is NOT double-counted and post-rollover usage (2000) is NOT dropped!
        assert_eq!(payload["metrics"]["tokens"]["input"], 15000);
        assert_eq!(payload["metrics"]["tokens"]["output"], 1900);

        // Workspace breakdown checks.
        let ws = payload["workspaceBreakdown"]
            .as_array()
            .expect("workspaceBreakdown array");
        assert_eq!(ws.len(), 3);
        let ro = &ws[0];
        let direct = &ws[1];
        let wt = &ws[2];
        assert_eq!(ro["workspace"], "readonly");
        assert_eq!(ro["taskCount"], 1);
        assert_eq!(ro["succeededTasks"], 1);
        assert_eq!(ro["failedTasks"], 0);
        assert_eq!(ro["successRate"], 1.0);
        assert_eq!(ro["activeMs"], 600);
        assert_eq!(ro["tokens"]["input"], 1000);
        assert_eq!(ro["tokens"]["output"], 100);
        assert_eq!(ro["tokens"]["byModel"].as_array().unwrap().len(), 1);

        assert_eq!(direct["workspace"], "direct");
        assert_eq!(direct["taskCount"], 2);
        assert_eq!(direct["succeededTasks"], 1);
        assert_eq!(direct["failedTasks"], 1);
        assert_eq!(direct["successRate"], 0.5);
        assert_eq!(direct["activeMs"], 1010);
        assert_eq!(direct["tokens"]["input"], 7000);
        assert_eq!(direct["tokens"]["output"], 800);

        assert_eq!(wt["workspace"], "worktree");
        assert_eq!(wt["taskCount"], 1);
        assert_eq!(wt["succeededTasks"], 1);
        assert_eq!(wt["successRate"], 1.0);
        assert_eq!(wt["tokens"]["input"], 3000);
        assert_eq!(wt["tokens"]["output"], 600);
        assert_eq!(wt["tokens"]["byModel"][0]["provider"], "antigravity");
        assert_eq!(wt["tokens"]["byModel"][0]["model"], "gemini-pro");

        // Board metrics checks.
        let bm = &payload["boardMetrics"];
        assert_eq!(bm["postCount"], 4);
        assert_eq!(bm["postsByKind"]["contract"], 1);
        assert_eq!(bm["postsByKind"]["handoff"], 1);
        assert_eq!(bm["postsByKind"]["question"], 1);
        assert_eq!(bm["postsByKind"]["blocker"], 1);
        assert_eq!(bm["postsByAuthorKind"]["worker"], 2);
        assert_eq!(bm["wakeCount"], 3);
        assert_eq!(bm["reworkWakeCount"], 1);
        assert_eq!(bm["circuitBreakerCount"], 1);
        assert_eq!(bm["circuitBreakersByReason"]["wakeLimit"], 1);

        // Watchdog metrics checks.
        let wm = &payload["watchdogMetrics"];
        assert_eq!(wm["totalEvents"], 4);
        assert_eq!(wm["activeStallEvents"], 3);
        assert_eq!(wm["l3PauseCount"], 1);
        assert_eq!(wm["byIncident"]["sleep_timeout"], 1);
        assert_eq!(wm["byIncident"]["repeated_command_failure_loop"], 1);
        assert_eq!(wm["byIncident"]["active_worker_stall"], 1);
        assert_eq!(wm["byIncident"]["excessive_context_rollover"], 1);
        assert_eq!(wm["byLevel"]["L1"], 2);
        assert_eq!(wm["byLevel"]["L2"], 1);
        assert_eq!(wm["byLevel"]["L3"], 1);

        // Rollover metrics checks.
        let rm = &payload["rolloverMetrics"];
        assert_eq!(rm["totalCount"], 3);
        assert_eq!(rm["proactiveCount"], 2);
        assert_eq!(rm["workerProactiveCount"], 1);
        assert_eq!(rm["coordinatorCapsuleCount"], 1);
        assert_eq!(rm["compactRecoveryCount"], 1);
        assert_eq!(rm["hotExtractCount"], 2);
        assert_eq!(rm["deterministicCount"], 1);
        assert_eq!(rm["forkCount"], 1);
        // Proactive rollover tokens: 4000(lead capsule) + 3000(wt proactive) = 7000 input, 1000 output.
        assert_eq!(rm["proactiveTokens"]["input"], 7000);
        assert_eq!(rm["proactiveTokens"]["output"], 1000);
        // Compact recovery tokens: 2000 input, 300 output (pre-rollover 5000 excluded!).
        assert_eq!(rm["compactRecoveryTokens"]["input"], 2000);
        assert_eq!(rm["compactRecoveryTokens"]["output"], 300);
        // Combined rollover tokens: 9000 input, 1300 output.
        assert_eq!(rm["tokens"]["input"], 9000);
        assert_eq!(rm["tokens"]["output"], 1300);
        Ok(())
    }

    #[test]
    fn ongoing_sleeping_task_closes_at_session_end_and_marks_sleeping_state() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_session(&st, "s-still-sleep", "paused", Some("Watchdog L3 暂停"))?;

        st.write_silent(|db| {
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, created_at)
                 VALUES('t1', 's-still-sleep', 'api', ?, 0, 'sleeping', 1, 1000)",
                [json!({"title": "休眠任务", "dependsOn": [], "workspace": "worktree"}).to_string()],
            )?;
            db.execute(
                "INSERT INTO board_cursors(requirement, task_id, sleep_after_post_id, sleep_reason, updated_at)
                 VALUES('s-still-sleep', 't1', 5, '等待上游', 2000)",
                [],
            )?;
            Ok(())
        })?;

        push_event(&st, "s-still-sleep", Some("t1"), Some("a1"), 1000, &json!({"kind": "stage", "text": "准备工作区"}))?;
        push_event(
            &st,
            "s-still-sleep",
            Some("t1"),
            Some("a1"),
            2000,
            &json!({"kind": "stage", "text": "休眠中：等待上游", "sleepAfterPostId": 5}),
        )?;
        push_event(
            &st,
            "s-still-sleep",
            None,
            None,
            7000,
            &json!({"kind": "watchdog", "level": "L3", "issue": "sleep_timeout"}),
        )?;

        let payload = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-still-sleep"}),
        )?;
        assert_eq!(payload["sleepMs"], 5000);
        assert_eq!(payload["metrics"]["wallMs"], 6000);
        assert_eq!(payload["metrics"]["activeWallMs"], 1000);
        assert_eq!(payload["metrics"]["sleepOnlyWallMs"], 5000);
        assert_eq!(payload["metrics"]["unobservedMs"], 0);
        let span = &payload["spans"][0];
        assert_eq!(span["state"], "sleeping");
        assert_eq!(span["durationMs"], 1000);
        assert_eq!(span["sleepMs"], 5000);
        assert_eq!(payload["boardMetrics"]["sleepCount"], 1);
        assert_eq!(payload["watchdogMetrics"]["l3PauseCount"], 1);
        Ok(())
    }

    #[test]
    fn review_and_predict_attempts_do_not_inflate_lead_spans_and_expose_paired_cache_stats()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        seed_session(&st, "s-aux", "artifact_ready", None)?;

        // Coordinator round 1 (cold start missing cached).
        push_event(
            &st,
            "s-aux",
            None,
            Some("lead-1"),
            1_000,
            &json!({
                "kind": "coordinator_call",
                "provider": "antigravity",
                "model": "gemini-3-pro",
                "tokenSource": "response",
                "input": 2_000,
                "cached": null,
                "output": 200
            }),
        )?;
        push_event(
            &st,
            "s-aux",
            None,
            Some("lead-1"),
            1_500,
            &json!({"kind": "coordinator_analysis"}),
        )?;

        // Build round.
        push_event(
            &st,
            "s-aux",
            None,
            Some("build:1"),
            1_600,
            &json!({"kind": "stage", "text": "合成候选"}),
        )?;
        push_event(
            &st,
            "s-aux",
            None,
            Some("build:1"),
            2_000,
            &json!({"kind": "stage", "text": "候选合成完成"}),
        )?;

        // Candidate review attempt after build.
        push_event(
            &st,
            "s-aux",
            None,
            Some("review:ver-1"),
            2_200,
            &json!({"kind": "context_usage", "provider": "codex", "model": "gpt-5", "used": 30_000, "size": 128_000}),
        )?;
        push_event(
            &st,
            "s-aux",
            None,
            Some("review:ver-1"),
            3_500,
            &json!({
                "kind": "usage",
                "provider": "codex",
                "model": "gpt-5",
                "tokenSource": "thread_delta",
                "input": 6_000,
                "cached": 4_500,
                "output": 400
            }),
        )?;
        push_event(
            &st,
            "s-aux",
            None,
            Some("review:ver-1"),
            3_510,
            &json!({
                "kind": "turn_status",
                "provider": "codex",
                "model": "gpt-5",
                "thread": "th-rev",
                "turnId": "turn-rev",
                "status": "completed"
            }),
        )?;

        // Composer predict attempt triggered much later while viewing session.
        push_event(
            &st,
            "s-aux",
            None,
            Some("predict:req-7"),
            60_000,
            &json!({
                "kind": "usage",
                "provider": "antigravity",
                "model": "gemini-3-flash",
                "tokenSource": "response",
                "input": 2_000,
                "cached": 1_500,
                "output": 50,
                "inputIncludesCache": true
            }),
        )?;

        let payload = request(
            &st,
            "/retrospective",
            &json!({"kind": "repo", "id": "s-aux"}),
        )?;

        // Execution timeline spans and lead/wall durations must exclude review:* and predict:*.
        let metrics = &payload["metrics"];
        assert_eq!(metrics["leadMs"], 500);
        assert_eq!(metrics["leadWallMs"], 500);
        assert_eq!(metrics["buildMs"], 400);
        assert_eq!(metrics["wallMs"], 1_000);

        let spans = payload["spans"].as_array().expect("spans");
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0]["role"], "lead");
        assert_eq!(spans[0]["label"], "协调员分析");
        assert_eq!(spans[1]["role"], "build");

        // Token metrics must include lead + review + predict and compute paired subset hit rate.
        let summary = &metrics["tokens"]["breakdown"]["summary"];
        assert_eq!(summary["records"], 3);
        assert_eq!(summary["input"], 10_000);
        assert_eq!(summary["output"], 650);
        assert_eq!(summary["total"], 10_650);
        assert!(summary["cached"].is_null());
        assert!(summary["uncached"].is_null());
        assert!(summary["cacheHitRate"].is_null());
        assert_eq!(summary["knownCached"], 6_000);
        assert_eq!(summary["cachedRecords"], 2);
        assert_eq!(summary["pairedCacheHitRate"], 0.75);

        let by_role = metrics["tokens"]["breakdown"]["byRole"]
            .as_array()
            .expect("byRole");
        assert_eq!(by_role.len(), 3);
        assert_eq!(by_role[0]["role"], "lead");
        assert_eq!(by_role[1]["role"], "predict");
        assert_eq!(by_role[2]["role"], "review");
        Ok(())
    }
}
