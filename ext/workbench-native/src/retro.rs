use crate::{
    process, prompts, repo,
    state::{State, field, now, one, rows},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::Arc,
};

mod tokens;

/// 瓶颈对会话耗时或成功率的影响等级（high / medium / low）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum BottleneckImpact {
    High,
    Medium,
    Low,
}

/// 改进建议所属分类，限定为复盘视图约定的四个固定中文类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
enum SuggestionCategory {
    #[serde(rename = "任务拆解与并行")]
    TaskDecompositionAndParallelism,
    #[serde(rename = "提示词与需求表述")]
    PromptAndRequirements,
    #[serde(rename = "命令与环境")]
    CommandsAndEnvironment,
    #[serde(rename = "Skill 沉淀")]
    SkillCapture,
}

/// 单条会话执行瓶颈定位记录。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AiBottleneck {
    /// 简明瓶颈标题。
    title: String,
    /// 瓶颈影响程度（high / medium / low）。
    impact: BottleneckImpact,
    /// 引用会话统计数据中的具体任务名、命令或耗时数值作为证据。
    evidence: String,
    /// 瓶颈成因及对整体耗时的具体影响说明。
    detail: String,
}

/// 单条可落地的复盘反哺改进建议。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AiSuggestion {
    /// 建议分类，限定为复盘视图约定的四个固定中文类别之一。
    category: SuggestionCategory,
    /// 简明改进建议标题。
    title: String,
    /// 可直接执行的具体改进行动方案。
    action: String,
}

/// 单次多代理会话的 AI 结构化复盘诊断报告。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AiRetroReport {
    /// 1-2 句直指核心原因的复盘结论。
    summary: String,
    /// 最关键的 1-4 个耗时、失败或串行瓶颈列表。
    bottlenecks: Vec<AiBottleneck>,
    /// 2-5 条可直接落地的反哺改进建议列表。
    suggestions: Vec<AiSuggestion>,
    /// 可直接发给下一次 AI 会话的精炼改进指令（3-6 行）。
    feedback_prompt: String,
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

fn load_saved_ai(db: &Connection, kind: &str, session_id: &str) -> Result<Value> {
    Ok(rows(
        db,
        "SELECT updated_at AS updatedAt, report AS 'report:json' FROM retrospectives WHERE kind=? AND session_id=?",
        params![kind, session_id],
    )?
    .pop()
    .unwrap_or(Value::Null))
}

fn finalize_retro(db: &Connection, mut d: RetroDraft) -> Result<Value> {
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

    let ai = load_saved_ai(db, d.kind, &d.id)?;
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
        "failedCommands": failed_commands,
        "ai": ai
    });
    payload["metrics"]["tokens"] = d.tokens;
    if let Some(root) = d.root {
        payload["root"] = json!(root);
    }
    Ok(payload)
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
    let conflict_count = usize::from(
        session_error
            .as_deref()
            .is_some_and(|e| e.contains("冲突") || e.contains("合并失败")),
    );

    finalize_retro(
        db,
        RetroDraft {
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
        },
    )
}

fn collect(st: &State, kind: &str, session_id: &str) -> Result<Value> {
    ensure!(kind == "repo", "未知复盘类型 {kind}");
    st.read_snapshot(|db| collect_repo(db, session_id))
}

pub fn request(st: &Arc<State>, route: &str, b: &Value) -> Result<Value> {
    let kind = field(b, "kind")?;
    let session_id = field(b, "id")?;
    ensure!(!session_id.trim().is_empty(), "缺少会话 ID");

    if route == "/retrospective" {
        return collect(st, kind, session_id);
    }
    if route == "/retrospective/analyze" {
        ensure!(kind == "repo", "未知复盘类型 {kind}");
        let job = st.register_job(session_id, "retrospective");
        let cancel = job.cancellation();
        let mut payload = collect(st, kind, session_id)?;
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("ai");
        }
        // Keep the per-event timeline out of the analysis prompt.
        let breakdown = payload["metrics"]["tokens"]["breakdown"].take();
        let prompt = prompts::retrospective_prompt(&payload);
        payload["metrics"]["tokens"]["breakdown"] = breakdown;
        let work_dir = payload["root"]
            .as_str()
            .map(Path::new)
            .filter(|p| p.exists());
        let temp_dir = if work_dir.is_none() {
            Some(tempfile::tempdir()?)
        } else {
            None
        };
        let dir = work_dir.unwrap_or_else(|| temp_dir.as_ref().expect("tempdir created").path());
        let schema = repo::schema::<AiRetroReport>()?;
        let session = crate::SessionRef::Repository(session_id);
        let agents = st.read_snapshot(|db| session.read_agents(db))?;
        let raw = st.agent.call(
            agents.lead,
            process::Invocation {
                dir,
                system_prompt: None,
                prompt: &prompt,
                schema: Some(&schema),
                images: &[],
            },
            &cancel,
            |_| {},
        )?;
        ensure!(!cancel.is_cancelled(), "已停止");
        let parsed: AiRetroReport = serde_json::from_str(&raw).context("AI 复盘报告格式无效")?;
        let report_val = serde_json::to_value(&parsed)?;
        let report_json = serde_json::to_string(&report_val)?;
        let updated_at = now();
        let topic = field(&payload, "root")?.to_owned();
        st.write(&topic, |db| {
            db.execute(
                "INSERT INTO retrospectives(kind,session_id,updated_at,report) VALUES(?,?,?,?)
                 ON CONFLICT(kind,session_id) DO UPDATE SET updated_at=excluded.updated_at, report=excluded.report",
                params![kind, session_id, updated_at, report_json],
            )?;
            Ok(())
        })?;
        drop(job);
        payload["ai"] = json!({ "updatedAt": updated_at, "report": report_val });
        return Ok(payload);
    }
    anyhow::bail!("未知复盘路由 {route}")
}
