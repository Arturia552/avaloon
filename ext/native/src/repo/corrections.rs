use super::*;

pub(crate) fn for_task(db: &Connection, s: &str, task: &str) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT id,content,task_instruction AS instruction,attachments AS 'attachments:json',
                delivery_status AS deliveryStatus,delivery_attempt AS deliveryAttempt,
                correction AS 'correction:json',
                (SELECT json_group_array(json_object('id',p.id,'content',p.content,
                        'attachments',json(p.attachments)) ORDER BY p.id)
                 FROM messages p WHERE p.id IN (SELECT value FROM json_each(m.correction,'$.sourceMessages'))
                   AND p.requirement=m.requirement AND p.target_task_id=m.target_task_id) AS 'sources:json'
         FROM messages m WHERE requirement=? AND target_task_id=? AND correction IS NOT NULL
         ORDER BY id",
        params![s, task],
    )
}

pub(crate) fn acknowledge(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    message: i64,
) -> Result<bool> {
    let received = db.execute(
        "UPDATE messages SET delivery_status='agentReceived',delivery_attempt=?3,
             delivery_seq=(SELECT n+1 FROM sequence)
         WHERE requirement=?1 AND target_task_id=?2 AND id=?4 AND correction IS NOT NULL
           AND delivery_status='queuedForNextRun' AND delivery_attempt IS NOT ?3
           AND EXISTS(SELECT 1 FROM tasks WHERE requirement=?1 AND id=?2
                      AND current_attempt=?3 AND enabled=1 AND state='running')",
        params![s, task, attempt, message],
    )? == 1;
    if received {
        db.execute(
            "UPDATE messages SET delivery_status='agentReceived',delivery_attempt=?3,
                 delivery_seq=(SELECT n+1 FROM sequence)
             WHERE requirement=?1 AND target_task_id=?2 AND task_instruction IS NULL
               AND delivery_status='queuedForNextRun' AND id IN (
                 SELECT value FROM messages m,json_each(m.correction,'$.sourceMessages') WHERE m.id=?4)",
            params![s, task, attempt, message],
        )?;
    }
    Ok(received)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Recorded,
    Retry,
    Pause,
    Ignored,
}

// None means the attempt ended without reporting this delivered instruction.
pub(crate) fn record_result(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    message: i64,
    result: Option<&Value>,
) -> Result<Outcome> {
    if let Some(value) = result {
        ensure!(!value.is_null(), "缺少修正处理结果");
    }
    let updated = db
        .query_row(
            "UPDATE messages SET
           correction=CASE WHEN ?5 IS NOT NULL THEN json_set(correction,'$.result',json(?5))
             ELSE json_set(correction,'$.retryCount',1,'$.missedAttempts[#]',?3) END,
           delivery_status=CASE WHEN ?5 IS NULL THEN 'queuedForNextRun' ELSE delivery_status END,
           delivery_seq=(SELECT n+1 FROM sequence)
         WHERE requirement=?1 AND target_task_id=?2 AND id=?4 AND correction IS NOT NULL
           AND delivery_attempt=?3 AND delivery_status='agentReceived'
           AND correction->'$.result' IS NULL
           AND EXISTS(SELECT 1 FROM tasks WHERE requirement=?1 AND id=?2
                      AND current_attempt=?3 AND enabled=1 AND state='running')
         RETURNING json_array_length(correction,'$.missedAttempts')",
            params![s, task, attempt, message, result.map(Value::to_string)],
            |row| row.get::<_, i64>(0),
        )
        .optional()?;
    Ok(match updated {
        None => Outcome::Ignored,
        Some(_) if result.is_some() => Outcome::Recorded,
        Some(1) => Outcome::Retry,
        Some(_) => Outcome::Pause,
    })
}
