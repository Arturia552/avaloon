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
    spans: Vec<TimelineSpan>,
    commands: Vec<CommandStat>,
}

fn union_span_ms(mut intervals: Vec<(i64, i64)>) -> i64 {
    intervals.retain(|(s, e)| e > s);
    if intervals.is_empty() {
        return 0;
    }
    intervals.sort_by_key(|(s, _)| *s);
    let mut total = 0_i64;
    let (mut cur_s, mut cur_e) = intervals[0];
    for (s, e) in intervals.into_iter().skip(1) {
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
    let observed = union_span_ms(d.spans.iter().map(|s| (s.start_ms, s.end_ms)).collect());
    let role_wall = |role| {
        union_span_ms(
            d.spans
                .iter()
                .filter(|s| s.role == role)
                .map(|s| (s.exec_start_ms, s.end_ms))
                .collect(),
        )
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
            "waitOnlyWallMs": (observed - d.active_wall_ms).max(0),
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

    let enabled_tasks: Vec<&Value> = all_tasks
        .iter()
        .filter(|t| t["enabled"].as_i64().unwrap_or(0) == 1)
        .collect();
    let replaced_count = all_tasks.len().saturating_sub(enabled_tasks.len());

    let mut task_titles: HashMap<String, String> = HashMap::new();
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

    let mut origin = i64::MAX;
    let mut last_at = 0_i64;
    let mut cmd_map: BTreeMap<(String, String, String), CommandStat> = BTreeMap::new();
    let mut cmd_seq = 0_usize;
    let mut sys_groups: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    let mut task_rows: HashMap<&str, BTreeMap<String, Vec<&Value>>> = HashMap::new();
    let mut legacy_attempts: HashMap<&str, i64> = HashMap::new();

    for row in &timeline {
        let at = row["at"].as_i64().unwrap_or(0);
        if at > 0 {
            origin = origin.min(at);
            last_at = last_at.max(at);
        }
        let ev = &row["event"];
        let tid = row["task"].as_str();
        let attempt = match (tid, row["attempt"].as_str()) {
            (_, Some(attempt)) => attempt.to_owned(),
            (Some(tid), None) => {
                if !matches!(
                    ev["kind"].as_str(),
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
                (tid.unwrap_or_default().to_owned(), attempt.clone(), op),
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
        if let Some(tid) = tid {
            task_rows
                .entry(tid)
                .or_default()
                .entry(attempt)
                .or_default()
                .push(row);
        } else if row["attempt"].is_string() {
            sys_groups.entry(attempt).or_default().push(row);
        }
    }
    if origin == i64::MAX {
        origin = 0;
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
            if build_attempts.contains(attempt) {
                "候选合成".to_owned()
            } else {
                "协调员".to_owned()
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

    let mut worker_runs = HashMap::new();
    for t in &all_tasks {
        let tid = t["id"].as_str().unwrap_or_default();
        let Some(attempts) = task_rows.get(tid) else {
            continue;
        };
        let mut runs: Vec<_> = attempts
            .iter()
            .map(|(attempt, rows)| (attempt.as_str(), span_window(rows, origin)))
            .collect();
        runs.sort_by_key(|(id, (start, _, _))| (*start, *id));
        task_retries += runs.len().saturating_sub(1);
        let first_at = runs[0].1.0;
        let end_at = runs
            .iter()
            .map(|(_, (_, end, _))| *end)
            .max()
            .unwrap_or(first_at);
        let dur = runs.iter().map(|(_, (_, _, duration))| *duration).sum();
        if let Some(src) = t["source"].as_i64() {
            round_earliest_worker_at
                .entry(src)
                .and_modify(|earliest| *earliest = (*earliest).min(first_at))
                .or_insert(first_at);
        }
        last_at = last_at.max(end_at);
        worker_times.insert(tid.to_owned(), (first_at, end_at, dur));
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
    let mut worker_intervals = Vec::new();
    let mut succeeded_tasks = 0_usize;
    let mut failed_tasks = 0_usize;

    let mut run_count = 0;
    for (idx, t) in all_tasks.iter().enumerate() {
        let tid = t["id"].as_str().unwrap_or_default().to_owned();
        let t_state = t["state"].as_str().unwrap_or("waiting");
        if t["enabled"] == 1 && t_state == "artifact_ready" {
            succeeded_tasks += 1;
        } else if t["enabled"] == 1 && t_state == "failed" {
            failed_tasks += 1;
        }
        let Some(runs) = worker_runs.get(tid.as_str()) else {
            continue;
        };
        run_count += runs.len();
        let exec_start = runs[0].1.0;
        let created_at = t["created_at"].as_i64().unwrap_or(0);
        let mut ready_at = if created_at > 0 {
            created_at
        } else {
            t["source"]
                .as_i64()
                .and_then(|src| round_earliest_worker_at.get(&src).copied())
                .unwrap_or(exec_start)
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
        for (i, (attempt, (exec_start, end_at, dur))) in runs.iter().copied().enumerate() {
            let wait_ms = if i == 0 {
                (exec_start - ready_at.max(origin)).max(0)
            } else {
                0
            };
            let start_at = exec_start - wait_ms;
            worker_sum_ms += dur;
            wait_ms_total += wait_ms;
            worker_intervals.push((exec_start, end_at));
            active_intervals.push((exec_start, end_at));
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
                commands: cmd_counts
                    .get(&(tid.as_str(), attempt))
                    .copied()
                    .unwrap_or_default(),
                critical: critical_ids.contains(&tid),
            });
        }
    }

    let worker_wall_ms = union_span_ms(worker_intervals);
    let active_wall_ms = union_span_ms(active_intervals);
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

    Ok(finalize_retro(RetroDraft {
        kind: "repo",
        id: session_id.to_owned(),
        root: Some(root),
        title: goal,
        state,
        error: session_error,
        wall_ms,
        active_wall_ms,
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
        tokens: tokens::collect(&timeline, &task_titles, &build_attempts, origin),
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
}
