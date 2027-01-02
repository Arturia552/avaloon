//! Cross-task hot fork resolution and previous attempt session lookup.

use super::super::*;
use super::lifecycle;

#[derive(Clone, Debug)]
pub(super) struct CrossTaskFork {
    pub(super) from: String,
    pub(super) source_kind: &'static str,
    pub(super) source_label: String,
    pub(super) source_workspace: Option<TaskWorkspace>,
    pub(super) source_task_id: Option<String>,
    pub(super) source_attempt: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct CrossTaskForkFallback {
    pub(super) from: String,
    pub(super) source_kind: &'static str,
    pub(super) reason: &'static str,
    pub(super) worker_provider: String,
    pub(super) source_provider: Option<String>,
    pub(super) source_task_id: Option<String>,
    pub(super) source_attempt: Option<String>,
    pub(super) detail: String,
}

pub(super) enum CrossTaskForkResolution {
    Fork { run: Value, origin: CrossTaskFork },
    Fallback(CrossTaskForkFallback),
}

pub(super) enum TaskSessionPlan {
    New,
    Resume(Value),
    Fork {
        run: Value,
        source_artifact: Option<String>,
        cross_task: Option<CrossTaskFork>,
    },
}

pub(super) fn log_cross_task_fork_fallback(
    db: &Connection,
    s: &str,
    tid: &str,
    attempt: &str,
    fallback: &CrossTaskForkFallback,
) -> Result<()> {
    let mut event = json!({
        "kind": "cross_task_fork_fallback",
        "forkFrom": fallback.from,
        "sourceKind": fallback.source_kind,
        "reason": fallback.reason,
        "workerProvider": fallback.worker_provider,
        "detail": fallback.detail,
    });
    if let Some(ref provider) = fallback.source_provider {
        event["sourceProvider"] = json!(provider);
    }
    if let Some(ref source_task_id) = fallback.source_task_id {
        event["sourceTaskId"] = json!(source_task_id);
    }
    if let Some(ref source_attempt) = fallback.source_attempt {
        event["sourceAttempt"] = json!(source_attempt);
    }
    log(db, s, Some(tid), Some(attempt), &event)
}

pub(super) fn format_parent_context_too_large_detail(
    source_label: &str,
    window: crate::prompts::context::ContextWindow,
    added_request_tokens: Option<u64>,
) -> String {
    if let Some(request_tokens) = added_request_tokens
        && window.size > 0
    {
        return format!(
            "{source_label}上下文已用 {}/{} tokens（叠加当前请求约 {} tokens 后达到 75% 重建阈值），已降级为新开会话",
            window.used, window.size, request_tokens
        );
    }
    if window.size > 0 {
        let ratio_percent = (u128::from(window.used) * 100) / u128::from(window.size);
        format!(
            "{source_label}上下文已用 {}/{} tokens（约 {}%，触发跨任务热派生上限 {} tokens / {}%），已降级为新开会话",
            window.used,
            window.size,
            ratio_percent,
            crate::prompts::context::CROSS_TASK_FORK_MAX_TOKENS,
            crate::prompts::context::CROSS_TASK_FORK_MAX_RATIO_PERCENT,
        )
    } else {
        format!(
            "{source_label}上下文已用 {} tokens（窗口上限未知，触发跨任务热派生上限 {} tokens），已降级为新开会话",
            window.used,
            crate::prompts::context::CROSS_TASK_FORK_MAX_TOKENS,
        )
    }
}

pub(super) fn resolve_cross_task_fork(
    db: &Connection,
    s: &str,
    fork_target: &str,
    worker: &crate::AgentConfig,
    cli: process::Cli,
) -> Result<CrossTaskForkResolution> {
    let make_fallback = |source_kind: &'static str,
                         reason: &'static str,
                         source_provider: Option<String>,
                         source_task_id: Option<String>,
                         source_attempt: Option<String>,
                         detail: String| {
        Ok(CrossTaskForkResolution::Fallback(CrossTaskForkFallback {
            from: fork_target.to_owned(),
            source_kind,
            reason,
            worker_provider: worker.provider.clone(),
            source_provider,
            source_task_id,
            source_attempt,
            detail,
        }))
    };

    if fork_target == board::COORDINATOR_KEY {
        let Some(saved) = coordinator::storage::load(db, s)? else {
            return make_fallback(
                "coordinator",
                "coordinator_thread_missing",
                None,
                None,
                None,
                "当前会话缺少协调员热线程，已降级为新开会话".to_owned(),
            );
        };
        if !saved.valid || saved.thread.trim().is_empty() {
            return make_fallback(
                "coordinator",
                "coordinator_thread_invalid",
                Some(saved.provider),
                None,
                None,
                "当前会话协调员线程已失效或标识为空，已降级为新开会话".to_owned(),
            );
        }
        if saved.protocol_version != coordinator::PROTOCOL_VERSION {
            return make_fallback(
                "coordinator",
                "coordinator_thread_protocol_mismatch",
                Some(saved.provider),
                None,
                None,
                "当前会话最新线程为原生对话线程而非协调员协议线程，已降级为新开会话".to_owned(),
            );
        }
        if saved.provider != worker.provider {
            let detail = format!(
                "协调员引擎（{}）与当前子代理引擎（{}）不一致，已降级为新开会话",
                saved.provider, worker.provider
            );
            return make_fallback(
                "coordinator",
                "provider_mismatch",
                Some(saved.provider),
                None,
                None,
                detail,
            );
        }
        let last_turn: Option<String> = db
            .query_row(
                "SELECT coalesce(
                     (SELECT CASE ?2
                               WHEN 'antigravity' THEN e.event->>'$.messageId'
                               ELSE e.event->>'$.turnId'
                             END
                      FROM timeline e
                      WHERE e.requirement = ?1 AND e.task IS NULL
                        AND e.event->>'$.kind' = 'turn_status'
                        AND e.event->>'$.thread' = ?3
                        AND e.event->>'$.status' = 'completed'
                      ORDER BY e.id DESC LIMIT 1),
                     CASE WHEN ?2 = 'codex' THEN (
                         SELECT e.event->>'$.turnId'
                         FROM timeline e
                         WHERE e.requirement = ?1 AND e.task IS NULL
                           AND e.event->>'$.kind' = 'coordinator_call'
                           AND e.event->>'$.thread' = ?3
                           AND e.event->>'$.turnId' IS NOT NULL
                         ORDER BY e.id DESC LIMIT 1
                     ) END
                 )",
                params![s, saved.provider, saved.thread],
                |r| r.get(0),
            )
            .optional()?
            .flatten()
            .filter(|id: &String| !id.trim().is_empty());
        if cli == process::Cli::Antigravity && last_turn.is_none() {
            return make_fallback(
                "coordinator",
                "missing_fork_turn",
                Some(saved.provider),
                None,
                None,
                "协调员 Antigravity 会话缺少可派生 messageId，已降级为新开会话".to_owned(),
            );
        }
        let usage = coordinator::storage::load_usage(db, s, &saved.provider, &saved.thread)?
            .unwrap_or_default();
        let codex_usage_str: Option<String> = if cli == process::Cli::Codex {
            load_coordinator_codex_baseline(db, s, &saved.thread)?
                .map(|counters| counters.to_json().to_string())
        } else {
            None
        };
        let session_model = usage["sessionModel"]
            .as_str()
            .filter(|v| !v.is_empty() && *v != "default")
            .or_else(|| {
                saved
                    .model
                    .as_deref()
                    .filter(|v| !v.is_empty() && *v != "default")
            });
        let run = json!({
            "thread": saved.thread,
            "provider": saved.provider,
            "session_model": session_model,
            "model_override": i64::from(usage["modelOverride"] == true),
            "effort_override": i64::from(usage["effortOverride"] == true),
            "last_turn": last_turn,
            "last_context_usage": usage,
            "usage": codex_usage_str,
            "already_resumed": 0,
            "task": Value::Null,
            "attempt": Value::Null,
        });
        let window = super::rollover::run_context_window_for(&run, worker.model.as_deref());
        if window.exceeds_cross_task_fork_limit() {
            return make_fallback(
                "coordinator",
                "parent_context_too_large",
                Some(saved.provider),
                None,
                None,
                format_parent_context_too_large_detail("协调员会话", window, None),
            );
        }
        return Ok(CrossTaskForkResolution::Fork {
            run,
            origin: CrossTaskFork {
                from: fork_target.to_owned(),
                source_kind: "coordinator",
                source_label: "协调员会话".to_owned(),
                source_workspace: None,
                source_task_id: None,
                source_attempt: None,
            },
        });
    }

