use super::*;

#[cfg(test)]
pub(crate) fn snapshot(st: &State, root: &str) -> Result<Value> {
    snapshot_response(st, root, &json!({}), false)
}

#[derive(Serialize)]
struct SnapshotState<'a> {
    repo: &'a Value,
    requirements: &'a [Value],
    spaces: &'a [Value],
    tasks: &'a [Value],
    canvases: &'a [canvas::CanvasSummary],
    pending_memory_count: usize,
    active_memory_count: usize,
}

const SNAPSHOT_MESSAGES: &str = "SELECT m.id,m.requirement,m.role,m.content,m.attachments,
    m.discussion AS 'discussion:json',m.author_device AS authorDevice,m.author_name AS authorName,
    m.target_task_id AS targetTaskId,m.delivery_status AS deliveryStatus,m.correction AS 'correction:json',
    m.created_at AS createdAt,
    m.analysis_state AS analysisState,m.analysis_duration_ms AS analysisDurationMs,
    m.analysis_steps AS 'analysisSteps:json',m.interrupted
    FROM messages m JOIN sessions s ON s.id=m.requirement WHERE s.root=?";

fn is_analysis_interrupting(st: &State, requirement: &str) -> bool {
    st.is_analysis_interrupting(requirement)
}

const SNAPSHOT_BOARD_POSTS: &str = "SELECT p.id,p.requirement,p.rev,
    p.author_kind AS authorKind,p.author_task_id AS authorTaskId,p.author_key AS authorKey,
    p.kind,p.body,p.mentions AS 'mentions:json',p.reply_to AS replyTo,
    p.supersedes,p.pinned,p.created_at AS createdAt,p.attachments AS 'attachments:json'
    FROM board_posts p JOIN sessions s ON s.id=p.requirement WHERE s.root=?";

