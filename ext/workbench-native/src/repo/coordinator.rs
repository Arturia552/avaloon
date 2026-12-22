mod protocol;
mod provider;
mod session;
pub(crate) mod storage;
pub(crate) mod usage;

use super::{
    AnalysisKind, CandidateAction, Decision, DiscussionStatus, Intent, ReviewRepair,
    ScheduleDependencyConflicts, analysis_session, awaiting_merge_command, board,
    build_coordinator_context, candidate, coordinator_skill_references, delivery,
    insert_analysis_reply, install_with_posts, log, log_agent_event, next_pending_analysis,
    pending_plan, prepare_attachments, publish_decision_board_posts, repair_dependencies,
    reply_excerpt, route_escalation_task_message, route_task_message, schedule, session_read_only,
    task_analysis_paused, validate_decision_board_posts_in_db, validate_merge_request,
    validate_schedule,
};
use crate::{
    AgentConfig, State, files,
    process::{AgentSession, Cancellation, CodexPolicy, Invocation},
    prompts::{
        CoordinatorPrompt, HISTORY_MESSAGE_MAX_CHARS, HISTORY_MESSAGES_TOTAL_CHARS,
        LATEST_LEAD_MESSAGE_MAX_CHARS,
        context::{ContextSnapshot, ContextWindow},
        coordinator_model_context, truncate_chars_counted, truncate_history_messages,
    },
    state::{id, now, one, rows},
};
use anyhow::{Context, Result, ensure};
use protocol::DecisionProtocol;
pub(crate) use protocol::PROTOCOL_VERSION;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use session::Session;
pub(crate) use session::cleanup;
use std::{path::Path, sync::Arc, time::Instant};

const NATIVE_HISTORY_LIMIT: usize = 32;
const NATIVE_COMPLETED_TASKS_LIMIT: usize = 8;
const NATIVE_TASK_SUMMARY_MAX_CHARS: usize = 400;
const NATIVE_TASK_SUMMARIES_TOTAL_CHARS: usize = 1_600;
const NATIVE_COMPACT_TASK_SUMMARY_MAX_CHARS: usize = 200;
const NATIVE_COMPACT_TASK_SUMMARIES_TOTAL_CHARS: usize = 600;
const NATIVE_COMPACT_MESSAGE_MAX_CHARS: usize = HISTORY_MESSAGE_MAX_CHARS / 2;
const NATIVE_COMPACT_HISTORY_TOTAL_CHARS: usize = HISTORY_MESSAGES_TOTAL_CHARS / 4;
const NATIVE_COMPACT_LATEST_LEAD_MAX_CHARS: usize = NATIVE_COMPACT_HISTORY_TOTAL_CHARS * 3 / 4;
const NATIVE_TITLE_MAX_CHARS: usize = 80;

/// Minimum cooldown interval between board escalations within the same session revision.
pub(crate) const BOARD_ESCALATION_COOLDOWN_MS: i64 = 15_000;
/// Maximum number of board escalations accepted within a single session revision.
pub(crate) const BOARD_ESCALATION_MAX_PER_REV: usize = 3;
const BOARD_ESCALATION_TRIGGER_MAX_CHARS: usize = 256;

enum EscalationEnqueue {
    Queued,
    Start {
        token: String,
        source: i64,
        event_id: i64,
    },
}

fn enqueue_board_escalation_with(
    st: &Arc<State>,
    root: &str,
    session_id: &str,
    trigger: &str,
    post_id: Option<i64>,
    cooldown_ms: i64,
    max_per_rev: usize,
) -> Result<bool> {
    let trigger = trigger.trim();
    ensure!(
        !trigger.is_empty() && trigger.chars().count() <= BOARD_ESCALATION_TRIGGER_MAX_CHARS,
        "无效的公告板升级触发原因"
    );
    if let Some(pid) = post_id {
        ensure!(pid > 0, "无效的公告板帖子 ID");
    }
    let runtime = crate::process::runtime()?;
    let gate = st.gate("session", session_id);
    let _guard = gate.lock().expect("session lock poisoned");
    let action = st.write(root, |db| {
        let r = super::session(db, session_id)?;
        ensure!(r["root"] == root, "会话不属于此仓库");
        if let Some(pid) = post_id {
            ensure!(
                db.prepare_cached(
                    "SELECT 1 FROM board_posts WHERE id = ?1 AND requirement = ?2"
                )?
                .exists(params![pid, session_id])?,
                "升级触发的公告板帖子不存在或不属于当前会话"
            );
        }
        if session_read_only(&r)
            || r["plan"].is_string()
            || task_analysis_paused(&r)
            || matches!(
                r["state"].as_str(),
                Some(
                    "delivering"
                        | "delivery_interrupted"
                        | "merged"
                        | "applied"
                        | "deleting"
                        | "handing_off"
                        | "handed_off"
                )
            )
        {
            return Ok(None);
        }
        let rev = r["rev"].as_i64().context("缺少会话版本")?;
        if let Some(pid) = post_id {
            let duplicate: bool = db.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM timeline
                     WHERE requirement = ?1 AND task IS NULL
                       AND json_extract(event, '$.kind') = 'board_escalation'
                       AND json_extract(event, '$.rev') = ?2
                       AND json_extract(event, '$.postId') = ?3
                       AND json_extract(event, '$.status') IN ('queued', 'running', 'completed')
                 )",
                params![session_id, rev, pid],
                |row| row.get(0),
            )?;
            if duplicate {
                return Ok(None);
            }
        }
        let (count, last_at): (i64, Option<i64>) = db.query_row(
            "SELECT count(*), max(at) FROM timeline
             WHERE requirement = ?1 AND task IS NULL
               AND json_extract(event, '$.kind') = 'board_escalation'
               AND json_extract(event, '$.rev') = ?2
               AND json_extract(event, '$.status') IN ('queued', 'running', 'completed', 'failed')",
            params![session_id, rev],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if count >= max_per_rev as i64 {
            return Ok(None);
        }
        let current_at = now();
        if let Some(prev_at) = last_at
            && cooldown_ms > 0
            && current_at.saturating_sub(prev_at) < cooldown_ms
        {
            return Ok(None);
        }
        if r["analyzing"] == 1 {
            let already_queued: bool = db.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM timeline
                     WHERE requirement = ?1 AND task IS NULL
                       AND json_extract(event, '$.kind') = 'board_escalation'
                       AND json_extract(event, '$.rev') = ?2
                       AND json_extract(event, '$.status') = 'queued'
                 )",
                params![session_id, rev],
                |row| row.get(0),
            )?;
            if already_queued {
                return Ok(None);
            }
            log(
                db,
                session_id,
                None,
                None,
                &json!({
                    "kind": "board_escalation",
                    "rev": rev,
                    "trigger": trigger,
                    "postId": post_id,
                    "status": "queued",
                }),
            )?;
            return Ok(Some(EscalationEnqueue::Queued));
        }
        let token = id();
        let source: i64 = db.query_row(
            "SELECT coalesce(max(id), 0) FROM messages WHERE requirement = ?",
            [session_id],
            |row| row.get(0),
        )?;
        let updated = db.execute(
            "UPDATE sessions SET analyzing=1,analysis=?1,analysis_started_at=?2,error=NULL
             WHERE id=?3 AND analyzing=0",
            params![token, current_at, session_id],
        )?;
        if updated == 0 {
            return Ok(None);
        }
        log(
            db,
            session_id,
            None,
            Some(&token),
            &json!({
                "kind": "board_escalation",
                "rev": rev,
                "trigger": trigger,
                "postId": post_id,
                "status": "running",
                "token": token,
            }),
        )?;
        let event_id = db.last_insert_rowid();
        Ok(Some(EscalationEnqueue::Start {
            token,
            source,
            event_id,
        }))
    })?;
    match action {
        None => Ok(false),
        Some(EscalationEnqueue::Queued) => Ok(true),
        Some(EscalationEnqueue::Start {
            token,
            source,
            event_id,
        }) => {
            analyze(
                st,
                &runtime,
                session_id.to_owned(),
                root.to_owned(),
                token,
                source,
                AnalysisKind::BoardEscalation {
                    trigger: trigger.to_owned(),
                    post_id,
                    event_id,
                },
            );
            Ok(true)
        }
    }
}

/// Enqueues or immediately starts a controlled read-only [`AnalysisKind::BoardEscalation`] turn
/// for `@coordinator` mentions or Watchdog L2 escalations, enforcing per-revision cooldown and cap.
///
/// Returns `Ok(true)` when the escalation was started or queued, and `Ok(false)` when suppressed
/// by cooldown, per-revision cap, duplicate post, or session ineligibility.
///
/// # Errors
/// Returns an error if `trigger` or `post_id` is invalid, the session/post does not exist, or DB fails.
pub(crate) fn enqueue_board_escalation(
    st: &Arc<State>,
    root: &str,
    session: &str,
    trigger: &str,
    post_id: Option<i64>,
) -> Result<bool> {
    enqueue_board_escalation_with(
        st,
        root,
        session,
        trigger,
        post_id,
        BOARD_ESCALATION_COOLDOWN_MS,
        BOARD_ESCALATION_MAX_PER_REV,
    )
}

struct Analysis {
    st: Arc<State>,
    session: String,
    root: String,
    token: String,
    source: i64,
    kind: Arc<AnalysisKind>,
    cancel: Cancellation,
    provider_session: Session,
    repair_conflicts: Option<String>,
}