    let upstream = rows(
        db,
        "SELECT id, plan_key, state, current_attempt,
                coalesce(definition->>'$.workspace', 'worktree') AS workspace,
                coalesce(definition->>'$.title', '') AS title
         FROM tasks
         WHERE requirement = ?1 AND plan_key = ?2
         ORDER BY enabled DESC, rowid DESC
         LIMIT 1",
        params![s, fork_target],
    )?
    .pop();
    let Some(upstream) = upstream else {
        return make_fallback(
            "task",
            "upstream_task_not_found",
            None,
            None,
            None,
            format!("未找到跨任务 forkFrom 指向的上游任务 {fork_target}，已降级为新开会话"),
        );
    };
    let upstream_id = field(&upstream, "id")?.to_owned();
    let upstream_state = upstream["state"].as_str().unwrap_or("");
    let upstream_attempt = upstream["current_attempt"]
        .as_str()
        .filter(|att| !att.trim().is_empty())
        .map(str::to_owned);
    if upstream_state != "artifact_ready" {
        return make_fallback(
            "task",
            "upstream_task_not_ready",
            None,
            Some(upstream_id),
            upstream_attempt,
            format!(
                "上游任务 {fork_target} 当前状态为 {upstream_state}（未完成），已降级为新开会话"
            ),
        );
    }
    let Some(upstream_attempt) = upstream_attempt else {
        return make_fallback(
            "task",
            "upstream_missing_attempt",
            None,
            Some(upstream_id),
            None,
            format!("上游任务 {fork_target} 缺少已完成 attempt 记录，已降级为新开会话"),
        );
    };
    let Some(run) = load_previous_run(db, s, &upstream_attempt)? else {
        return make_fallback(
            "task",
            "upstream_missing_run",
            None,
            Some(upstream_id),
            Some(upstream_attempt),
            format!("上游任务 {fork_target} 缺少可派生 task_runs 凭据，已降级为新开会话"),
        );
    };
    let source_provider = run["provider"].as_str().unwrap_or("").to_owned();
    if source_provider != worker.provider {
        let detail = format!(
            "上游任务 {fork_target} 引擎（{source_provider}）与当前子代理引擎（{}）不一致，已降级为新开会话",
            worker.provider
        );
        return make_fallback(
            "task",
            "provider_mismatch",
            (!source_provider.is_empty()).then_some(source_provider),
            Some(upstream_id),
            Some(upstream_attempt),
            detail,
        );
    }
    if run["thread"].as_str().is_none_or(|t| t.trim().is_empty()) {
        return make_fallback(
            "task",
            "missing_thread",
            Some(source_provider),
            Some(upstream_id),
            Some(upstream_attempt),
            format!("上游任务 {fork_target} 缺少有效线程 ID，已降级为新开会话"),
        );
    }
    if cli == process::Cli::Codex && run["already_resumed"] == 1 && run["last_turn"].is_null() {
        return make_fallback(
            "task",
            "missing_fork_turn",
            Some(source_provider),
            Some(upstream_id),
            Some(upstream_attempt),
            format!("上游任务 {fork_target} 的 Codex 会话已续跑且缺少 turnId，已降级为新开会话"),
        );
    }
    if cli == process::Cli::Antigravity
        && run["last_turn"]
            .as_str()
            .is_none_or(|id| id.trim().is_empty())
    {
        return make_fallback(
            "task",
            "missing_fork_turn",
            Some(source_provider),
            Some(upstream_id),
            Some(upstream_attempt),
            format!("上游任务 {fork_target} 缺少 Antigravity 回复 messageId，已降级为新开会话"),
        );
    }
    let title = upstream["title"].as_str().unwrap_or("").trim();
    let source_label = if !title.is_empty() && title != fork_target {
        format!("上游任务 {fork_target}（{title}）")
    } else {
        format!("上游任务 {fork_target}")
    };
    let window = super::rollover::run_context_window_for(&run, worker.model.as_deref());
    if window.exceeds_cross_task_fork_limit() {
        return make_fallback(
            "task",
            "parent_context_too_large",
            Some(source_provider),
            Some(upstream_id),
            Some(upstream_attempt),
            format_parent_context_too_large_detail(&source_label, window, None),
        );
    }
    let source_workspace = match upstream["workspace"].as_str() {
        Some("readonly") => TaskWorkspace::Readonly,
        Some("direct") => TaskWorkspace::Direct,
        Some("canvas") => TaskWorkspace::Canvas,
        _ => TaskWorkspace::Worktree,
    };
    Ok(CrossTaskForkResolution::Fork {
        run,
        origin: CrossTaskFork {
            from: fork_target.to_owned(),
            source_kind: "task",
            source_label,
            source_workspace: Some(source_workspace),
            source_task_id: Some(upstream_id),
            source_attempt: Some(upstream_attempt),
        },
    })
}