fn snapshot_memory_counts(db: &Connection, root: &str) -> Result<(usize, usize)> {
    let (pending, active): (i64, i64) = db.query_row(
        "SELECT
             coalesce(sum(CASE WHEN status = 'proposed' THEN 1 ELSE 0 END), 0),
             coalesce(sum(CASE WHEN status = 'active' THEN 1 ELSE 0 END), 0)
         FROM repo_memories
         WHERE root = ?1",
        [root],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((
        usize::try_from(pending).unwrap_or(0),
        usize::try_from(active).unwrap_or(0),
    ))
}

fn snapshot_board_posts(
    db: &Connection,
    root: &str,
    after_board_post: Option<i64>,
) -> Result<Vec<Value>> {
    let mut posts = match after_board_post {
        Some(after_id) => rows(
            db,
            &format!("{SNAPSHOT_BOARD_POSTS} AND p.id>? ORDER BY p.id ASC"),
            params![root, after_id],
        )?,
        None => rows(
            db,
            &format!("{SNAPSHOT_BOARD_POSTS} ORDER BY p.id ASC"),
            [root],
        )?,
    };
    for post in &mut posts {
        post["pinned"] = json!(post["pinned"] == 1);
    }
    Ok(posts)
}

fn board_overview(db: &Connection, rid: &str, waiting: Vec<Value>) -> Result<Value> {
    let blockers: Vec<_> = board::active_worker_blockers(db, rid)?
        .into_iter()
        .map(|post| {
            json!({
                "id": post.id, "authorKey": post.author_key, "authorTaskId": post.author_task_id,
                "excerpt": reply_excerpt(&post.body),
            })
        })
        .collect();
    let contracts = rows(
        db,
        "SELECT p.id,p.kind,p.supersedes,substr(p.body,1,80) AS excerpt
         FROM board_posts p
         LEFT JOIN board_posts old ON old.requirement=p.requirement AND old.id=p.supersedes
         WHERE p.requirement=?1
           AND (p.kind IN ('contract','decision') OR old.kind IN ('contract','decision'))
           AND NOT EXISTS (SELECT 1 FROM board_posts newer
                           WHERE newer.requirement=p.requirement AND newer.supersedes=p.id)
         ORDER BY p.id DESC LIMIT 5",
        [rid],
    )?;
    let reworks = rows(
        db,
        "SELECT t.id AS taskId,t.plan_key AS taskKey,c.rework_wake_count AS count
         FROM board_cursors c JOIN tasks t ON t.requirement=c.requirement AND t.id=c.task_id
         WHERE c.requirement=?1 AND c.rework_wake_count>0 ORDER BY t.ordinal,t.id",
        [rid],
    )?;
    let pinned_ids = db
        .prepare_cached(
            "SELECT p.id FROM board_posts p WHERE p.requirement=?1 AND p.pinned=1
             AND NOT EXISTS (SELECT 1 FROM board_posts newer
                             WHERE newer.requirement=p.requirement AND newer.supersedes=p.id)
             ORDER BY p.id",
        )?
        .query_map([rid], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({
        "blockers": blockers, "waiting": waiting, "contracts": contracts,
        "reworks": reworks, "pinnedIds": pinned_ids,
    }))
}

fn snapshot_cursors_valid(
    db: &Connection,
    root: &str,
    compact: bool,
    timeline: i64,
    message: i64,
    board_post: i64,
) -> Result<bool> {
    if timeline < 0 || message < 0 || board_post < 0 {
        return Ok(false);
    }
    // Compaction can remove the exact cursor row while newer rows still exist.
    if message > 0
        && !db
            .prepare_cached(
                "SELECT 1 FROM messages m JOIN sessions s ON s.id=m.requirement
                 WHERE s.root=? AND m.id>=? LIMIT 1",
            )?
            .exists(params![root, message])?
    {
        return Ok(false);
    }
    if board_post > 0
        && !db
            .prepare_cached(
                "SELECT 1 FROM board_posts p JOIN sessions s ON s.id=p.requirement
                 WHERE s.root=? AND p.id>=? LIMIT 1",
            )?
            .exists(params![root, board_post])?
    {
        return Ok(false);
    }
    if timeline == 0 {
        return Ok(true);
    }
    let filter = if compact {
        COMPACT_TIMELINE_FILTER
    } else {
        DESKTOP_TIMELINE_FILTER
    };
    Ok(db
        .prepare_cached(&format!(
            "SELECT 1 FROM timeline e JOIN sessions s ON s.id=e.requirement
             WHERE s.root=? AND e.id>=? AND {filter} LIMIT 1"
        ))?
        .exists(params![root, timeline])?)
}

const AUTO_RESOLVED_CONFLICTS_SQL: &str = "SELECT s.id, e.event
    FROM sessions s
    JOIN timeline e ON e.id = (
        SELECT t.id FROM timeline t
        WHERE t.requirement = s.id
          AND t.task IS NULL
          AND json_extract(t.event, '$.kind') = 'conflict_resolved'
          AND json_extract(t.event, '$.rev') = s.rev
          AND json_extract(t.event, '$.candidate') = s.candidate
          AND json_extract(t.event, '$.source') IN ('synthesis', 'delivery', 'rebase')
          AND json_type(t.event, '$.paths') = 'array'
          AND json_array_length(t.event, '$.paths') > 0
        ORDER BY t.id DESC
        LIMIT 1
    )
    WHERE s.root = ? AND s.candidate IS NOT NULL AND s.candidate != ''";

fn auto_resolved_conflicts_by_root(
    db: &Connection,
    root: &str,
) -> Result<HashMap<String, Value>> {
    let mut stmt = db.prepare_cached(AUTO_RESOLVED_CONFLICTS_SQL)?;
    let mut grouped = HashMap::new();
    for item in stmt.query_map([root], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Value>(1)?))
    })? {
        let (rid, event) = item?;
        let Some(source) = event["source"]
            .as_str()
            .filter(|source| matches!(*source, "synthesis" | "delivery" | "rebase"))
        else {
            continue;
        };
        let Some(paths) = event["paths"].as_array().and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()
        }) else {
            continue;
        };
        if paths.is_empty() {
            continue;
        }
        grouped.insert(rid, json!({ "source": source, "paths": paths }));
    }
    Ok(grouped)
}

fn pending_user_message_targets_by_root(
    db: &Connection,
    root: &str,
) -> Result<HashMap<String, Vec<Option<String>>>> {
    let mut stmt = db.prepare_cached(
        "SELECT m.requirement, m.target_task_id
         FROM messages m
         JOIN sessions s ON s.id = m.requirement
         WHERE s.root = ?1
           AND m.role = 'user'
           AND m.analysis_state IN ('queued', 'running')",
    )?;
    let mut grouped: HashMap<String, Vec<Option<String>>> = HashMap::new();
    for item in stmt.query_map([root], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })? {
        let (rid, target) = item?;
        grouped.entry(rid).or_default().push(target);
    }
    Ok(grouped)
}

