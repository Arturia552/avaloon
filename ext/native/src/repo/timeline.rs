use super::*;
use std::borrow::Cow;

/// Maximum UTF-8 character length persisted per `timeline_outputs` row.
pub(crate) const MAX_TIMELINE_OUTPUT_CHARS: usize = 512 * 1024;

const TRANSIENT_FULL_OUTPUT_KEY: &str = "_fullOutput";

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

fn truncate_timeline_output(text: &str, orig_chars: usize, max_chars: usize) -> Cow<'_, str> {
    if orig_chars <= max_chars {
        return Cow::Borrowed(text);
    }
    crate::prompts::truncate_head_tail_counted(text, max_chars).0
}

pub(crate) fn log(
    db: &Connection,
    s: &str,
    t: Option<&str>,
    attempt: Option<&str>,
    e: &Value,
) -> Result<()> {
    log_returning_id(db, s, t, attempt, e)?;
    Ok(())
}

pub(crate) fn log_returning_id(
    db: &Connection,
    s: &str,
    t: Option<&str>,
    attempt: Option<&str>,
    e: &Value,
) -> Result<i64> {
    log_with_output(db, s, t, attempt, e, None)
}

pub(crate) fn log_with_output(
    db: &Connection,
    s: &str,
    t: Option<&str>,
    attempt: Option<&str>,
    e: &Value,
    full_output: Option<&str>,
) -> Result<i64> {
    if e["kind"] == "turn_received" {
        return Ok(0);
    }

    let explicit_output = full_output.filter(|text| !text.is_empty());
    let has_transient_key = e
        .as_object()
        .is_some_and(|obj| obj.contains_key(TRANSIENT_FULL_OUTPUT_KEY));

    let mut owned_event: Option<Value> = None;
    let mut transient_output: Option<String> = None;

    if has_transient_key || explicit_output.is_some() {
        let mut cloned = e.clone();
        if let Some(obj) = cloned.as_object_mut()
            && let Some(raw) = obj.remove(TRANSIENT_FULL_OUTPUT_KEY)
            && let Some(text) = raw.as_str()
            && !text.is_empty()
        {
            transient_output = Some(text.to_owned());
        }
        owned_event = Some(cloned);
    }

    let chosen_output = explicit_output.or(transient_output.as_deref());
    let prepared_output = chosen_output.map(|text| {
        let orig_chars = text.chars().count();
        let stored = truncate_timeline_output(text, orig_chars, MAX_TIMELINE_OUTPUT_CHARS);
        (stored, orig_chars)
    });

    if let (Some((_, orig_chars)), Some(ev)) = (&prepared_output, owned_event.as_mut())
        && let Some(obj) = ev.as_object_mut()
    {
        obj.insert("hasFullOutput".into(), json!(true));
        let has_positive_chars = obj
            .get("fullOutputChars")
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0);
        if !has_positive_chars {
            obj.insert("fullOutputChars".into(), json!(*orig_chars));
        }
    }

    let stored_event = owned_event.as_ref().unwrap_or(e);
    let ts = now();
    db.prepare_cached("INSERT INTO timeline(requirement,task,attempt,at,event) VALUES(?,?,?,?,?)")?
        .execute(params![s, t, attempt, ts, stored_event])?;
    let inserted_id = db.last_insert_rowid();

    if let Some((stored_output, _)) = prepared_output {
        let kind = stored_event["kind"]
            .as_str()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .unwrap_or("unknown");
        db.prepare_cached(
            "INSERT INTO timeline_outputs(timeline_id,requirement,kind,content,created_at)
             VALUES(?,?,?,?,?)",
        )?
        .execute(params![inserted_id, s, kind, stored_output.as_ref(), ts])?;
    }

    if let Some(op) = stored_event["op"].as_str()
        && ((stored_event["kind"] == "reasoning" && op.starts_with("acp-reasoning-"))
            || (op.starts_with("codex:")
                && matches!(
                    stored_event["kind"].as_str(),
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
        .execute(params![
            s,
            t,
            attempt,
            stored_event["kind"].as_str(),
            op,
            inserted_id
        ])?;
    } else if stored_event["kind"] == "context_usage" {
        // Keep only the latest context_usage entry per (requirement, task, attempt).
        db.execute(
            "DELETE FROM timeline WHERE requirement=? AND task IS ? AND attempt IS ?
             AND json_extract(event,'$.kind')='context_usage' AND id < ?",
            params![s, t, attempt, inserted_id],
        )?;
    }
    Ok(inserted_id)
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
