//! Controlled read-only board escalation queueing and rate-limiting.

use super::{board, board_escalation_eligible, log, next_pending_analysis_with_native_queue};
use crate::{
    State,
    repo::{AnalysisKind, session, watchdog},
    state::now,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) const BOARD_ESCALATION_COOLDOWN_MS: i64 = 15_000;
const BOARD_ESCALATION_MAX_PER_REV: i64 = 2;
const WATCHDOG_L2: &str = "watchdog_l2";

fn active_issue(
    db: &Connection,
    s: &str,
    rev: i64,
    trigger: &str,
    post_id: Option<i64>,
) -> Result<Option<(String, Option<board::BoardPostKind>)>> {
    let Some(pid) = post_id else {
        return Ok((trigger == WATCHDOG_L2).then(|| (trigger.to_owned(), None)));
    };
    let Some(post) = board::get_post(db, s, pid)? else {
        return Ok(None);
    };
    if post.rev != rev
        || db
            .prepare_cached("SELECT 1 FROM board_posts WHERE requirement=? AND supersedes=?")?
            .exists(params![s, pid])?
    {
        return Ok(None);
    }
    let blocker = match trigger {
        "mention" if post.requests_arbitration() => {
            let worker = post.author_kind == board::BoardAuthorKind::Worker;
            (worker && post.kind == board::BoardPostKind::Blocker).then_some(pid)
        }
        WATCHDOG_L2 | "circuit_breaker"
            if post.author_kind == board::BoardAuthorKind::System
                && post.kind == board::BoardPostKind::Blocker =>
        {
            post.reply_to
        }
        _ => return Ok(None),
    };
    if let Some(id) = blocker {
        return Ok(board::active_worker_blockers(db, s)?
            .iter()
            .any(|p| p.id == id)
            .then(|| (format!("post:{id}"), Some(post.kind))));
    }
    if let Some(task) = post.author_task_id.as_deref()
        && !db
            .prepare_cached(
                "SELECT 1 FROM tasks WHERE requirement=? AND id=? AND enabled=1 AND state!='artifact_ready'",
            )?
            .exists(params![s, task])?
    {
        return Ok(None);
    }
    if post.kind == board::BoardPostKind::Question
        && db
            .prepare_cached(
                "SELECT 1 FROM board_posts a
                 WHERE a.requirement=? AND a.reply_to=? AND a.kind IN ('answer','decision','contract')
                   AND NOT EXISTS (SELECT 1 FROM board_posts n
                                   WHERE n.requirement=a.requirement AND n.supersedes=a.id)",
            )?
            .exists(params![s, pid])?
    {
        return Ok(None);
    }
    Ok(Some((format!("post:{pid}"), Some(post.kind))))
}

fn enqueue_board_escalation_with(
    st: &Arc<State>,
    root: &str,
    session_id: &str,
    trigger: &str,
    post_id: Option<i64>,
    cooldown_ms: i64,
    max_per_rev: i64,
) -> Result<bool> {
    let trigger = trigger.trim();
    let l2 = trigger == WATCHDOG_L2;
    let limit = if l2 { 1 } else { max_per_rev };
    let gate = st.gate("session", session_id);
    let guard = gate.lock().expect("session lock poisoned");
    let accepted = st.write(root, |db| {
        let r = session(db, session_id)?;
        ensure!(r["root"] == root, "会话不属于此仓库");
        if !board_escalation_eligible(&r) {
            return Ok(None);
        }
        let rev = r["rev"].as_i64().context("缺少会话版本")?;
        let Some((key, post_kind)) = active_issue(db, session_id, rev, trigger, post_id)? else {
            return Ok(None);
        };
        let (count, last_at): (i64, Option<i64>) = db.query_row(
            "SELECT count(*), max(at) FROM timeline
             WHERE requirement = ?1 AND task IS NULL
               AND event->>'$.kind' = 'board_escalation' AND event->>'$.rev' = ?2
               AND (event->>'$.trigger' = 'watchdog_l2') = ?3
               AND event->>'$.status' IN ('queued', 'running', 'completed', 'failed', 'cancelled')",
            params![session_id, rev, l2],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if count >= limit
            || (!l2 && last_at.is_some_and(|last| now().saturating_sub(last) < cooldown_ms))
        {
            return Ok(None);
        }

        let existing = db.query_row(
            "SELECT id, event->>'$.status' FROM timeline
             WHERE requirement=?1 AND task IS NULL AND event->>'$.kind'='board_escalation'
               AND event->>'$.rev'=?2 AND coalesce(event->>'$.issueKey', 'post:' || (event->>'$.postId'))=?3
               AND (event->>'$.status' IN ('queued','running')
                    OR (event->>'$.status'='completed' AND ?4=0))
             LIMIT 1",
            params![session_id, rev, key, l2],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        ).optional()?;
        let event = json!({
            "kind": "board_escalation",
            "rev": rev,
            "trigger": trigger,
            "category": if l2 { WATCHDOG_L2 } else { "regular" },
            "issueKey": key,
            "postId": post_id,
            "postKind": post_kind,
            "status": "queued",
        });
        if let Some((id, status)) = existing {
            if !l2 || status != "queued" {
                return Ok(None);
            }
            // Promote a pending worker blocker to L2 without scheduling a second turn.
            db.execute("UPDATE timeline SET event=? WHERE id=?", params![event, id])?;
        } else {
            log(db, session_id, None, None, &event)?;
        }
        Ok(Some(r["analyzing"] == 0))
    })?;
    drop(guard);
    let Some(idle) = accepted else {
        return Ok(false);
    };
    if idle {
        next_pending_analysis_with_native_queue(st, session_id, root, true)?;
    }
    Ok(true)
}

pub(in crate::repo) fn next_board_escalation(
    st: &State,
    db: &Connection,
    root: &str,
    s: &str,
    r: &Value,
) -> Result<Option<AnalysisKind>> {
    let queued: Vec<(i64, Value)> = db
        .prepare_cached(
            "SELECT id, event FROM timeline
             WHERE requirement=? AND task IS NULL AND event->>'$.kind'='board_escalation'
               AND event->>'$.status'='queued'
             ORDER BY CASE
                 WHEN event->>'$.trigger'='watchdog_l2' THEN 0
                 WHEN event->>'$.postKind'='blocker' THEN 1
                 ELSE 2
             END, id ASC",
        )?
        .query_map([s], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let rev = r["rev"].as_i64().context("缺少会话版本")?;
    for (event_id, event) in queued {
        let trigger = event["trigger"].as_str().unwrap_or_default();
        let post_id = event["postId"].as_i64();
        let mut active = board_escalation_eligible(r)
            && event["rev"] == rev
            && active_issue(db, s, rev, trigger, post_id)?.is_some();
        if active
            && trigger == WATCHDOG_L2
            && let Some(pid) = post_id
        {
            active = watchdog::queued_incident_active(st, db, root, s, pid)?;
        }
        if active {
            return Ok(Some(AnalysisKind::BoardEscalation {
                trigger: trigger.to_owned(),
                post_id,
                event_id,
            }));
        }
        db.execute(
            "UPDATE timeline SET event=json_set(event, '$.status', 'skipped') WHERE id=?",
            [event_id],
        )?;
    }
    Ok(None)
}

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
