use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CoordinatorState {
    pub provider: String,
    pub model: Option<String>,
    pub thread: String,
    pub protocol_version: i64,
    pub last_message_id: i64,
    pub context_snapshot: Value,
    pub valid: bool,
}

pub(crate) fn load(db: &Connection, session: &str) -> Result<Option<CoordinatorState>> {
    Ok(db
        .query_row(
            "SELECT provider,model,thread,protocol_version,last_message_id,context_snapshot,valid
             FROM coordinator_threads WHERE session_id=?",
            [session],
            |r| {
                Ok(CoordinatorState {
                    provider: r.get(0)?,
                    model: r.get(1)?,
                    thread: r.get(2)?,
                    protocol_version: r.get(3)?,
                    last_message_id: r.get(4)?,
                    context_snapshot: r.get(5)?,
                    valid: r.get(6)?,
                })
            },
        )
        .optional()?)
}

// Keep the new thread reclaimable across a crash, without acknowledging any input.
pub(super) fn opened(
    db: &Connection,
    session: &str,
    analysis: &str,
    provider: &str,
    thread: &str,
) -> Result<bool> {
    Ok(db.execute(
        "INSERT INTO coordinator_threads(session_id,provider,thread,protocol_version,
                                         last_message_id,context_snapshot,valid)
         SELECT id,?3,?4,0,0,'{}',0 FROM sessions WHERE id=?1 AND analyzing=1 AND analysis=?2",
        params![session, analysis, provider, thread],
    )? == 1)
}

// Commit in the decision transaction before clearing sessions.analysis.
pub(crate) fn commit(
    db: &Connection,
    session: &str,
    analysis: &str,
    state: &CoordinatorState,
) -> Result<bool> {
    Ok(db.execute(
        "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,
                                         last_message_id,context_snapshot,valid)
         SELECT id,?3,?4,?5,?6,?7,?8,?9 FROM sessions WHERE id=?1 AND analyzing=1 AND analysis=?2
         ON CONFLICT(session_id) DO UPDATE SET
            provider=excluded.provider,model=excluded.model,thread=excluded.thread,
            protocol_version=excluded.protocol_version,last_message_id=excluded.last_message_id,
            context_snapshot=excluded.context_snapshot,valid=excluded.valid",
        params![
            session,
            analysis,
            state.provider,
            state.model,
            state.thread,
            state.protocol_version,
            state.last_message_id,
            state.context_snapshot.to_string(),
            state.valid,
        ],
    )? == 1)
}

pub(crate) fn invalidate(db: &Connection, session: &str, analysis: &str) -> Result<bool> {
    Ok(db.execute(
        "UPDATE coordinator_threads SET valid=0 WHERE session_id=?1
         AND EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND analyzing=1 AND analysis=?2)",
        params![session, analysis],
    )? == 1)
}

pub(crate) fn discard_unconfirmed(
    db: &Connection,
    session: &str,
    analysis: &str,
) -> Result<Option<(String, String)>> {
    if db
        .prepare("SELECT 1 FROM coordinator_threads WHERE session_id=? AND valid=0")?
        .exists([session])?
    {
        return delete(db, session, Some(analysis));
    }
    Ok(None)
}

// Only session teardown can reclaim a thread without an active analysis.
pub(crate) fn delete(
    db: &Connection,
    session: &str,
    analysis: Option<&str>,
) -> Result<Option<(String, String)>> {
    let removed = db
        .query_row(
            "DELETE FROM coordinator_threads WHERE session_id=?1 AND EXISTS(
                SELECT 1 FROM sessions WHERE id=?1 AND
                ((analyzing=1 AND analysis=?2) OR (state='deleting' AND ?2 IS NULL)))
             RETURNING provider,thread",
            params![session, analysis],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((provider, thread)) = &removed {
        db.execute(
            "DELETE FROM coordinator_usage WHERE session_id=? AND provider=? AND thread=?",
            params![session, provider, thread],
        )?;
    }
    Ok(removed)
}

pub(crate) fn reset_idle(
    db: &Connection,
    session: &str,
) -> Result<Option<(String, String)>> {
    let removed = db
        .query_row(
            "DELETE FROM coordinator_threads WHERE session_id=?1
             AND EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND analyzing=0)
             RETURNING provider,thread",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    db.execute(
        "DELETE FROM coordinator_usage WHERE session_id=?1
         AND EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND analyzing=0)",
        [session],
    )?;
    Ok(removed)
}

pub(crate) fn reset_for_handoff(
    db: &Connection,
    session: &str,
) -> Result<Option<(String, String)>> {
    db.execute(
        "DELETE FROM coordinator_usage WHERE session_id=?",
        [session],
    )?;
    Ok(db
        .query_row(
            "DELETE FROM coordinator_threads WHERE session_id=? RETURNING provider,thread",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

pub(crate) fn load_usage(
    db: &Connection,
    session: &str,
    provider: &str,
    thread: &str,
) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT usage FROM coordinator_usage WHERE session_id=? AND provider=? AND thread=?",
            params![session, provider, thread],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) fn save_usage(
    db: &Connection,
    session: &str,
    analysis: &str,
    provider: &str,
    thread: &str,
    usage: &Value,
) -> Result<bool> {
    Ok(db.execute(
        "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
         SELECT id,?3,?4,?5 FROM sessions WHERE id=?1 AND analyzing=1 AND analysis=?2
         ON CONFLICT(session_id,provider,thread) DO UPDATE SET usage=excluded.usage",
        params![session, analysis, provider, thread, usage.to_string()],
    )? == 1)
}