fn question_has_pending_answer(
    question: &Value,
    pending_targets: Option<&[Option<String>]>,
    queued: &[native_queue::QueuedNativeMessage],
) -> bool {
    if !question.is_object() || !question["mergeCandidate"].is_null() {
        return false;
    }
    let question_target = question["targetTaskId"]
        .as_str()
        .filter(|target| !target.is_empty());
    let matches_target = |target: Option<&str>| {
        target
            .filter(|id| !id.is_empty())
            .is_none_or(|id| Some(id) == question_target)
    };
    pending_targets.is_some_and(|targets| {
        targets
            .iter()
            .any(|target| matches_target(target.as_deref()))
    }) || queued
        .iter()
        .any(|msg| matches_target(msg.target_task_id.as_deref()))
}

pub(crate) fn snapshot_response(
    st: &State,
    root: &str,
    body: &Value,
    remote: bool,
) -> Result<Value> {
    let meta = st
        .repos
        .lock()
        .expect("repository cache lock poisoned")
        .get(root)
        .cloned()
        .context("请先打开仓库")?;
    let compact = remote || body["compact"] == true;
    let include_timeline = body
        .get("includeTimeline")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let since_seq = body.get("sinceSeq").and_then(Value::as_i64);
    let after_timeline = body.get("afterTimeline").and_then(Value::as_i64);
    let after_message = body.get("afterMessage").and_then(Value::as_i64);
    let after_board_post = match body.get("afterBoardPost") {
        None | Some(Value::Null) => Some(0),
        Some(v) => v.as_i64(),
    };
    let client_state_hash = body
        .get("stateHash")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    st.read_snapshot(|db| {
        let seq: i64 = db.query_row("SELECT n FROM sequence", [], |r| r.get(0))?;
        let mut requirements = rows(
            db,
            "SELECT id,goal,rev,state AS executionState,CASE WHEN state IN ('handed_off','handing_off') THEN state WHEN analyzing THEN 'planning' WHEN plan IS NOT NULL THEN 'ready' ELSE state END state,analyzing,analysis,CASE WHEN analyzing THEN analysis_started_at END AS analysisStartedAt,plan,error,question AS 'question:json',candidate,CASE WHEN state='building' THEN candidate_run END AS candidateRun,dir,branch,base,skip_module_verification AS skipModuleVerification,skip_full_verification AS skipFullVerification,reviewer_enabled AS reviewerEnabled,reviewer_config AS 'reviewerConfig:json',handoff_to_pc AS handoffToPc,handoff_from_pc AS handoffFromPc,
             conflict_delivery_policy AS conflictDeliveryPolicy,
             candidate_run AS buildRun,
             json_object('lead',json(lead_config),'worker',json(worker_config)) AS 'agents:json' FROM sessions WHERE root=? ORDER BY rowid",
            [root],
        )?;
        let mut auto_resolved_map = auto_resolved_conflicts_by_root(db, root)?;
        let mut queued_by_session = native_queue::list_for_root(db, root)?;
        let pending_user_targets = pending_user_message_targets_by_root(db, root)?;
        for r in &mut requirements {
            let rid = field(r, "id")?.to_owned();
            let review = review::current(db, r)?;
            r["reviewAllowsMerge"] = json!(review::allows_delivery(&review));
            r["candidateReview"] = review;
            r["autoResolvedConflicts"] = auto_resolved_map.remove(&rid).unwrap_or(Value::Null);
            r["reviewerEnabled"] = json!(r["reviewerEnabled"] == 1);
            let skip_module = r["skipModuleVerification"] == 1;
            let skip_full = r["skipFullVerification"] == 1;
            r["skipModuleVerification"] = json!(skip_module);
            r["skipFullVerification"] = json!(skip_full);
            r["skipVerification"] = json!(skip_module && skip_full);
            let queued = queued_by_session.remove(&rid).unwrap_or_default();
            if question_has_pending_answer(
                &r["question"],
                pending_user_targets.get(&rid).map(Vec::as_slice),
                &queued,
            ) {
                r["question"] = Value::Null;
            }
            r["queuedMessages"] = serde_json::to_value(queued)?;
            let is_analyzing = r
                .as_object_mut()
                .and_then(|obj| obj.remove("analyzing"))
                .is_some_and(|v| v == 1);
            let native_live = r["analysis"]
                .as_str()
                .is_some_and(|token| st.is_native_analysis_live(&rid, Some(token)));
            r["nativeLive"] = json!(native_live);
            r["interrupting"] = json!(is_analysis_interrupting(st, &rid));
            if is_analyzing
                && let Some(analysis) = r["analysis"].as_str().filter(|s| !s.is_empty())
                && let Some(live) = st.live_streams.snapshot(&rid, analysis)
            {
                r["liveStream"] = serde_json::to_value(live)?;
            }
            if let Some(token) = r["candidateRun"].as_str() {
                r["stopping"] = json!(st.candidate_stopping(&rid, token));
            }
            if matches!(r["state"].as_str(), Some("paused" | "stopped")) {
                r["canResume"] = json!(can_resume_tasks(db, &rid)?);
            }
        }
        let mut tasks = rows(
            db,
            "SELECT t.* FROM tasks t JOIN sessions s ON s.id=t.requirement WHERE s.root=? ORDER BY t.rowid",
            [root],
        )?;
        viewmodel::attach_snapshot_views(&st.snapshot_views, db, root, seq, &mut requirements, &mut tasks)?;
        let mut sleeping: HashMap<&str, Vec<Value>> = HashMap::new();
        for task in &tasks {
            if task["enabled"] == 1
                && task["state"].as_str() == Some("sleeping")
                && let Some(rid) = task["requirement"].as_str()
            {
                sleeping.entry(rid).or_default().push(json!({
                    "taskId": task["id"], "taskKey": task["plan_key"], "sleep": task["view"]["sleep"],
                }));
            }
        }
        for r in &mut requirements {
            let rid = r["id"].as_str().unwrap_or_default();
            let waiting = sleeping.remove(rid).unwrap_or_default();
            let sleeping_count = waiting.len();
            let restart_sleeping_recovery = r["executionState"].as_str() == Some("stopped")
                && r["state"].as_str() == Some("stopped")
                && sleeping_count > 0;
            r["boardOverview"] = board_overview(db, rid, waiting)?;
            r["sleepingCount"] = json!(sleeping_count);
            r["restartSleepingRecovery"] = json!(restart_sleeping_recovery);
        }
        let spaces = query_spaces(db, st, root, None)?;
        let canvases = canvas::list_canvases_for_root(db, root)?;
        let (pending_memory_count, active_memory_count) = snapshot_memory_counts(db, root)?;
        let state_hash = crate::state::json_hash(&SnapshotState {
            repo: &meta,
            requirements: &requirements,
            spaces: &spaces,
            tasks: &tasks,
            canvases: &canvases,
            pending_memory_count,
            active_memory_count,
        })?;
        let state_same = client_state_hash == Some(state_hash.as_str());

        let cursors_in_bounds = since_seq.is_some_and(|since| since >= 0 && since <= seq)
            && after_board_post.is_some()
            && snapshot_cursors_valid(
                db,
                root,
                compact,
                after_timeline.unwrap_or(0),
                after_message.unwrap_or(0),
                after_board_post.unwrap_or(0),
            )?;
        let effective_after_timeline = if include_timeline {
            after_timeline
        } else {
            after_timeline.or(Some(0))
        };

        if since_seq == Some(seq)
            && cursors_in_bounds
            && client_state_hash.is_none_or(|h| h == state_hash)
        {
            return Ok(json!({
                "seq": seq,
                "unchanged": true,
                "stateHash": state_hash,
            }));
        }

        if let (Some(since), Some(after_t), Some(after_m), Some(after_b)) = (
            since_seq,
            effective_after_timeline,
            after_message,
            after_board_post,
        ) && cursors_in_bounds
            && (body["messageUpdates"] == true || !db.prepare("SELECT 1 FROM messages m JOIN sessions s ON s.id=m.requirement
                WHERE s.root=? AND m.id<=? AND m.delivery_seq>? LIMIT 1")?
                .exists(params![root, after_m, since])?)
        {
            let mut messages = if body["messageUpdates"] == true {
                rows(
                    db,
                    &format!("{SNAPSHOT_MESSAGES} AND m.id<=? AND m.delivery_seq>? ORDER BY m.id"),
                    params![root, after_m, since],
                )?
            } else {
                Vec::new()
            };
            messages.extend(rows(
                db,
                &format!("{SNAPSHOT_MESSAGES} AND m.id>? ORDER BY m.id"),
                params![root, after_m],
            )?);
            viewmodel::attach_message_views(&mut messages);
            let board_posts = snapshot_board_posts(db, root, Some(after_b))?;
            let (mut timeline, truncated) = if !include_timeline {
                (Vec::new(), false)
            } else if !remote {
                desktop_timeline(db, root, after_t, compact)?
            } else {
                (rows(
                    db,
                    &format!(
                        "SELECT e.id,e.requirement,e.task,e.at,e.attempt,e.event AS 'event:json' FROM timeline e JOIN sessions s ON s.id=e.requirement WHERE s.root=? AND e.id>? AND {COMPACT_TIMELINE_FILTER} ORDER BY e.id"
                    ),
                    params![root, after_t],
                )?, false)
            };
            if compact && include_timeline {
                timeline = compact_timeline(timeline, &requirements, &tasks, true);
            }
            let mut response = json!({
                "delta": true,
                "seq": seq,
                "stateHash": state_hash,
                "pendingMemoryCount": pending_memory_count,
                "activeMemoryCount": active_memory_count,
            });
            response["timeline"] = Value::Array(timeline);
            response["messages"] = Value::Array(messages);
            response["boardPosts"] = Value::Array(board_posts);
            if !state_same {
                response["repo"] = meta;
                response["project"] = one(db, "SELECT root FROM projects WHERE root=?", [root])?;
                response["tasks"] = Value::Array(tasks);
                response["spaces"] = Value::Array(spaces);
                response["requirements"] = json!(requirements);
                response["canvases"] = serde_json::to_value(&canvases)?;
            }
            if truncated {
                response["timelineTruncated"] = json!(true);
            }
            fit_remote_snapshot(&mut response, &requirements, REMOTE_PAYLOAD_BYTES)?;
            return Ok(response);
        }

        let mut messages = rows(
            db,
            &format!("{SNAPSHOT_MESSAGES} ORDER BY m.id"),
            [root],
        )?;
        viewmodel::attach_message_views(&mut messages);
        let board_posts = snapshot_board_posts(db, root, None)?;
        let (mut timeline, truncated) = if !include_timeline {
            (Vec::new(), false)
        } else if !remote {
            desktop_timeline(db, root, 0, compact)?
        } else {
            (rows(
                db,
                &format!(
                    "SELECT e.id,e.requirement,e.task,e.at,e.attempt,e.event AS 'event:json' FROM timeline e JOIN sessions s ON s.id=e.requirement WHERE s.root=? AND {COMPACT_TIMELINE_FILTER} ORDER BY e.id"
                ),
                [root],
            )?, false)
        };
        if compact && include_timeline {
            timeline = compact_timeline(timeline, &requirements, &tasks, false);
        }
        let mut response = json!({
            "seq": seq,
            "stateHash": state_hash,
            "project": one(db, "SELECT root FROM projects WHERE root=?", [root])?,
            "requirements": requirements,
            "pendingMemoryCount": pending_memory_count,
            "activeMemoryCount": active_memory_count,
        });
        response["repo"] = meta;
        response["messages"] = Value::Array(messages);
        response["tasks"] = Value::Array(tasks);
        response["spaces"] = Value::Array(spaces);
        response["timeline"] = Value::Array(timeline);
        response["boardPosts"] = Value::Array(board_posts);
        response["canvases"] = serde_json::to_value(&canvases)?;
        if truncated {
            response["timelineTruncated"] = json!(true);
        }
        fit_remote_snapshot(&mut response, &requirements, REMOTE_PAYLOAD_BYTES)?;
        Ok(response)
    })
}

fn desktop_timeline(
    db: &Connection,
    root: &str,
    after: i64,
    compact: bool,
) -> Result<(Vec<Value>, bool)> {
    let filter = if compact {
        COMPACT_TIMELINE_FILTER
    } else {
        DESKTOP_TIMELINE_FILTER
    };
    let mut stmt = db.prepare(&format!(
        "SELECT e.id,e.requirement,e.task,e.at,e.attempt,json_remove(e.event,'$.update')
         FROM timeline e JOIN sessions s ON s.id=e.requirement
         WHERE s.root=? AND e.id>? AND {filter} ORDER BY e.id DESC LIMIT ?"
    ))?;
    let mut result = Vec::new();
    let mut bytes = 0;
    let mut truncated = false;
    let mut rows = stmt.query(params![root, after, (DESKTOP_TIMELINE_ROWS + 1) as i64])?;
    while let Some(row) = rows.next()? {
        let raw = row.get_ref(5)?.as_str()?;
        bytes += raw.len();
        if !result.is_empty()
            && (bytes > REMOTE_PAYLOAD_BYTES || result.len() == DESKTOP_TIMELINE_ROWS)
        {
            truncated = true;
            break;
        }
        result.push(json!({
            "id":row.get::<_,i64>(0)?, "requirement":row.get::<_,String>(1)?,
            "task":row.get::<_,Option<String>>(2)?, "at":row.get::<_,i64>(3)?,
            "attempt":row.get::<_,Option<String>>(4)?, "event":serde_json::from_str::<Value>(raw)?,
        }));
    }
    result.reverse();
    Ok((result, truncated))
}

struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Returns the compact UTF-8 JSON byte length of `value` without allocating an intermediate buffer.
pub(crate) fn json_byte_len<T: Serialize + ?Sized>(value: &T) -> Result<usize> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

fn is_terminal_session_state(state: Option<&str>) -> bool {
    matches!(
        state,
        Some("merged" | "applied" | "completed" | "failed" | "stopped")
    )
}

fn strip_timeline_raw_updates(rows: &mut [Value]) {
    for row in rows {
        if let Some(obj) = row["event"].as_object_mut() {
            obj.remove("update");
        }
    }
}

fn compact_timeline(
    mut rows: Vec<Value>,
    requirements: &[Value],
    tasks: &[Value],
    is_delta: bool,
) -> Vec<Value> {
    strip_timeline_raw_updates(&mut rows);

    let filtered = if is_delta {
        rows
    } else {
        let task_current: HashMap<&str, &str> = tasks
            .iter()
            .filter_map(|t| Some((t["id"].as_str()?, t["current_attempt"].as_str()?)))
            .collect();
        let mut tasks_with_current = HashSet::new();
        for row in &rows {
            if let (Some(tid), Some(attempt)) = (row["task"].as_str(), row["attempt"].as_str())
                && task_current.get(tid).copied() == Some(attempt)
            {
                tasks_with_current.insert(tid.to_owned());
            }
        }

        let mut session_ids: HashSet<&str> = HashSet::new();
        let mut session_analysis: HashMap<&str, &str> = HashMap::new();
        let mut session_candidate: HashMap<&str, &str> = HashMap::new();
        let mut session_terminal: HashSet<&str> = HashSet::new();
        let mut session_has_candidate_run: HashSet<&str> = HashSet::new();
        let mut latest_build: HashMap<&str, String> = HashMap::new();
        for req in requirements {
            let Some(rid) = req["id"].as_str() else {
                continue;
            };
            session_ids.insert(rid);
            if let Some(aid) = req["analysis"].as_str() {
                session_analysis.insert(rid, aid);
            }
            if let Some(cand) = req["candidate"].as_str() {
                session_candidate.insert(rid, cand);
            }
            if is_terminal_session_state(req["state"].as_str()) {
                session_terminal.insert(rid);
            }
            if let Some(run) = req["candidateRun"].as_str() {
                session_has_candidate_run.insert(rid);
                latest_build.insert(rid, format!("build:{run}"));
            }
        }
        for row in &rows {
            if row["task"].is_null()
                && let (Some(rid), Some(attempt)) =
                    (row["requirement"].as_str(), row["attempt"].as_str())
                && let Some(&rid_ref) = session_ids.get(rid)
                && !session_has_candidate_run.contains(rid_ref)
                && (attempt.starts_with("build:")
                    || session_candidate.get(rid_ref).copied() == Some(attempt))
            {
                latest_build.insert(rid_ref, attempt.to_owned());
            }
        }

        rows.into_iter()
            .filter(|row| {
                let Some(rid) = row["requirement"].as_str() else {
                    return true;
                };
                let attempt = row["attempt"].as_str();
                if let Some(tid) = row["task"].as_str() {
                    if tasks_with_current.contains(tid) {
                        return attempt == task_current.get(tid).copied();
                    }
                    return true;
                }
                if let Some(att) = attempt
                    && att.starts_with("build:")
                {
                    return latest_build.get(rid).map(String::as_str) == Some(att);
                }
                if session_terminal.contains(rid) && !session_analysis.contains_key(rid) {
                    return attempt.is_some()
                        && latest_build.get(rid).map(String::as_str) == attempt;
                }
                true
            })
            .collect()
    };

    let mut slots: Vec<Option<Value>> = Vec::with_capacity(filtered.len());
    let mut first_in_group: HashMap<(String, Option<String>, Option<String>), usize> =
        HashMap::new();
    let mut last_op: HashMap<(String, Option<String>, Option<String>, String), usize> =
        HashMap::new();
    for row in filtered {
        let group = (
            row["requirement"].as_str().unwrap_or_default().to_owned(),
            row["task"].as_str().map(str::to_owned),
            row["attempt"].as_str().map(str::to_owned),
        );
        let idx = slots.len();
        let group_first = *first_in_group.entry(group.clone()).or_insert(idx);
        if let Some(op) = row["event"]["op"].as_str() {
            let op_key = (group.0, group.1, group.2, op.to_owned());
            if let Some(prev) = last_op.insert(op_key, idx)
                && prev != group_first
            {
                slots[prev] = None;
            }
        }
        slots.push(Some(row));
    }

    slots.into_iter().flatten().collect()
}

fn evict_rows_while(
    rows: &[Value],
    row_sizes: &[usize],
    keep: &mut [bool],
    protected_last: usize,
    current_bytes: &mut usize,
    budget_bytes: usize,
    mut should_evict: impl FnMut(&Value) -> bool,
) {
    for (idx, row) in rows.iter().enumerate() {
        if *current_bytes <= budget_bytes {
            break;
        }
        if idx != protected_last && keep[idx] && should_evict(row) {
            keep[idx] = false;
            *current_bytes = current_bytes.saturating_sub(row_sizes[idx]);
        }
    }
}

fn evict_terminal_session_rows(
    rows: &[Value],
    row_sizes: &[usize],
    keep: &mut [bool],
    protected_last: usize,
    current_bytes: &mut usize,
    budget_bytes: usize,
    requirements: &[Value],
) {
    for req in requirements {
        if *current_bytes <= budget_bytes {
            break;
        }
        if !is_terminal_session_state(req["state"].as_str()) {
            continue;
        }
        let Some(rid) = req["id"].as_str() else {
            continue;
        };
        evict_rows_while(
            rows,
            row_sizes,
            keep,
            protected_last,
            current_bytes,
            budget_bytes,
            |row| row["requirement"].as_str() == Some(rid),
        );
    }
}

fn compact_kept(rows: &mut Vec<Value>, keep: &[bool]) {
    let mut idx = 0;
    rows.retain(|_| {
        let retain = keep[idx];
        idx += 1;
        retain
    });
}

fn fit_remote_snapshot(
    response: &mut Value,
    requirements: &[Value],
    budget_bytes: usize,
) -> Result<()> {
    let mut current_bytes = json_byte_len(response)?;
    if current_bytes <= budget_bytes {
        return Ok(());
    }

    if response["timeline"]
        .as_array()
        .is_some_and(|rows| rows.len() >= 2)
    {
        response["timelineTruncated"] = json!(true);
        current_bytes = json_byte_len(response)?;
        let timeline = response["timeline"]
            .as_array_mut()
            .expect("checked timeline");
        let row_sizes: Vec<usize> = timeline
            .iter()
            .map(|row| json_byte_len(row).map(|n| n + 1))
            .collect::<Result<_>>()?;
        let mut keep = vec![true; timeline.len()];

        // Preserve the last row so the client's afterTimeline cursor stays at the latest ID.
        let protected_last = timeline.len().saturating_sub(1);

        // 1. Evict timeline rows of oldest terminal sessions first.
        evict_terminal_session_rows(
            timeline,
            &row_sizes,
            &mut keep,
            protected_last,
            &mut current_bytes,
            budget_bytes,
            requirements,
        );

        // 2. If still over budget, evict remaining timeline rows from oldest to newest.
        evict_rows_while(
            timeline,
            &row_sizes,
            &mut keep,
            protected_last,
            &mut current_bytes,
            budget_bytes,
            |_| true,
        );

        compact_kept(timeline, &keep);
        current_bytes = json_byte_len(response)?;
    }

    if current_bytes <= budget_bytes
        || response["boardPosts"]
            .as_array()
            .is_none_or(|rows| rows.len() < 2)
    {
        return Ok(());
    }

    response["boardPostsTruncated"] = json!(true);
    current_bytes = json_byte_len(response)?;
    let posts = response["boardPosts"]
        .as_array_mut()
        .expect("checked boardPosts");
    let row_sizes: Vec<usize> = posts
        .iter()
        .map(|row| json_byte_len(row).map(|n| n + 1))
        .collect::<Result<_>>()?;
    let mut keep = vec![true; posts.len()];

    // Preserve the last row so the client's afterBoardPost cursor stays at the latest ID.
    let protected_last = posts.len().saturating_sub(1);

    let superseded_ids: HashSet<(String, i64)> = posts
        .iter()
        .filter_map(|row| {
            let rid = row["requirement"].as_str()?;
            let superseded = row["supersedes"].as_i64()?;
            Some((rid.to_owned(), superseded))
        })
        .collect();

    // 1. Evict superseded board posts first.
    evict_rows_while(
        posts,
        &row_sizes,
        &mut keep,
        protected_last,
        &mut current_bytes,
        budget_bytes,
        |row| {
            let (Some(rid), Some(pid)) = (row["requirement"].as_str(), row["id"].as_i64()) else {
                return false;
            };
            superseded_ids.contains(&(rid.to_owned(), pid))
        },
    );

    // 2. Evict board posts of oldest terminal sessions next.
    evict_terminal_session_rows(
        posts,
        &row_sizes,
        &mut keep,
        protected_last,
        &mut current_bytes,
        budget_bytes,
        requirements,
    );

    // 3. Evict non-pinned, non-contract board posts from oldest to newest.
    evict_rows_while(
        posts,
        &row_sizes,
        &mut keep,
        protected_last,
        &mut current_bytes,
        budget_bytes,
        |row| {
            let pinned = row["pinned"].as_bool().unwrap_or(false);
            let is_contract = row["kind"].as_str() == Some("contract");
            !pinned && !is_contract
        },
    );

    // 4. If still over budget, evict remaining oldest posts while keeping protected_last.
    evict_rows_while(
        posts,
        &row_sizes,
        &mut keep,
        protected_last,
        &mut current_bytes,
        budget_bytes,
        |_| true,
    );

    compact_kept(posts, &keep);
    Ok(())
}

pub(super) fn truncate_remote_diff(diff: String, budget_bytes: usize) -> Result<String> {
    if json_byte_len(&json!({"diff": &diff}))? <= budget_bytes {
        return Ok(diff);
    }
    let mut lo = 0usize;
    let mut hi = diff.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut cut = diff.floor_char_boundary(mid);
        if cut <= lo {
            cut = diff.ceil_char_boundary(lo + 1);
            if cut >= hi {
                let candidate = format!("{}{REMOTE_DIFF_TRUNCATED_SUFFIX}", &diff[..hi]);
                if json_byte_len(&json!({"diff": &candidate}))? <= budget_bytes {
                    lo = hi;
                }
                break;
            }
        }
        let candidate = format!("{}{REMOTE_DIFF_TRUNCATED_SUFFIX}", &diff[..cut]);
        if json_byte_len(&json!({"diff": &candidate}))? <= budget_bytes {
            lo = cut;
        } else {
            hi = diff.floor_char_boundary(cut.saturating_sub(1));
        }
    }
    Ok(format!("{}{REMOTE_DIFF_TRUNCATED_SUFFIX}", &diff[..lo]))
}

#[cfg(test)]
mod tests;