pub(super) fn resolve_attempt_artifact(
    db: &Connection,
    requirement: &str,
    attempt: &str,
) -> Result<Option<String>> {
    db.query_row(
        "SELECT artifact FROM worktrees WHERE requirement=?2 AND id=?1 AND task IS NOT NULL AND artifact IS NOT NULL
         UNION ALL
         SELECT artifact FROM tasks WHERE requirement=?2 AND current_attempt=?1 AND artifact IS NOT NULL
         UNION ALL
         SELECT c.expected_head FROM task_runs c JOIN tasks t ON t.id=c.task WHERE c.attempt=?1 AND t.requirement=?2 AND c.expected_head IS NOT NULL
         LIMIT 1",
        params![attempt, requirement],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(Into::into)
}

pub(super) fn resolve_attempt_task(
    db: &Connection,
    requirement: &str,
    attempt: &str,
) -> Result<Option<String>> {
    db.query_row(
        "SELECT c.task FROM task_runs c JOIN tasks t ON t.id=c.task WHERE c.attempt=?1 AND t.requirement=?2
         UNION ALL
         SELECT task FROM worktrees WHERE requirement=?2 AND id=?1 AND task IS NOT NULL
         UNION ALL
         SELECT id FROM tasks WHERE requirement=?2 AND current_attempt=?1
         UNION ALL
         SELECT task FROM timeline WHERE requirement=?2 AND attempt=?1 AND task IS NOT NULL
         LIMIT 1",
        params![attempt, requirement],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .map_err(Into::into)
}

fn load_coordinator_codex_baseline(
    db: &Connection,
    requirement: &str,
    thread: &str,
) -> Result<Option<process::CodexUsageCounters>> {
    if thread.trim().is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare_cached(
        "SELECT e.event->>'$.threadTotal'
         FROM timeline e
         WHERE e.requirement = ?1 AND e.task IS NULL
           AND e.event->>'$.thread' = ?2
           AND json_type(e.event, '$.threadTotal') = 'object'
           AND (
               (e.event->>'$.kind' = 'coordinator_call' AND e.event->>'$.provider' = 'codex')
               OR (e.event->>'$.kind' = 'context_usage'
                   AND coalesce(e.event->>'$.provider', 'codex') = 'codex')
           )
         ORDER BY e.id DESC",
    )?;
    let mut rows = stmt.query(params![requirement, thread])?;
    lifecycle::collect_codex_baseline_rows(&mut rows)
}

pub(super) fn load_previous_run(
    db: &Connection,
    requirement: &str,
    attempt: &str,
) -> Result<Option<Value>> {
    let mut run = rows(
        db,
        "SELECT c.*,w.dir,w.base,w.task worktree_task,w.artifact,
                coalesce(w.artifact,c.expected_head) checkpoint,
                coalesce(
                    w.artifact,
                    CASE WHEN t.current_attempt=c.attempt THEN t.artifact END,
                    c.expected_head
                ) source_artifact,
                EXISTS(
                    SELECT 1 FROM task_runs c2
                    WHERE c2.provider=c.provider AND c2.thread=c.thread AND c2.rowid>c.rowid
                ) already_resumed,
                (SELECT CASE c.provider WHEN 'antigravity' THEN e.event->>'$.messageId'
                                        ELSE e.event->>'$.turnId' END FROM timeline e
                 WHERE e.requirement=t.requirement AND e.task=c.task AND e.attempt=c.attempt
                   AND e.event->>'$.kind'='turn_status' AND e.event->>'$.thread'=c.thread
                   AND (e.event->>'$.status'='completed'
                        OR (c.provider='codex' AND e.event->>'$.status' IN ('failed','interrupted')))
                   AND e.id > coalesce((
                       SELECT max(r.id) FROM timeline r
                       WHERE r.requirement=t.requirement AND r.task=c.task AND r.attempt=c.attempt
                         AND r.event->>'$.kind' IN ('worker_context_rollover','cross_task_fork_fallback')
                   ), 0)
                 ORDER BY e.id DESC LIMIT 1) last_turn,
                t.enabled,t.current_attempt,t.dir task_dir,
                coalesce(t.definition->>'$.workspace','worktree') prev_workspace
         FROM task_runs c
         JOIN tasks t ON t.id=c.task
         LEFT JOIN worktrees w ON w.id=c.attempt AND w.requirement=t.requirement AND w.task IS NOT NULL
         WHERE c.attempt=? AND t.requirement=?",
        params![attempt, requirement],
    )?
    .pop();
    if let Some(run) = &mut run {
        let mut stmt = db.prepare_cached(
            "SELECT event FROM timeline
             WHERE requirement=?1 AND task=?2 AND attempt=?3
               AND event->>'$.kind' IN ('context_usage','usage','turn_status')
               AND coalesce(event->>'$.purpose','') NOT IN ('merge','merge_resolve','merge_review','commit_correction')
               AND (event->>'$.thread' IS NULL OR event->>'$.thread'=?4)
               AND (event->>'$.provider' IS NULL OR event->>'$.provider'=?5)
               AND id > coalesce((
                   SELECT max(id) FROM timeline
                   WHERE requirement=?1 AND task=?2 AND attempt=?3
                     AND event->>'$.kind' IN ('worker_context_rollover','cross_task_fork_fallback')
               ), 0)
             ORDER BY id",
        )?;
        let events = stmt.query_map(
            params![
                requirement,
                run["task"],
                attempt,
                run["thread"],
                run["provider"]
            ],
            |row| row.get::<_, Value>(0),
        )?;
        let mut samples = Vec::new();
        let mut turn = None;
        for event in events {
            let event = event?;
            if event["kind"] == "context_usage" {
                samples.push(event);
            } else if let Some(id) = event["turnId"].as_str() {
                turn = Some(id.to_owned());
            }
        }
        let mut selected = Value::Null;
        for sample in samples {
            if turn
                .as_deref()
                .zip(sample["turnId"].as_str())
                .is_some_and(|(a, b)| a != b)
                || run["session_model"]
                    .as_str()
                    .zip(sample["model"].as_str())
                    .is_some_and(|(a, b)| a != b)
            {
                continue;
            }
            if crate::prompts::context::prefer_window(&sample, &selected) {
                selected = sample;
            }
        }
        run["last_context_usage"] = selected;
    }
    if let Some(ref mut run) = run
        && run["provider"] == "codex"
    {
        let parsed = process::CodexUsageCounters::from_json_value(&run["usage"]);
        let baseline = if parsed.is_some_and(process::CodexUsageCounters::has_all) {
            parsed
        } else {
            lifecycle::load_codex_attempt_baseline(db, attempt)?
        };
        run["usage"] = match baseline {
            Some(counters) => json!(counters.to_json().to_string()),
            None => Value::Null,
        };
    }
    Ok(run)
}

pub(super) fn resolve_previous_run(
    db: &Connection,
    s: &str,
    tid: &str,
    task: &Value,
    reuse_paths: &[String],
    reuse_attempt: Option<&str>,
) -> Result<Option<(String, Value)>> {
    if task["fresh_session"] != 0 {
        return Ok(None);
    }
    if let Some(current) = task["current_attempt"].as_str() {
        if let Some(run) = load_previous_run(db, s, current)? {
            Ok(Some((current.to_owned(), run)))
        } else if let Some(fork_from) = db
            .query_row(
                "SELECT json_extract(event,'$.forkFrom') FROM timeline
                 WHERE requirement=? AND task=? AND attempt=?
                   AND json_extract(event,'$.kind') IN ('acp','codex_fork')
                   AND coalesce(json_extract(event,'$.crossTask'), 0) = 0
                   AND json_extract(event,'$.forkFrom') IS NOT NULL
                 ORDER BY id DESC LIMIT 1",
                params![s, tid, current],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
        {
            Ok(load_previous_run(db, s, &fork_from)?.map(|run| (fork_from, run)))
        } else {
            Ok(None)
        }
    } else if reuse_paths.is_empty()
        && let Some(reuse) = reuse_attempt
    {
        Ok(load_previous_run(db, s, reuse)?.map(|run| (reuse.to_owned(), run)))
    } else {
        Ok(None)
    }
}
