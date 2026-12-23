use super::*;

pub(super) fn skip_agent_event(event: &Value) -> bool {
    matches!(
        event["kind"].as_str(),
        Some("acp" | "usage_request" | "usage_partial" | "session_title")
    )
}

pub(crate) fn sanitize_agent_event(event: &Value) -> Option<Value> {
    if skip_agent_event(event) {
        return None;
    }
    let mut cleaned = event.clone();
    if let Some(obj) = cleaned.as_object_mut() {
        obj.remove("update");
    }
    Some(cleaned)
}

pub(crate) fn log(
    db: &Connection,
    s: &str,
    t: Option<&str>,
    attempt: Option<&str>,
    e: &Value,
) -> Result<()> {
    if e["kind"] == "turn_received" {
        return Ok(());
    }
    db.prepare_cached("INSERT INTO timeline(requirement,task,attempt,at,event) VALUES(?,?,?,?,?)")?
        .execute(params![s, t, attempt, now(), e])?;
    let inserted_id = db.last_insert_rowid();
    if let Some(op) = e["op"].as_str()
        && ((e["kind"] == "reasoning" && op.starts_with("acp-reasoning-"))
            || (op.starts_with("codex:")
                && matches!(
                    e["kind"].as_str(),
                    Some("reasoning" | "commentary" | "partial_answer" | "plan")
                )))
    {
        // Keep the start timestamp and the newest cumulative text with a fresh cursor.
        db.prepare_cached(
            "DELETE FROM timeline WHERE id IN (
                 SELECT id FROM timeline WHERE requirement=? AND task IS ? AND attempt IS ?
                 AND json_extract(event,'$.kind') IN ('reasoning','commentary','partial_answer','plan')
                 AND json_extract(event,'$.kind')=? AND json_extract(event,'$.op')=?
                 AND id < ? ORDER BY id LIMIT -1 OFFSET 1
             )",
        )?
        .execute(params![s, t, attempt, e["kind"].as_str(), op, inserted_id])?;
    } else if e["kind"] == "context_usage" {
        // Keep only the latest context_usage entry per (requirement, task, attempt).
        db.execute(
            "DELETE FROM timeline WHERE requirement=? AND task IS ? AND attempt IS ?
             AND json_extract(event,'$.kind')='context_usage' AND id < ?",
            params![s, t, attempt, inserted_id],
        )?;
    }
    Ok(())
}

pub(super) fn log_context_usage(
    db: &Connection,
    s: &str,
    t: Option<&str>,
    attempt: Option<&str>,
    e: &Value,
    last_id: &mut Option<i64>,
) -> Result<()> {
    db.prepare_cached("INSERT INTO timeline(requirement,task,attempt,at,event) VALUES(?,?,?,?,?)")?
        .execute(params![s, t, attempt, now(), e])?;
    let inserted_id = db.last_insert_rowid();
    if let Some(prev) = last_id.replace(inserted_id) {
        db.prepare_cached("DELETE FROM timeline WHERE id=?")?
            .execute([prev])?;
    }
    Ok(())
}
pub(super) fn log_agent_event(
    st: &State,
    root: &str,
    s: &str,
    attempt: &str,
    event: &Value,
) -> Result<()> {
    let Some(cleaned) = sanitize_agent_event(event) else {
        return Ok(());
    };
    if matches!(
        cleaned["kind"].as_str(),
        Some("thread" | "usage" | "context_usage" | "turn_status")
    ) {
        st.write_silent(|db| log(db, s, None, Some(attempt), &cleaned))
    } else {
        st.write(root, |db| log(db, s, None, Some(attempt), &cleaned))
    }
}
