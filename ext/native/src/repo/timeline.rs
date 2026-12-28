use super::*;
use std::borrow::Cow;

/// Maximum UTF-8 character length persisted per `timeline_outputs` row.
pub(crate) const MAX_TIMELINE_OUTPUT_CHARS: usize = 512 * 1024;

const TRANSIENT_FULL_OUTPUT_KEY: &str = "_fullOutput";

pub(super) fn skip_agent_event(event: &Value) -> bool {
    matches!(
        event["kind"].as_str(),
        Some(
            "acp"
                | "usage_request"
                | "usage_partial"
                | "session_title"
                | "message_delta"
                | "message_reset"
        )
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
        prune_superseded_context_usage(db, s, t, attempt, inserted_id, stored_event)?;
    }
    Ok(inserted_id)
}

fn prune_superseded_context_usage(
    db: &Connection,
    s: &str,
    t: Option<&str>,
    attempt: Option<&str>,
    inserted_id: i64,
    event: &Value,
) -> Result<()> {
    let new_has_snapshot = event["usageSnapshot"].is_object();
    let new_is_usage_command = event["origin"].as_str() == Some("usage_command");
    let new_turn_id = event["turnId"].as_str().filter(|id| !id.trim().is_empty());
    // Keep context_usage isolated across rollover segments and protect interrupt usageSnapshots
    // and non-command usage_update records from being overwritten by weaker updates.
    db.prepare_cached(
        "DELETE FROM timeline
         WHERE requirement=?1 AND task IS ?2 AND attempt IS ?3
           AND json_extract(event,'$.kind')='context_usage'
           AND id < ?4
           AND id > coalesce((
               SELECT max(r.id) FROM timeline r
               WHERE r.requirement=?1 AND r.task IS ?2 AND r.attempt IS ?3
                 AND json_extract(r.event,'$.kind') IN ('worker_context_rollover','coordinator_context_rollover')
                 AND r.id < ?4
           ), 0)
           AND (NOT ?5 OR event->>'$.origin'='usage_command')
           AND (
               json_type(event,'$.usageSnapshot') IS NOT 'object'
               OR (
                   ?6
                   AND (
                       ?7 IS NULL
                       OR event->>'$.turnId' IS NULL
                       OR event->>'$.turnId' = ?7
                   )
               )
           )",
    )?
    .execute(params![
        s,
        t,
        attempt,
        inserted_id,
        new_is_usage_command,
        new_has_snapshot,
        new_turn_id,
    ])?;
    Ok(())
}

#[derive(Default)]
pub(super) struct ContextUsageTracker {
    last_id: Option<i64>,
    last_snapshot_turn: Option<Option<String>>,
}

pub(super) fn persist_usage_capture(
    st: &State,
    session: &str,
    attempt: &str,
    capture: &process::UsageCapture,
    succeeded: bool,
    cancelled: bool,
) {
    if capture.should_persist(succeeded, cancelled) {
        let _ = st.write_silent(|db| {
            for ev in capture.events() {
                log(db, session, None, Some(attempt), ev)?;
            }
            Ok(())
        });
    }
}

pub(super) fn log_context_usage(
    db: &Connection,
    s: &str,
    t: Option<&str>,
    attempt: Option<&str>,
    e: &Value,
    tracker: &mut ContextUsageTracker,
) -> Result<()> {
    db.prepare_cached("INSERT INTO timeline(requirement,task,attempt,at,event) VALUES(?,?,?,?,?)")?
        .execute(params![s, t, attempt, now(), e])?;
    let inserted_id = db.last_insert_rowid();
    let new_has_snapshot = e["usageSnapshot"].is_object();
    let new_is_usage_command = e["origin"].as_str() == Some("usage_command");
    if new_has_snapshot && !new_is_usage_command {
        let turn_key = e["turnId"].as_str().filter(|id| !id.trim().is_empty());
        if let Some(prev_id) = tracker.last_id
            && tracker
                .last_snapshot_turn
                .as_ref()
                .is_some_and(|prev_turn| prev_turn.as_deref() == turn_key)
        {
            db.prepare_cached("DELETE FROM timeline WHERE id=?1")?
                .execute([prev_id])?;
        } else {
            prune_superseded_context_usage(db, s, t, attempt, inserted_id, e)?;
            tracker.last_snapshot_turn = Some(turn_key.map(str::to_owned));
        }
        tracker.last_id = Some(inserted_id);
    } else if new_is_usage_command {
        prune_superseded_context_usage(db, s, t, attempt, inserted_id, e)?;
        tracker.last_snapshot_turn = None;
    } else {
        if let Some(prev) = tracker.last_id.replace(inserted_id) {
            db.prepare_cached(
                "DELETE FROM timeline WHERE id=?1
                 AND json_type(event,'$.usageSnapshot') IS NOT 'object'",
            )?
            .execute([prev])?;
        }
        tracker.last_snapshot_turn = None;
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