struct PreparedCoordinator {
    context: Value,
    session_task_skills: Vec<String>,
    grill_active: bool,
    protocol: DecisionProtocol,
    snapshot: ContextSnapshot,
    sync_mode: &'static str,
    system_prompt: Option<String>,
    prompt: String,
    prompt_bytes: Value,
}

enum PreparedMode {
    Coordinator(Box<PreparedCoordinator>),
    NativeDirect {
        prompt: String,
        sync_mode: &'static str,
    },
}

struct Prepared {
    _attachments: tempfile::TempDir,
    images: Vec<String>,
    lead: AgentConfig,
    mode: PreparedMode,
}

fn is_image_attachment(attachment: &Value) -> bool {
    attachment["mime"]
        .as_str()
        .is_some_and(|mime| mime.starts_with("image/"))
        || attachment["path"]
            .as_str()
            .is_some_and(|path| files::image_mime(Path::new(path)).is_some())
}

fn attachment_display_name(item: &Value) -> Option<&str> {
    item["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            item["path"]
                .as_str()
                .and_then(|p| Path::new(p).file_name())
                .and_then(|n| n.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

fn format_native_user_message(content: &str, text_attachments: &[String]) -> String {
    if text_attachments.is_empty() {
        return content.to_owned();
    }
    let mut out = String::new();
    if !content.is_empty() {
        out.push_str(content);
        out.push_str("\n\n");
    }
    out.push_str("附件：\n");
    for (i, path) in text_attachments.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str("- ");
        out.push_str(path);
    }
    out
}

fn format_native_history(messages: &[Value]) -> Option<String> {
    let mut out = String::new();
    for message in messages {
        let content = message["content"].as_str().unwrap_or("").trim();
        if content.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str("近期对话历史：\n");
        } else {
            out.push('\n');
        }
        let speaker = if message["role"] == "user" {
            "用户"
        } else {
            "助手"
        };
        out.push_str(speaker);
        out.push('：');
        out.push_str(content);
    }
    (!out.is_empty()).then_some(out)
}

fn format_native_completed_tasks(tasks: &[Value], compact: bool) -> Option<String> {
    let (per_task, mut remaining) = if compact {
        (
            NATIVE_COMPACT_TASK_SUMMARY_MAX_CHARS,
            NATIVE_COMPACT_TASK_SUMMARIES_TOTAL_CHARS,
        )
    } else {
        (
            NATIVE_TASK_SUMMARY_MAX_CHARS,
            NATIVE_TASK_SUMMARIES_TOTAL_CHARS,
        )
    };
    let mut kept_rev = Vec::new();
    for task in tasks.iter().rev() {
        let summary = task["summary"].as_str().unwrap_or("").trim();
        if summary.is_empty() {
            continue;
        }
        let cap = per_task.min(remaining);
        if cap == 0 {
            break;
        }
        let (trimmed, count) = truncate_chars_counted(summary, cap);
        remaining = remaining.saturating_sub(count);
        let key = task["plan_key"].as_str().unwrap_or("").trim();
        let title = task["title"].as_str().unwrap_or("").trim();
        let workspace = task["workspace"].as_str().unwrap_or("worktree").trim();
        let label = match (title.is_empty(), key.is_empty() || key == title) {
            (false, false) => format!("{title}（{key}）"),
            (false, true) => title.to_owned(),
            (true, false) => key.to_owned(),
            (true, true) => "任务".to_owned(),
        };
        kept_rev.push(format!("- [{workspace}] {label}：{trimmed}"));
    }
    if kept_rev.is_empty() {
        return None;
    }
    kept_rev.reverse();
    Some(format!("近期已完成任务摘要：\n{}", kept_rev.join("\n")))
}

fn build_native_fallback_prompt(
    mut history: Vec<Value>,
    completed_tasks: &[Value],
    current_prompt: String,
    compact: bool,
) -> (String, bool) {
    let (per_message, latest_lead, total_budget) = if compact {
        (
            NATIVE_COMPACT_MESSAGE_MAX_CHARS,
            NATIVE_COMPACT_LATEST_LEAD_MAX_CHARS,
            NATIVE_COMPACT_HISTORY_TOTAL_CHARS,
        )
    } else {
        (
            HISTORY_MESSAGE_MAX_CHARS,
            LATEST_LEAD_MESSAGE_MAX_CHARS,
            HISTORY_MESSAGES_TOTAL_CHARS,
        )
    };
    for message in &mut history {
        if message["content"].as_str().unwrap_or("").trim().is_empty() {
            let names: Vec<&str> = message["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(attachment_display_name)
                .collect();
            if !names.is_empty() {
                message["content"] = json!(format!("附件：{}", names.join("、")));
            }
        }
    }
    truncate_history_messages(&mut history, None, per_message, latest_lead, total_budget);
    let mut sections = Vec::new();
    if let Some(history_block) = format_native_history(&history) {
        sections.push(history_block);
    }
    if let Some(tasks_block) = format_native_completed_tasks(completed_tasks, compact) {
        sections.push(tasks_block);
    }
    let has_history = !sections.is_empty();
    if !current_prompt.is_empty() {
        sections.push(current_prompt);
    }
    (sections.join("\n\n"), has_history)
}

fn native_direct_title(db: &Connection, session_id: &str) -> Result<Option<String>> {
    let Some((content, attachments)): Option<(String, Value)> = db
        .query_row(
            "SELECT content, attachments FROM messages
             WHERE requirement=? AND role='user' ORDER BY id ASC LIMIT 1",
            [session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    if let Some(title) = reply_excerpt(&content) {
        return Ok(Some(title));
    }
    let first_name = attachments
        .as_array()
        .into_iter()
        .flatten()
        .find_map(attachment_display_name);
    Ok(first_name.map(|name| {
        truncate_chars_counted(name, NATIVE_TITLE_MAX_CHARS)
            .0
            .into_owned()
    }))
}

pub(super) fn analyze(
    st: &Arc<State>,
    runtime: &tokio::runtime::Handle,
    session: String,
    root: String,
    token: String,
    source: i64,
    kind: AnalysisKind,
) {
    let job = st.register_job(&session, "analysis");
    job.start_async(runtime, move |st, cancel| async move {
        let mut analysis = Analysis {
            st,
            session,
            root,
            token,
            source,
            kind: Arc::new(kind),
            cancel,
            provider_session: Session::default(),
            repair_conflicts: None,
        };
        let started = Instant::now();
        let result = analysis.run().await;
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(e) = analysis.st.write_silent(|db| {
                usage::record_analysis(
                    db,
                    &analysis.session,
                    &analysis.token,
                    analysis.source,
                    started.elapsed().as_millis(),
                    usage::outcome(&result, &analysis.cancel),
                )
            }) {
                log::warn!("无法记录协调员分析用量: {e}");
            }
            if let Err(error) = result {
                analysis.fail(error);
            }
            if let Err(e) = next_pending_analysis(&analysis.st, &analysis.session, &analysis.root) {
                log::error!("无法处理排队的协调员消息: {e}");
            }
        })
        .await;
    });
}

impl Analysis {
    fn clone_for_blocking(&self) -> Self {
        Self {
            st: Arc::clone(&self.st),
            session: self.session.clone(),
            root: self.root.clone(),
            token: self.token.clone(),
            source: self.source,
            kind: Arc::clone(&self.kind),
            cancel: self.cancel.clone(),
            provider_session: Session::default(),
            repair_conflicts: self.repair_conflicts.clone(),
        }
    }

    async fn run(&mut self) -> Result<()> {
        let mut recovery = None;
        loop {
            let mut blocking = self.clone_for_blocking();
            let (prepared, provider_session) = tokio::task::spawn_blocking(move || {
                let prepared = blocking.prepare(recovery)?;
                Ok::<_, anyhow::Error>((prepared, blocking.provider_session))
            })
            .await
            .context("准备协调员上下文任务异常退出")??;
            self.provider_session = provider_session;
            let outcome = match &prepared.mode {
                PreparedMode::Coordinator(coord) => {
                    self.ask(
                        &prepared,
                        CodexPolicy::Coordinator,
                        coord.system_prompt.as_deref(),
                        &coord.prompt,
                        Some(&coord.protocol.schema),
                    )
                    .await
                }
                PreparedMode::NativeDirect { prompt, .. } => {
                    self.ask(&prepared, CodexPolicy::NativeDirect, None, prompt, None)
                        .await
                }
            };
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(error) => {
                    let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
                    return Err(error);
                }
            };
            if recovery.is_none() && outcome.recovery.is_some() {
                recovery = outcome.recovery;
                let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
                continue;
            }
            return match outcome.reply {
                Ok(reply) => match prepared.mode {
                    PreparedMode::NativeDirect { .. } => {
                        self.finish_native_direct(prepared, &reply).await
                    }
                    PreparedMode::Coordinator(_) => self.decide(prepared, &reply).await,
                },
                Err(error) => {
                    let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
                    Err(error)
                }
            };
        }
    }

    async fn finish_native_direct(&mut self, prepared: Prepared, reply: &str) -> Result<()> {
        if reply.trim().is_empty() {
            let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
            anyhow::bail!("代理没有返回答复");
        }
        let reply = reply.to_owned();
        let mut blocking = self.clone_for_blocking();
        blocking.provider_session = std::mem::take(&mut self.provider_session);
        let (provider_session, result) = tokio::task::spawn_blocking(move || {
            let result = blocking.commit_native(&prepared, &reply);
            drop(prepared);
            (blocking.provider_session, result)
        })
        .await
        .context("提交原生对话回复任务异常退出")?;
        self.provider_session = provider_session;
        result
    }

    fn commit_native(&mut self, prepared: &Prepared, reply: &str) -> Result<()> {
        let st = &self.st;
        let root = &self.root;
        let s = &self.session;
        let gate = st.gate("session", s);
        let _guard = gate.lock().expect("session lock poisoned");
        st.write(root, |db| {
            let r = self.current(db)?;
            ensure!(!self.cancel.is_cancelled(), "已停止");
            self.provider_session
                .commit_native(db, self, &prepared.lead)?;
            self.clear_running_message(db)?;
            let title = if matches!(r["goal"].as_str(), Some("" | "新仓库会话")) {
                native_direct_title(db, s)?.unwrap_or_default()
            } else {
                String::new()
            };
            insert_analysis_reply(db, &r, reply, None, None)?;
            db.execute(
                "UPDATE sessions
                 SET analyzing=0,analysis=NULL,analysis_started_at=NULL,error=NULL,
                     goal=CASE WHEN goal IN ('','新仓库会话') THEN coalesce(nullif(?1,''),goal) ELSE goal END
                 WHERE id=?2",
                params![title, s],
            )?;
            Ok(())
        })?;
        crate::gateway::repo_notice(root, s, "协调员已回复", reply_excerpt(reply));
        Ok(())
    }

    async fn decide(&mut self, prepared: Prepared, reply: &str) -> Result<()> {
        let parsed = {
            let PreparedMode::Coordinator(coord) = &prepared.mode else {
                unreachable!("coordinator decision requires coordinator mode");
            };
            coord.protocol.parse(reply)
        };
        let parsed = match parsed {
            Ok(decision) => decision,
            Err(error) => {
                let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
                return Err(error);
            }
        };
        let decision = match self.process_decision(&prepared, parsed).await {
            Ok(decision) => decision,
            Err(error) => {
                let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
                return Err(error);
            }
        };
        let mut blocking = self.clone_for_blocking();
        blocking.provider_session = std::mem::take(&mut self.provider_session);
        let (provider_session, repair_conflicts, result) =
            tokio::task::spawn_blocking(move || {
                let result = blocking.commit(&prepared, decision);
                drop(prepared);
                (blocking.provider_session, blocking.repair_conflicts, result)
            })
            .await
            .context("提交协调员决策任务异常退出")?;
        self.provider_session = provider_session;
        self.repair_conflicts = repair_conflicts;
        result
    }

    fn current(&self, db: &Connection) -> Result<Value> {
        analysis_session(db, &self.session, &self.token, &self.kind)
    }

    fn prepare_native_direct(&mut self, recovery: Option<provider::Recovery>) -> Result<Prepared> {
        let st = &self.st;
        let s = &self.session;
        let source = self.source;
        let compact = recovery == Some(provider::Recovery::Compact);
        let sql_cap = (if compact {
            NATIVE_COMPACT_MESSAGE_MAX_CHARS
        } else {
            HISTORY_MESSAGE_MAX_CHARS
        } + 1) as i64;
        let (lead, session, mut current_message, history, completed_tasks) = st.read(|db| {
            self.current(db)?;
            let lead = crate::SessionRef::Repository(s).read_agents(db)?.lead;
            let session = if recovery.is_some() {
                Session::default()
            } else {
                Session::load_native(db, s, source, &lead)?
            };
            let current_message = one(
                db,
                "SELECT id,role,content,attachments AS 'attachments:json'
                 FROM messages WHERE requirement=? AND id=?",
                params![s, source],
            )?;
            let (history, completed_tasks) = if session.thread.is_none() {
                let latest_lead_id: Option<i64> = db
                    .query_row(
                        "SELECT id FROM messages
                         WHERE requirement=? AND id<? AND role!='user'
                         ORDER BY id DESC LIMIT 1",
                        params![s, source],
                        |row| row.get(0),
                    )
                    .optional()?;
                let history = rows(
                    db,
                    "SELECT id,role,content,attachments AS 'attachments:json'
                     FROM (SELECT id,role,CASE WHEN id=? THEN content ELSE substr(content,1,?) END AS content,attachments
                           FROM messages WHERE requirement=? AND id<?
                           ORDER BY id DESC LIMIT ?)
                     ORDER BY id ASC",
                    params![
                        latest_lead_id,
                        sql_cap,
                        s,
                        source,
                        NATIVE_HISTORY_LIMIT as i64
                    ],
                )?;
                let completed_tasks = rows(
                    db,
                    "WITH latest_summary AS (
                         SELECT task, id, json_extract(event,'$.text') AS summary,
                                ROW_NUMBER() OVER (PARTITION BY task ORDER BY id DESC) AS rn
                         FROM timeline
                         WHERE requirement=?1 AND task IS NOT NULL AND json_extract(event,'$.kind')='summary'
                     )
                     SELECT plan_key, title, workspace, summary
                     FROM (
                         SELECT t.plan_key,
                                t.definition->>'$.title' AS title,
                                coalesce(t.definition->>'$.workspace','worktree') AS workspace,
                                ls.summary AS summary,
                                coalesce(ls.id, 0) AS summary_id,
                                t.ordinal,
                                t.rowid AS task_rowid
                         FROM tasks t
                         JOIN latest_summary ls ON ls.task=t.id AND ls.rn=1
                         WHERE t.requirement=?1
                           AND t.enabled=1
                           AND t.state='artifact_ready'
                           AND ls.summary IS NOT NULL
                           AND trim(ls.summary, char(9, 10, 13, 32)) != ''
                         ORDER BY summary_id DESC, t.ordinal DESC, t.rowid DESC
                         LIMIT ?2
                     )
                     ORDER BY summary_id ASC, ordinal ASC, task_rowid ASC",
                    params![s, NATIVE_COMPLETED_TASKS_LIMIT as i64],
                )?;
                (history, completed_tasks)
            } else {
                (Vec::new(), Vec::new())
            };
            Ok((lead, session, current_message, history, completed_tasks))
        })?;
        let image_dir = tempfile::tempdir()?;
        let images = prepare_attachments(st, &mut current_message, image_dir.path(), true)?;
        let text_attachments: Vec<String> = current_message["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| !is_image_attachment(item))
            .filter_map(|item| item["path"].as_str().map(str::to_owned))
            .collect();
        let current_prompt = format_native_user_message(
            current_message["content"].as_str().unwrap_or(""),
            &text_attachments,
        );
        let (prompt, sync_mode) = if session.thread.is_some() {
            (current_prompt, "resume")
        } else {
            let (prompt, has_history) =
                build_native_fallback_prompt(history, &completed_tasks, current_prompt, compact);
            (prompt, if has_history { "fallback" } else { "direct" })
        };
        let gate = st.gate("session", s);
        let _guard = gate.lock().expect("session lock poisoned");
        let removed = st.write_silent(|db| {
            self.current(db)?;
            ensure!(!self.cancel.is_cancelled(), "已停止");
            if session.thread.is_some() {
                ensure!(storage::invalidate(db, s, &self.token)?, "分析已被替换");
                Ok(None)
            } else {
                storage::delete(db, s, Some(&self.token))
            }
        })?;
        cleanup(st, removed);
        self.provider_session = session;
        Ok(Prepared {
            _attachments: image_dir,
            images,
            lead,
            mode: PreparedMode::NativeDirect { prompt, sync_mode },
        })
    }

    fn prepare(&mut self, recovery: Option<provider::Recovery>) -> Result<Prepared> {
        let st = &self.st;
        let s = &self.session;
        let source = self.source;
        ensure!(!self.cancel.is_cancelled(), "已停止");
        let is_native_direct = st.read(|db| Ok(session_read_only(&self.current(db)?)))?;
        if is_native_direct {
            return self.prepare_native_direct(recovery);
        }
        let (mut context, user_texts, has_handoff_from) = st.read(|db| {
            let r = self.current(db)?;
            let has_handoff_from = r["handoff_from_pc"]
                .as_str()
                .is_some_and(|pc| !pc.is_empty());
            let context = build_coordinator_context(db, s, &r, source, &self.kind)?;
            let user_texts: Vec<String> = db
                .prepare(
                    "SELECT content FROM messages WHERE requirement=? AND id<=? AND role='user'
                    AND (target_task_id IS NULL OR target_task_id=?) ORDER BY id",
                )?
                .query_map(
                    params![s, source, context["targetTask"]["id"].as_str()],
                    |row| row.get(0),
                )?
                .collect::<rusqlite::Result<_>>()?;
            Ok((context, user_texts, has_handoff_from))
        })?;
        let image_dir = tempfile::tempdir()?;
        let mut images = vec![];
        for message in context["messages"].as_array_mut().context("缺少仓库消息")? {
            let current = message["id"] == source;
            let prepared = prepare_attachments(st, message, image_dir.path(), current)?;
            if current {
                images = prepared;
            }
        }
        let repo_path = Path::new(&self.root);
        let is_normal = matches!(*self.kind, AnalysisKind::Normal);
        let current_skills = if is_normal {
            user_texts
                .last()
                .map(|text| crate::skills::mentioned_names(text))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut session_task_skills = Vec::new();
        for text in &user_texts {
            for name in crate::skills::mentioned_names(text) {
                if crate::skills::is_task_skill(&name) && !session_task_skills.contains(&name) {
                    session_task_skills.push(name);
                }
            }
        }
        let grill_active = is_normal
            && context["targetTask"].is_null()
            && (current_skills.iter().any(|n| n == "grill-me")
                || context["session"]["plan"]["discussion"].is_object()
                || matches!(
                    context["previousDiscussion"]["status"].as_str(),
                    Some("awaitingAnswer" | "awaitingConfirmation")
                ));
        let skill_refs =
            coordinator_skill_references(st, repo_path, &current_skills, grill_active)?;
        let handoff_section = if has_handoff_from {
            crate::handoff::coordinator_hydration_prompt_section(st, s, &self.root)
                .unwrap_or_default()
        } else {
            String::new()
        };
        let (lead, mut session, confirmed) = st.read(|db| {
            let lead = crate::SessionRef::Repository(s).read_agents(db)?.lead;
            if recovery.is_some() || self.kind.is_board_escalation() {
                return Ok((lead, Session::default(), None));
            }
            let (session, confirmed) = Session::load(db, s, source, &lead)?;
            Ok((lead, session, confirmed))
        })?;
        let input = CoordinatorPrompt {
            mode: self.kind.coordinator_mode(),
            grill_active,
            session_task_skills: &session_task_skills,
            skills: &skill_refs,
            handoff_section: &handoff_section,
            context: &context,
        };
        let protocol = DecisionProtocol::new(&input)?;
        let window = if recovery == Some(provider::Recovery::Compact) {
            ContextWindow {
                size: 16_000,
                used: 0,
            }
        } else {
            session.window()
        };
        let model = coordinator_model_context(&input, confirmed, window);
        if model.rebuild {
            session = Session::default();
        }
        log::debug!("协调员上下文字符数 {:?}", model.lengths());
        let (system_prompt, prompt, prompt_bytes) = model.invocation_prompt(&lead.provider, &input);
        let prepared = Prepared {
            _attachments: image_dir,
            images,
            lead,
            mode: PreparedMode::Coordinator(Box::new(PreparedCoordinator {
                context,
                session_task_skills,
                grill_active,
                protocol,
                sync_mode: model.sync_mode(),
                snapshot: model.snapshot,
                system_prompt,
                prompt,
                prompt_bytes,
            })),
        };
        let gate = st.gate("session", s);
        let _guard = gate.lock().expect("session lock poisoned");
        let removed = st.write_silent(|db| {
            self.current(db)?;
            ensure!(!self.cancel.is_cancelled(), "已停止");
            if self.kind.is_board_escalation() {
                return Ok(None);
            }
            if session.thread.is_some() {
                // A resumed turn mutates the provider even if the decision rolls back.
                ensure!(storage::invalidate(db, s, &self.token)?, "分析已被替换");
                Ok(None)
            } else {
                storage::delete(db, s, Some(&self.token))
            }
        })?;
        cleanup(st, removed);
        self.provider_session = session;
        Ok(prepared)
    }

    async fn ask(
        &mut self,
        prepared: &Prepared,
        policy: CodexPolicy,
        system_prompt: Option<&str>,
        prompt: &str,
        schema: Option<&str>,
    ) -> Result<provider::Outcome> {
        let mode = if self.kind.is_board_escalation() {
            AgentSession::Ephemeral
        } else {
            self.provider_session.mode()
        };
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let writer_st = Arc::clone(&self.st);
        let writer_root = self.root.clone();
        let writer_session = self.session.clone();
        let writer_token = self.token.clone();
        let writer_provider = prepared.lead.provider.clone();
        let record_opened = matches!(mode, AgentSession::New);
        let call_meta = match &prepared.mode {
            PreparedMode::Coordinator(coord) => {
                if self.repair_conflicts.is_none() {
                    usage::CallMeta::Decision {
                        modules: coord.prompt_bytes.clone(),
                        sync_mode: coord.sync_mode,
                    }
                } else {
                    usage::CallMeta::Repair {
                        sync_mode: Some(coord.sync_mode),
                    }
                }
            }
            PreparedMode::NativeDirect { sync_mode, .. } => usage::CallMeta::NativeDirect {
                sync_mode: *sync_mode,
            },
        };
        let writer = tokio::spawn(async move {
            let mut registered: Result<bool> = Ok(true);
            while let Some(event) = event_rx.recv().await {
                let mut batch = vec![event];
                while let Ok(next) = event_rx.try_recv() {
                    batch.push(next);
                }
                let st = Arc::clone(&writer_st);
                let root = writer_root.clone();
                let session = writer_session.clone();
                let token = writer_token.clone();
                let provider = writer_provider.clone();
                let call_meta = call_meta.clone();
                match tokio::task::spawn_blocking(move || {
                    let mut opened = None;
                    for event in &batch {
                        if record_opened
                            && event["kind"] == "thread"
                            && let Some(thread) = event["thread"].as_str()
                        {
                            opened = Some(st.write_silent(|db| {
                                storage::opened(db, &session, &token, &provider, thread)
                            }));
                        }
                        if event["kind"] != "coordinator_call" {
                            let _ = log_agent_event(&st, &root, &session, &token, event);
                            continue;
                        }
                        if let Err(e) = st.write_silent(|db| {
                            usage::record_call(db, &session, &token, event, &call_meta)
                        }) {
                            log::warn!("无法记录协调员调用用量: {e}");
                        }
                    }
                    opened
                })
                .await
                {
                    Ok(Some(res)) => registered = res,
                    Ok(None) => {}
                    Err(join_err) => {
                        registered =
                            Err(anyhow::anyhow!("协调员事件写入任务异常退出: {join_err}"));
                    }
                }
            }
            registered
        });
        let mut outcome = provider::invoke(
            &self.st.agent,
            &prepared.lead,
            Invocation {
                dir: Path::new(&self.root),
                system_prompt,
                prompt,
                schema,
                images: &prepared.images,
            },
            mode,
            policy,
            &self.cancel,
            |event| {
                if !super::skip_agent_event(event) {
                    let _ = event_tx.send(event.clone());
                }
            },
        )
        .await;
        drop(event_tx);
        let registered = writer
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("协调员事件写入任务异常退出: {e}")));
        if let Some(thread) = outcome.thread.take() {
            if !self.kind.is_board_escalation() {
                if !registered? {
                    cleanup(&self.st, Some((prepared.lead.provider.clone(), thread)));
                    anyhow::bail!("分析已被替换");
                }
                self.provider_session.thread = Some(thread);
            }
        }
        if let Some(model) = outcome.session_model.take() {
            self.provider_session.observed_session_model = Some(model);
        }
        if let Some(usage) = outcome.context_usage.take() {
            self.provider_session.usage = usage;
        }
        ensure!(!self.cancel.is_cancelled(), "已停止");
        Ok(outcome)
    }

    async fn process_decision(&mut self, prepared: &Prepared, mut d: Decision) -> Result<Decision> {
        let PreparedMode::Coordinator(coord) = &prepared.mode else {
            unreachable!("process_decision requires coordinator mode");
        };
        let context = &coord.context;
        if context["targetTask"]["id"].as_str().is_none() {
            d.prepare(
                &self.kind,
                &context["previousDiscussion"],
                coord.grill_active,
            )?;
            if !d.cancel_tasks.is_empty() && matches!(d.intent, Intent::Execute | Intent::Plan) {
                d = self.repair_schedule(prepared, d).await?;
            }
        }
        for task in &mut d.tasks {
            task.skills
                .retain(|name| coord.session_task_skills.contains(name));
        }
        Ok(d)
    }

    async fn repair_schedule(&mut self, prepared: &Prepared, d: Decision) -> Result<Decision> {
        let blocking = self.clone_for_blocking();
        let (mut d, conflict) = tokio::task::spawn_blocking(move || {
            let conflict = blocking.st.read(|db| {
                blocking.current(db)?;
                match validate_schedule(db, &blocking.session, &d) {
                    Ok(()) => Ok(None),
                    Err(e) => {
                        let conflicts = e.downcast::<ScheduleDependencyConflicts>()?;
                        let dependencies =
                            repair_dependencies(db, &blocking.session, &d.cancel_tasks)?;
                        Ok(Some((conflicts, dependencies)))
                    }
                }
            });
            (d, conflict)
        })
        .await
        .context("校验协调员调度依赖任务异常退出")?;
        let Some((conflicts, dependencies)) = conflict? else {
            return Ok(d);
        };
        let conflicts_text = self.repair_conflicts.insert(conflicts.to_string());
        let original_plan = serde_json::to_value(&d)?;
        let prompt = crate::prompts::review_repair_prompt(&crate::prompts::ReviewRepairPrompt {
            original_plan: &original_plan,
            dependencies: &dependencies,
            conflicts: conflicts_text,
        });
        let schema = protocol::review_repair_schema()?;
        let reply = self
            .ask(
                prepared,
                CodexPolicy::Coordinator,
                None,
                &prompt,
                Some(&schema),
            )
            .await?
            .reply?;
        let repair: ReviewRepair = serde_json::from_str(&reply)?;
        repair.apply(&mut d, &dependencies)?;
        Ok(d)
    }

    fn commit(&mut self, prepared: &Prepared, mut d: Decision) -> Result<()> {
        let PreparedMode::Coordinator(coord) = &prepared.mode else {
            unreachable!("commit requires coordinator mode");
        };
        let context = &coord.context;
        let st = &self.st;
        let root = &self.root;
        let s = &self.session;
        let target = context["targetTask"]["id"]
            .as_str()
            .or(d.target_task_id.as_deref())
            .map(str::to_owned);
        let gate = st.gate("session", s);
        let guard = gate.lock().expect("session lock poisoned");
        let (stopped, pending, verify, created_posts, intervention_msg_id) =
            st.write(root, |db| {
                let r = self.current(db)?;
                ensure!(!self.cancel.is_cancelled(), "已停止");
                if !self.kind.is_board_escalation() {
                    self.provider_session
                        .commit(db, self, &prepared.lead, &coord.snapshot)?;
                    self.clear_running_message(db)?;
                }
                let result = if let Some(target) = target.as_deref() {
                    if self.kind.is_board_escalation() {
                        let (stopped, msg_id) =
                            route_escalation_task_message(db, s, target, &d)?;
                        let created_posts =
                            publish_decision_board_posts(db, s, None, &d.board_posts)?;
                        (stopped, None, false, created_posts, Some(msg_id))
                    } else {
                        let stopped = route_task_message(db, s, self.source, target, &d)?;
                        let created_posts =
                            publish_decision_board_posts(db, s, None, &d.board_posts)?;
                        (stopped, None, false, created_posts, Some(self.source))
                    }
                } else {
                    let raw_input = context["messages"]
                        .as_array()
                        .and_then(|m| m.last())
                        .and_then(|m| m["content"].as_str());
                    let input = if self.kind.is_board_escalation() {
                        raw_input.unwrap_or("")
                    } else {
                        raw_input.context("缺少用户消息")?
                    };
                    let (stopped, pending, created_posts) =
                        self.apply(db, &r, context, input, &mut d)?;
                    let verify = !self.kind.is_board_escalation()
                        && matches!(d.intent, Intent::Execute)
                        && d.verify_existing(&r);
                    (stopped, pending, verify, created_posts, None)
                };
                if let Some(event_id) = self.kind.escalation_event_id() {
                    db.execute(
                        "UPDATE timeline SET event = json_set(event, '$.status', 'completed') WHERE id = ?",
                        [event_id],
                    )?;
                }
                Ok(result)
            })?;
        self.repair_conflicts = None;
        if d.intent == Intent::Intervene
            && let (Some(task), Some(msg_id)) = (&target, intervention_msg_id)
        {
            st.notify(&format!("intervention:{task}:{msg_id}"));
        }
        if matches!(d.intent, Intent::Clarify | Intent::ClarifyTarget) {
            st.notify("attention");
            crate::gateway::repo_notice(root, s, "仓库会话有待答问题", None);
        } else if matches!(d.intent, Intent::Plan) {
            crate::gateway::repo_notice(root, s, "仓库计划待确认", None);
        } else if matches!(d.intent, Intent::Reply) {
            crate::gateway::repo_notice(root, s, "协调员已回复", reply_excerpt(&d.message));
        }
        for k in stopped {
            st.cancel(s, Some(&k))
        }
        if let Some(delivery) = pending {
            delivery.start();
        }
        if verify {
            let res = candidate(st, root, s, CandidateAction::Verify);
            drop(guard);
            for post in created_posts {
                st.emit_board_event(board::BoardEvent::PostCreated {
                    root: root.clone(),
                    post,
                });
            }
            return res;
        }
        drop(guard);
        for post in created_posts {
            st.emit_board_event(board::BoardEvent::PostCreated {
                root: root.clone(),
                post,
            });
        }
        if target.is_some() && matches!(d.intent, Intent::Reply | Intent::Clarify) {
            return Ok(());
        }
        schedule(st, root, s)
    }

    fn apply(
        &self,
        db: &Connection,
        r: &Value,
        context: &Value,
        input: &str,
        d: &mut Decision,
    ) -> Result<(Vec<String>, Option<delivery::Pending>, Vec<board::BoardPost>)> {
        let s = &self.session;
        let mut pending = None;
        match d.intent {
            Intent::Merge => validate_merge_request(input, &context["session"], r)?,
            Intent::Execute | Intent::Plan if !d.changes_tasks() => {
                ensure!(d.verify_existing(r), "缺少任务或可验证的现有候选");
            }
            _ => {}
        }
        let mut reply_inserted = false;
        let source = if let Some(round) = d.discussion.as_ref().filter(|r| r.started == Some(true))
        {
            let (mut plan, plan_source) = pending_plan(db, r)?;
            ensure!(
                context["session"]["plan"]["sourceMessage"] == plan_source
                    && plan
                        .discussion
                        .as_ref()
                        .is_some_and(|saved| saved.summary == round.summary
                            && saved.confirmed_items == round.confirmed_items),
                "计划已更新，请重新查看"
            );
            plan.intent = Intent::Execute;
            plan.message = std::mem::take(&mut d.message);
            plan.discussion = d.discussion.take();
            plan.board_posts.extend(std::mem::take(&mut d.board_posts));
            *d = plan;
            plan_source
        } else if self.kind.is_board_escalation() && matches!(d.intent, Intent::Execute | Intent::Plan) {
            insert_analysis_reply(db, r, &d.message, None, None)?;
            reply_inserted = true;
            db.last_insert_rowid()
        } else {
            self.source
        };
        let mut stopped = vec![];
        let mut created_posts = vec![];
        if r["plan"].is_string()
            && !matches!(d.intent, Intent::Plan)
            && d.discussion
                .as_ref()
                .is_none_or(|round| round.status != DiscussionStatus::Confirmed)
        {
            db.execute("UPDATE sessions SET plan=NULL WHERE id=? AND (? OR json_type(plan,'$.discussion')='object')", params![s, d.discussion.is_some()])?;
        }
        match d.intent {
            Intent::Reply => {
                created_posts = publish_decision_board_posts(db, s, None, &d.board_posts)?;
            }
            Intent::Intervene | Intent::Supplement => anyhow::bail!("缺少目标任务"),
            Intent::Merge => {
                pending = Some(delivery::reserve(
                    &self.st,
                    db,
                    &self.root,
                    s,
                    r,
                    delivery::Checks::Standard(d.full_test == Some(true)),
                )?);
            }
            Intent::Clarify | Intent::ClarifyTarget => {
                if d.changes_tasks() {
                    let (stop, posts) = install_with_posts(db, s, d, source)?;
                    stopped = stop;
                    created_posts = posts;
                } else {
                    created_posts = publish_decision_board_posts(db, s, None, &d.board_posts)?;
                }
            }
            Intent::Plan => {
                validate_schedule(db, s, d)?;
                validate_decision_board_posts_in_db(db, s, &d.board_posts)?;
                let mut plan = serde_json::to_value(&*d)?;
                plan["sourceMessage"] = json!(source);
                db.execute("UPDATE sessions SET plan=? WHERE id=?", params![plan, s])?;
            }
            Intent::Execute => {
                if matches!(*self.kind, AnalysisKind::Normal) && d.verify_existing(r) {
                    super::review::require_processed(db, r)?;
                }
                let (stop, posts) = install_with_posts(db, s, d, source)?;
                stopped = stop;
                created_posts = posts;
            }
        }
        if awaiting_merge_command(r)
            && matches!(
                d.intent,
                Intent::Clarify | Intent::ClarifyTarget | Intent::Plan
            )
            && stopped.is_empty()
        {
            db.execute("UPDATE sessions SET state='artifact_ready' WHERE id=?", [s])?;
        }
        let message = if pending.is_some() {
            "候选已加入目标分支交付队列"
        } else {
            &d.message
        };
        self.record_reply(db, r, source, d, message, !reply_inserted)?;
        Ok((stopped, pending, created_posts))
    }

    fn record_reply(
        &self,
        db: &Connection,
        r: &Value,
        source: i64,
        d: &Decision,
        message: &str,
        insert_message: bool,
    ) -> Result<()> {
        let s = &self.session;
        let mut question = d.question.as_ref().map(|q| json!(q));
        if d.intent == Intent::ClarifyTarget
            && let Some(question) = &mut question
        {
            let mut sources = r["question"]["sourceMessages"]
                .as_array()
                .filter(|_| r["question"]["targetTaskId"].is_null())
                .cloned()
                .unwrap_or_default();
            sources.push(json!(source));
            question["sourceMessages"] = Value::Array(sources);
        }
        db.execute(
            "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL,goal=CASE WHEN goal IN ('','新仓库会话') THEN coalesce(nullif(?,''),goal) ELSE goal END,question=CASE WHEN ? THEN question ELSE ? END WHERE id=?",
            params![d.title.trim(), (awaiting_merge_command(r) && matches!(d.intent, Intent::Reply)), question, s],
        )?;
        if insert_message {
            let discussion = d.discussion.as_ref().map(|round| {
                let mut value = json!(round);
                if let Some(question) = &d.question {
                    value["question"] = json!(question.prompt);
                }
                value
            });
            insert_analysis_reply(db, r, message, discussion, None)?;
        }
        if let Some(version) = self.kind.review_version() {
            if matches!(d.intent, Intent::Reply) {
                db.execute(
                    "UPDATE candidate_reviews SET submission=NULL
                     WHERE version=? AND json_extract(submission,'$.sourceMessage')=?",
                    params![version, source],
                )?;
            } else {
                let updated = db.execute(
                    "UPDATE candidate_reviews SET submission=json_set(submission,'$.status','submitted')
                     WHERE version=? AND json_extract(submission,'$.sourceMessage')=?",
                    params![version, source],
                )?;
                if updated > 0 {
                    db.execute("UPDATE sessions SET reviewer_enabled=0 WHERE id=?", [s])?;
                }
            }
        }
        Ok(())
    }

    fn clear_running_message(&self, db: &Connection) -> Result<()> {
        db.execute("UPDATE messages SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence) WHERE id=? AND analysis_state='running'", [self.source])?;
        Ok(())
    }

    fn fail(&self, e: anyhow::Error) {
        let s = &self.session;
        let root = &self.root;
        let error = if let Some(conflicts) = &self.repair_conflicts {
            let message = if matches!(*self.kind, AnalysisKind::ReviewFindings(_)) {
                "审查已完成，返修任务尚未安排"
            } else {
                "任务依赖冲突自动修复失败"
            };
            if e.is::<ScheduleDependencyConflicts>() {
                format!("{message}\n{e}")
            } else {
                format!("{message}\n{conflicts}\n{e}")
            }
        } else if matches!(*self.kind, AnalysisKind::ReviewFindings(_)) {
            format!("协调员未完成审查问题处理\n{e}")
        } else if self.kind.is_board_escalation() {
            format!("公告板升级处理失败\n{e}")
        } else {
            e.to_string()
        };
        let gate = self.st.gate("session", s);
        let _guard = gate.lock().expect("session lock poisoned");
        let changed = self.st.write(root, |db| {
            let removed = if self.kind.is_board_escalation() {
                None
            } else {
                storage::discard_unconfirmed(db, s, &self.token)?
            };
            let changed = db.execute(
                "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL,error=?
                 WHERE id=? AND analysis=?",
                params![error, s, self.token],
            )?;
            if let Some(event_id) = self.kind.escalation_event_id() {
                db.execute(
                    "UPDATE timeline SET event = json_set(event, '$.status', 'failed') WHERE id = ?",
                    [event_id],
                )?;
            }
            if changed == 0 {
                return Ok(None);
            }
            if let Some(version) = self.kind.review_version() {
                db.execute("UPDATE candidate_reviews SET submission=json_set(submission,'$.status','failed')
                    WHERE version=? AND json_extract(submission,'$.sourceMessage')=? AND json_extract(submission,'$.status')='pending'", params![version, self.source])?;
            }
            if !self.kind.is_board_escalation() {
                self.clear_running_message(db)?;
            }
            Ok(Some(removed))
        });
        drop(_guard);
        if let Ok(Some(removed)) = changed {
            cleanup(&self.st, removed);
            crate::gateway::repo_notice(root, s, "仓库分析失败", None);
        }
        if self.kind.is_board_escalation() {
            super::watchdog::on_transition(&self.st, root, s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labeled(head: &str, fill: char, tail: &str, total_chars: usize) -> String {
        let used = head.chars().count() + tail.chars().count();
        let pad = total_chars.saturating_sub(used);
        let mut out = String::with_capacity(head.len() + tail.len() + pad * fill.len_utf8());
        out.push_str(head);
        for _ in 0..pad {
            out.push(fill);
        }
        out.push_str(tail);
        out
    }

    #[test]
    fn native_fallback_prompt_protects_latest_assistant_reply_in_normal_and_compact_modes() {
        let older = labeled("OLD_HEAD:", 'a', ":OLD_TAIL", 3_000);
        let mid_latest = labeled("MID_HEAD:", 'b', ":MID_REC", 3_200);
        let (prompt_mid, has_history) = build_native_fallback_prompt(
            vec![
                json!({"id": 1, "role": "assistant", "content": older}),
                json!({"id": 2, "role": "assistant", "content": mid_latest}),
            ],
            &[],
            "按推荐来".into(),
            false,
        );
        assert!(has_history);
        assert!(prompt_mid.contains(&mid_latest));
        assert!(prompt_mid.contains("OLD_HEAD:"));
        assert!(prompt_mid.contains("...[已截断]"));
        assert!(!prompt_mid.contains(":OLD_TAIL"));

        let long_latest = labeled("LONG_HEAD:", 'c', ":FINAL_REC", 5_200);
        let (prompt_long, has_history) = build_native_fallback_prompt(
            vec![
                json!({"id": 1, "role": "lead", "content": older}),
                json!({"id": 2, "role": "lead", "content": long_latest}),
            ],
            &[],
            "继续".into(),
            false,
        );
        assert!(has_history);
        assert!(prompt_long.contains("LONG_HEAD:"));
        assert!(prompt_long.contains("\n...[已截断]...\n"));
        assert!(prompt_long.contains(":FINAL_REC"));
        assert!(!prompt_long.contains(":OLD_TAIL"));

        let (prompt_compact, has_history) = build_native_fallback_prompt(
            vec![
                json!({"id": 1, "role": "lead", "content": older}),
                json!({"id": 2, "role": "lead", "content": long_latest}),
            ],
            &[],
            "继续".into(),
            true,
        );
        assert!(has_history);
        assert!(prompt_compact.contains("LONG_HEAD:"));
        assert!(prompt_compact.contains("\n...[已截断]...\n"));
        assert!(prompt_compact.contains(":FINAL_REC"));
        assert!(!prompt_compact.contains(":OLD_TAIL"));
        let history_part = prompt_compact.strip_suffix("\n\n继续").unwrap();
        let body = history_part.strip_prefix("近期对话历史：\n").unwrap();
        assert_eq!(
            body.chars().count(),
            "助手：".chars().count() * 2 + 1 + NATIVE_COMPACT_HISTORY_TOTAL_CHARS
        );
    }

    #[test]
    fn prepare_native_direct_exempts_latest_non_user_from_sql_truncation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let st = State::open(tmp.path())?;
        let older = labeled("OLD_NATIVE:", 'a', ":OLD_NATIVE_TAIL", 5_200);
        let latest = labeled("LATEST_NATIVE:", 'b', ":LATEST_NATIVE_REC", 5_200);
        let source = st.write("root", |db| {
            db.execute("INSERT INTO projects VALUES('root')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,read_only,analyzing,analysis)
                 VALUES('native','root','','main','base',1,1,'tok')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('native','lead',?)",
                [&older],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('native','user','追问')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('native','assistant',?)",
                [&latest],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('native','user','按推荐来')",
                [],
            )?;
            Ok(db.last_insert_rowid())
        })?;

        let make_analysis = || Analysis {
            st: Arc::clone(&st),
            session: "native".into(),
            root: "root".into(),
            token: "tok".into(),
            source,
            kind: Arc::new(AnalysisKind::Normal),
            cancel: Cancellation::default(),
            provider_session: Session::default(),
            repair_conflicts: None,
        };

        let normal = make_analysis().prepare_native_direct(None)?;
        let PreparedMode::NativeDirect {
            prompt: normal_prompt,
            sync_mode: normal_mode,
        } = normal.mode
        else {
            anyhow::bail!("expected native direct mode");
        };
        assert_eq!(normal_mode, "fallback");
        assert!(normal_prompt.contains("LATEST_NATIVE:"));
        assert!(normal_prompt.contains("\n...[已截断]...\n"));
        assert!(normal_prompt.contains(":LATEST_NATIVE_REC"));
        assert!(normal_prompt.contains("OLD_NATIVE:"));
        assert!(!normal_prompt.contains(":OLD_NATIVE_TAIL"));

        let compact = make_analysis().prepare_native_direct(Some(provider::Recovery::Compact))?;
        let PreparedMode::NativeDirect {
            prompt: compact_prompt,
            sync_mode: compact_mode,
        } = compact.mode
        else {
            anyhow::bail!("expected native direct mode");
        };
        assert_eq!(compact_mode, "fallback");
        assert!(compact_prompt.contains("LATEST_NATIVE:"));
        assert!(compact_prompt.contains("\n...[已截断]...\n"));
        assert!(compact_prompt.contains(":LATEST_NATIVE_REC"));
        assert!(!compact_prompt.contains(":OLD_NATIVE_TAIL"));
        assert!(compact_prompt.chars().count() < normal_prompt.chars().count());
        Ok(())
    }

    #[test]
    fn prepare_native_direct_includes_recent_completed_task_summaries_and_skips_when_resuming()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let st = State::open(tmp.path())?;
        let long_direct_summary = labeled("DIRECT_HEAD:", 'd', ":DIRECT_TAIL", 500);
        let source = st.write("root", |db| {
            db.execute("INSERT INTO projects VALUES('root')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,read_only,analyzing,analysis)
                 VALUES('native_tasks','root','','main','base',1,1,'tok')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('native_tasks','user','帮我调研并修改')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('native_tasks','lead','已派发只读和直改任务')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('native_tasks','user','切回原生对话后总结一下')",
                [],
            )?;
            let source = db.last_insert_rowid();

            let ro_def = json!({"key":"audit","title":"只读调研","delivery":"调研","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null,"workspace":"readonly"});
            let direct_def = json!({"key":"patch","title":"原地修复","delivery":"修改","dependsOn":["audit"],"paths":["a.rs"],"reusePaths":[],"reuseAttempt":null,"workspace":"direct"});
            let old_def = json!({"key":"superseded","title":"旧任务","delivery":"旧","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null,"workspace":"direct"});
            let failed_def = json!({"key":"broken","title":"失败任务","delivery":"失败","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null,"workspace":"direct"});
            let blank_def = json!({"key":"blank","title":"空摘要","delivery":"空","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null,"workspace":"readonly"});

            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled)
                 VALUES('t_ro','native_tasks','audit',?1,0,'artifact_ready',1),
                       ('t_direct','native_tasks','patch',?2,1,'artifact_ready',1),
                       ('t_old','native_tasks','superseded',?3,2,'artifact_ready',0),
                       ('t_failed','native_tasks','broken',?4,3,'failed',1),
                       ('t_blank','native_tasks','blank',?5,4,'artifact_ready',1)",
                params![
                    ro_def.to_string(),
                    direct_def.to_string(),
                    old_def.to_string(),
                    failed_def.to_string(),
                    blank_def.to_string(),
                ],
            )?;
            db.execute(
                "INSERT INTO timeline(requirement,task,attempt,at,event)
                 VALUES('native_tasks','t_ro','a1',1,?1),
                       ('native_tasks','t_ro','a2',2,?2),
                       ('native_tasks','t_direct','a3',3,?3),
                       ('native_tasks','t_old','a4',4,?4),
                       ('native_tasks','t_failed','a5',5,?5),
                       ('native_tasks','t_blank','a6',6,?6)",
                params![
                    json!({"kind":"summary","text":"过期的调研结论"}).to_string(),
                    json!({"kind":"summary","text":"最新调研结论：发现模式切换限制"}).to_string(),
                    json!({"kind":"summary","text":long_direct_summary}).to_string(),
                    json!({"kind":"summary","text":"被替换任务摘要"}).to_string(),
                    json!({"kind":"summary","text":"失败任务摘要"}).to_string(),
                    json!({"kind":"summary","text":" \n\t "}).to_string(),
                ],
            )?;
            Ok(source)
        })?;

        let make_analysis = || Analysis {
            st: Arc::clone(&st),
            session: "native_tasks".into(),
            root: "root".into(),
            token: "tok".into(),
            source,
            kind: Arc::new(AnalysisKind::Normal),
            cancel: Cancellation::default(),
            provider_session: Session::default(),
            repair_conflicts: None,
        };

        let normal = make_analysis().prepare_native_direct(None)?;
        let PreparedMode::NativeDirect {
            prompt: normal_prompt,
            sync_mode: normal_mode,
        } = normal.mode
        else {
            anyhow::bail!("expected native direct mode");
        };
        assert_eq!(normal_mode, "fallback");
        assert!(normal_prompt.contains("近期对话历史：\n"));
        assert!(normal_prompt.contains("近期已完成任务摘要：\n"));
        let ro_pos = normal_prompt
            .find("- [readonly] 只读调研（audit）：最新调研结论：发现模式切换限制")
            .context("missing readonly summary")?;
        let direct_pos = normal_prompt
            .find("- [direct] 原地修复（patch）：DIRECT_HEAD:")
            .context("missing direct summary")?;
        assert!(ro_pos < direct_pos, "completed summaries should stay chronological");
        assert!(normal_prompt.contains("...[已截断]"));
        assert!(!normal_prompt.contains(":DIRECT_TAIL"));
        assert!(!normal_prompt.contains("过期的调研结论"));
        assert!(!normal_prompt.contains("被替换任务摘要"));
        assert!(!normal_prompt.contains("失败任务摘要"));
        assert!(!normal_prompt.contains("空摘要"));
        assert!(normal_prompt.ends_with("\n\n切回原生对话后总结一下"));

        let compact = make_analysis().prepare_native_direct(Some(provider::Recovery::Compact))?;
        let PreparedMode::NativeDirect {
            prompt: compact_prompt,
            sync_mode: compact_mode,
        } = compact.mode
        else {
            anyhow::bail!("expected native direct mode");
        };
        assert_eq!(compact_mode, "fallback");
        assert!(compact_prompt.contains("近期已完成任务摘要：\n"));
        assert!(compact_prompt.contains("最新调研结论：发现模式切换限制"));
        assert!(compact_prompt.chars().count() < normal_prompt.chars().count());

        let thread_id = uuid::Uuid::new_v4().to_string();
        st.write_silent(|db| {
            storage::commit(
                db,
                "native_tasks",
                "tok",
                &storage::CoordinatorState {
                    provider: "codex".into(),
                    model: None,
                    thread: thread_id,
                    protocol_version: session::NATIVE_DIRECT_PROTOCOL_VERSION,
                    last_message_id: source - 1,
                    context_snapshot: json!({}),
                    valid: true,
                },
            )?;
            Ok(())
        })?;
        let resumed = make_analysis().prepare_native_direct(None)?;
        let PreparedMode::NativeDirect {
            prompt: resumed_prompt,
            sync_mode: resumed_mode,
        } = resumed.mode
        else {
            anyhow::bail!("expected native direct mode");
        };
        assert_eq!(resumed_mode, "resume");
        assert_eq!(resumed_prompt, "切回原生对话后总结一下");
        Ok(())
    }

    struct CaptureBoardHook {
        events: Arc<std::sync::Mutex<Vec<board::BoardEvent>>>,
    }

    impl board::BoardEventHook for CaptureBoardHook {
        fn on_board_event(&self, _st: &Arc<State>, event: board::BoardEvent) {
            self.events
                .lock()
                .expect("board events lock poisoned")
                .push(event);
        }
    }

    #[test]
    fn enqueue_board_escalation_enforces_cooldown_cap_dedup_queueing_and_ephemeral_thread()
    -> Result<()> {
        use std::sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen_ctxs = Arc::new(Mutex::new(Vec::<Value>::new()));
        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let calls = Arc::clone(&calls);
            let seen_ctxs = Arc::clone(&seen_ctxs);
            Arc::get_mut(&mut st)
                .expect("fresh state is unique")
                .agent
                .mock = Some(Box::new(move |_, invocation, _| {
                let ctx: Value = serde_json::from_str(
                    invocation.prompt.lines().last().context("context")?,
                )?;
                seen_ctxs.lock().unwrap().push(ctx.clone());
                let idx = calls.fetch_add(1, Ordering::SeqCst) + 1;
                let trigger_post_id = ctx["escalation"]["postId"].as_i64();
                Ok(json!({
                    "intent": "reply",
                    "title": "升级裁决",
                    "message": format!("第 {idx} 次裁决已发布"),
                    "question": null,
                    "targetTaskId": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "cancelTasks": [],
                    "tasks": [],
                    "boardPosts": [{
                        "kind": "decision",
                        "body": format!("裁决 #{idx}"),
                        "mentions": ["worker-a"],
                        "replyTo": trigger_post_id,
                        "supersedes": null,
                        "pinned": false
                    }]
                })
                .to_string())
            }));
        }

        let captured_events = Arc::new(Mutex::new(Vec::new()));
        st.set_board_event_hook(Arc::new(CaptureBoardHook {
            events: Arc::clone(&captured_events),
        }));

        let (p1_id, p2_id, p3_id, p4_id, p5_id, saved_thread) = st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
                 VALUES('s_esc',?,'测试升级','running',1,'main','')",
                [&root],
            )?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only)
                 VALUES('s_ro',?,'原生','draft',0,'main','',1)",
                [&root],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state)
                 VALUES('t_a','s_esc','worker-a',?1,0,'running')",
                [json!({
                    "key": "worker-a",
                    "title": "任务A",
                    "delivery": "交付A",
                    "dependsOn": [],
                    "paths": [],
                    "reusePaths": [],
                    "reuseAttempt": null,
                    "workspace": "readonly"
                })
                .to_string()],
            )?;
            let thread = uuid::Uuid::new_v4().to_string();
            db.execute(
                "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
                 VALUES('s_esc','codex',NULL,?1,?2,0,'{}',1)",
                params![thread, PROTOCOL_VERSION],
            )?;
            let limits = board::BoardCircuitLimits::default();
            let mut ids = Vec::new();
            for i in 1..=5 {
                let post = board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s_esc".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Worker,
                        author_task_id: Some("t_a".into()),
                        author_key: "worker-a".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Question,
                        body: format!("需要裁决 #{i}"),
                        mentions: vec!["coordinator".into()],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &limits,
                )?;
                ids.push(post.id);
            }
            Ok((ids[0], ids[1], ids[2], ids[3], ids[4], thread))
        })?;

        // Invalid inputs fail with Err; read-only session returns Ok(false).
        assert!(enqueue_board_escalation(&st, &root, "s_esc", "   ", None).is_err());
        assert!(enqueue_board_escalation(&st, &root, "s_esc", "mention", Some(999_999)).is_err());
        assert!(!enqueue_board_escalation(&st, &root, "s_ro", "mention", None)?);

        // 1st escalation starts immediately, emits BoardEvent::PostCreated, and preserves coordinator_threads.
        assert!(enqueue_board_escalation(
            &st,
            &root,
            "s_esc",
            "mention",
            Some(p1_id),
        )?);
        st.drain("s_esc");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            seen_ctxs.lock().unwrap()[0]["escalation"]["trigger"],
            "mention"
        );
        assert_eq!(seen_ctxs.lock().unwrap()[0]["escalation"]["postId"], p1_id);
        assert_eq!(
            captured_events.lock().unwrap().len(),
            1,
            "expected BoardEvent::PostCreated from coordinator escalation"
        );
        st.read(|db| {
            let preserved = storage::load(db, "s_esc")?.context("coordinator thread lost")?;
            assert_eq!(preserved.thread, saved_thread);
            assert!(preserved.valid);
            Ok(())
        })?;

        // Duplicate post_id in same rev is suppressed; immediate second escalation is suppressed by cooldown.
        assert!(!enqueue_board_escalation(
            &st,
            &root,
            "s_esc",
            "mention",
            Some(p1_id),
        )?);
        assert!(!enqueue_board_escalation(
            &st,
            &root,
            "s_esc",
            "mention",
            Some(p2_id),
        )?);

        // Backdate timeline timestamps to expire cooldown, then run 2nd and 3rd escalations up to cap.
        let expire_cooldown = || -> Result<()> {
            st.write_silent(|db| {
                db.execute(
                    "UPDATE timeline SET at = at - ?1
                     WHERE requirement = 's_esc' AND json_extract(event,'$.kind') = 'board_escalation'",
                    [BOARD_ESCALATION_COOLDOWN_MS + 1_000],
                )?;
                Ok(())
            })
        };
        expire_cooldown()?;
        assert!(enqueue_board_escalation(
            &st,
            &root,
            "s_esc",
            "watchdog_l2",
            Some(p2_id),
        )?);
        st.drain("s_esc");
        expire_cooldown()?;
        assert!(enqueue_board_escalation(
            &st,
            &root,
            "s_esc",
            "mention",
            Some(p3_id),
        )?);
        st.drain("s_esc");
        assert_eq!(calls.load(Ordering::SeqCst), BOARD_ESCALATION_MAX_PER_REV);

        // 4th escalation in same rev hits per-rev cap even after cooldown expires.
        expire_cooldown()?;
        assert!(!enqueue_board_escalation(
            &st,
            &root,
            "s_esc",
            "mention",
            Some(p4_id),
        )?);

        // Bumping rev resets cap & cooldown; busy session queues one escalation and drains via next_pending_analysis.
        st.write_silent(|db| {
            db.execute(
                "UPDATE sessions SET rev=2, analyzing=1, analysis='busy-tok' WHERE id='s_esc'",
                [],
            )?;
            Ok(())
        })?;
        assert!(enqueue_board_escalation(
            &st,
            &root,
            "s_esc",
            "mention",
            Some(p4_id),
        )?);
        // Second queued escalation in same busy window is deduplicated/suppressed.
        assert!(!enqueue_board_escalation(
            &st,
            &root,
            "s_esc",
            "watchdog_l2",
            Some(p5_id),
        )?);
        assert_eq!(calls.load(Ordering::SeqCst), BOARD_ESCALATION_MAX_PER_REV);

        // Releasing analyzing and invoking next_pending_analysis executes the queued escalation.
        st.write_silent(|db| {
            db.execute(
                "UPDATE sessions SET analyzing=0, analysis=NULL WHERE id='s_esc'",
                [],
            )?;
            Ok(())
        })?;
        next_pending_analysis(&st, "s_esc", &root)?;
        st.drain("s_esc");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            BOARD_ESCALATION_MAX_PER_REV + 1
        );
        Ok(())
    }

    #[test]
    fn board_escalation_supports_intervene_task_change_clarify_and_forbids_merge() -> Result<()> {
        use std::sync::Mutex;

        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let scripted = Arc::new(Mutex::new(std::collections::VecDeque::<Value>::new()));
        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let scripted = Arc::clone(&scripted);
            Arc::get_mut(&mut st)
                .expect("fresh state is unique")
                .agent
                .mock = Some(Box::new(move |_, invocation, _| {
                if invocation.schema.is_some() {
                    let answer = scripted
                        .lock()
                        .unwrap()
                        .pop_front()
                        .context("missing scripted escalation answer")?;
                    return Ok(answer.to_string());
                }
                let source_line = invocation
                    .prompt
                    .lines()
                    .rev()
                    .nth(1)
                    .and_then(|line| line.strip_prefix("派工来源 "));
                if let Some(source_line) = source_line
                    && let Ok(source) = serde_json::from_str::<Value>(source_line)
                    && let Some(ids) = source["correctionIds"].as_array()
                    && !ids.is_empty()
                {
                    let reports: Vec<_> = ids
                        .iter()
                        .map(|id| {
                            json!({"id": id, "status": "applied", "summary": "已按升级指令处理"})
                        })
                        .collect();
                    return Ok(format!(
                        "worker 已收到升级指令并完成\n---CORRECTIONS---\n{}",
                        Value::Array(reports)
                    ));
                }
                Ok("worker 已收到升级指令并完成".into())
            }));
        }

        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
                 VALUES('s_act',?,'升级动作测试','running',1,'main','','cand-sha')",
                [&root],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s_act','user','初始需求')",
                [],
            )?;
            let src = db.last_insert_rowid();
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES('t_sleep','s_act',?1,'sleeper',?2,0,'sleeping')",
                params![
                    src,
                    json!({
                        "key": "sleeper",
                        "title": "休眠任务",
                        "delivery": "等待裁决",
                        "dependsOn": [],
                        "paths": [],
                        "reusePaths": [],
                        "reuseAttempt": null,
                        "workspace": "readonly"
                    })
                    .to_string()
                ],
            )?;
            board::record_sleep_intent(
                db,
                &board::BoardSleepInput {
                    requirement: "s_act".into(),
                    task_id: "t_sleep".into(),
                    after_post_id: Some(0),
                    reason: "等待协调员决定".into(),
                    wait_for: vec!["coordinator".into()],
                },
            )?;
            Ok(())
        })?;

        let expire_cooldown = |st: &Arc<State>| -> Result<()> {
            st.write_silent(|db| {
                db.execute(
                    "UPDATE timeline SET at = at - ?1
                     WHERE requirement = 's_act' AND json_extract(event,'$.kind') = 'board_escalation'",
                    [BOARD_ESCALATION_COOLDOWN_MS + 1_000],
                )?;
                Ok(())
            })
        };

        // 1. Intervene wakes sleeping task, clears sleep cursor, leaves user message intact, and publishes board decision.
        scripted.lock().unwrap().push_back(json!({
            "intent": "intervene",
            "targetTaskId": "t_sleep",
            "title": "唤醒任务",
            "message": "按新协议继续执行",
            "question": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "tasks": [],
            "boardPosts": [{
                "kind": "contract",
                "body": "升级后契约",
                "mentions": ["sleeper"],
                "replyTo": null,
                "supersedes": null,
                "pinned": true
            }]
        }));
        assert!(enqueue_board_escalation(&st, &root, "s_act", "watchdog_l2", None)?);
        st.drain("s_act");
        st.read(|db| {
            let cursor = board::cursor(db, "s_act", "t_sleep")?;
            assert!(cursor.is_none_or(|c| !c.is_sleeping()));
            let user_msg = one(
                db,
                "SELECT target_task_id, delivery_status FROM messages WHERE requirement='s_act' AND role='user' LIMIT 1",
                [],
            )?;
            assert!(user_msg["target_task_id"].is_null());
            assert!(user_msg["delivery_status"].is_null());
            assert_eq!(board::active_contracts(db, "s_act")?.len(), 1);
            let task = one(db, "SELECT state FROM tasks WHERE id='t_sleep'", [])?;
            assert_eq!(task["state"], "artifact_ready");
            Ok(())
        })?;

        // 2. Execute adds a new task and cancels an old one with valid FK source.
        expire_cooldown(&st)?;
        scripted.lock().unwrap().push_back(json!({
            "intent": "execute",
            "targetTaskId": null,
            "title": "增撤任务",
            "message": "替换为新任务",
            "question": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": ["t_sleep"],
            "tasks": [{
                "key": "replacement",
                "title": "替代任务",
                "delivery": "完成剩余核查",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            }],
            "boardPosts": []
        }));
        assert!(enqueue_board_escalation(&st, &root, "s_act", "watchdog_l2", None)?);
        st.drain("s_act");
        st.read(|db| {
            let old = one(db, "SELECT enabled,state FROM tasks WHERE id='t_sleep'", [])?;
            assert_eq!(old["enabled"], 0);
            assert_eq!(old["state"], "superseded");
            let added = one(
                db,
                "SELECT state,source FROM tasks WHERE requirement='s_act' AND plan_key='replacement'",
                [],
            )?;
            assert_eq!(added["state"], "artifact_ready");
            assert!(added["source"].as_i64().is_some_and(|id| id > 0));
            Ok(())
        })?;

        // 3. Clarify escalates to human user and sets session question.
        expire_cooldown(&st)?;
        scripted.lock().unwrap().push_back(json!({
            "intent": "clarify",
            "targetTaskId": null,
            "title": "请用户确认",
            "message": "需要确认兼容策略",
            "question": {
                "mode": "single",
                "prompt": "请选择协议版本",
                "options": ["仅支持 v6", "先暂停"],
                "recommendedIndex": 0,
                "recommendation": "与当前重构一致"
            },
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "tasks": [],
            "boardPosts": [{
                "kind": "notice",
                "body": "已转问用户确认协议版本",
                "mentions": [],
                "replyTo": null,
                "supersedes": null,
                "pinned": false
            }]
        }));
        assert!(enqueue_board_escalation(&st, &root, "s_act", "mention", None)?);
        st.drain("s_act");
        st.read(|db| {
            let sess = crate::repo::session(db, "s_act")?;
            assert_eq!(sess["question"]["prompt"], "请选择协议版本");
            Ok(())
        })?;

        // 4. Attempting merge in BoardEscalation is strictly rejected.
        expire_cooldown(&st)?;
        st.write_silent(|db| {
            db.execute(
                "UPDATE sessions SET state='artifact_ready', question=NULL WHERE id='s_act'",
                [],
            )?;
            Ok(())
        })?;
        scripted.lock().unwrap().push_back(json!({
            "intent": "merge",
            "targetTaskId": null,
            "title": "禁止自动合并",
            "message": "尝试自动合并",
            "question": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "tasks": [],
            "boardPosts": []
        }));
        assert!(enqueue_board_escalation(&st, &root, "s_act", "watchdog_l2", None)?);
        st.drain("s_act");
        st.read(|db| {
            let sess = crate::repo::session(db, "s_act")?;
            assert_eq!(sess["state"], "artifact_ready");
            assert!(
                sess["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("公告板升级处理失败"))
            );
            Ok(())
        })?;
        Ok(())
    }
}
