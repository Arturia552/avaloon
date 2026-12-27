//! Controlled read-only board escalation queueing and rate-limiting (`@coordinator` & Watchdog L2).

use super::{analyze, board, board_escalation_eligible, log};
use crate::{
    State,
    repo::AnalysisKind,
    state::{id, now},
};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::json;
use std::sync::Arc;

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
        let r = crate::repo::session(db, session_id)?;
        ensure!(r["root"] == root, "会话不属于此仓库");
        if let Some(pid) = post_id {
            ensure!(
                board::post_exists(db, session_id, pid)?,
                "升级触发的公告板帖子不存在或不属于当前会话"
            );
        }
        if !board_escalation_eligible(&r) {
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
