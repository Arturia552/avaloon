use super::*;

pub(super) fn can_resume_tasks(db: &Connection, s: &str) -> Result<bool> {
    Ok(db.query_row(
        "WITH active AS (SELECT state,plan_key,definition FROM tasks WHERE requirement=? AND enabled=1)
         SELECT NOT EXISTS(SELECT 1 FROM active WHERE state='resume_failed')
             OR EXISTS(SELECT 1 FROM active t WHERE t.state IN ('waiting','stopped')
                       AND NOT EXISTS(SELECT 1 FROM json_each(t.definition,'$.dependsOn') d
                                      WHERE NOT EXISTS(SELECT 1 FROM active a WHERE a.plan_key=d.value AND a.state='artifact_ready')))",
        [s], |row| row.get(0),
    )?)
}

fn task_observation_label(db: &Connection, requirement: &str, task_id: &str) -> String {
    let meta: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT plan_key, definition->>'$.title' FROM tasks WHERE id = ?1 AND requirement = ?2",
            params![task_id, requirement],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    match meta {
        Some((plan_key, Some(title))) => {
            let title = title.trim();
            if !title.is_empty() && title != plan_key.as_str() {
                format!("{plan_key}({title})")
            } else {
                plan_key
            }
        }
        Some((plan_key, None)) => plan_key,
        None => task_id.to_owned(),
    }
}

fn bounded_worker_excerpt(raw: &str) -> &str {
    let trimmed = raw.trim();
    match trimmed.char_indices().nth(capsule::MAX_OBSERVATION_CHARS) {
        Some((idx, _)) => &trimmed[..idx],
        None => trimmed,
    }
}

fn record_worker_summary_observation(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    attempt: &str,
    summary: &str,
) {
    let excerpt = bounded_worker_excerpt(summary);
    if excerpt.is_empty() {
        return;
    }
    let label = task_observation_label(db, requirement, task_id);
    let input = capsule::RecordObservationInput {
        kind: capsule::ObservationKind::Progress,
        priority: capsule::ObservationPriority::Normal,
        source_type: capsule::ObservationSourceType::Task,
        source_ref: Some(format!("task:{task_id}:{attempt}:summary")),
        content: format!("任务 {label} 完成摘要：{excerpt}"),
    };
    if let Err(err) = capsule::record_observation(db, requirement, &input) {
        log::warn!(
            "记录任务摘要观察条目失败 (session={requirement}, task={task_id}, attempt={attempt}): {err:#}"
        );
    }
}

fn record_worker_error_observation(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    attempt: Option<&str>,
    error: &str,
) {
    let excerpt = bounded_worker_excerpt(error);
    if excerpt.is_empty() {
        return;
    }
    let label = task_observation_label(db, requirement, task_id);
    let source_ref = match attempt.map(str::trim).filter(|s| !s.is_empty()) {
        Some(att) => format!("task:{task_id}:{att}:error"),
        None => format!("task:{task_id}:error"),
    };
    let input = capsule::RecordObservationInput {
        kind: capsule::ObservationKind::Pitfall,
        priority: capsule::ObservationPriority::High,
        source_type: capsule::ObservationSourceType::Task,
        source_ref: Some(source_ref),
        content: format!("任务 {label} 执行失败：{excerpt}"),
    };
    if let Err(err) = capsule::record_observation(db, requirement, &input) {
        log::warn!("记录任务失败观察条目失败 (session={requirement}, task={task_id}): {err:#}");
    }
}

fn pause_resume(
    db: &Connection,
    requirement: &str,
    task: &str,
    attempt: Option<&str>,
    error: &str,
) -> Result<()> {
    db.execute(
        "UPDATE tasks SET state='resume_failed',stage='会话恢复暂停',error=? WHERE id=?",
        params![error, task],
    )?;
    record_worker_error_observation(db, requirement, task, attempt, error);
    Ok(())
}

fn check_resume_dir(st: &State, root: &Path, dir: &Path, artifact: Option<&str>) -> Result<()> {
    ensure!(
        is_managed_worktree_dir(st, root, dir) && dir.join(".git").is_file(),
        "原任务工作区已清理或移动"
    );
    let root_common = git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let info = git(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-toplevel",
            "--absolute-git-dir",
            "HEAD",
            "--abbrev-ref",
            "HEAD",
        ],
    )?;
    let mut lines = info.lines();
    let (Some(dir_common), Some(toplevel), Some(admin), Some(head)) =
        (lines.next(), lines.next(), lines.next(), lines.next())
    else {
        bail!("原任务工作区归属已改变");
    };
    let branch = lines.next();
    ensure!(
        fs::canonicalize(root_common)? == fs::canonicalize(dir_common)?
            && fs::canonicalize(dir)? == fs::canonicalize(toplevel)?
            && branch == Some("HEAD"),
        "原任务工作区归属已改变"
    );
    if let Some(sha) = artifact {
        ensure!(head == sha, "原任务工作区提交已改变");
    }
    merge::check_admin(Path::new(admin), head, None)
}

fn check_codex_worktree(
    st: &State,
    root: &Path,
    dir: &Path,
    run: &Value,
    inputs: &[String],
) -> Result<()> {
    let gate = st.worktree_gate(dir);
    let _guard = gate
        .try_lock()
        .map_err(|_| anyhow::anyhow!("原任务工作区正在使用"))?;
    let checkpoint = run["checkpoint"].as_str();
    check_resume_dir(st, root, dir, checkpoint)?;
    if checkpoint.is_some() {
        ensure!(
            git(
                dir,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain",
                    "--untracked-files=normal"
                ]
            )?
            .is_empty(),
            "原任务工作区已修改"
        );
    } else {
        // Interrupted turns may still have uncommitted work.
        let head = git(dir, &["rev-parse", "HEAD"])?;
        let mut sources = inputs.to_vec();
        if let Some(sha) = run["source_artifact"].as_str() {
            sources.push(sha.to_owned());
        }
        merge::check_history(
            dir,
            field(run, "base")?,
            &sources,
            &head,
            &Cancellation::default(),
        )?;
    }
    Ok(())
}

fn task_usage(db: &Connection, attempt: &str, event: &mut Value, fresh: bool) -> Result<()> {
    let previous: Option<Value> = db.query_row(
        "SELECT coalesce(c.usage,(SELECT usage FROM task_runs WHERE provider='codex' AND thread=c.thread
            AND rowid<c.rowid ORDER BY rowid DESC LIMIT 1))
         FROM task_runs c WHERE attempt=? AND provider='codex'", [attempt], |r| r.get(0)
    )?;
    db.execute(
        "UPDATE task_runs SET usage=? WHERE attempt=?",
        params![event.to_string(), attempt],
    )?;
    // Only a new thread starts at zero. Preserve the snapshot even when a delta is unknown.
    for key in ["input", "cached", "output"] {
        let base = match &previous {
            Some(snapshot) => snapshot[key].as_u64(),
            None => fresh.then_some(0),
        };
        event[key] = json!(
            event[key]
                .as_u64()
                .zip(base)
                .and_then(|(n, b)| n.checked_sub(b))
        );
    }
    Ok(())
}

pub(crate) fn parse_name_status(output: &str) -> Vec<Value> {
    let mut parts = output.split_terminator('\0');
    let mut files = Vec::new();
    while let Some(status) = parts.next() {
        if status.is_empty() {
            continue;
        }
        let Some(path) = parts.next() else {
            break;
        };
        if path.is_empty() {
            continue;
        }
        let kind = match status {
            "A" => "add",
            "D" => "delete",
            _ => "update",
        };
        files.push(json!({"path": path.replace('\\', "/"), "kind": kind}));
    }
    files
}

fn has_attempt_files_event(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM timeline
             WHERE requirement=?1 AND task=?2 AND attempt=?3
               AND json_extract(event,'$.kind')='files'
         )",
        params![s, task, attempt],
        |r| r.get(0),
    )?)
}

fn has_attempt_direct_snapshot(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM timeline
             WHERE requirement=?1 AND task=?2 AND attempt=?3
               AND json_extract(event,'$.kind')='direct_snapshot'
         )",
        params![s, task, attempt],
        |r| r.get(0),
    )?)
}

fn latest_other_direct_snapshot_attempt(
    db: &Connection,
    s: &str,
    task: &str,
    exclude_attempt: Option<&str>,
) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT attempt FROM timeline
             WHERE requirement=?1 AND task=?2
               AND attempt IS NOT NULL AND attempt != ''
               AND (?3 IS NULL OR attempt IS NOT ?3)
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            params![s, task, exclude_attempt],
            |r| r.get(0),
        )
        .optional()?)
}

fn collect_attempt_changed_files(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT event FROM timeline
         WHERE requirement=?1 AND task=?2 AND attempt=?3
           AND json_extract(event,'$.kind')='files'
         ORDER BY id ASC",
    )?;
    let mut files: Vec<(String, String)> = Vec::new();
    let mut idx_by_path: HashMap<String, usize> = HashMap::new();
    let mut rows = stmt.query(params![s, task, attempt])?;
    while let Some(row) = rows.next()? {
        let ev: Value = row.get(0)?;
        if ev.get("replace").and_then(Value::as_bool) == Some(true) {
            files.clear();
            idx_by_path.clear();
        }
        let Some(items) = ev.get("files").and_then(Value::as_array) else {
            continue;
        };
        for item in items {
            let Some(path) = item
                .get("path")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
            else {
                continue;
            };
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
            if let Some(&idx) = idx_by_path.get(path) {
                files[idx].1 = kind.to_owned();
            } else {
                let idx = files.len();
                idx_by_path.insert(path.to_owned(), idx);
                files.push((path.to_owned(), kind.to_owned()));
            }
        }
    }
    Ok(files
        .into_iter()
        .map(|(path, kind)| json!({"path": path, "kind": kind}))
        .collect())
}

fn carry_forward_changed_files(
    db: &Connection,
    s: &str,
    src_task: &str,
    src_attempt: &str,
    dst_task: &str,
    dst_attempt: &str,
) -> Result<()> {
    let files = collect_attempt_changed_files(db, s, src_task, src_attempt)?;
    if !files.is_empty() {
        log(
            db,
            s,
            Some(dst_task),
            Some(dst_attempt),
            &json!({"kind": "files", "files": files, "replace": true}),
        )?;
    }
    Ok(())
}

fn claim_task_inputs(db: &Connection, s: &str, task: &str, attempt: &str) -> Result<Vec<Value>> {
    ensure!(db.prepare("SELECT 1 FROM tasks WHERE requirement=? AND id=? AND current_attempt=? AND enabled=1 AND state='running'")?
        .exists(params![s, task, attempt])?, "任务运行已更新");
    let mut messages = rows(
        db,
        "UPDATE messages SET delivery_attempt=?1,delivery_status='queuedForNextRun'
        WHERE requirement=?2 AND target_task_id=?3 AND delivery_attempt IS NOT ?1
          AND (delivery_status='queuedForNextRun' OR (delivery_status='agentReceived'
               AND correction IS NOT NULL AND correction->'$.result' IS NULL))
        RETURNING id,content,task_instruction AS instruction,attachments AS 'attachments:json',
                  correction AS 'correction:json'",
        params![attempt, s, task],
    )?;
    messages.sort_by_key(|m| m["id"].as_i64());
    Ok(messages)
}

pub(crate) fn acknowledge_task_inputs(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<()> {
    db.execute("UPDATE messages SET delivery_status='agentReceived',delivery_seq=(SELECT n+1 FROM sequence)
        WHERE requirement=?1 AND target_task_id=?2 AND delivery_attempt=?3 AND delivery_status='queuedForNextRun'
        AND EXISTS(SELECT 1 FROM tasks WHERE requirement=?1 AND id=?2 AND current_attempt=?3 AND enabled=1 AND state='running')",
        params![s, task, attempt])?;
    Ok(())
}

fn effective_task_skills(
    assigned: &[String],
    mentioned: &[String],
    allowed: &HashSet<String>,
) -> Vec<String> {
    let mut effective = Vec::new();
    for name in assigned.iter().chain(mentioned) {
        if crate::skills::is_task_skill(name) && allowed.contains(name) && !effective.contains(name)
        {
            effective.push(name.clone());
        }
    }
    effective
}

fn worker_session_purpose(
    workspace: TaskWorkspace,
    effective_skills: &[String],
) -> process::SessionPurpose {
    match workspace {
        TaskWorkspace::Readonly => {
            process::SessionPurpose::Standard(process::CodexPolicy::ReadOnly)
        }
        TaskWorkspace::Direct | TaskWorkspace::Worktree => {
            match process::Subagents::for_skills(effective_skills) {
                process::Subagents::Enabled => process::SessionPurpose::Simplify,
                process::Subagents::Disabled => process::SessionPurpose::Standard(
                    process::CodexPolicy::Worker(process::Subagents::Disabled),
                ),
            }
        }
    }
}

fn append_task_inputs(
    st: &State,
    message: &mut Value,
    key: &str,
    mut inputs: Vec<Value>,
    dir: &Path,
    skills: &mut Vec<String>,
) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let attachments = message["attachments"]
        .as_array_mut()
        .context("缺少附件列表")?;
    for input in &mut inputs {
        if input["correction"].is_null() {
            input
                .as_object_mut()
                .expect("message row")
                .remove("correction");
        }
        skills.extend(crate::skills::mentioned_names(field(input, "content")?));
        let mid = input["id"].as_i64().context("缺少补充消息 ID")?;
        if input["attachments"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            let dir = dir.join(mid.to_string());
            fs::create_dir(&dir)?;
            prepare_attachments(st, input, &dir, false)?;
        }
        if let Some(Value::Array(files)) = input
            .as_object_mut()
            .expect("message row")
            .remove("attachments")
        {
            for mut file in files {
                file["sourceMessageId"] = json!(mid);
                attachments.push(file);
            }
        }
    }
    message[key] = Value::Array(inputs);
    Ok(())
}

fn received_task_inputs(
    db: &Connection,
    s: &str,
    task: &str,
    resuming: bool,
) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT id,content,task_instruction AS instruction,attachments AS 'attachments:json',
            correction AS 'correction:json' FROM messages
        WHERE requirement=?1 AND target_task_id=?2 AND delivery_status='agentReceived'
        AND (NOT ?3 OR json_array_length(attachments)>0 OR correction IS NOT NULL OR id IN (
            SELECT value FROM messages m,json_each(m.correction,'$.sourceMessages')
            WHERE m.requirement=?1 AND m.target_task_id=?2 AND m.correction IS NOT NULL))
        ORDER BY id",
        params![s, task, resuming],
    )
}

enum AttemptEnd {
    Completed(Option<String>),
    Sleeping,
    Retry,
    RetryBoard,
    RecheckStop,
    Pause(String),
}

fn format_sleep_stage(reason: Option<&str>) -> String {
    let Some(reason) = reason.map(str::trim).filter(|s| !s.is_empty()) else {
        return "休眠中".to_owned();
    };
    let (short, _) = crate::prompts::truncate_chars_counted(reason, 48);
    format!("休眠中：{short}")
}

fn latest_attempt_summary(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT json_extract(event, '$.text') FROM timeline
             WHERE requirement = ?1 AND task = ?2 AND attempt = ?3
               AND json_extract(event, '$.kind') = 'summary'
             ORDER BY id DESC LIMIT 1",
            params![s, task, attempt],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

fn record_attempt_summary_observation_if_no_handoff(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<()> {
    if !board::has_attempt_handoff_post(db, s, task, attempt)?
        && let Some(summary) = latest_attempt_summary(db, s, task, attempt)?
    {
        record_worker_summary_observation(db, s, task, attempt, &summary);
    }
    Ok(())
}

fn auto_handoff_body(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    sha: Option<&str>,
) -> Result<String> {
    let summary = latest_attempt_summary(db, s, task, attempt)?;
    if let Some(text) = summary.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        return Ok(
            crate::prompts::truncate_head_tail_counted(text, board::MAX_POST_BODY_CHARS)
                .0
                .into_owned(),
        );
    }
    let (plan_key, title): (String, Option<String>) = db.query_row(
        "SELECT plan_key, definition->>'$.title' FROM tasks WHERE id = ?1 AND requirement = ?2",
        params![task, s],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let label = title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != plan_key.as_str())
        .map_or_else(
            || plan_key.clone(),
            |t| format!("{t}（{plan_key}）"),
        );
    Ok(match sha.filter(|v| !v.is_empty()) {
        Some(commit) => format!("任务 {label} 已完成（提交 {}）。", &commit[..commit.len().min(8)]),
        None => format!("任务 {label} 已完成。"),
    })
}

struct FinishAttemptOutcome {
    pause_notice: Option<String>,
    auto_handoff: Option<board::BoardPost>,
}

fn correction_instruction(
    st: &State,
    id: i64,
    mut row: Value,
    dir: &Path,
) -> Result<process::TaskInstruction> {
    let dir = dir.join(format!("correction-{id}"));
    fs::create_dir(&dir)?;
    let Value::Array(mut inputs) = row["sources"].take() else {
        bail!("缺少修正来源消息");
    };
    row.as_object_mut().expect("message row").retain(|key, _| {
        matches!(key.as_str(), "id" | "content" | "instruction" | "attachments")
    });
    inputs.push(row);
    let mut message = json!({"id":id,"attachments":[],"correctionIds":[id]});
    let mut skills = Vec::new();
    append_task_inputs(st, &mut message, "taskInputs", inputs, &dir, &mut skills)?;
    if skills.iter().any(|name| crate::skills::is_task_skill(name)) {
        return Ok(process::TaskInstruction::Interrupt);
    }
    let images = prepare_attachments(st, &mut message, &dir, true)?;
    Ok(process::TaskInstruction::Append {
        prompt: crate::prompts::worker_correction_prompt(&message),
        images,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "task signal watcher coordinates session/task identity, attachments dir, board watermark, and broadcast/done channels"
)]
async fn watch_task_signals(
    st: &Arc<State>,
    root: &str,
    s: &str,
    task: &str,
    task_key: &str,
    provider: &str,
    attempt: &str,
    dir: &Path,
    initial_board_post_id: i64,
    slot: &mut ActiveWorkerSlot,
    mut topics: tokio::sync::broadcast::Receiver<String>,
    mut done: tokio::sync::oneshot::Receiver<()>,
) -> Result<Option<AttemptEnd>> {
    use process::TaskControlEvent::*;
    use tokio::sync::broadcast::error::RecvError;
    use tokio::time::{Duration, Instant, sleep_until};

    let corr_prefix = format!("intervention:{task}:");
    // Antigravity's main prompt must not overlap an automatic board append.
    let live_board = provider == "codex";
    let board_prefix = format!("board_mention:{task}:");
    let normalized_key = board::normalize_key(task_key)
        .ok()
        .flatten()
        .unwrap_or_else(|| task_key.to_owned());
    let coalesce = Duration::from_millis(150);
    let sweep = Duration::from_secs(30);
    let mut backoff = Duration::from_secs(1);
    let mut board_due = Instant::now() + coalesce;
    let mut pending = true;
    let mut check_initial_corrections = true;

    loop {
        let (check_corrections, check_board) = if std::mem::take(&mut check_initial_corrections) {
            if !matches!(
                done.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ) {
                return Ok(None);
            }
            (true, false)
        } else {
            tokio::select! {
                biased;
                _ = &mut done => return Ok(None),
                _ = sleep_until(board_due), if live_board => (false, true),
                topic = topics.recv() => {
                    let (correction, board) = match topic {
                        Ok(topic) => (topic.starts_with(&corr_prefix), topic.starts_with(&board_prefix)),
                        Err(RecvError::Closed) => return Ok(None),
                        Err(RecvError::Lagged(_)) => (true, true),
                    };
                    if live_board && board && !pending {
                        pending = true;
                        board_due = Instant::now() + coalesce;
                    }
                    (correction, false)
                }
            }
        };

        if check_corrections {
            let rows = {
                let st = Arc::clone(st);
                let s = s.to_owned();
                let task = task.to_owned();
                tokio::task::spawn_blocking(move || {
                    st.read(|db| corrections::for_task(db, &s, &task))
                })
                .await
                .context("读取任务修正任务异常退出")??
            };
            for row in rows {
                if row["deliveryStatus"] != "queuedForNextRun"
                    || row["deliveryAttempt"] == attempt
                    || !row["correction"]["result"].is_null()
                {
                    continue;
                }
                let id = row["id"].as_i64().context("缺少修正编号")?;
                let instruction = {
                    let st = Arc::clone(st);
                    let dir = dir.to_path_buf();
                    tokio::task::spawn_blocking(move || correction_instruction(&st, id, row, &dir))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or(process::TaskInstruction::Interrupt)
                };
                let Some(mut receipt) = st.notify_task(s, task, attempt, instruction) else {
                    return Ok(None);
                };
                match receipt.recv().await {
                    Some(Appended) => {
                        let st = Arc::clone(st);
                        let root = root.to_owned();
                        let s = s.to_owned();
                        let task = task.to_owned();
                        let attempt = attempt.to_owned();
                        tokio::task::spawn_blocking(move || {
                            st.write(&root, |db| {
                                corrections::acknowledge(db, &s, &task, &attempt, id)
                            })
                        })
                        .await
                        .context("确认任务修正任务异常退出")??;
                    }
                    Some(WaitingForStop) => {
                        release_stopping_slot(st, root, s, task, attempt, slot).await?;
                        return Ok(await_stop_after_interrupt(receipt).await);
                    }
                    _ => return Ok(None),
                }
            }
        }

        if check_board {
            let mut posts = {
                let st = Arc::clone(st);
                let s = s.to_owned();
                let task = task.to_owned();
                let key = normalized_key.clone();
                let after_id = initial_board_post_id;
                tokio::task::spawn_blocking(move || {
                    st.read(|db| board::live_mentions_after(db, &s, &task, &key, after_id))
                })
                .await
                .context("读取公告板实时提及任务异常退出")??
            };
            if posts.is_empty() {
                pending = false;
                backoff = Duration::from_secs(1);
                board_due = Instant::now() + sweep;
                continue;
            }
            board::delivery_batch(&mut posts, &HashSet::new());
            let max_id = posts.last().expect("non-empty board posts").id;
            let instruction = process::TaskInstruction::AppendBoard {
                prompt: crate::prompts::worker_board_mention_prompt(&posts),
            };
            let Some(mut receipt) = st.notify_task(s, task, attempt, instruction) else {
                return Ok(None);
            };
            pending = true;
            match receipt.recv().await {
                Some(Appended) => {
                    let st = Arc::clone(st);
                    let s = s.to_owned();
                    let task = task.to_owned();
                    let attempt = attempt.to_owned();
                    tokio::task::spawn_blocking(move || {
                        st.write_silent(|db| {
                            board::mark_live_mentions_delivered(db, &s, &task, &attempt, max_id)
                        })
                    })
                    .await
                    .context("更新公告板实时提及游标任务异常退出")??;
                    backoff = Duration::from_secs(1);
                    board_due = Instant::now() + coalesce;
                }
                Some(Deferred) => {
                    board_due = Instant::now() + backoff;
                    backoff = (backoff * 2).min(sweep);
                }
                _ => return Ok(None),
            }
        }
    }
}

async fn await_stop_after_interrupt(mut receipt: process::TaskReceipt) -> Option<AttemptEnd> {
    while let Some(event) = receipt.recv().await {
        if event == process::TaskControlEvent::StopConfirmed {
            return Some(AttemptEnd::Retry);
        }
    }
    (!receipt.is_cancelled()).then_some(AttemptEnd::RecheckStop)
}

async fn release_stopping_slot(
    st: &Arc<State>,
    root: &str,
    s: &str,
    task: &str,
    attempt: &str,
    slot: &mut ActiveWorkerSlot,
) -> Result<()> {
    let Some(slot) = slot.slot.take() else {
        return Ok(());
    };
    let st = Arc::clone(st);
    let root = root.to_owned();
    let s = s.to_owned();
    let task = task.to_owned();
    let attempt = attempt.to_owned();
    tokio::task::spawn_blocking(move || {
        st.write(&root, |db| {
            set_task_stage(db, &s, &task, &attempt, "等待执行者停止")
        })?;
        slot.release();
        wake_waiting_sessions(&st);
        if let Err(error) = schedule(&st, &root, &s) {
            log::error!("停止期间调度其他任务失败: {error:#}");
        }
        Ok(())
    })
    .await
    .context("更新任务等待停止阶段任务异常退出")?
}

fn check_reports(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    reply: &mut String,
) -> Result<Option<AttemptEnd>> {
    let mut pending = corrections::for_task(db, s, task)?;
    pending.retain(|m| m["correction"]["result"].is_null());
    if pending.is_empty() {
        return Ok(None);
    }
    let reports = commit::take_reports(reply);
    let mut retry = false;
    let mut missing = Vec::new();
    let mut reasons = Vec::new();
    for message in pending {
        if message["deliveryStatus"] != "agentReceived" || message["deliveryAttempt"] != attempt {
            retry = true;
            continue;
        }
        let id = message["id"].as_i64().context("缺少修正编号")?;
        let report = reports.get(&id);
        if let Some(blocked) = report.filter(|r| r["status"] == "blocked") {
            reasons.push(format!("修正 {id} 未落实：{}", field(blocked, "summary")?));
            continue;
        }
        match corrections::record_result(db, s, task, attempt, id, report)? {
            corrections::Outcome::Recorded => {}
            corrections::Outcome::Retry => retry = true,
            corrections::Outcome::Pause => missing.push(id),
            corrections::Outcome::Ignored => bail!("修正投递状态已更新"),
        }
    }
    if !missing.is_empty() {
        reasons.push(format!("自动续跑后仍缺少修正 {missing:?} 的有效处理回报。"));
    }
    if !reasons.is_empty() {
        reasons.push("任务已暂停，请核对工作区后重试。".to_owned());
        return Ok(Some(AttemptEnd::Pause(reasons.join("\n"))));
    }
    Ok(retry.then_some(AttemptEnd::Retry))
}

fn finish_task_attempt_detailed(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    resuming: bool,
    result: Result<AttemptEnd>,
) -> Result<FinishAttemptOutcome> {
    if !db
        .prepare(
            "SELECT 1 FROM tasks WHERE requirement=? AND id=? AND current_attempt=? AND enabled=1 AND state='running'",
        )?
        .exists(params![s, task, attempt])?
    {
        return Ok(FinishAttemptOutcome {
            pause_notice: None,
            auto_handoff: None,
        });
    }
    let mut notice = None;
    let mut auto_handoff = None;
    let mut clear_expected_head = false;
    let has_pending_messages = || -> Result<bool> {
        Ok(db
            .prepare_cached(
                "SELECT 1 FROM messages WHERE requirement=? AND target_task_id=?
                 AND (delivery_status='queuedForNextRun' OR (correction IS NOT NULL AND correction->'$.result' IS NULL))",
            )?
            .exists(params![s, task])?)
    };
    let (state, stage, sha, error) = match result {
        Ok(AttemptEnd::RecheckStop) => {
            board::clear_sleep_state(db, s, task)?;
            ("running", "自动核验执行者停止".to_owned(), None, None)
        }
        Ok(AttemptEnd::RetryBoard) => {
            board::clear_sleep_state(db, s, task)?;
            clear_expected_head = true;
            ("waiting", "等待公告板新帖续跑".to_owned(), None, None)
        }
        Ok(AttemptEnd::Retry) => {
            board::clear_sleep_state(db, s, task)?;
            clear_expected_head = true;
            ("waiting", "等待修正续跑".to_owned(), None, None)
        }
        Ok(AttemptEnd::Pause(reason)) => {
            board::clear_sleep_state(db, s, task)?;
            notice = Some(reason.clone());
            ("resume_failed", "修正待确认".to_owned(), None, Some(reason))
        }
        Ok(AttemptEnd::Sleeping) => {
            clear_expected_head = true;
            if has_pending_messages()? || board::pending_important(db, s, task)? {
                board::clear_sleep_state(db, s, task)?;
                ("waiting", "等待依赖".to_owned(), None, None)
            } else {
                match board::verify_sleep_before_commit(db, s, task)? {
                    board::SleepCommitCheck::Confirmed(cur) => {
                        let stage = format_sleep_stage(cur.sleep_reason.as_deref());
                        log(
                            db,
                            s,
                            Some(task),
                            Some(attempt),
                            &json!({
                                "kind": "stage",
                                "text": stage,
                                "sleepAfterPostId": cur.sleep_after_post_id,
                                "sleepWaitFor": cur.sleep_wait_for,
                            }),
                        )?;
                        ("sleeping", stage, None, None)
                    }
                    board::SleepCommitCheck::Aborted => {
                        ("waiting", "等待公告板新帖续跑".to_owned(), None, None)
                    }
                }
            }
        }
        Ok(AttemptEnd::Completed(sha)) => {
            if board::pending_important(db, s, task)? {
                board::clear_sleep_state(db, s, task)?;
                record_attempt_summary_observation_if_no_handoff(db, s, task, attempt)?;
                ("waiting", "等待公告板新帖续跑".to_owned(), sha, None)
            } else if has_pending_messages()? {
                record_attempt_summary_observation_if_no_handoff(db, s, task, attempt)?;
                ("waiting", "等待依赖".to_owned(), sha, None)
            } else {
                board::clear_sleep_state(db, s, task)?;
                if !board::has_attempt_handoff_post(db, s, task, attempt)? {
                    let body = auto_handoff_body(db, s, task, attempt, sha.as_deref())?;
                    auto_handoff =
                        Some(board::create_auto_handoff_post(db, s, task, attempt, body)?);
                }
                ("artifact_ready", "已完成".to_owned(), sha, None)
            }
        }
        Err(ref e) if let Some(pause) = e.downcast_ref::<commit::Pause>() => {
            board::clear_sleep_state(db, s, task)?;
            log(
                db,
                s,
                Some(task),
                Some(attempt),
                &json!({"kind":"summary","text":pause.summary}),
            )?;
            if !board::has_attempt_handoff_post(db, s, task, attempt)? {
                record_worker_summary_observation(db, s, task, attempt, &pause.summary);
            }
            (
                "resume_failed",
                "提交文本待修正".to_owned(),
                None,
                Some(e.to_string()),
            )
        }
        Err(e) if resuming => {
            board::clear_sleep_state(db, s, task)?;
            pause_resume(db, s, task, Some(attempt), &format!("恢复任务会话失败: {e}"))?;
            return Ok(FinishAttemptOutcome {
                pause_notice: None,
                auto_handoff: None,
            });
        }
        Err(e) => {
            board::clear_sleep_state(db, s, task)?;
            ("failed", "失败".to_owned(), None, Some(e.to_string()))
        }
    };
    db.execute(
        "UPDATE tasks SET state=?,stage=?,artifact=coalesce(?,artifact),error=? WHERE id=?",
        params![state, stage, sha, error, task],
    )?;
    if let Some(ref err_msg) = error {
        record_worker_error_observation(db, s, task, Some(attempt), err_msg);
    }
    db.execute(
        "UPDATE worktrees SET artifact=? WHERE id=?",
        params![sha, attempt],
    )?;
    if clear_expected_head {
        db.execute(
            "UPDATE task_runs SET expected_head=NULL WHERE attempt=?",
            [attempt],
        )?;
    } else if let Some(sha) = sha {
        db.execute(
            "UPDATE task_runs SET expected_head=? WHERE attempt=? AND provider='codex'",
            params![sha, attempt],
        )?;
    }
    Ok(FinishAttemptOutcome {
        pause_notice: notice,
        auto_handoff,
    })
}

#[cfg(test)]
fn finish_task_attempt(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    resuming: bool,
    result: Result<AttemptEnd>,
) -> Result<Option<String>> {
    Ok(finish_task_attempt_detailed(db, s, task, attempt, resuming, result)?.pause_notice)
}

#[derive(Clone, Debug)]
struct CrossTaskFork {
    from: String,
    source_kind: &'static str,
    source_label: String,
    source_workspace: Option<TaskWorkspace>,
    source_task_id: Option<String>,
    source_attempt: Option<String>,
}

#[derive(Clone, Debug)]
struct CrossTaskForkFallback {
    from: String,
    source_kind: &'static str,
    reason: &'static str,
    worker_provider: String,
    source_provider: Option<String>,
    source_task_id: Option<String>,
    source_attempt: Option<String>,
    detail: String,
}

enum CrossTaskForkResolution {
    Fork {
        run: Value,
        origin: CrossTaskFork,
    },
    Fallback(CrossTaskForkFallback),
}

enum TaskSessionPlan {
    New,
    Resume(Value),
    Fork {
        run: Value,
        source_artifact: Option<String>,
        cross_task: Option<CrossTaskFork>,
    },
}

fn log_cross_task_fork_fallback(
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

fn resolve_cross_task_fork(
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
            db.query_row(
                "SELECT e.event->>'$.threadTotal'
                 FROM timeline e
                 WHERE e.requirement = ?1 AND e.task IS NULL
                   AND e.event->>'$.kind' = 'coordinator_call'
                   AND e.event->>'$.provider' = 'codex'
                   AND e.event->>'$.thread' = ?2
                   AND json_type(e.event, '$.threadTotal') = 'object'
                 ORDER BY e.id DESC LIMIT 1",
                params![s, saved.thread],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
        } else {
            None
        };
        let last_context_usage = if usage["size"].as_u64().unwrap_or(0) > 0 {
            json!({
                "used": usage["used"].as_u64().unwrap_or(0),
                "size": usage["size"].as_u64().unwrap_or(0),
            })
        } else {
            Value::Null
        };
        let session_model = usage["sessionModel"]
            .as_str()
            .filter(|v| !v.is_empty() && *v != "default")
            .or_else(|| saved.model.as_deref().filter(|v| !v.is_empty() && *v != "default"));
        let run = json!({
            "thread": saved.thread,
            "provider": saved.provider,
            "session_model": session_model,
            "model_override": i64::from(usage["modelOverride"] == true),
            "effort_override": i64::from(usage["effortOverride"] == true),
            "last_turn": last_turn,
            "last_context_usage": last_context_usage,
            "usage": codex_usage_str,
            "already_resumed": 0,
            "task": Value::Null,
            "attempt": Value::Null,
        });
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
            format!("上游任务 {fork_target} 当前状态为 {upstream_state}（未完成），已降级为新开会话"),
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
        && run["last_turn"].as_str().is_none_or(|id| id.trim().is_empty())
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
    let source_workspace = match upstream["workspace"].as_str() {
        Some("readonly") => TaskWorkspace::Readonly,
        Some("direct") => TaskWorkspace::Direct,
        _ => TaskWorkspace::Worktree,
    };
    let title = upstream["title"].as_str().unwrap_or("").trim();
    let source_label = if !title.is_empty() && title != fork_target {
        format!("上游任务 {fork_target}（{title}）")
    } else {
        format!("上游任务 {fork_target}")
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

fn resolve_attempt_artifact(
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

fn resolve_attempt_task(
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

pub(crate) const MAX_WORKER_COMPACT_RECOVERIES: usize = 2;

const WORKER_ROLLOVER_STATUS_MAX_CHARS: usize = 800;
const WORKER_ROLLOVER_DIFF_MAX_CHARS: usize = 1_200;
const WORKER_COMPACT_STATUS_MAX_CHARS: usize = 350;
const WORKER_COMPACT_DIFF_MAX_CHARS: usize = 550;
const WORKER_ROLLOVER_TIMELINE_EVENTS: usize = 12;

fn load_previous_run(db: &Connection, requirement: &str, attempt: &str) -> Result<Option<Value>> {
    Ok(rows(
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
                 ORDER BY e.id DESC LIMIT 1) last_turn,
                (SELECT e.event FROM timeline e
                 WHERE e.requirement=t.requirement AND e.task=c.task AND e.attempt=c.attempt
                   AND e.event->>'$.kind'='context_usage'
                   AND e.id > coalesce((
                       SELECT max(r.id) FROM timeline r
                       WHERE r.requirement=t.requirement AND r.task=c.task AND r.attempt=c.attempt
                         AND r.event->>'$.kind'='worker_context_rollover'
                   ), 0)
                 ORDER BY e.id DESC LIMIT 1) AS 'last_context_usage:json',
                t.enabled,t.current_attempt,t.dir task_dir,
                coalesce(t.definition->>'$.workspace','worktree') prev_workspace
         FROM task_runs c
         JOIN tasks t ON t.id=c.task
         LEFT JOIN worktrees w ON w.id=c.attempt AND w.requirement=t.requirement AND w.task IS NOT NULL
         WHERE c.attempt=? AND t.requirement=?",
        params![attempt, requirement],
    )?
    .pop())
}

fn run_context_window(run: &Value) -> crate::prompts::context::ContextWindow {
    let usage = &run["last_context_usage"];
    crate::prompts::context::ContextWindow {
        size: usage["size"].as_u64().unwrap_or_default(),
        used: usage["used"].as_u64().unwrap_or_default(),
    }
}

fn attach_stop_recorder(
    control: &mut process::TaskControl,
    st: &Arc<State>,
    task: &str,
    attempt: &str,
    provider: &str,
) {
    let st = Arc::clone(st);
    let task = task.to_owned();
    let attempt = attempt.to_owned();
    let provider = provider.to_owned();
    control.record_stops(Box::new(move |target, event| {
        st.write_silent(|db| record_stop_target(db, &task, &attempt, &provider, target, event))
    }));
}

fn board_delivery_watermark(db: &Connection, s: &str, tid: &str) -> Result<i64> {
    Ok(db
        .query_row(
            "SELECT coalesce(max(last_read_post_id, last_delivered_post_id), 0)
             FROM board_cursors WHERE requirement = ?1 AND task_id = ?2",
            params![s, tid],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn current_attempt_task_inputs(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<Vec<Value>> {
    rows(
        db,
        "SELECT id,content,task_instruction AS instruction,attachments AS 'attachments:json',
                correction AS 'correction:json'
         FROM messages
         WHERE requirement=?1 AND target_task_id=?2 AND delivery_attempt=?3
           AND delivery_status IN ('queuedForNextRun', 'agentReceived')
         ORDER BY id",
        params![s, task, attempt],
    )
}

fn parse_worker_handoff_summary(raw: &str) -> Result<crate::prompts::WorkerHandoffSummary> {
    let parsed: crate::prompts::WorkerHandoffSummary = serde_json::from_str(raw.trim())?;
    ensure!(parsed.has_content(), "提取的子代理交接摘要为空");
    Ok(parsed)
}

fn format_tree_file_changes(files: &[project::TreeFileChange], max_chars: usize) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for file in files {
        let _ = writeln!(out, "- [{}] {}", file.kind, file.path);
    }
    crate::prompts::truncate_head_tail_counted(out.trim(), max_chars)
        .0
        .into_owned()
}

fn format_timeline_files_event(files: &[Value], max_chars: usize) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for file in files {
        let Some(path) = file["path"].as_str().filter(|p| !p.is_empty()) else {
            continue;
        };
        let kind = file["kind"].as_str().unwrap_or("update");
        let _ = writeln!(out, "- [{kind}] {path}");
    }
    crate::prompts::truncate_head_tail_counted(out.trim(), max_chars)
        .0
        .into_owned()
}

#[expect(
    clippy::too_many_arguments,
    reason = "workspace state snapshot spans worktree git commands, direct tree diffs, and readonly fallback"
)]
async fn collect_workspace_rollover_state(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    base: &str,
    previous_task: Option<&str>,
    previous_attempt: Option<&str>,
    workspace: &WorkerWorkspace,
    budget_mode: crate::prompts::WorkerBudgetMode,
    cancel: &Cancellation,
) -> Result<String> {
    use std::fmt::Write as _;
    let (status_cap, diff_cap) = match budget_mode {
        crate::prompts::WorkerBudgetMode::Normal => (
            WORKER_ROLLOVER_STATUS_MAX_CHARS,
            WORKER_ROLLOVER_DIFF_MAX_CHARS,
        ),
        crate::prompts::WorkerBudgetMode::Compact => (
            WORKER_COMPACT_STATUS_MAX_CHARS,
            WORKER_COMPACT_DIFF_MAX_CHARS,
        ),
    };
    match workspace {
        WorkerWorkspace::Readonly => {
            Ok("只读工作区模式（未修改仓库文件），以下结合前序调研与执行摘要续作。".to_owned())
        }
        WorkerWorkspace::Worktree { start_head, .. } => {
            let status = project::git_cancellable_async(
                dir,
                &[
                    "--no-optional-locks",
                    "status",
                    "--short",
                    "--untracked-files=normal",
                ],
                cancel,
            )
            .await
            .unwrap_or_default();
            let diff_since_start = project::git_cancellable_async(
                dir,
                &["--no-optional-locks", "diff", "--stat", start_head, "--"],
                cancel,
            )
            .await
            .unwrap_or_default();
            let diff_since_base = if !base.is_empty() && base != start_head.as_str() {
                project::git_cancellable_async(
                    dir,
                    &[
                        "--no-optional-locks",
                        "diff",
                        "--stat",
                        base,
                        start_head,
                        "--",
                    ],
                    cancel,
                )
                .await
                .unwrap_or_default()
            } else {
                String::new()
            };
            let mut out = String::new();
            let status = status.trim();
            if status.is_empty() {
                out.push_str("git status: 当前无未提交改动。\n");
            } else {
                let (clipped, _) = crate::prompts::truncate_head_tail_counted(status, status_cap);
                let _ = writeln!(out, "git status --short:\n{clipped}");
            }
            let diff_since_start = diff_since_start.trim();
            if !diff_since_start.is_empty() {
                let short_head = &start_head[..start_head.len().min(8)];
                let (clipped, _) =
                    crate::prompts::truncate_head_tail_counted(diff_since_start, diff_cap);
                let _ = writeln!(
                    out,
                    "相对本轮起点 ({short_head}) 的差异统计 (git diff --stat):\n{clipped}"
                );
            }
            let diff_since_base = diff_since_base.trim();
            if !diff_since_base.is_empty() {
                let short_base = &base[..base.len().min(8)];
                let short_head = &start_head[..start_head.len().min(8)];
                let base_cap = if diff_since_start.is_empty() {
                    diff_cap
                } else {
                    diff_cap / 2
                };
                let (clipped, _) =
                    crate::prompts::truncate_head_tail_counted(diff_since_base, base_cap);
                let _ = writeln!(
                    out,
                    "前序已提交相对基线 ({short_base}..{short_head}) 的差异统计 (git diff --stat):\n{clipped}"
                );
            }
            Ok(out.trim().to_owned())
        }
        WorkerWorkspace::Direct(baseline) => {
            let st = Arc::clone(st);
            let root = root.to_owned();
            let s = s.to_owned();
            let tid = tid.to_owned();
            let attempt = attempt.to_owned();
            let before_tree = baseline.before_tree.clone();
            let snapshot_id = baseline.snapshot_id;
            let baseline_paths = baseline.paths.clone();
            let clip_paths = baseline.clip_paths.clone();
            let turn_before_tree = baseline.turn_before_tree.clone();
            let previous_task = previous_task.map(str::to_owned);
            let previous_attempt = previous_attempt.map(str::to_owned);
            let cancel = cancel.clone();
            let max_chars = status_cap + diff_cap;
            tokio::task::spawn_blocking(move || -> Result<String> {
                ensure!(!cancel.is_cancelled(), "任务已停止");
                let snapshot_gate = st.gate("direct-snapshot", &root);
                let _snapshot_guard = snapshot_gate
                    .lock()
                    .expect("direct snapshot lock poisoned");
                ensure!(!cancel.is_cancelled(), "任务已停止");
                let repo_root = Path::new(&root);
                let current_tree = project::snapshot_working_tree(repo_root)?;
                let base_scope = if baseline_paths.is_none()
                    && has_concurrent_direct_activity(&st, &root, &tid, &attempt, snapshot_id)?
                {
                    clip_paths
                } else {
                    baseline_paths
                };
                let scope_paths = expand_direct_turn_scope(
                    repo_root,
                    base_scope,
                    turn_before_tree.as_deref(),
                    &current_tree,
                )?;
                let changed = project::diff_trees_name_status(
                    repo_root,
                    &before_tree,
                    &current_tree,
                    scope_paths.as_deref(),
                )?;
                if !changed.is_empty() {
                    let formatted = format_tree_file_changes(&changed, max_chars);
                    return Ok(format!(
                        "主工作区相对 DirectBaseline 的已变更文件：\n{formatted}"
                    ));
                }
                if let Some(prev_att) = previous_attempt.as_deref()
                    && prev_att != attempt
                {
                    let source_task = previous_task.as_deref().unwrap_or(&tid);
                    let prev_files: Option<Value> = st.read(|db| {
                        Ok(db
                            .query_row(
                                "SELECT event->'$.files' FROM timeline
                                 WHERE requirement=?1 AND task=?2 AND attempt=?3
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                params![s, source_task, prev_att],
                                |r| r.get(0),
                            )
                            .optional()?
                            .flatten())
                    })?;
                    if let Some(Value::Array(items)) = prev_files
                        && !items.is_empty()
                    {
                        let formatted = format_timeline_files_event(&items, max_chars);
                        return Ok(format!(
                            "主工作区本轮基线后暂无新增改动；前序轮次改动文件：\n{formatted}"
                        ));
                    }
                }
                Ok("主工作区相对 DirectBaseline 暂无新增改动。".to_owned())
            })
            .await
            .context("采集主工作区交接差异任务异常退出")?
        }
    }
}

fn latest_task_summary(db: &Connection, s: &str, task: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT json_extract(event, '$.text') FROM timeline
             WHERE requirement = ?1 AND task = ?2
               AND json_extract(event, '$.kind') = 'summary'
             ORDER BY id DESC LIMIT 1",
            params![s, task],
            |r| r.get(0),
        )
        .optional()?
        .flatten())
}

fn load_attempt_activity_bullets(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    item_cap: usize,
) -> Result<Vec<String>> {
    let mut events = rows(
        db,
        "SELECT event AS 'event:json' FROM timeline
         WHERE requirement = ?1 AND task = ?2 AND attempt = ?3
           AND json_extract(event, '$.kind') IN ('plan','commentary','partial_answer','final_answer','command','files','error')
         ORDER BY id DESC LIMIT ?4",
        params![s, task, attempt, WORKER_ROLLOVER_TIMELINE_EVENTS as i64],
    )?;
    events.reverse();
    let mut bullets = Vec::new();
    for row in events {
        let ev = &row["event"];
        let line = match ev["kind"].as_str() {
            Some("command") => {
                let cmd = ev["command"].as_str().unwrap_or("").trim();
                if cmd.is_empty() {
                    continue;
                }
                let status = if let Some(outcome) = ev["outcome"].as_str() {
                    outcome.to_owned()
                } else if let Some(code) = ev["exit"].as_i64() {
                    format!("exit={code}")
                } else {
                    "running".to_owned()
                };
                let err = ev["error"].as_str().map(str::trim).unwrap_or("");
                if err.is_empty() {
                    format!("命令 `{cmd}` ({status})")
                } else {
                    format!("命令 `{cmd}` ({status}): {err}")
                }
            }
            Some("files") => {
                let Some(files) = ev["files"].as_array() else {
                    continue;
                };
                let names: Vec<String> = files
                    .iter()
                    .filter_map(|f| {
                        let path = f["path"].as_str()?;
                        let kind = f["kind"].as_str().unwrap_or("update");
                        Some(format!("{kind}:{path}"))
                    })
                    .take(8)
                    .collect();
                if names.is_empty() {
                    continue;
                }
                format!("记录文件变更：{}", names.join(", "))
            }
            Some("error") => {
                let text = ev["error"]
                    .as_str()
                    .or_else(|| ev["text"].as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                format!("错误：{text}")
            }
            Some(kind @ ("plan" | "commentary" | "partial_answer" | "final_answer")) => {
                let text = ev["text"].as_str().map(str::trim).unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                let label = match kind {
                    "plan" => "计划",
                    "final_answer" => "阶段结论",
                    _ => "进展",
                };
                format!("{label}：{text}")
            }
            _ => continue,
        };
        let (clipped, _) = crate::prompts::truncate_chars_counted(&line, item_cap);
        bullets.push(format!("- {clipped}"));
    }
    Ok(bullets)
}

#[expect(
    clippy::too_many_arguments,
    reason = "synthesizes deterministic rollover summary from task timeline summaries, activity events, optional parent fallback, and delivered mentions"
)]
fn build_deterministic_worker_summary(
    db: &Connection,
    s: &str,
    tid: &str,
    task_key: &str,
    source_task: &str,
    source_attempt: Option<&str>,
    fallback_source: Option<(&str, &str)>,
    attempt_start_board_watermark: i64,
    include_delivered_mentions: bool,
    budget_mode: crate::prompts::WorkerBudgetMode,
) -> Result<String> {
    use std::fmt::Write as _;
    let (summary_cap, item_cap, total_cap) = match budget_mode {
        crate::prompts::WorkerBudgetMode::Normal => (1_200, 220, 2_500),
        crate::prompts::WorkerBudgetMode::Compact => (550, 140, 1_100),
    };
    let mut out = String::new();

    let mut latest_summary = match source_attempt {
        Some(att) => latest_attempt_summary(db, s, source_task, att)?,
        None => None,
    };
    if latest_summary.is_none()
        && let Some((fb_task, fb_att)) = fallback_source
    {
        latest_summary = latest_attempt_summary(db, s, fb_task, fb_att)?;
    }
    if latest_summary.is_none() {
        latest_summary = latest_task_summary(db, s, source_task)?;
    }
    if latest_summary.is_none()
        && let Some((fb_task, _)) = fallback_source
        && fb_task != source_task
    {
        latest_summary = latest_task_summary(db, s, fb_task)?;
    }
    if let Some(summary) = latest_summary
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let (clipped, _) = crate::prompts::truncate_head_tail_counted(summary, summary_cap);
        let _ = writeln!(out, "前序摘要：\n{clipped}");
    }

    let mut bullets = match source_attempt {
        Some(att) => load_attempt_activity_bullets(db, s, source_task, att, item_cap)?,
        None => Vec::new(),
    };
    if bullets.is_empty()
        && let Some((fb_task, fb_att)) = fallback_source
        && (Some(fb_att) != source_attempt || fb_task != source_task)
    {
        bullets = load_attempt_activity_bullets(db, s, fb_task, fb_att, item_cap)?;
    }
    if !bullets.is_empty() {
        let _ = writeln!(out, "近期执行轨迹：\n{}", bullets.join("\n"));
    }

    if include_delivered_mentions {
        let delivered_watermark = board_delivery_watermark(db, s, tid)?;
        if delivered_watermark > attempt_start_board_watermark {
            let normalized_key = board::normalize_key(task_key)
                .ok()
                .flatten()
                .unwrap_or_else(|| task_key.to_owned());
            let current_ctx = board::worker_board_context(db, s, tid)?;
            let already_present: HashSet<i64> = current_ctx
                .active_contracts
                .iter()
                .chain(&current_ctx.pinned_posts)
                .chain(&current_ctx.upstream_handoffs)
                .chain(&current_ctx.unread_mentions)
                .map(|p| p.id)
                .collect();
            let own_post_ids: HashSet<i64> = db
                .prepare_cached(
                    "SELECT id FROM board_posts WHERE requirement=?1 AND (author_task_id=?2 OR author_key=?3)",
                )?
                .query_map(params![s, tid, normalized_key], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let read = board::read_posts(
                db,
                s,
                &board::BoardReadQuery {
                    after_id: Some(attempt_start_board_watermark),
                    include_superseded: false,
                    advance_cursor: false,
                    limit: Some(30),
                    ..Default::default()
                },
            )?;
            let mut carried = Vec::new();
            for post in read.posts {
                if post.id > delivered_watermark || already_present.contains(&post.id) {
                    continue;
                }
                if post.author_task_id.as_deref() == Some(tid) || post.author_key == normalized_key {
                    continue;
                }
                let targets_me = post
                    .mentions
                    .iter()
                    .any(|m| m == &normalized_key || m == "all")
                    || post.reply_to.is_some_and(|id| own_post_ids.contains(&id));
                if !targets_me {
                    continue;
                }
                let (body, _) = crate::prompts::truncate_chars_counted(post.body.trim(), item_cap);
                carried.push(format!(
                    "- [#{} | {} | by {}]：{body}",
                    post.id, post.kind, post.author_key
                ));
            }
            if !carried.is_empty() {
                let _ = writeln!(
                    out,
                    "本轮此前已投递的公告板提及（新线程须继续落实）：\n{}",
                    carried.join("\n")
                );
            }
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        Ok("暂无前序文字摘要，请结合当前工作区状态、公告板上下文与任务定义直接续作。".to_owned())
    } else {
        Ok(crate::prompts::truncate_head_tail_counted(trimmed, total_cap)
            .0
            .into_owned())
    }
}

struct RolloverRecordParams<'a> {
    trigger: &'static str,
    source: &'static str,
    reason: &'static str,
    stage_label: &'a str,
    workspace: TaskWorkspace,
    used: Option<u64>,
    size: Option<u64>,
    previous_thread: Option<&'a str>,
    recovery_count: usize,
    error: Option<&'a str>,
}

fn clear_attempt_task_run(
    db: &Connection,
    attempt: &str,
) -> Result<(Option<String>, Option<String>)> {
    let existing: Option<(String, String)> = db
        .query_row(
            "SELECT thread, provider FROM task_runs WHERE attempt=?",
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    db.execute("DELETE FROM task_runs WHERE attempt=?", [attempt])?;
    let mut old_thread = None;
    let mut orphaned_agy = None;
    if let Some((thread, provider)) = existing {
        if provider == "antigravity"
            && !db
                .prepare("SELECT 1 FROM task_runs WHERE provider='antigravity' AND thread=?")?
                .exists([&thread])?
        {
            orphaned_agy = Some(thread.clone());
        }
        old_thread = Some(thread);
    }
    Ok((old_thread, orphaned_agy))
}

fn record_worker_rollover(
    st: &State,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    params: &RolloverRecordParams<'_>,
) -> Result<Option<String>> {
    let (old_thread, orphaned_agy) = st.write(root, |db| -> Result<_> {
        let (old_thread, orphaned_agy) = clear_attempt_task_run(db, attempt)?;
        let mut event = json!({
            "kind": "worker_context_rollover",
            "trigger": params.trigger,
            "source": params.source,
            "reason": params.reason,
            "workspace": params.workspace,
            "recoveryCount": params.recovery_count,
        });
        if let Some(used) = params.used {
            event["used"] = json!(used);
        }
        if let Some(size) = params.size {
            event["size"] = json!(size);
        }
        if let Some(prev) = old_thread.as_deref().or(params.previous_thread) {
            event["previousThread"] = json!(prev);
        }
        if let Some(err) = params.error.map(str::trim).filter(|e| !e.is_empty()) {
            let (clipped, _) = crate::prompts::truncate_chars_counted(err, 400);
            event["error"] = json!(clipped);
        }
        log(db, s, Some(tid), Some(attempt), &event)?;
        set_task_stage(db, s, tid, attempt, params.stage_label)?;
        Ok((old_thread, orphaned_agy))
    })?;
    if let Some(agy_thread) = orphaned_agy {
        st.agent.clean_agy_conversations(&[agy_thread]);
    }
    Ok(old_thread)
}

#[expect(
    clippy::too_many_arguments,
    reason = "rebuilds fresh-thread worker prompt bundle on blocking threadpool across rollover and fallback paths"
)]
async fn rebuild_fresh_prompt_bundle(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    round_dir: PathBuf,
    spec: &TaskSpec,
    provider: &str,
    nsh_restrictions: bool,
    has_handoff_from: bool,
    allowed_user_skills: &HashSet<String>,
    repair: Option<&Value>,
    budget_mode: crate::prompts::WorkerBudgetMode,
    rollover_section: &str,
    join_err: &'static str,
) -> Result<(Vec<String>, Option<String>, String, i64, Vec<String>, bool)> {
    let st = Arc::clone(st);
    let root = root.to_owned();
    let s = s.to_owned();
    let tid = tid.to_owned();
    let attempt = attempt.to_owned();
    let dir = dir.to_path_buf();
    let spec = spec.clone();
    let provider = provider.to_owned();
    let allowed_user_skills = allowed_user_skills.clone();
    let repair = repair.cloned();
    let rollover_section = rollover_section.to_owned();
    tokio::task::spawn_blocking(move || {
        build_worker_prompt_bundle(
            &st,
            &root,
            &s,
            &tid,
            &attempt,
            &dir,
            &round_dir,
            &spec,
            &provider,
            nsh_restrictions,
            has_handoff_from,
            &allowed_user_skills,
            repair.as_ref(),
            None,
            None,
            crate::prompts::WorkerSessionMode::Fresh,
            budget_mode,
            true,
            &rollover_section,
            "",
        )
    })
    .await
    .context(join_err)?
}

#[expect(
    clippy::too_many_arguments,
    reason = "rebuilds fresh-thread worker message, attachments, board context, skills, and prompt atomically on rollover"
)]
fn build_worker_prompt_bundle(
    st: &State,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    round_image_dir: &Path,
    spec: &TaskSpec,
    provider: &str,
    nsh_restrictions: bool,
    has_handoff_from: bool,
    allowed_user_skills: &HashSet<String>,
    repair: Option<&Value>,
    existing_message: Option<Value>,
    existing_effective_skills: Option<Vec<String>>,
    session_mode: crate::prompts::WorkerSessionMode,
    budget_mode: crate::prompts::WorkerBudgetMode,
    is_fresh: bool,
    rollover_section: &str,
    cross_task_fork_section: &str,
) -> Result<(Vec<String>, Option<String>, String, i64, Vec<String>, bool)> {
    fs::create_dir_all(round_image_dir)?;
    let (mut message, effective_skills, reloaded_has_inputs) = match (
        existing_message,
        existing_effective_skills,
    ) {
        (Some(msg), Some(skills)) => (msg, skills, false),
        _ => {
            let (mut message, current_inputs, all_received) = st.read(|db| {
                let message = one(
                    db,
                    "SELECT m.id,m.content,m.attachments AS 'attachments:json'
                     FROM tasks t JOIN messages m ON m.id=t.source WHERE t.id=?",
                    [tid],
                )?;
                let current_inputs = current_attempt_task_inputs(db, s, tid, attempt)?;
                let all_received = received_task_inputs(db, s, tid, false)?;
                Ok((message, current_inputs, all_received))
            })?;
            let current_ids: HashSet<i64> = current_inputs
                .iter()
                .filter_map(|m| m["id"].as_i64())
                .collect();
            let previous_inputs: Vec<Value> = all_received
                .into_iter()
                .filter(|m| m["id"].as_i64().is_none_or(|id| !current_ids.contains(&id)))
                .collect();
            let mut source_mentions = message["content"]
                .as_str()
                .map(crate::skills::mentioned_names)
                .unwrap_or_default();
            let has_current_inputs = !current_inputs.is_empty();
            let correction_ids: Vec<_> = current_inputs
                .iter()
                .filter(|m| m["correction"].is_object() && m["correction"]["result"].is_null())
                .map(|m| m["id"].clone())
                .collect();
            if !correction_ids.is_empty() {
                message["correctionIds"] = Value::Array(correction_ids);
            }
            append_task_inputs(
                st,
                &mut message,
                "priorTaskInputs",
                previous_inputs,
                round_image_dir,
                &mut source_mentions,
            )?;
            append_task_inputs(
                st,
                &mut message,
                "taskInputs",
                current_inputs,
                round_image_dir,
                &mut source_mentions,
            )?;
            let effective_skills =
                effective_task_skills(&spec.skills, &source_mentions, allowed_user_skills);
            if let Some(repair) = repair {
                message["verificationRepair"] = repair.clone();
            }
            (message, effective_skills, has_current_inputs)
        }
    };
    if session_mode == crate::prompts::WorkerSessionMode::Resume {
        let current_input_ids: HashSet<i64> = message["taskInputs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item["id"].as_i64())
            .collect();
        if let Some(attachments) = message["attachments"].as_array_mut() {
            attachments.retain(|att| {
                att["sourceMessageId"]
                    .as_i64()
                    .is_some_and(|mid| current_input_ids.contains(&mid))
            });
        }
    }
    let images = prepare_attachments(st, &mut message, round_image_dir, true)?;
    let mut skill_refs = Vec::new();
    for name in &effective_skills {
        if let Some(body) =
            files::resolve_skill_body(Some(st), &[dir, Path::new(root)], &[], name)?
        {
            skill_refs.push(crate::prompts::SkillReference::new(name.clone(), body));
        }
    }
    let handoff_section = if has_handoff_from && is_fresh {
        crate::handoff::hydration_prompt_section(st, s, root).unwrap_or_default()
    } else {
        String::new()
    };
    let (mut board_context, pinned_memories) = st.read(|db| {
        let board_context = board::worker_board_context(db, s, tid)?;
        let pinned_memories = memory::pinned_memories_for_worker(
            db,
            root,
            memory::DEFAULT_WORKER_PINNED_MAX_ITEMS,
            memory::DEFAULT_WORKER_PINNED_MAX_CHARS,
        )?;
        Ok((board_context, pinned_memories))
    })?;
    let upper_post_ids = board_context.displayed_upper_post_ids(budget_mode);
    crate::prompts::trim_worker_board_mentions(
        &mut board_context.unread_mentions,
        budget_mode,
        &upper_post_ids,
    );
    let initial_board_post_id = board_context
        .unread_mentions
        .last()
        .map_or(0, |post| post.id);
    let task_spec_json = serde_json::to_string(spec)?;
    let (system_prompt, prompt) = crate::prompts::worker_invocation_prompt(
        provider,
        &crate::prompts::WorkerPrompt {
            mode: session_mode,
            budget_mode,
            workspace: spec.workspace,
            nsh_restrictions,
            skills: &skill_refs,
            handoff_section: &handoff_section,
            rollover_section,
            cross_task_fork_section,
            pinned_memories: Some(&pinned_memories),
            board_context: Some(&board_context),
            source_message: &message,
            task_spec_json: &task_spec_json,
        },
    );
    Ok((
        images,
        system_prompt,
        prompt,
        initial_board_post_id,
        effective_skills,
        reloaded_has_inputs,
    ))
}

const WORKER_BATCH_LIMIT: usize = 32;
const WORKER_EVENT_CHANNEL_CAPACITY: usize = 256;
const WORKER_BATCH_FLUSH_DELAY: std::time::Duration = std::time::Duration::from_millis(25);

enum WorkerEventMessage {
    Event(Value),
}

fn is_immediate_worker_event(event: &Value) -> bool {
    matches!(
        event["kind"].as_str(),
        Some("thread" | "session_config" | "usage" | "turn_received")
    )
}

fn is_silent_worker_event(event: &Value) -> bool {
    matches!(
        event["kind"].as_str(),
        Some("thread" | "session_config" | "usage")
    )
}

struct WorkerEvents;

#[derive(Default)]
struct WorkerEventSendState {
    overflow: std::collections::VecDeque<WorkerEventMessage>,
    draining: bool,
}

struct WorkerEventSender {
    state: Arc<std::sync::Mutex<WorkerEventSendState>>,
    tx: tokio::sync::mpsc::Sender<WorkerEventMessage>,
    runtime: tokio::runtime::Handle,
}

struct WorkerEventWriter {
    handle: tokio::task::JoinHandle<Result<()>>,
}

impl WorkerEvents {
    fn spawn<F>(
        state: Arc<State>,
        root: String,
        cancel_on_error: Option<Cancellation>,
        save: F,
    ) -> (WorkerEventSender, WorkerEventWriter)
    where
        F: FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static,
    {
        Self::spawn_with(
            state,
            root,
            cancel_on_error,
            save,
            WORKER_EVENT_CHANNEL_CAPACITY,
            WORKER_BATCH_FLUSH_DELAY,
        )
    }

    fn spawn_with<F>(
        state: Arc<State>,
        root: String,
        cancel_on_error: Option<Cancellation>,
        save: F,
        capacity: usize,
        flush_delay: std::time::Duration,
    ) -> (WorkerEventSender, WorkerEventWriter)
    where
        F: FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static,
    {
        let runtime = tokio::runtime::Handle::current();
        let (tx, rx) = tokio::sync::mpsc::channel(capacity.max(1));
        let handle = tokio::spawn(run_worker_event_writer(
            state,
            root,
            cancel_on_error,
            save,
            rx,
            flush_delay,
        ));
        (
            WorkerEventSender {
                state: Arc::default(),
                tx,
                runtime,
            },
            WorkerEventWriter { handle },
        )
    }
}

async fn drain_worker_event_overflow(
    state: Arc<std::sync::Mutex<WorkerEventSendState>>,
    tx: tokio::sync::mpsc::Sender<WorkerEventMessage>,
) {
    loop {
        let Ok(permit) = tx.reserve().await else {
            let mut st = state.lock().expect("worker event queue poisoned");
            st.overflow.clear();
            st.draining = false;
            return;
        };
        let mut st = state.lock().expect("worker event queue poisoned");
        let Some(next) = st.overflow.pop_front() else {
            st.draining = false;
            return;
        };
        permit.send(next);
        if st.overflow.is_empty() {
            st.draining = false;
            return;
        }
    }
}

impl WorkerEventSender {
    fn enqueue(&self, msg: WorkerEventMessage) {
        let mut st = self.state.lock().expect("worker event queue poisoned");
        if !st.draining && st.overflow.is_empty() {
            match self.tx.try_send(msg) {
                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
                Err(tokio::sync::mpsc::error::TrySendError::Full(msg)) => {
                    st.overflow.push_back(msg);
                }
            }
        } else {
            st.overflow.push_back(msg);
        }
        if !st.draining {
            st.draining = true;
            let state = Arc::clone(&self.state);
            let tx = self.tx.clone();
            self.runtime.spawn(drain_worker_event_overflow(state, tx));
        }
    }

    fn push(&self, event: Value) {
        if skip_agent_event(&event) {
            return;
        }
        self.enqueue(WorkerEventMessage::Event(event));
    }
}

impl WorkerEventWriter {
    async fn finish(self) -> Result<()> {
        self.handle
            .await
            .map_err(|err| anyhow::anyhow!("worker 事件写入任务异常终止: {err}"))?
    }
}

async fn run_with_worker_events<T, Fut>(
    sender: WorkerEventSender,
    writer: WorkerEventWriter,
    run: impl FnOnce(WorkerEventSender) -> Fut,
) -> (T, Result<()>)
where
    Fut: std::future::Future<Output = T>,
{
    let reply = run(sender).await;
    let write_result = writer.finish().await;
    (reply, write_result)
}

async fn flush_worker_batch<F>(
    state: &Arc<State>,
    root: &str,
    cancel_on_error: Option<&Cancellation>,
    save: &mut Option<F>,
    batch: &mut Vec<Value>,
) -> Result<()>
where
    F: FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static,
{
    if batch.is_empty() {
        return Ok(());
    }
    let silent = is_silent_worker_event(&batch[0]);
    let mut events = std::mem::take(batch);
    let mut save_fn = save.take().expect("worker event save callback");
    let state = Arc::clone(state);
    let root = root.to_owned();
    let outcome = tokio::task::spawn_blocking(move || {
        let write = |db: &Connection| {
            for event in &mut events {
                save_fn(db, event)?;
            }
            Ok(())
        };
        let result = if silent {
            state.write_silent(write)
        } else {
            state.write(&root, write)
        };
        (save_fn, result)
    })
    .await;
    match outcome {
        Ok((save_fn, Ok(()))) => {
            *save = Some(save_fn);
            Ok(())
        }
        Ok((_, Err(err))) => {
            if let Some(cancel) = cancel_on_error {
                cancel.cancel();
            }
            Err(err)
        }
        Err(join_err) => {
            if let Some(cancel) = cancel_on_error {
                cancel.cancel();
            }
            Err(anyhow::anyhow!("worker 事件写入任务异常终止: {join_err}"))
        }
    }
}

async fn run_worker_event_writer<F>(
    state: Arc<State>,
    root: String,
    cancel_on_error: Option<Cancellation>,
    save: F,
    mut rx: tokio::sync::mpsc::Receiver<WorkerEventMessage>,
    flush_delay: std::time::Duration,
) -> Result<()>
where
    F: FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static,
{
    let mut save = Some(save);
    let mut pending = Vec::with_capacity(WORKER_BATCH_LIMIT);
    let flush_timer = tokio::time::sleep(std::time::Duration::ZERO);
    tokio::pin!(flush_timer);
    let mut timer_armed = false;

    let result: Result<()> = async {
        loop {
            let msg = tokio::select! {
                biased;
                msg = rx.recv() => msg,
                _ = &mut flush_timer, if timer_armed => {
                    timer_armed = false;
                    flush_worker_batch(
                        &state,
                        &root,
                        cancel_on_error.as_ref(),
                        &mut save,
                        &mut pending,
                    )
                    .await?;
                    continue;
                }
            };
            let Some(msg) = msg else {
                flush_worker_batch(
                    &state,
                    &root,
                    cancel_on_error.as_ref(),
                    &mut save,
                    &mut pending,
                )
                .await?;
                return Ok(());
            };
            match msg {
                WorkerEventMessage::Event(mut event) => {
                    if is_immediate_worker_event(&event) {
                        timer_armed = false;
                        flush_worker_batch(
                            &state,
                            &root,
                            cancel_on_error.as_ref(),
                            &mut save,
                            &mut pending,
                        )
                        .await?;
                        pending.push(event);
                        flush_worker_batch(
                            &state,
                            &root,
                            cancel_on_error.as_ref(),
                            &mut save,
                            &mut pending,
                        )
                        .await?;
                    } else {
                        if let Some(obj) = event.as_object_mut() {
                            obj.remove("update");
                        }
                        if pending.is_empty() {
                            flush_timer
                                .as_mut()
                                .reset(tokio::time::Instant::now() + flush_delay);
                            timer_armed = true;
                        }
                        pending.push(event);
                        if pending.len() == WORKER_BATCH_LIMIT {
                            timer_armed = false;
                            flush_worker_batch(
                                &state,
                                &root,
                                cancel_on_error.as_ref(),
                                &mut save,
                                &mut pending,
                            )
                            .await?;
                        }
                    }
                }
            }
        }
    }
    .await;

    if result.is_err() {
        rx.close();
    }
    result
}

pub(super) const DIRECT_REF_PREFIX: &str = "refs/avalonz/direct/";

pub(super) fn direct_snapshot_ref(attempt: &str, phase: &str) -> String {
    format!("{DIRECT_REF_PREFIX}{attempt}-{phase}")
}

fn path_prefix_overlaps(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn direct_paths_conflict(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    let mut norm_a = Vec::with_capacity(a.len());
    for raw in a {
        match project::normalize_repo_rel_path(raw) {
            Some(norm) => norm_a.push(norm),
            None => return true,
        }
    }
    let mut norm_b = Vec::with_capacity(b.len());
    for raw in b {
        match project::normalize_repo_rel_path(raw) {
            Some(norm) => norm_b.push(norm),
            None => return true,
        }
    }
    norm_a
        .iter()
        .any(|pa| norm_b.iter().any(|pb| path_prefix_overlaps(pa, pb)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskScopeDef {
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    reuse_paths: Vec<String>,
    #[serde(default)]
    reuse_attempt: Option<String>,
}

#[derive(Clone, Copy)]
struct DirectScopeInput<'a> {
    paths: &'a [String],
    reuse_paths: &'a [String],
    reuse_attempt: Option<&'a str>,
}

#[derive(Default)]
struct DirectScopes {
    running: Vec<Vec<String>>,
    retrying: Vec<Vec<String>>,
    paused_here: Vec<Vec<String>>,
}

fn direct_scopes(db: &Connection, root: &str, session: &str) -> Result<DirectScopes> {
    let tasks = rows(
        db,
        "SELECT t.id,t.definition,t.state,t.requirement,t.current_attempt,t.fresh_session,
                (SELECT e.event FROM timeline e
                 WHERE e.requirement=t.requirement AND e.task=t.id AND e.attempt=t.current_attempt
                   AND json_extract(e.event,'$.kind')='direct_snapshot'
                 ORDER BY e.id DESC LIMIT 1) AS 'snapshot:json'
         FROM tasks t JOIN sessions s ON s.id=t.requirement
         WHERE s.root=?1 AND t.enabled=1
           AND (t.state='running'
                OR (t.state='resume_failed' AND t.stage='停止核验暂停')
                OR (s.state='running' AND t.state='waiting' AND t.stage IN ('等待公告板新帖续跑','等待修正续跑')
                    AND NOT EXISTS(
                        SELECT 1 FROM json_each(t.definition,'$.dependsOn') dep
                        WHERE NOT EXISTS(SELECT 1 FROM tasks upstream
                            WHERE upstream.requirement=t.requirement AND upstream.enabled=1
                              AND upstream.plan_key=dep.value AND upstream.state='artifact_ready'))))
           AND json_extract(t.definition,'$.workspace')='direct'",
        [root],
    )?;
    let mut scopes = DirectScopes::default();
    for task in tasks {
        let mut def: TaskScopeDef = serde_json::from_str(field(&task, "definition")?)?;
        let state = task["state"].as_str();
        if let Some(mut bounded) = project::normalize_scope_paths(&def.paths) {
            if state == Some("running") {
                let snap = &task["snapshot"];
                if !snap.is_null() {
                    if let Some(extra) = routes::parse_scope_paths(snap.get("paths"))
                        .or_else(|| routes::parse_scope_paths(snap.get("clipPaths")))
                    {
                        merge_unique_paths(&mut bounded, extra);
                    }
                    def.paths = bounded;
                } else {
                    let task_req = field(&task, "requirement")?;
                    let task_id = field(&task, "id")?;
                    let current = task["current_attempt"]
                        .as_str()
                        .filter(|a| !a.is_empty());
                    let baseline = if let Some(prev_att) =
                        latest_other_direct_snapshot_attempt(db, task_req, task_id, current)?
                    {
                        load_direct_baseline_for_attempt(
                            db,
                            task_req,
                            task_id,
                            &prev_att,
                            &def.paths,
                            def.reuse_attempt.is_some(),
                        )?
                    } else if def.reuse_paths.is_empty()
                        && let Some(reuse) =
                            def.reuse_attempt.as_deref().filter(|a| !a.is_empty())
                        && let Some(src_task) = resolve_attempt_task(db, task_req, reuse)?
                    {
                        load_direct_baseline_for_attempt(
                            db,
                            task_req,
                            &src_task,
                            reuse,
                            &def.paths,
                            true,
                        )?
                    } else {
                        None
                    };
                    def.paths = merge_direct_scope(&def.paths, baseline.as_ref());
                }
            } else {
                let task_req = field(&task, "requirement")?;
                let task_id = field(&task, "id")?;
                let input = DirectScopeInput {
                    paths: &def.paths,
                    reuse_paths: &def.reuse_paths,
                    reuse_attempt: def.reuse_attempt.as_deref(),
                };
                def.paths =
                    resolve_direct_schedule_context(db, task_req, task_id, &task, input)?.scope;
            }
        }
        match state {
            Some("waiting") => scopes.retrying.push(def.paths),
            Some("resume_failed") if task["requirement"] == session => {
                scopes.paused_here.push(def.paths)
            }
            _ => scopes.running.push(def.paths),
        }
    }
    Ok(scopes)
}

pub(super) fn has_concurrent_direct_activity_in(
    db: &Connection,
    root: &str,
    tid: &str,
    attempt: &str,
    start_snapshot_id: i64,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM tasks t
             JOIN sessions s ON s.id = t.requirement
             WHERE s.root = ?1
               AND t.enabled = 1
               AND (t.state='running' OR (t.state='resume_failed' AND t.stage='停止核验暂停'))
               AND t.id != ?2
               AND coalesce(json_extract(t.definition, '$.workspace'), 'worktree') = 'direct'
         ) OR EXISTS(
             SELECT 1 FROM timeline e
             JOIN sessions s ON s.id = e.requirement
             WHERE s.root = ?1
               AND e.id > ?3
               AND e.attempt IS NOT ?4
               AND json_extract(e.event, '$.kind') = 'direct_snapshot'
         )",
        params![root, tid, start_snapshot_id, attempt],
        |r| r.get(0),
    )?)
}

fn has_concurrent_direct_activity(
    st: &State,
    root: &str,
    tid: &str,
    attempt: &str,
    start_snapshot_id: i64,
) -> Result<bool> {
    st.read(|db| has_concurrent_direct_activity_in(db, root, tid, attempt, start_snapshot_id))
}

fn wake_repo_direct_waiters(st: &Arc<State>, root: &str, exclude_session: Option<&str>) {
    let Ok(sessions) = st.read(|db| {
        let mut stmt = db.prepare(
            "SELECT DISTINCT s.id
             FROM sessions s
             JOIN tasks t ON t.requirement = s.id
             WHERE s.root = ?1
               AND s.state = 'running'
               AND t.enabled = 1
               AND t.state = 'waiting'
               AND coalesce(json_extract(t.definition, '$.workspace'), 'worktree') = 'direct'
             ORDER BY s.rowid",
        )?;
        let ids = stmt
            .query_map([root], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }) else {
        return;
    };
    for sid in sessions {
        if exclude_session == Some(sid.as_str()) {
            continue;
        }
        let _ = schedule(st, root, &sid);
    }
}

enum WorkerWorkspace {
    Readonly,
    Direct(DirectBaseline),
    Worktree {
        commands: crate::validation::WorkerCommands,
        before: String,
        start_head: String,
        task_base_head: String,
    },
}

fn set_task_stage(
    db: &Connection,
    s: &str,
    tid: &str,
    attempt: &str,
    label: &str,
) -> Result<()> {
    ensure!(
        db.execute(
            "UPDATE tasks SET stage=? WHERE id=? AND current_attempt=? AND enabled=1 AND state='running'",
            params![label, tid, attempt],
        )? == 1,
        "任务已停止"
    );
    log(
        db,
        s,
        Some(tid),
        Some(attempt),
        &json!({"kind":"stage","text":label}),
    )
}

async fn set_task_stage_async(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    label: &str,
) -> Result<()> {
    let st = Arc::clone(st);
    let root = root.to_owned();
    let s = s.to_owned();
    let tid = tid.to_owned();
    let attempt = attempt.to_owned();
    let label = label.to_owned();
    tokio::task::spawn_blocking(move || {
        st.write(&root, |db| set_task_stage(db, &s, &tid, &attempt, &label))
    })
    .await
    .context("更新任务阶段任务异常退出")?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskDeps {
    #[serde(default)]
    depends_on: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TaskPriority {
    max_depth: usize,
    descendants: usize,
    order: usize,
}

impl TaskPriority {
    fn sort_key(self) -> (std::cmp::Reverse<usize>, std::cmp::Reverse<usize>, usize) {
        (
            std::cmp::Reverse(self.max_depth),
            std::cmp::Reverse(self.descendants),
            self.order,
        )
    }
}

fn task_priorities(tasks: &[Value]) -> Vec<TaskPriority> {
    let n = tasks.len();
    let mut key_to_idx: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (idx, task) in tasks.iter().enumerate() {
        if let Some(key) = task["plan_key"].as_str() {
            key_to_idx.entry(key).or_insert(idx);
        }
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (idx, task) in tasks.iter().enumerate() {
        let Some(raw) = task["definition"].as_str() else {
            continue;
        };
        let Ok(deps) = serde_json::from_str::<TaskDeps>(raw) else {
            continue;
        };
        let mut seen_deps = HashSet::new();
        for dep in deps.depends_on {
            if let Some(&parent_idx) = key_to_idx.get(dep.as_str())
                && seen_deps.insert(parent_idx)
            {
                children[parent_idx].push(idx);
            }
        }
    }

    let mut depth_memo = vec![None; n];
    let mut visiting = vec![false; n];
    let mut priorities = Vec::with_capacity(n);
    for idx in 0..n {
        let max_depth = downstream_max_depth(idx, &children, &mut depth_memo, &mut visiting);
        let descendants = downstream_descendant_count(idx, &children);
        priorities.push(TaskPriority {
            max_depth,
            descendants,
            order: idx,
        });
    }
    priorities
}

fn downstream_max_depth(
    node: usize,
    children: &[Vec<usize>],
    memo: &mut [Option<usize>],
    visiting: &mut [bool],
) -> usize {
    if let Some(depth) = memo[node] {
        return depth;
    }
    visiting[node] = true;
    let mut best = 0;
    for &child in &children[node] {
        if visiting[child] {
            continue;
        }
        best = best.max(1 + downstream_max_depth(child, children, memo, visiting));
    }
    visiting[node] = false;
    memo[node] = Some(best);
    best
}

fn downstream_descendant_count(start: usize, children: &[Vec<usize>]) -> usize {
    let mut visited = vec![false; children.len()];
    visited[start] = true;
    let mut stack = children[start].clone();
    let mut count = 0;
    while let Some(node) = stack.pop() {
        if !visited[node] {
            visited[node] = true;
            count += 1;
            stack.extend_from_slice(&children[node]);
        }
    }
    count
}

struct ActiveWorkerSlot {
    state: Arc<State>,
    slot: Option<crate::state::WorkerSlot>,
}

impl ActiveWorkerSlot {
    fn new(state: Arc<State>, slot: crate::state::WorkerSlot) -> Self {
        Self {
            state,
            slot: Some(slot),
        }
    }

    fn release_quietly(mut self) -> bool {
        self.slot
            .take()
            .is_some_and(crate::state::WorkerSlot::release)
    }
}

impl Drop for ActiveWorkerSlot {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take()
            && slot.release()
        {
            spawn_wake_waiting_sessions(Arc::clone(&self.state));
        }
    }
}

fn wake_waiting_sessions(st: &Arc<State>) {
    while let Some((root, session_id)) = st.take_waiting_session_if_available() {
        let _ = schedule(st, &root, &session_id);
    }
}

fn spawn_wake_waiting_sessions(st: Arc<State>) {
    if let Ok(runtime) = process::runtime() {
        runtime.spawn_blocking(move || wake_waiting_sessions(&st));
    }
}

struct DirectBaseline {
    snapshot_id: i64,
    before_tree: String,
    paths: Option<Vec<String>>,
    clip_paths: Option<Vec<String>>,
    persist_clip_paths: bool,
    src_after_tree: Option<String>,
    turn_before_tree: Option<String>,
    needs_turn_before_tree: bool,
}

fn is_valid_git_tree(repo_root: &Path, tree: &str) -> bool {
    !tree.trim().is_empty()
        && !tree.starts_with('-')
        && project::git(
            repo_root,
            &["--no-replace-objects", "cat-file", "-t", tree],
        )
        .is_ok_and(|kind| kind.trim() == "tree")
}

fn merge_unique_paths(dst: &mut Vec<String>, extra: impl IntoIterator<Item = String>) {
    for path in extra {
        if !dst.contains(&path) {
            dst.push(path);
        }
    }
}

fn append_tree_diff_paths(
    repo_root: &Path,
    from_tree: &str,
    to_tree: &str,
    dst: &mut Vec<String>,
) -> Result<()> {
    if from_tree == to_tree {
        return Ok(());
    }
    let changed = project::diff_trees_name_status(repo_root, from_tree, to_tree, None)?;
    for entry in changed {
        if let Some(norm) = project::normalize_repo_rel_path(&entry.path)
            && !dst.contains(&norm)
        {
            dst.push(norm);
        }
    }
    Ok(())
}

pub(super) fn expand_direct_turn_scope(
    repo_root: &Path,
    base_paths: Option<Vec<String>>,
    turn_before_tree: Option<&str>,
    current_tree: &str,
) -> Result<Option<Vec<String>>> {
    let Some(mut paths) = base_paths else {
        return Ok(None);
    };
    let Some(turn_before) = turn_before_tree.filter(|t| is_valid_git_tree(repo_root, t)) else {
        return Ok(Some(paths));
    };
    append_tree_diff_paths(repo_root, turn_before, current_tree, &mut paths)?;
    Ok(Some(paths))
}

fn load_direct_baseline_for_attempt(
    db: &Connection,
    s: &str,
    src_task: &str,
    src_attempt: &str,
    def_paths: &[String],
    is_reuse_replacement: bool,
) -> Result<Option<DirectBaseline>> {
    let Some((snapshot_id, event)) = db
        .query_row(
            "SELECT id, event FROM timeline
             WHERE requirement=?1 AND task=?2 AND attempt=?3
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            params![s, src_task, src_attempt],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Value>(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let Some(before_tree) = event["beforeTree"]
        .as_str()
        .filter(|v| !v.trim().is_empty())
    else {
        return Ok(None);
    };
    let rolled_back: bool = db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM timeline
             WHERE requirement=?1 AND task=?2 AND attempt=?3 AND id>?4
               AND json_extract(event,'$.kind')='direct_rollback'
         )",
        params![s, src_task, src_attempt, snapshot_id],
        |r| r.get(0),
    )?;
    if rolled_back {
        return Ok(None);
    }
    let mut paths = routes::parse_scope_paths(event.get("paths"));
    let saved_clip_paths = routes::parse_scope_paths(event.get("clipPaths"));
    let saved_turn_before_tree = event["turnBeforeTree"]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .map(str::to_owned);
    let src_after_tree = event["afterTree"]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .map(str::to_owned);
    let cur_def_paths = project::normalize_scope_paths(def_paths);

    let (clip_paths, persist_clip_paths, turn_before_tree, needs_turn_before_tree) =
        if let Some(ref mut prev_paths) = paths {
            if is_reuse_replacement {
                if let Some(new_paths) = cur_def_paths {
                    merge_unique_paths(prev_paths, new_paths);
                    (None, false, saved_turn_before_tree, false)
                } else {
                    let needs_turn = saved_turn_before_tree.is_none();
                    (None, false, saved_turn_before_tree, needs_turn)
                }
            } else {
                (None, false, saved_turn_before_tree, false)
            }
        } else if is_reuse_replacement {
            if let Some(cur_paths) = cur_def_paths {
                let mut merged = Vec::new();
                if let Some(prev_clip) = saved_clip_paths {
                    merge_unique_paths(&mut merged, prev_clip);
                }
                let src_def_paths: Option<Value> = db
                    .query_row(
                        "SELECT definition->'$.paths' FROM tasks WHERE requirement=?1 AND id=?2",
                        params![s, src_task],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                if let Some(src_bounded) = routes::parse_scope_paths(src_def_paths.as_ref()) {
                    merge_unique_paths(&mut merged, src_bounded);
                }
                for file in collect_attempt_changed_files(db, s, src_task, src_attempt)? {
                    if let Some(path) = file["path"].as_str()
                        && let Some(norm) = project::normalize_repo_rel_path(path)
                        && !merged.contains(&norm)
                    {
                        merged.push(norm);
                    }
                }
                merge_unique_paths(&mut merged, cur_paths);
                (Some(merged), true, None, false)
            } else {
                (None, false, None, false)
            }
        } else {
            let persist = saved_clip_paths.is_some();
            (saved_clip_paths.or(cur_def_paths), persist, None, false)
        };

    Ok(Some(DirectBaseline {
        snapshot_id,
        before_tree: before_tree.to_owned(),
        paths,
        clip_paths,
        persist_clip_paths,
        src_after_tree,
        turn_before_tree,
        needs_turn_before_tree,
    }))
}

fn resolve_previous_run(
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

fn merge_direct_scope(def_paths: &[String], baseline: Option<&DirectBaseline>) -> Vec<String> {
    if let Some(mut bounded) = project::normalize_scope_paths(def_paths) {
        if let Some(extra) = baseline.and_then(|b| b.paths.as_ref().or(b.clip_paths.as_ref())) {
            merge_unique_paths(&mut bounded, extra.iter().cloned());
        }
        bounded
    } else {
        def_paths.to_vec()
    }
}

struct ResolvedDirectContext {
    previous_run: Option<(String, Value)>,
    baseline_source: Option<(String, String)>,
    baseline: Option<DirectBaseline>,
    scope: Vec<String>,
}

fn resolve_direct_schedule_context(
    db: &Connection,
    s: &str,
    tid: &str,
    task: &Value,
    input: DirectScopeInput<'_>,
) -> Result<ResolvedDirectContext> {
    let previous_run =
        resolve_previous_run(db, s, tid, task, input.reuse_paths, input.reuse_attempt)?;
    let prev_run_source = previous_run.as_ref().map(|(previous, run)| {
        let src_task = run["task"]
            .as_str()
            .filter(|t| !t.is_empty())
            .unwrap_or(tid);
        (src_task, previous.as_str())
    });
    let baseline_source = if task["fresh_session"] == 0 {
        let current = task["current_attempt"]
            .as_str()
            .filter(|a| !a.is_empty());
        if let Some(current) = current
            && has_attempt_direct_snapshot(db, s, tid, current)?
        {
            Some((tid.to_owned(), current.to_owned()))
        } else if let Some((src_task, previous)) = prev_run_source
            && has_attempt_direct_snapshot(db, s, src_task, previous)?
        {
            Some((src_task.to_owned(), previous.to_owned()))
        } else if let Some(prev_att) = latest_other_direct_snapshot_attempt(db, s, tid, current)? {
            Some((tid.to_owned(), prev_att))
        } else if input.reuse_paths.is_empty()
            && let Some(reuse) = input.reuse_attempt.filter(|a| !a.is_empty())
        {
            resolve_attempt_task(db, s, reuse)?.map(|src_task| (src_task, reuse.to_owned()))
        } else {
            None
        }
    } else {
        None
    };
    let baseline = if let Some((ref src_task, ref src_attempt)) = baseline_source {
        let is_reuse_replacement = src_task != tid || input.reuse_attempt.is_some();
        load_direct_baseline_for_attempt(
            db,
            s,
            src_task,
            src_attempt,
            input.paths,
            is_reuse_replacement,
        )?
    } else {
        None
    };
    let scope = merge_direct_scope(input.paths, baseline.as_ref());
    Ok(ResolvedDirectContext {
        previous_run,
        baseline_source,
        baseline,
        scope,
    })
}

struct ScheduledTask {
    tid: String,
    attempt: String,
    dir: PathBuf,
    spec: TaskSpec,
    inputs: Vec<String>,
    base: String,
    repair: Option<Value>,
    session_plan: TaskSessionPlan,
    checkpoint: Option<String>,
    direct_baseline: Option<DirectBaseline>,
    worker: crate::AgentConfig,
    slot: ActiveWorkerSlot,
}

struct SchedulePlan {
    selected: Vec<ScheduledTask>,
    build: bool,
    completed: bool,
    failed: bool,
    wake_others: bool,
    check_watchdog: bool,
    board_events: Vec<board::BoardEvent>,
}

fn record_stop_target(
    db: &Connection,
    task: &str,
    attempt: &str,
    provider: &str,
    target: &process::StopTarget,
    event: Option<process::TaskControlEvent>,
) -> Result<()> {
    let confirmed = event == Some(process::TaskControlEvent::StopConfirmed);
    db.execute(
        "INSERT INTO task_stop_targets(task,attempt,provider,target,confirmed)
         SELECT id,current_attempt,?3,?4,?5 FROM tasks
         WHERE id=?1 AND current_attempt=?2 AND enabled=1 AND state='running'
         ON CONFLICT(task) DO UPDATE SET attempt=excluded.attempt,provider=excluded.provider,
            target=excluded.target,confirmed=excluded.confirmed",
        params![
            task,
            attempt,
            provider,
            serde_json::to_string(target)?,
            confirmed
        ],
    )?;
    if event == Some(process::TaskControlEvent::WaitingForStop) {
        db.execute(
            "UPDATE tasks SET stage='等待执行者停止' WHERE id=? AND current_attempt=? AND enabled=1 AND state='running'",
            params![task, attempt],
        )?;
    }
    Ok(())
}

pub(crate) fn recover_task_sessions(st: &Arc<State>) -> Result<()> {
    let sessions = st.read(|db| {
        rows(
            db,
            "SELECT DISTINCT s.root,s.id FROM sessions s JOIN tasks t ON t.requirement=s.id
              WHERE s.state='running' AND s.read_only=0 AND t.enabled=1
              AND ((t.state='running' AND t.stage='自动核验执行者停止')
                OR (t.state='resume_failed' AND t.stage='停止核验暂停')
                OR (t.state='waiting' AND t.current_attempt IS NOT NULL AND t.stage IN ('等待修正续跑','等待公告板新帖续跑'))
                OR t.state='sleeping')",
            [],
        )
    })?;
    if !sessions.is_empty() {
        st.watchdog.ensure_started(st);
    }
    for session in sessions {
        let st = Arc::clone(st);
        let root = field(&session, "root")?.to_owned();
        let s = field(&session, "id")?.to_owned();
        let job = st.register_job(&s, "recover");
        process::runtime()?.spawn_blocking(move || {
            let _job = job;
            if let Err(error) = schedule(&st, &root, &s) {
                log::error!("恢复任务调度失败: {error:#}");
                watchdog::on_transition(&st, &root, &s);
            }
        });
    }
    Ok(())
}

enum StopCheck {
    Confirmed,
    Missing,
    Pending(process::Cli, process::StopTarget),
}

fn stop_check(db: &Connection, s: &str, task: &str, attempt: &str) -> Result<Option<StopCheck>> {
    Ok(db
        .query_row(
            "SELECT r.provider,r.target,r.confirmed FROM tasks t
             JOIN sessions s ON s.id=t.requirement
             LEFT JOIN task_stop_targets r ON r.task=t.id AND r.attempt=t.current_attempt
             WHERE t.requirement=? AND t.id=? AND t.current_attempt=? AND t.enabled=1
               AND t.state='running' AND t.stage='自动核验执行者停止' AND s.state='running'",
            params![s, task, attempt],
            |row| {
                let provider = row.get::<_, Option<String>>(0)?;
                let target = row.get::<_, Option<String>>(1)?;
                let confirmed = row.get::<_, Option<i64>>(2)?;
                let Some(cli) = provider
                    .as_deref()
                    .and_then(|p| process::Cli::try_from(p).ok())
                else {
                    return Ok(StopCheck::Missing);
                };
                let Some(target) = target
                    .as_deref()
                    .and_then(|t| serde_json::from_str::<process::StopTarget>(t).ok())
                else {
                    return Ok(StopCheck::Missing);
                };
                if !target.valid_for_stop(cli, confirmed == Some(1)) {
                    return Ok(StopCheck::Missing);
                }
                Ok(match confirmed {
                    Some(1) => StopCheck::Confirmed,
                    Some(0) => StopCheck::Pending(cli, target),
                    _ => StopCheck::Missing,
                })
            },
        )
        .optional()?)
}

fn finish_stop_check(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    confirmed: bool,
) -> Result<bool> {
    let (state, stage, error) = if confirmed {
        ("waiting", "等待修正续跑", None)
    } else {
        (
            "resume_failed",
            "停止核验暂停",
            Some("停止凭据缺失或损坏，无法确认原执行者已停止。请核对原执行者和工作区后重试。"),
        )
    };
    let updated = db.execute(
        "UPDATE tasks SET state=?4,stage=?5,error=?6
         WHERE requirement=?1 AND id=?2 AND current_attempt=?3 AND enabled=1
           AND state='running' AND stage='自动核验执行者停止'
           AND EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND state='running')",
        params![s, task, attempt, state, stage, error],
    )?;
    if updated == 0 {
        return Ok(false);
    }
    board::clear_sleep_state(db, s, task)?;
    if confirmed {
        db.execute(
            "UPDATE task_runs SET expected_head=NULL WHERE attempt=?",
            [attempt],
        )?;
    } else if let Some(err_msg) = error {
        record_worker_error_observation(db, s, task, Some(attempt), err_msg);
    }
    Ok(true)
}

async fn recheck_stop(
    st: Arc<State>,
    root: String,
    s: String,
    task: String,
    attempt: String,
    worktree: Option<PathBuf>,
    cancel: Cancellation,
) {
    use std::time::Duration;
    let mut tree_guard = if let Some(dir) = worktree {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            guard = st.worktree_gate(&dir).lock_owned() => Some(guard),
        }
    } else {
        None
    };
    let mut delay = Duration::from_secs(1);
    loop {
        let outcome = match st.read(|db| stop_check(db, &s, &task, &attempt)) {
            Ok(None) => return,
            Ok(Some(StopCheck::Confirmed)) => Some(true),
            Ok(Some(StopCheck::Missing)) => Some(false),
            Ok(Some(StopCheck::Pending(cli, target))) => tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                proof = tokio::time::timeout(Duration::from_secs(30), st.agent.recheck_stop(cli, &target)) => proof.ok().filter(|stopped| *stopped),
            },
            Err(_) => None,
        };
        if let Some(confirmed) = outcome {
            drop(tree_guard.take());
            let st = Arc::clone(&st);
            let root = root.clone();
            let s = s.clone();
            let task = task.clone();
            let attempt = attempt.clone();
            let cancel = cancel.clone();
            let result = tokio::task::spawn_blocking(move || -> Result<()> {
                let gate = st.gate("session", &s);
                let guard = gate.lock().expect("session lock poisoned");
                if cancel.is_cancelled()
                    || !st.write(&root, |db| finish_stop_check(db, &s, &task, &attempt, confirmed))?
                {
                    return Ok(());
                }
                drop(guard);
                if !confirmed {
                    st.notify("attention");
                }
                schedule(&st, &root, &s)?;
                wake_repo_direct_waiters(&st, &root, Some(&s));
                Ok(())
            })
            .await;
            if matches!(result, Ok(Ok(()))) {
                return;
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(delay) => delay = (delay * 2).min(Duration::from_secs(60)),
        }
    }
}

pub(super) fn schedule(st: &Arc<State>, root: &str, s: &str) -> Result<()> {
    let runtime = process::runtime()?;
    let gate = st.gate("session", s);
    let _guard = gate.lock().expect("session lock poisoned");
    let mut rechecks = Vec::new();
    let SchedulePlan {
        selected,
        build,
        completed,
        failed,
        wake_others,
        check_watchdog,
        board_events,
    } = st.write(root, |db| {
        let r = session(db, s)?;
        ensure!(!session_read_only(&r), "原生对话会话不支持任务调度");
        if r["state"] != "running" {
            st.remove_waiting_session(root, s);
            return Ok(SchedulePlan {
                selected: Vec::new(),
                build: false,
                completed: false,
                failed: false,
                wake_others: false,
                check_watchdog: false,
                board_events: Vec::new(),
            });
        }
        let (mut board_events, breaker_trips) =
            board::wake_unblocked_sleeping_tasks(db, root, s, &st.board_limits())?;
        for reason in breaker_trips {
            board_events.push(board::BoardEvent::CircuitBreakerTripped {
                root: root.to_owned(),
                requirement: s.to_owned(),
                reason,
            });
        }
        let tasks = rows(db, "SELECT * FROM tasks WHERE requirement=? AND enabled=1 ORDER BY ordinal,rowid", [s])?;
        let worker = crate::SessionRef::Repository(s).read_agents(db)?.worker;
        let cli = process::Cli::try_from(worker.provider.as_str())?;
        let running_count = tasks.iter().filter(|t| t["state"] == "running").count();
        let mut stopping = 0;
        for task in tasks.iter().filter(|t| t["state"] == "running") {
            match task["stage"].as_str() {
                Some("自动核验执行者停止") => {
                    stopping += 1;
                    let attempt = field(task, "current_attempt")?;
                    if !st.rechecking_stop(s, attempt) {
                        let worktree = task["dir"].as_str().filter(|dir| *dir != root).map(PathBuf::from);
                        rechecks.push((field(task, "id")?.to_owned(), attempt.to_owned(), worktree));
                    }
                }
                Some("等待执行者停止") => stopping += 1,
                _ => {}
            }
        }
        let session_slots = MAX_CONCURRENCY.saturating_sub(running_count - stopping);
        let mut picked = Vec::new();
        let mut throttled_by_global = false;
        let mut blocked_by_direct = false;
        let mut released_unused_slot = false;
        if session_slots > 0 {
            let priorities = task_priorities(&tasks);
            let mut scopes = direct_scopes(db, root, s)?;
            let mut ready = Vec::new();
            for (idx, task) in tasks
                .iter()
                .enumerate()
                .filter(|(_, t)| t["state"] == "waiting")
            {
                let def: TaskSpec = serde_json::from_str(field(task, "definition")?)?;
                let mut all_deps_ready = true;
                let mut inputs = Vec::new();
                for k in &def.depends_on {
                    if let Some(dep_task) = tasks
                        .iter()
                        .find(|t| t["plan_key"] == *k && t["state"] == "artifact_ready")
                    {
                        if let Some(sha) = dep_task["artifact"].as_str().filter(|s| !s.is_empty()) {
                            inputs.push(sha.to_owned());
                        }
                    } else {
                        all_deps_ready = false;
                        break;
                    }
                }
                if all_deps_ready {
                    ready.push((idx, task, def, inputs));
                }
            }
            ready.sort_by_key(|(idx, _, _, _)| priorities[*idx].sort_key());

            for (_, task, def, mut inputs) in ready {
                if picked.len() >= session_slots {
                    break;
                }
                let tid = field(task, "id")?.to_owned();
                let retry_direct = def.workspace == TaskWorkspace::Direct
                    && matches!(task["stage"].as_str(), Some("等待公告板新帖续跑" | "等待修正续跑"));
                let (direct_previous_run, direct_baseline_source, direct_baseline, direct_scope) =
                    if def.workspace == TaskWorkspace::Direct {
                        let resolved = resolve_direct_schedule_context(
                            db,
                            s,
                            &tid,
                            task,
                            DirectScopeInput {
                                paths: &def.paths,
                                reuse_paths: &def.reuse_paths,
                                reuse_attempt: def.reuse_attempt.as_deref(),
                            },
                        )?;
                        (
                            resolved.previous_run,
                            resolved.baseline_source,
                            resolved.baseline,
                            Some(resolved.scope),
                        )
                    } else {
                        (None, None, None, None)
                    };
                if let Some(ref scope) = direct_scope {
                    let overlaps = |paths: &Vec<String>| direct_paths_conflict(scope, paths);
                    if scopes.paused_here.iter().any(overlaps) {
                        continue;
                    }
                    // Keep competing writers out between snapshots, including across sessions.
                    if scopes.running.iter().any(overlaps)
                        || (!retry_direct && scopes.retrying.iter().any(overlaps))
                    {
                        blocked_by_direct = true;
                        if !retry_direct && task["stage"] != "等待主工作区释放" {
                            db.execute(
                                "UPDATE tasks SET stage='等待主工作区释放' WHERE id=? AND state='waiting'",
                                [&tid],
                            )?;
                        }
                        continue;
                    }
                }
                let Some(slot) = st.try_acquire_worker_slot_or_enqueue(root, s) else {
                    throttled_by_global = true;
                    break;
                };
                let active_slot = ActiveWorkerSlot::new(Arc::clone(st), slot);
                let attempt = id();
                let repair: Option<Value> = db.query_row(
                    "SELECT event FROM timeline WHERE requirement=? AND task=?
                     AND json_extract(event,'$.kind')='verification_repair' AND json_extract(event,'$.rev')=?",
                    params![s, tid, r["rev"]], |row| row.get(0),
                ).optional()?;
                let base = if let Some(failure) = &repair {
                    inputs.clear();
                    field(failure, "candidate")?.to_owned()
                } else {
                    field(&r, "base")?.to_owned()
                };
                let previous_run = if def.workspace == TaskWorkspace::Direct {
                    direct_previous_run
                } else {
                    resolve_previous_run(
                        db,
                        s,
                        &tid,
                        task,
                        &def.reuse_paths,
                        def.reuse_attempt.as_deref(),
                    )?
                };
                let carry_forward_source = if def.workspace == TaskWorkspace::Worktree
                    && task["fresh_session"] == 0
                {
                    if let Some(current) = task["current_attempt"]
                        .as_str()
                        .filter(|a| !a.is_empty())
                        && has_attempt_files_event(db, s, &tid, current)?
                    {
                        Some((tid.clone(), current.to_owned()))
                    } else if let Some((ref previous, ref run)) = previous_run {
                        let src_task = run["task"]
                            .as_str()
                            .filter(|t| !t.is_empty())
                            .unwrap_or(&tid)
                            .to_owned();
                        Some((src_task, previous.clone()))
                    } else if let Some(current) = task["current_attempt"]
                        .as_str()
                        .filter(|a| !a.is_empty())
                    {
                        Some((tid.clone(), current.to_owned()))
                    } else if def.reuse_paths.is_empty()
                        && let Some(reuse) =
                            def.reuse_attempt.as_deref().filter(|a| !a.is_empty())
                    {
                        resolve_attempt_task(db, s, reuse)?
                            .map(|src_task| (src_task, reuse.to_owned()))
                    } else {
                        None
                    }
                } else {
                    None
                };
                let create_worktree = |db: &Connection| -> Result<PathBuf> {
                    let dir = worktree_dir(st, Path::new(root), &def.key, "task", &attempt);
                    db.execute("INSERT INTO worktrees(id,requirement,dir,base,task) VALUES(?,?,?,?,?)", params![attempt, s, dir.to_str(), base, tid])?;
                    Ok(dir)
                };
                let (dir, session_plan) = if let Some((previous, run)) = previous_run {
                    if run["provider"] != worker.provider {
                        pause_resume(
                            db,
                            s,
                            &tid,
                            None,
                            "原会话与当前子代理的 CLI 不一致。可选择新开会话。",
                        )?;
                        released_unused_slot |= active_slot.release_quietly();
                        continue;
                    }
                    let inputs_json = serde_json::to_string(&inputs)?;
                    let can_resume_in_place = match def.workspace {
                        TaskWorkspace::Worktree => {
                            run["base"] == base
                                && run["inputs"] == inputs_json
                                && (run["task"] == tid
                                    || (cli == process::Cli::Codex
                                        && run["enabled"] == 0
                                        && run["current_attempt"] == previous))
                                && run["worktree_task"] == run["task"]
                                && run["already_resumed"] == 0
                                && run["dir"].as_str().is_some_and(|d| {
                                    let path = Path::new(d);
                                    if cli == process::Cli::Codex {
                                        check_codex_worktree(st, Path::new(root), path, &run, &inputs)
                                            .is_ok()
                                    } else {
                                        is_managed_worktree_dir(st, Path::new(root), path)
                                            && path.join(".git").is_file()
                                    }
                                })
                        }
                        TaskWorkspace::Readonly | TaskWorkspace::Direct => {
                            let expected_ws = match def.workspace {
                                TaskWorkspace::Readonly => "readonly",
                                TaskWorkspace::Direct => "direct",
                                TaskWorkspace::Worktree => unreachable!(),
                            };
                            run["inputs"] == inputs_json
                                && (run["task"] == tid
                                    || (cli == process::Cli::Codex
                                        && run["enabled"] == 0
                                        && run["current_attempt"] == previous))
                                && run["worktree_task"].is_null()
                                && run["prev_workspace"].as_str() == Some(expected_ws)
                                && run["task_dir"].as_str() == Some(root)
                                && run["already_resumed"] == 0
                                && Path::new(root).is_dir()
                        }
                    };
                    if can_resume_in_place {
                        if def.workspace == TaskWorkspace::Worktree {
                            if let Some(sha) = run["checkpoint"].as_str() {
                                db.execute("UPDATE task_runs SET expected_head=? WHERE attempt=? AND expected_head IS NULL",
                                    params![sha, previous])?;
                            }
                            db.execute("UPDATE worktrees SET id=?,task=?,artifact=NULL WHERE id=?", params![attempt, tid, previous])?;
                            db.execute("INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider,model_override,effort_override,session_model)
                                SELECT ?,?,thread,untracked,inputs,?,provider,model_override,effort_override,session_model FROM task_runs WHERE attempt=?",
                                params![attempt, tid, run["checkpoint"].as_str(), previous])?;
                            (PathBuf::from(field(&run, "dir")?), TaskSessionPlan::Resume(run))
                        } else {
                            db.execute("INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider,model_override,effort_override,session_model)
                                SELECT ?,?,thread,untracked,inputs,NULL,provider,model_override,effort_override,session_model FROM task_runs WHERE attempt=?",
                                params![attempt, tid, previous])?;
                            (PathBuf::from(root), TaskSessionPlan::Resume(run))
                        }
                    } else {
                        // Without lastTurnId the server forks the latest turn, including later repairs.
                        if cli == process::Cli::Codex && run["already_resumed"] == 1 && run["last_turn"].is_null() {
                            pause_resume(
                                db,
                                s,
                                &tid,
                                None,
                                "原 Codex 会话已续跑，缺少指定轮次标识，无法从该次任务派生。可选择新开会话。",
                            )?;
                            released_unused_slot |= active_slot.release_quietly();
                            continue;
                        }
                        if cli == process::Cli::Antigravity && run["last_turn"].as_str().is_none_or(|id| id.trim().is_empty()) {
                            pause_resume(
                                db,
                                s,
                                &tid,
                                None,
                                "原 Antigravity 任务缺少回复 messageId，无法精确派生任务会话。可选择新开会话。",
                            )?;
                            released_unused_slot |= active_slot.release_quietly();
                            continue;
                        }
                        let (dir, source_artifact) = if def.workspace == TaskWorkspace::Worktree {
                            let source_artifact = match run["source_artifact"].as_str() {
                                Some(sha) => Some(sha.to_owned()),
                                None if task["artifact"].is_null() && def.reuse_paths.is_empty() => {
                                    match def.reuse_attempt.as_deref() {
                                        Some(reuse) => resolve_attempt_artifact(db, s, reuse)?,
                                        None => None,
                                    }
                                }
                                None => None,
                            };
                            (create_worktree(db)?, source_artifact)
                        } else {
                            (PathBuf::from(root), None)
                        };
                        let event = if cli == process::Cli::Codex {
                            json!({"kind":"codex_fork","forkFrom":previous,"parentThread":run["thread"],"lastTurnId":run["last_turn"]})
                        } else {
                            json!({"kind":"acp","forkFrom":previous,"messageId":run["last_turn"]})
                        };
                        log(db, s, Some(&tid), Some(&attempt), &event)?;
                        (
                            dir,
                            TaskSessionPlan::Fork {
                                run,
                                source_artifact,
                                cross_task: None,
                            },
                        )
                    }
                } else if task["fresh_session"] == 0
                    && def.reuse_attempt.is_none()
                    && let Some(fork_target) = def.fork_from.as_deref()
                {
                    let dir = if def.workspace == TaskWorkspace::Worktree {
                        create_worktree(db)?
                    } else {
                        PathBuf::from(root)
                    };
                    match resolve_cross_task_fork(db, s, fork_target, &worker, cli)? {
                        CrossTaskForkResolution::Fork { run, origin } => {
                            let (wire_kind, turn_key) = if cli == process::Cli::Codex {
                                ("codex_fork", "lastTurnId")
                            } else {
                                ("acp", "messageId")
                            };
                            let mut wire_event = json!({
                                "kind": wire_kind,
                                "crossTask": true,
                                "forkFrom": origin.from,
                                "sourceKind": origin.source_kind,
                                "sourceTaskId": origin.source_task_id,
                                "sourceAttempt": origin.source_attempt,
                                "parentThread": run["thread"],
                            });
                            wire_event[turn_key] = run["last_turn"].clone();
                            log(db, s, Some(&tid), Some(&attempt), &wire_event)?;
                            let mut info_event = json!({
                                "kind": "cross_task_fork",
                                "forkFrom": origin.from,
                                "sourceKind": origin.source_kind,
                                "provider": worker.provider,
                                "parentThread": run["thread"],
                            });
                            if let Some(turn) = run["last_turn"].as_str().filter(|t| !t.is_empty()) {
                                if cli == process::Cli::Codex {
                                    info_event["lastTurnId"] = json!(turn);
                                } else {
                                    info_event["messageId"] = json!(turn);
                                }
                            }
                            if let Some(ref src_tid) = origin.source_task_id {
                                info_event["sourceTaskId"] = json!(src_tid);
                            }
                            if let Some(ref src_att) = origin.source_attempt {
                                info_event["sourceAttempt"] = json!(src_att);
                            }
                            if let Some(ws) = origin.source_workspace {
                                info_event["sourceWorkspace"] = json!(ws);
                            }
                            log(db, s, Some(&tid), Some(&attempt), &info_event)?;
                            (
                                dir,
                                TaskSessionPlan::Fork {
                                    run,
                                    // Never inherit git source_artifact via cross-task forkFrom;
                                    // worktree dependencies already rebase via `inputs` (dependsOn),
                                    // and readonly/direct/coordinator upstreams produce no commit artifact.
                                    source_artifact: None,
                                    cross_task: Some(origin),
                                },
                            )
                        }
                        CrossTaskForkResolution::Fallback(fallback) => {
                            log_cross_task_fork_fallback(db, s, &tid, &attempt, &fallback)?;
                            (dir, TaskSessionPlan::New)
                        }
                    }
                } else if def.workspace == TaskWorkspace::Worktree {
                    (create_worktree(db)?, TaskSessionPlan::New)
                } else {
                    (PathBuf::from(root), TaskSessionPlan::New)
                };
                let initial_stage = match def.workspace {
                    TaskWorkspace::Readonly => "只读分析中",
                    TaskWorkspace::Direct => "捕获主工作区快照",
                    TaskWorkspace::Worktree => "准备工作区",
                };
                db.execute(
                    "UPDATE tasks SET state='running',stage=?,current_attempt=?,dir=?,fresh_session=0,error=NULL WHERE id=?",
                    params![initial_stage, attempt, dir.to_str(), tid],
                )?;
                let carry_source = if def.workspace == TaskWorkspace::Direct {
                    direct_baseline
                        .as_ref()
                        .and(direct_baseline_source.as_ref())
                } else {
                    carry_forward_source.as_ref()
                };
                if let Some((src_task, src_attempt)) = carry_source {
                    carry_forward_changed_files(db, s, src_task, src_attempt, &tid, &attempt)?;
                }
                if let Some(scope) = direct_scope {
                    scopes.running.push(scope);
                }
                let checkpoint = task["artifact"].as_str().map(str::to_owned);
                picked.push(ScheduledTask {
                    tid,
                    attempt,
                    dir,
                    spec: def,
                    inputs,
                    base,
                    repair,
                    session_plan,
                    checkpoint,
                    direct_baseline,
                    worker: worker.clone(),
                    slot: active_slot,
                });
            }
        }
        if !throttled_by_global {
            st.remove_waiting_session(root, s);
        }
        let all_ready = !tasks.is_empty() && tasks.iter().all(|t| t["state"] == "artifact_ready");
        let rev = r["rev"].as_i64().context("缺少会话版本")?;
        let has_worktree_artifact = tasks
            .iter()
            .any(|t| t["artifact"].as_str().is_some_and(|sha| !sha.is_empty()));
        let has_retained_checkpoint = if all_ready && !has_worktree_artifact {
            delivery::simplification_checkpoint(db, s, rev)?.is_some()
        } else {
            false
        };
        let has_sleeping = tasks.iter().any(|t| t["state"] == "sleeping");
        let build = all_ready && (has_worktree_artifact || has_retained_checkpoint);
        let completed = all_ready && !build;
        if completed {
            db.execute(
                "UPDATE sessions SET state='completed',candidate=NULL,candidate_run=NULL,dir=NULL,error=NULL WHERE id=? AND state='running'",
                [s],
            )?;
        } else if !all_ready
            && picked.is_empty()
            && !throttled_by_global
            && !blocked_by_direct
            && !has_sleeping
            && running_count == 0
        {
            let failed = tasks.iter().any(|t| t["state"] == "failed");
            let resume_error: Option<String> = db.query_row(
                "SELECT coalesce(error,'原任务会话需要恢复') FROM tasks WHERE requirement=? AND enabled=1 AND state='resume_failed' ORDER BY ordinal,rowid LIMIT 1",
                [s], |row| row.get(0),
            ).optional()?;
            let state = if resume_error.is_some() { "paused" }
                else if failed { "failed" } else { "stopped" };
            db.execute("UPDATE sessions SET state=?,error=coalesce(?,error) WHERE id=? AND state='running'", params![state, resume_error, s])?;
            return Ok(SchedulePlan {
                selected: picked,
                build,
                completed: false,
                failed: state == "failed",
                wake_others: released_unused_slot,
                check_watchdog: false,
                board_events,
            });
        }
        let check_watchdog = !completed && !build && (has_sleeping || st.watchdog.has_incident(s));
        Ok(SchedulePlan {
            selected: picked,
            build,
            completed,
            failed: false,
            wake_others: released_unused_slot,
            check_watchdog,
            board_events,
        })
    })?;
    for (task, attempt, worktree) in rechecks {
        let job = st.register_job(s, &attempt);
        let (root, s) = (root.to_owned(), s.to_owned());
        job.start_async(&runtime, move |st, cancel| {
            recheck_stop(st, root, s, task, attempt, worktree, cancel)
        });
    }
    if completed {
        st.notify("attention");
        crate::gateway::repo_notice(root, s, "仓库任务已完成", None);
    }
    if failed {
        crate::gateway::repo_notice(root, s, "仓库任务执行失败", None);
    }
    for ScheduledTask {
        tid,
        attempt,
        dir,
        spec,
        inputs,
        base,
        repair,
        session_plan,
        checkpoint,
        direct_baseline,
        worker,
        slot: mut active_slot,
    } in selected
    {
        let (root, s) = (root.to_owned(), s.to_owned());
        let (job, mut control) = st.register_task(&s, &tid, &attempt);
        attach_stop_recorder(&mut control, st, &tid, &attempt, &worker.provider);
        job.start_async(&runtime, move |st, cancel| async move {
            let tree_guard = if spec.workspace == TaskWorkspace::Worktree {
                Some(st.worktree_gate(&dir).lock_owned().await)
            } else {
                None
            };
            let mut topics = st.events.subscribe();
            let mut active_session_plan = session_plan;
            let mut is_fresh = matches!(active_session_plan, TaskSessionPlan::New);
            let is_cross_task_fork = matches!(
                active_session_plan,
                TaskSessionPlan::Fork {
                    cross_task: Some(_),
                    ..
                }
            );
            let fresh_without_reuse = (is_fresh || is_cross_task_fork)
                && spec.reuse_attempt.is_none()
                && checkpoint.is_none();
            let mut resuming = !is_fresh && !is_cross_task_fork;
            let same_task_resume = match &active_session_plan {
                TaskSessionPlan::Resume(run)
                | TaskSessionPlan::Fork {
                    run,
                    cross_task: None,
                    ..
                } => run["task"].as_str() == Some(tid.as_str()),
                TaskSessionPlan::New | TaskSessionPlan::Fork { cross_task: Some(_), .. } => false,
            };
            let mut image_dir: Option<tempfile::TempDir> = None;
            let result = async {
                let (
                    message,
                    created_image_dir,
                    mut has_inputs,
                    mut effective_skills,
                    has_handoff_from,
                    allowed_user_skills,
                    attempt_start_board_watermark,
                ) = {
                    let st = Arc::clone(&st);
                    let s = s.clone();
                    let tid = tid.clone();
                    let attempt = attempt.clone();
                    let spec_skills = spec.skills.clone();
                    let repair = repair.clone();
                    tokio::task::spawn_blocking(move || -> Result<_> {
                        let (
                            mut message,
                            additions,
                            previous_inputs,
                            allowed_user_skills,
                            has_handoff_from,
                            attempt_start_board_watermark,
                        ) = st.write_silent(|db| {
                            let sess = session(db, &s)?;
                            let has_handoff_from = sess["handoff_from_pc"].is_string();
                            let message = one(db, "SELECT m.id,m.content,m.attachments AS 'attachments:json' FROM tasks t JOIN messages m ON m.id=t.source WHERE t.id=?", [&tid])?;
                            let additions = claim_task_inputs(db, &s, &tid, &attempt)?;
                            let previous_inputs =
                                received_task_inputs(db, &s, &tid, same_task_resume)?;
                            let texts: Vec<String> = db
                                .prepare("SELECT content FROM messages WHERE requirement=? AND role='user'
                                    AND (target_task_id IS NULL OR target_task_id=?) ORDER BY id")?
                                .query_map(params![s, tid], |row| row.get(0))?
                                .collect::<rusqlite::Result<_>>()?;
                            let mut allowed = HashSet::new();
                            for text in texts {
                                for name in crate::skills::mentioned_names(&text) {
                                    if crate::skills::is_task_skill(&name) {
                                        allowed.insert(name);
                                    }
                                }
                            }
                            let attempt_start_board_watermark =
                                board_delivery_watermark(db, &s, &tid)?;
                            Ok((
                                message,
                                additions,
                                previous_inputs,
                                allowed,
                                has_handoff_from,
                                attempt_start_board_watermark,
                            ))
                        })?;
                        let mut source_mentions = message["content"]
                            .as_str()
                            .map(crate::skills::mentioned_names)
                            .unwrap_or_default();
                        let image_dir = tempfile::tempdir()?;
                        let round_dir = image_dir.path().join("round-0");
                        fs::create_dir(&round_dir)?;
                        let has_inputs = !additions.is_empty();
                        let correction_ids: Vec<_> = additions
                            .iter()
                            .filter(|m| m["correction"].is_object())
                            .map(|m| m["id"].clone())
                            .collect();
                        if !correction_ids.is_empty() {
                            message["correctionIds"] = Value::Array(correction_ids);
                        }
                        if same_task_resume {
                            for prev in &previous_inputs {
                                if let Some(text) = prev["content"].as_str() {
                                    source_mentions.extend(crate::skills::mentioned_names(text));
                                }
                            }
                        } else {
                            append_task_inputs(
                                &st,
                                &mut message,
                                "priorTaskInputs",
                                previous_inputs,
                                &round_dir,
                                &mut source_mentions,
                            )?;
                        }
                        append_task_inputs(&st, &mut message, "taskInputs", additions, &round_dir, &mut source_mentions)?;
                        let effective_skills =
                            effective_task_skills(&spec_skills, &source_mentions, &allowed_user_skills);
                        if let Some(repair) = repair {
                            message["verificationRepair"] = repair;
                        }
                        Ok((
                            message,
                            image_dir,
                            has_inputs,
                            effective_skills,
                            has_handoff_from,
                            allowed_user_skills,
                            attempt_start_board_watermark,
                        ))
                    })
                    .await
                    .context("准备任务输入任务异常退出")??
                };
                image_dir = Some(created_image_dir);
                if is_fresh && spec.workspace != TaskWorkspace::Worktree {
                    spec.validate()?;
                    if !has_handoff_from
                        && let Some(reuse) = spec.reuse_attempt.as_deref()
                    {
                        let saved_session = {
                            let st = Arc::clone(&st);
                            let s = s.clone();
                            let reuse = reuse.to_owned();
                            tokio::task::spawn_blocking(move || {
                                st.read(|db| -> Result<bool> {
                                    Ok(db.query_row(
                                        "SELECT EXISTS(SELECT 1 FROM task_runs c JOIN tasks t ON t.id=c.task WHERE c.attempt=?1 AND t.requirement=?2)",
                                        params![reuse, s],
                                        |r| r.get(0),
                                    )?)
                                })
                            })
                            .await
                            .context("校验复用任务会话任务异常退出")??
                        };
                        ensure!(saved_session, "原任务没有可复用的本地会话");
                    }
                }
                let workspace = match spec.workspace {
                    TaskWorkspace::Readonly => {
                        set_task_stage_async(
                            &st,
                            &root,
                            &s,
                            &tid,
                            &attempt,
                            if resuming {
                                "恢复原任务会话"
                            } else if is_cross_task_fork {
                                "从上游热派生分析"
                            } else {
                                "只读分析中"
                            },
                        )
                        .await?;
                        WorkerWorkspace::Readonly
                    }
                    TaskWorkspace::Direct => {
                        set_task_stage_async(&st, &root, &s, &tid, &attempt, "捕获主工作区快照")
                            .await?;
                        let baseline = {
                            let st = Arc::clone(&st);
                            let root = root.clone();
                            let s = s.clone();
                            let tid = tid.clone();
                            let attempt = attempt.clone();
                            let spec_paths = spec.paths.clone();
                            let cancel = cancel.clone();
                            let stage_label = if resuming {
                                "恢复原任务会话"
                            } else if is_cross_task_fork {
                                "从上游热派生执行"
                            } else {
                                "主工作区执行中"
                            };
                            tokio::task::spawn_blocking(move || -> Result<_> {
                                ensure!(!cancel.is_cancelled(), "任务已停止");
                                let snapshot_gate = st.gate("direct-snapshot", &root);
                                let _snapshot_guard = snapshot_gate
                                    .lock()
                                    .expect("direct snapshot lock poisoned");
                                ensure!(!cancel.is_cancelled(), "任务已停止");
                                let repo_root = Path::new(&root);
                                let default_clip_paths =
                                    project::normalize_scope_paths(&spec_paths);
                                let (
                                    before_tree,
                                    prior_id,
                                    mut paths,
                                    mut clip_paths,
                                    persist_clip_paths,
                                    src_after_tree,
                                    mut turn_before_tree,
                                    needs_turn_before_tree,
                                    current_tree,
                                ) = match direct_baseline {
                                    Some(baseline)
                                        if is_valid_git_tree(repo_root, &baseline.before_tree) =>
                                    {
                                        let current_tree =
                                            project::snapshot_working_tree(repo_root)?;
                                        (
                                            baseline.before_tree,
                                            baseline.snapshot_id,
                                            baseline.paths,
                                            baseline.clip_paths,
                                            baseline.persist_clip_paths,
                                            baseline.src_after_tree,
                                            baseline.turn_before_tree,
                                            baseline.needs_turn_before_tree,
                                            Some(current_tree),
                                        )
                                    }
                                    Some(baseline) => {
                                        log::warn!(
                                            "继承的 Direct 基线树对象已缺失，降级重新捕获主工作区快照 (task={tid}, attempt={attempt}, beforeTree={})",
                                            baseline.before_tree
                                        );
                                        (
                                            project::snapshot_working_tree(repo_root)?,
                                            i64::MAX,
                                            None,
                                            default_clip_paths,
                                            false,
                                            None,
                                            None,
                                            false,
                                            None,
                                        )
                                    }
                                    None => (
                                        project::snapshot_working_tree(repo_root)?,
                                        i64::MAX,
                                        None,
                                        default_clip_paths,
                                        false,
                                        None,
                                        None,
                                        false,
                                        None,
                                    ),
                                };
                                if paths.is_some()
                                    && (needs_turn_before_tree || turn_before_tree.is_some())
                                {
                                    let valid_existing = turn_before_tree
                                        .as_deref()
                                        .is_some_and(|t| is_valid_git_tree(repo_root, t));
                                    if !valid_existing {
                                        turn_before_tree = current_tree.clone();
                                    }
                                    if let Some(ref turn_tree) = turn_before_tree {
                                        let turn_ref =
                                            direct_snapshot_ref(&attempt, "turn-before");
                                        project::git(
                                            repo_root,
                                            &["update-ref", &turn_ref, turn_tree],
                                        )?;
                                    }
                                }
                                if paths.is_none()
                                    && persist_clip_paths
                                    && let Some(ref mut clip) = clip_paths
                                {
                                    if let Some(ref after) = src_after_tree
                                        && is_valid_git_tree(repo_root, after)
                                    {
                                        append_tree_diff_paths(
                                            repo_root,
                                            &before_tree,
                                            after,
                                            clip,
                                        )?;
                                    } else if let Some(ref cur) = current_tree
                                        && !st.read(|db| {
                                            has_concurrent_direct_activity_in(
                                                db, &root, &tid, &attempt, prior_id,
                                            )
                                        })?
                                    {
                                        append_tree_diff_paths(
                                            repo_root,
                                            &before_tree,
                                            cur,
                                            clip,
                                        )?;
                                    }
                                }
                                let before_ref = direct_snapshot_ref(&attempt, "before");
                                project::git(
                                    repo_root,
                                    &["update-ref", &before_ref, &before_tree],
                                )?;
                                let snapshot_id = st.write(&root, |db| {
                                    ensure!(!cancel.is_cancelled(), "任务已停止");
                                    if paths.is_none()
                                        && has_concurrent_direct_activity_in(
                                            db, &root, &tid, &attempt, prior_id,
                                        )?
                                    {
                                        paths = clip_paths.clone();
                                    }
                                    let mut event = json!({
                                        "kind": "direct_snapshot",
                                        "beforeTree": before_tree,
                                        "afterTree": Value::Null,
                                    });
                                    if let Some(paths) = &paths {
                                        event["paths"] = json!(paths);
                                        if let Some(turn_before) = &turn_before_tree {
                                            event["turnBeforeTree"] = json!(turn_before);
                                        }
                                    } else if persist_clip_paths
                                        && let Some(clip) = &clip_paths
                                    {
                                        event["clipPaths"] = json!(clip);
                                    }
                                    log(db, &s, Some(&tid), Some(&attempt), &event)?;
                                    let snapshot_id = db.last_insert_rowid();
                                    set_task_stage(db, &s, &tid, &attempt, stage_label)?;
                                    if current_tree.is_none()
                                        && has_attempt_files_event(db, &s, &tid, &attempt)?
                                    {
                                        log(
                                            db,
                                            &s,
                                            Some(&tid),
                                            Some(&attempt),
                                            &json!({
                                                "kind": "files",
                                                "files": [],
                                                "replace": true,
                                            }),
                                        )?;
                                    }
                                    Ok(snapshot_id)
                                })?;
                                if let Some(current_tree) = current_tree {
                                    ensure!(!cancel.is_cancelled(), "任务已停止");
                                    let initial_scope = expand_direct_turn_scope(
                                        repo_root,
                                        paths.clone(),
                                        turn_before_tree.as_deref(),
                                        &current_tree,
                                    )?;
                                    let initial_files = project::diff_trees_name_status(
                                        repo_root,
                                        &before_tree,
                                        &current_tree,
                                        initial_scope.as_deref(),
                                    )?;
                                    if !initial_files.is_empty()
                                        || st.read(|db| {
                                            has_attempt_files_event(db, &s, &tid, &attempt)
                                        })?
                                    {
                                        st.write(&root, |db| {
                                            ensure!(!cancel.is_cancelled(), "任务已停止");
                                            if !initial_files.is_empty()
                                                || has_attempt_files_event(
                                                    db, &s, &tid, &attempt,
                                                )?
                                            {
                                                log(
                                                    db,
                                                    &s,
                                                    Some(&tid),
                                                    Some(&attempt),
                                                    &json!({
                                                        "kind": "files",
                                                        "files": initial_files,
                                                        "replace": true,
                                                    }),
                                                )?;
                                            }
                                            Ok(())
                                        })?;
                                    }
                                }
                                Ok(DirectBaseline {
                                    before_tree,
                                    snapshot_id,
                                    paths,
                                    clip_paths,
                                    persist_clip_paths,
                                    src_after_tree: None,
                                    turn_before_tree,
                                    needs_turn_before_tree: false,
                                })
                            })
                            .await
                            .context("捕获主工作区基线快照任务异常退出")??
                        };
                        WorkerWorkspace::Direct(baseline)
                    }
                    TaskWorkspace::Worktree => {
                        let mut fresh_inputs = inputs.clone();
                        if let Some(sha) = checkpoint.as_ref()
                            && !fresh_inputs.iter().any(|existing| existing == sha)
                        {
                            fresh_inputs.push(sha.clone());
                        }

                        set_task_stage_async(&st, &root, &s, &tid, &attempt, "准备工作区").await?;
                        if let TaskSessionPlan::Resume(run) = &active_session_plan {
                            let st = Arc::clone(&st);
                            let root = PathBuf::from(&root);
                            let dir = dir.clone();
                            let checkpoint = run["checkpoint"].as_str().map(str::to_owned);
                            tokio::task::spawn_blocking(move || {
                                check_resume_dir(&st, &root, &dir, checkpoint.as_deref())
                            })
                            .await
                            .context("检查恢复工作区任务异常退出")??;
                        } else {
                            let parent = dir.parent().expect("worktrees parent").to_path_buf();
                            tokio::task::spawn_blocking(move || fs::create_dir_all(parent))
                                .await
                                .context("创建工作区目录任务异常退出")??;
                            let path = dir.to_str().context("工作区路径无效")?;
                            project::git_cancellable_async(
                                Path::new(&root),
                                &["worktree", "add", "--detach", path, &base],
                                &cancel,
                            )
                            .await?;
                            if let TaskSessionPlan::Fork {
                                source_artifact: Some(sha),
                                ..
                            } = &active_session_plan
                                && !fresh_inputs.iter().any(|existing| existing == sha)
                            {
                                fresh_inputs.push(sha.clone());
                            }
                        }
                        let mut restore = None;
                        if is_fresh
                            && (worker.provider != "codex" || checkpoint.is_none())
                            && let Some(reuse) = &spec.reuse_attempt
                        {
                            let (sha, saved_session) = {
                                let st = Arc::clone(&st);
                                let s = s.clone();
                                let reuse = reuse.clone();
                                tokio::task::spawn_blocking(move || {
                                    st.read(|db| {
                                        let sha = resolve_attempt_artifact(db, &s, &reuse)?;
                                        let saved_session: bool = db.query_row(
                                            "SELECT EXISTS(SELECT 1 FROM task_runs c JOIN tasks t ON t.id=c.task WHERE attempt=?1 AND t.requirement=?2)",
                                            params![reuse, s],
                                            |r| r.get(0),
                                        )?;
                                        Ok((sha, saved_session))
                                    })
                                })
                                .await
                                .context("解析复用任务产物任务异常退出")??
                            };
                            if !spec.reuse_paths.is_empty() {
                                restore = Some(sha.context("原任务没有可恢复文件的提交")?);
                            } else {
                                ensure!(
                                    saved_session || has_handoff_from || sha.is_some(),
                                    "原任务产物不存在"
                                );
                                if (saved_session || has_handoff_from || worker.provider == "codex")
                                    && let Some(sha) = sha
                                    && !fresh_inputs.iter().any(|existing| existing == &sha)
                                {
                                    fresh_inputs.push(sha);
                                }
                            }
                        }
                        if !matches!(active_session_plan, TaskSessionPlan::Resume(_))
                            && !fresh_inputs.is_empty()
                        {
                            let st = Arc::clone(&st);
                            let root = root.clone();
                            let s = s.clone();
                            let tid = tid.clone();
                            let attempt = attempt.clone();
                            let dir = dir.clone();
                            let spec = spec.clone();
                            let worker = worker.clone();
                            let fresh_inputs = fresh_inputs.clone();
                            let cancel = cancel.clone();
                            tokio::task::spawn_blocking(move || -> Result<()> {
                                let stage = |label: &str| {
                                    st.write(&root, |db| set_task_stage(db, &s, &tid, &attempt, label))
                                };
                                let contracts = merge::contracts(&st, &s, &fresh_inputs, Some(&spec))?;
                                let resolver = merge::Resolver {
                                    st: &st,
                                    worker: &worker,
                                    contracts: &contracts,
                                    candidate: None,
                                    stage: &stage,
                                    event: &|event| {
                                        if let Some(cleaned) = sanitize_agent_event(&event) {
                                            let _ = st.write(&root, |db| {
                                                log(db, &s, Some(&tid), Some(&attempt), &cleaned)
                                            });
                                        }
                                    },
                                };
                                let integration = merge::Integration {
                                    st: &st,
                                    worktree: Some(&attempt),
                                    stage: &stage,
                                };
                                merge::ordered(
                                    integration,
                                    &dir,
                                    &fresh_inputs,
                                    &cancel,
                                    |i| {
                                        stage(&format!(
                                            "正在变基工作区输入 {}/{}",
                                            i + 1,
                                            fresh_inputs.len()
                                        ))
                                    },
                                    Some(&resolver),
                                )?;
                                Ok(())
                            })
                            .await
                            .context("变基工作区输入任务异常退出")??;
                        }
                        if let Some(sha) = restore {
                            let mut args = vec![
                                "--literal-pathspecs",
                                "restore",
                                "--staged",
                                "--worktree",
                                "--source",
                                &sha,
                                "--",
                            ];
                            args.extend(spec.reuse_paths.iter().map(String::as_str));
                            project::git_cancellable_async(&dir, &args, &cancel).await?;
                        }
                        set_task_stage_async(
                            &st,
                            &root,
                            &s,
                            &tid,
                            &attempt,
                            if resuming {
                                "恢复原任务会话"
                            } else if is_cross_task_fork {
                                "从上游热派生编写"
                            } else {
                                "子代理编写中"
                            },
                        )
                        .await?;
                        let start_head =
                            project::git_cancellable_async(&dir, &["rev-parse", "HEAD"], &cancel)
                                .await?;
                        let check_base = if fresh_without_reuse {
                            start_head.clone()
                        } else {
                            base.clone()
                        };
                        let commands = {
                            let dir = dir.clone();
                            let cancel = cancel.clone();
                            tokio::task::spawn_blocking(move || {
                                crate::validation::WorkerCommands::prepare(&dir, &check_base, &cancel)
                            })
                            .await
                            .context("准备任务验证限制任务异常退出")??
                        };
                        let before = match &active_session_plan {
                            TaskSessionPlan::Resume(run) if run["checkpoint"].is_null() => {
                                field(run, "untracked")?.to_owned()
                            }
                            _ => {
                                project::git_cancellable_async(
                                    &dir,
                                    &["ls-files", "--others", "--exclude-standard", "-z"],
                                    &cancel,
                                )
                                .await?
                            }
                        };
                        let task_base_head = {
                            let st = Arc::clone(&st);
                            let root = root.clone();
                            let s = s.clone();
                            let tid = tid.clone();
                            let attempt = attempt.clone();
                            let dir = dir.clone();
                            let base = base.clone();
                            let inputs = inputs.clone();
                            let start_head = start_head.clone();
                            let before = before.clone();
                            let cancel = cancel.clone();
                            tokio::task::spawn_blocking(move || -> Result<String> {
                                let task_base_head = merge::inputs_head(
                                    &dir,
                                    &base,
                                    &inputs,
                                    &start_head,
                                    &cancel,
                                )?;
                                ensure!(!cancel.is_cancelled(), "任务已停止");
                                let raw =
                                    project::diff_worktree_name_status(&dir, &task_base_head)?;
                                let mut initial_files =
                                    parse_name_status(&String::from_utf8_lossy(&raw));
                                let pre_untracked: HashSet<String> = before
                                    .split('\0')
                                    .filter(|p| !p.is_empty())
                                    .map(|p| p.replace('\\', "/"))
                                    .collect();
                                if !pre_untracked.is_empty() {
                                    initial_files.retain(|entry| {
                                        entry["path"]
                                            .as_str()
                                            .is_none_or(|p| !pre_untracked.contains(p))
                                    });
                                }
                                if !initial_files.is_empty()
                                    || st.read(|db| {
                                        has_attempt_files_event(db, &s, &tid, &attempt)
                                    })?
                                {
                                    st.write(&root, |db| {
                                        ensure!(!cancel.is_cancelled(), "任务已停止");
                                        if !initial_files.is_empty()
                                            || has_attempt_files_event(db, &s, &tid, &attempt)?
                                        {
                                            log(
                                                db,
                                                &s,
                                                Some(&tid),
                                                Some(&attempt),
                                                &json!({
                                                    "kind": "files",
                                                    "files": initial_files,
                                                    "replace": true,
                                                }),
                                            )?;
                                        }
                                        Ok(())
                                    })?;
                                }
                                Ok(task_base_head)
                            })
                            .await
                            .context("同步工作区初始改动文件任务异常退出")??
                        };
                        WorkerWorkspace::Worktree {
                            commands,
                            before,
                            start_head,
                            task_base_head,
                        }
                    }
                };
                let nsh_restrictions = match &workspace {
                    WorkerWorkspace::Worktree { commands, .. } => commands.nsh_restrictions,
                    WorkerWorkspace::Readonly | WorkerWorkspace::Direct(_) => false,
                };
                let provider = worker.provider.clone();
                let cross_task_fork_header = match &active_session_plan {
                    TaskSessionPlan::Fork {
                        cross_task: Some(origin),
                        ..
                    } => crate::prompts::format_cross_task_fork_header(
                        &origin.source_label,
                        &spec.key,
                        &spec.title,
                        spec.workspace,
                    ),
                    _ => String::new(),
                };
                let (mut images, mut system_prompt, mut prompt, mut initial_board_post_id) = {
                    let st = Arc::clone(&st);
                    let root = root.clone();
                    let s = s.clone();
                    let tid = tid.clone();
                    let attempt = attempt.clone();
                    let dir = dir.clone();
                    let round_dir = image_dir.as_ref().expect("image dir").path().join("round-0");
                    let spec = spec.clone();
                    let provider = provider.clone();
                    let allowed_user_skills = allowed_user_skills.clone();
                    let repair = repair.clone();
                    let existing_skills = effective_skills.clone();
                    let session_mode = if same_task_resume {
                        crate::prompts::WorkerSessionMode::Resume
                    } else {
                        crate::prompts::WorkerSessionMode::Fresh
                    };
                    tokio::task::spawn_blocking(move || -> Result<_> {
                        let (images, system_prompt, prompt, initial_board_post_id, _, _) =
                            build_worker_prompt_bundle(
                                &st,
                                &root,
                                &s,
                                &tid,
                                &attempt,
                                &dir,
                                &round_dir,
                                &spec,
                                &provider,
                                nsh_restrictions,
                                has_handoff_from,
                                &allowed_user_skills,
                                repair.as_ref(),
                                Some(message),
                                Some(existing_skills),
                                session_mode,
                                crate::prompts::WorkerBudgetMode::Normal,
                                is_fresh,
                                "",
                                &cross_task_fork_header,
                            )?;
                        Ok((images, system_prompt, prompt, initial_board_post_id))
                    })
                    .await
                    .context("构建任务提示词任务异常退出")??
                };

                let (origin_prev_task, origin_prev_attempt) = match &active_session_plan {
                    TaskSessionPlan::Resume(run) | TaskSessionPlan::Fork { run, .. } => (
                        run["task"].as_str().map(str::to_owned),
                        run["attempt"].as_str().map(str::to_owned),
                    ),
                    TaskSessionPlan::New => (None, None),
                };
                let mut abandoned_codex_threads: HashSet<String> = HashSet::new();
                let proactive_rollover = match &active_session_plan {
                    TaskSessionPlan::Resume(run) => {
                        let window = run_context_window(run);
                        let current_chars = prompt.chars().count() as u64;
                        window
                            .should_rebuild(current_chars)
                            .then(|| (window, run.clone(), false))
                    }
                    TaskSessionPlan::Fork { run, .. } => {
                        let window = run_context_window(run);
                        let current_chars = prompt.chars().count() as u64;
                        window
                            .should_rebuild(current_chars)
                            .then(|| (window, run.clone(), true))
                    }
                    TaskSessionPlan::New => None,
                };
                if let Some((window, prev_run, was_fork)) = proactive_rollover {
                    let prev_task = prev_run["task"].as_str().map(str::to_owned);
                    let prev_attempt = prev_run["attempt"].as_str().map(str::to_owned);
                    let prev_thread = prev_run["thread"].as_str().map(str::to_owned);
                    let already_resumed = prev_run["already_resumed"] == 1;
                    let allow_hot_extract =
                        !was_fork && !already_resumed && window.allows_hot_capsule_extract();
                    let mut extracted_summary: Option<crate::prompts::WorkerHandoffSummary> = None;
                    if allow_hot_extract {
                        set_task_stage_async(&st, &root, &s, &tid, &attempt, "提炼上下文交接摘要")
                            .await?;
                        let extract_prompt =
                            crate::prompts::worker_handoff_extract_prompt(spec.workspace);
                        let extract_schema = crate::prompts::worker_handoff_schema()?;
                        let extract_session = process::AgentSession::Resume {
                            thread: field(&prev_run, "thread")?,
                            session_model: prev_run["session_model"].as_str(),
                            model_override: prev_run["model_override"] == 1,
                            effort_override: prev_run["effort_override"] == 1,
                        };
                        let extract_result = st
                            .agent
                            .run_session_with_board_async(
                                worker.clone(),
                                process::Invocation {
                                    dir: &dir,
                                    system_prompt: None,
                                    prompt: &extract_prompt,
                                    schema: Some(&extract_schema),
                                    images: &[],
                                },
                                extract_session,
                                None,
                                None,
                                process::CodexPolicy::SourceQuestion,
                                None,
                                None,
                                &cancel,
                                |_| {},
                            )
                            .await;
                        ensure!(!cancel.is_cancelled(), "任务已停止");
                        match extract_result {
                            Ok(raw) => match parse_worker_handoff_summary(&raw) {
                                Ok(summary) => extracted_summary = Some(summary),
                                Err(err) => {
                                    log::warn!(
                                        "Worker 热线程交接摘要解析失败，降级为确定性合成 (task={tid}, attempt={attempt}): {err:#}"
                                    );
                                }
                            },
                            Err(err) => {
                                log::warn!(
                                    "Worker 热线程交接摘要提取失败，降级为确定性合成 (task={tid}, attempt={attempt}): {err:#}"
                                );
                            }
                        }
                    }

                    let workspace_state = collect_workspace_rollover_state(
                        &st,
                        &root,
                        &s,
                        &tid,
                        &attempt,
                        &dir,
                        &base,
                        prev_task.as_deref(),
                        prev_attempt.as_deref(),
                        &workspace,
                        crate::prompts::WorkerBudgetMode::Normal,
                        &cancel,
                    )
                    .await?;
                    let handoff_summary = if let Some(ref extracted) = extracted_summary {
                        crate::prompts::format_worker_handoff_summary(extracted, 2_500)
                    } else {
                        let st = Arc::clone(&st);
                        let s = s.clone();
                        let tid = tid.clone();
                        let task_key = spec.key.clone();
                        let source_task = prev_task.clone().unwrap_or_else(|| tid.clone());
                        let prev_att = prev_attempt.clone();
                        tokio::task::spawn_blocking(move || {
                            st.read(|db| {
                                build_deterministic_worker_summary(
                                    db,
                                    &s,
                                    &tid,
                                    &task_key,
                                    &source_task,
                                    prev_att.as_deref(),
                                    None,
                                    attempt_start_board_watermark,
                                    false,
                                    crate::prompts::WorkerBudgetMode::Normal,
                                )
                            })
                        })
                        .await
                        .context("构建确定性交接摘要任务异常退出")??
                    };
                    let rollover_source = if extracted_summary.is_some() {
                        "hot_extract"
                    } else {
                        "deterministic"
                    };
                    let (rollover_reason, reason_label) = if was_fork {
                        ("fork_threshold", "派生原线程已达 75% 阈值，直接确定性合成交接")
                    } else if already_resumed {
                        (
                            "already_resumed_threshold",
                            "原线程已续跑且达 75% 阈值，直接确定性合成交接",
                        )
                    } else if !window.allows_hot_capsule_extract() {
                        (
                            "above_hot_ceiling",
                            "原线程上下文已达 92% 以上，跳过热提取并确定性合成交接",
                        )
                    } else if extracted_summary.is_some() {
                        (
                            "proactive_threshold",
                            "原线程达 75% 阈值，已完成热线程交接摘要提取",
                        )
                    } else {
                        (
                            "proactive_threshold_fallback",
                            "原线程达 75% 阈值，已降级为确定性交接摘要",
                        )
                    };
                    let rollover_section = crate::prompts::format_worker_rollover_section(
                        &crate::prompts::WorkerRolloverSection {
                            reason_label,
                            workspace_state: &workspace_state,
                            handoff_summary: &handoff_summary,
                            budget_mode: crate::prompts::WorkerBudgetMode::Normal,
                        },
                    );
                    let recorded_old = {
                        let st = Arc::clone(&st);
                        let root = root.clone();
                        let s = s.clone();
                        let tid = tid.clone();
                        let attempt = attempt.clone();
                        let prev_thread = prev_thread.clone();
                        let ws = spec.workspace;
                        tokio::task::spawn_blocking(move || {
                            record_worker_rollover(
                                &st,
                                &root,
                                &s,
                                &tid,
                                &attempt,
                                &RolloverRecordParams {
                                    trigger: "proactive",
                                    source: rollover_source,
                                    reason: rollover_reason,
                                    stage_label: "上下文交接新开线程",
                                    workspace: ws,
                                    used: Some(window.used),
                                    size: Some(window.size),
                                    previous_thread: prev_thread.as_deref(),
                                    recovery_count: 0,
                                    error: None,
                                },
                            )
                        })
                        .await
                        .context("记录上下文交接事件任务异常退出")??
                    };
                    if provider == "codex" {
                        if let Some(th) = prev_thread {
                            abandoned_codex_threads.insert(th);
                        }
                        if let Some(th) = recorded_old {
                            abandoned_codex_threads.insert(th);
                        }
                    }
                    active_session_plan = TaskSessionPlan::New;
                    is_fresh = true;
                    resuming = false;
                    let (
                        next_images,
                        next_system,
                        next_prompt,
                        next_board_id,
                        next_skills,
                        reloaded_inputs,
                    ) = rebuild_fresh_prompt_bundle(
                        &st,
                        &root,
                        &s,
                        &tid,
                        &attempt,
                        &dir,
                        image_dir
                            .as_ref()
                            .expect("image dir")
                            .path()
                            .join("rollover-proactive"),
                        &spec,
                        &provider,
                        nsh_restrictions,
                        has_handoff_from,
                        &allowed_user_skills,
                        repair.as_ref(),
                        crate::prompts::WorkerBudgetMode::Normal,
                        &rollover_section,
                        "重建交接任务提示词任务异常退出",
                    )
                    .await?;
                    images = next_images;
                    system_prompt = next_system;
                    prompt = next_prompt;
                    initial_board_post_id = next_board_id;
                    effective_skills = next_skills;
                    has_inputs = has_inputs || reloaded_inputs;
                }

                let explicit = |value: &Option<String>| {
                    provider == "antigravity" && value.as_deref().is_some_and(|v| v != "default")
                };
                let model_override = explicit(&worker.model);
                let effort_override = explicit(&worker.effort);
                let mut compact_recoveries: usize = 0;
                let mut current_control = Some(control);
                let (reply, received, final_initial_board_post_id) = loop {
                    let control = current_control.take().context("任务控制通道不可用")?;
                    let purpose = worker_session_purpose(spec.workspace, &effective_skills);
                    let mut received = false;
                    let (prev_model_override, prev_effort_override, prev_session_model) =
                        match &active_session_plan {
                            TaskSessionPlan::Fork { run, .. } => (
                                run["model_override"] == 1,
                                run["effort_override"] == 1,
                                run["session_model"].as_str().map(str::to_owned),
                            ),
                            _ => (false, false, None),
                        };
                    let pending_model_override = model_override || prev_model_override;
                    let pending_effort_override = effort_override || prev_effort_override;
                    let fork_parent = match &active_session_plan {
                        TaskSessionPlan::Fork { run, .. } => Some(run),
                        _ => None,
                    };
                    let fork_turn = fork_parent.and_then(|run| run["last_turn"].as_str());
                    let save_s = s.clone();
                    let save_tid = tid.clone();
                    let save_attempt = attempt.clone();
                    let save_before = match &workspace {
                        WorkerWorkspace::Worktree { before, .. } => before.clone(),
                        WorkerWorkspace::Readonly | WorkerWorkspace::Direct(_) => String::new(),
                    };
                    let save_provider = provider.clone();
                    let save_is_resume = matches!(active_session_plan, TaskSessionPlan::Resume(_));
                    let save_is_fresh = is_fresh;
                    let save_abandoned = abandoned_codex_threads.clone();
                    let save_fork_parent_thread = fork_parent
                        .and_then(|parent| parent["thread"].as_str().map(str::to_owned));
                    let save_codex_fork_usage = fork_parent
                        .filter(|_| provider == "codex")
                        .map(|parent| parent["usage"].as_str().map(str::to_owned));
                    let save_model = if provider == "codex" {
                        worker.model.clone()
                    } else {
                        prev_session_model
                    };
                    let save_inputs = json!(inputs);
                    let save_board_post_id = initial_board_post_id;
                    let mut last_context_usage_id = None;
                    let save = move |db: &Connection, event: &mut Value| -> Result<()> {
                        if event["kind"] == "turn_received" {
                            acknowledge_task_inputs(db, &save_s, &save_tid, &save_attempt)?;
                            board::mark_live_mentions_delivered(
                                db,
                                &save_s,
                                &save_tid,
                                &save_attempt,
                                save_board_post_id,
                            )
                        } else if event["kind"] == "thread" {
                            let thread = field(event, "thread")?;
                            if save_provider == "codex" && !save_is_resume {
                                ensure!(
                                    !save_abandoned.contains(thread)
                                        && save_fork_parent_thread.as_deref() != Some(thread)
                                        && !db
                                            .prepare(
                                                "SELECT 1 FROM task_runs WHERE provider='codex' AND thread=?",
                                            )?
                                            .exists([thread])?,
                                    "Codex 返回了已被使用的会话标识"
                                );
                            }
                            let inherited = if let Some(usage) = save_codex_fork_usage.as_ref() {
                                db.execute(
                                    "UPDATE timeline SET event=json_set(event,'$.thread',?,'$.inheritedUsage',json(?))
                                     WHERE requirement=? AND attempt=? AND event->>'$.kind'='codex_fork'",
                                    params![thread, usage.as_deref(), save_s, save_attempt],
                                )?;
                                usage.as_deref()
                            } else {
                                None
                            };
                            // Until configuration succeeds either the previous or the requested override may be active.
                            db.execute(
                                "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider,model_override,effort_override,session_model,usage) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                                    ON CONFLICT(attempt) DO UPDATE SET
                                        thread=CASE WHEN ?11 THEN excluded.thread ELSE thread END,
                                        untracked=excluded.untracked,
                                        inputs=excluded.inputs,
                                        expected_head=NULL,
                                        provider=excluded.provider,
                                        model_override=CASE WHEN ?11 THEN excluded.model_override ELSE max(model_override,excluded.model_override) END,
                                        effort_override=CASE WHEN ?11 THEN excluded.effort_override ELSE max(effort_override,excluded.effort_override) END,
                                        session_model=CASE WHEN ?11 OR excluded.provider='codex' THEN excluded.session_model ELSE session_model END,
                                        usage=CASE WHEN ?11 THEN excluded.usage ELSE usage END",
                                params![
                                    save_attempt,
                                    save_tid,
                                    thread,
                                    save_before,
                                    save_inputs,
                                    save_provider,
                                    pending_model_override,
                                    pending_effort_override,
                                    save_model.as_deref(),
                                    inherited,
                                    save_is_fresh,
                                ],
                            )?;
                            Ok(())
                        } else if event["kind"] == "session_config"
                            && save_provider == "antigravity"
                        {
                            db.execute(
                                "UPDATE task_runs SET model_override=?,effort_override=?,session_model=? WHERE attempt=?",
                                params![
                                    model_override,
                                    effort_override,
                                    event["model"].as_str(),
                                    save_attempt
                                ],
                            )?;
                            Ok(())
                        } else if event["kind"] == "context_usage" {
                            log_context_usage(
                                db,
                                &save_s,
                                Some(&save_tid),
                                Some(&save_attempt),
                                event,
                                &mut last_context_usage_id,
                            )
                        } else {
                            if save_provider == "codex" && event["kind"] == "usage" {
                                task_usage(db, &save_attempt, event, save_is_fresh)?;
                            }
                            log(db, &save_s, Some(&save_tid), Some(&save_attempt), event)
                        }
                    };
                    let mode = match &active_session_plan {
                        TaskSessionPlan::Resume(run) => process::AgentSession::Resume {
                            thread: field(run, "thread")?,
                            session_model: run["session_model"].as_str(),
                            model_override: run["model_override"] == 1,
                            effort_override: run["effort_override"] == 1,
                        },
                        TaskSessionPlan::Fork { run, .. } => process::AgentSession::Fork {
                            thread: field(run, "thread")?,
                            session_model: run["session_model"].as_str(),
                            model_override: run["model_override"] == 1,
                            effort_override: run["effort_override"] == 1,
                        },
                        TaskSessionPlan::New => process::AgentSession::New,
                    };
                    let (board_endpoint, board_token_guard) = st.register_board_token(
                        crate::board_mcp::BoardTokenSpec::worker(
                            root.clone(),
                            s.clone(),
                            tid.clone(),
                            spec.key.clone(),
                            attempt.clone(),
                            spec.workspace,
                        )
                        .with_limits(st.board_limits()),
                    )?;
                    let (event_tx, event_writer) = WorkerEvents::spawn(
                        Arc::clone(&st),
                        root.clone(),
                        (provider == "codex").then(|| cancel.clone()),
                        save,
                    );
                    let (finished, done) = tokio::sync::oneshot::channel();
                    let run = async {
                        let (reply, write_result) =
                            run_with_worker_events(event_tx, event_writer, |event_tx| {
                                let provider = &provider;
                                let received = &mut received;
                                let report = move |mut event: Value| {
                                    if provider == "codex" && event["kind"] == "usage_partial" {
                                        event["kind"] = json!("usage");
                                    }
                                    if event["kind"] == "turn_received" {
                                        *received = true;
                                        if !has_inputs && initial_board_post_id == 0 {
                                            return;
                                        }
                                    }
                                    event_tx.push(event);
                                };
                                let worker_commands = match &workspace {
                                    WorkerWorkspace::Worktree { commands, .. } => Some(commands),
                                    WorkerWorkspace::Readonly | WorkerWorkspace::Direct(_) => None,
                                };
                                st.agent.run_session_with_board_async(
                                    worker.clone(),
                                    process::Invocation {
                                        dir: &dir,
                                        system_prompt: system_prompt.as_deref(),
                                        prompt: &prompt,
                                        schema: None,
                                        images: &images,
                                    },
                                    mode,
                                    worker_commands,
                                    Some(&board_endpoint),
                                    purpose,
                                    fork_turn,
                                    Some(control),
                                    &cancel,
                                    report,
                                )
                            })
                            .await;
                        drop(finished);
                        (reply, write_result)
                    };
                    let image_path = image_dir.as_ref().expect("image dir").path();
                    let ((reply, write_result), intervention) = tokio::join!(
                        run,
                        watch_task_signals(
                            &st,
                            &root,
                            &s,
                            &tid,
                            &spec.key,
                            &provider,
                            &attempt,
                            image_path,
                            initial_board_post_id,
                            &mut active_slot,
                            topics,
                            done,
                        )
                    );
                    drop(board_token_guard);
                    write_result?;
                    ensure!(!cancel.is_cancelled(), "任务已停止");
                    let run_error = reply
                        .as_ref()
                        .err()
                        .and_then(|e| e.downcast_ref::<process::TaskRunError>())
                        .copied();
                    if run_error == Some(process::TaskRunError::RecheckStop) {
                        return Ok(AttemptEnd::RecheckStop);
                    }
                    if let Some(end) = intervention? {
                        return Ok(end);
                    }
                    match reply {
                        Ok(reply) => break (reply, received, initial_board_post_id),
                        Err(local_err) => {
                            let next_topics = st.events.subscribe();
                            let has_queued_correction = {
                                let st = Arc::clone(&st);
                                let s = s.clone();
                                let tid = tid.clone();
                                let attempt = attempt.clone();
                                tokio::task::spawn_blocking(move || {
                                    st.read(|db| {
                                        Ok(db
                                            .prepare(
                                                "SELECT 1 FROM messages WHERE requirement=? AND target_task_id=?
                                                 AND correction IS NOT NULL AND delivery_status='queuedForNextRun'
                                                 AND delivery_attempt IS NOT ?",
                                            )?
                                            .exists(params![s, tid, attempt])?)
                                    })
                                })
                                .await
                                .context("检查排队修正任务异常退出")??
                            };
                            if has_queued_correction {
                                return Ok(if run_error == Some(process::TaskRunError::NotStarted) {
                                    AttemptEnd::Retry
                                } else {
                                    AttemptEnd::RecheckStop
                                });
                            }
                            if let TaskSessionPlan::Fork {
                                run: ref parent_run,
                                cross_task: Some(ref origin),
                                ..
                            } = active_session_plan
                                && !received
                                && !coordinator::is_context_overflow_error(&local_err)
                            {
                                let parent_thread =
                                    parent_run["thread"].as_str().map(str::to_owned);
                                let err_text = format!("{local_err:#}");
                                let (clipped_err, _) =
                                    crate::prompts::truncate_chars_counted(&err_text, 400);
                                let fallback = CrossTaskForkFallback {
                                    from: origin.from.clone(),
                                    source_kind: origin.source_kind,
                                    reason: "fork_runtime_failed",
                                    worker_provider: provider.clone(),
                                    source_provider: parent_run["provider"]
                                        .as_str()
                                        .map(str::to_owned),
                                    source_task_id: origin.source_task_id.clone(),
                                    source_attempt: origin.source_attempt.clone(),
                                    detail: format!(
                                        "跨任务热 fork 运行时失败，已降级为新开会话：{clipped_err}"
                                    ),
                                };
                                let mut rebound = st
                                    .rebind_task_control(&s, &tid, &attempt)
                                    .ok_or_else(|| anyhow::anyhow!("任务已停止"))?;
                                attach_stop_recorder(&mut rebound, &st, &tid, &attempt, &provider);
                                let fallback_stage = match spec.workspace {
                                    TaskWorkspace::Readonly => "降级新开只读分析",
                                    TaskWorkspace::Direct => "降级新开主工作区执行",
                                    TaskWorkspace::Worktree => "降级新开会话编写",
                                };
                                let orphaned_agy = {
                                    let st = Arc::clone(&st);
                                    let root = root.clone();
                                    let s = s.clone();
                                    let tid = tid.clone();
                                    let attempt = attempt.clone();
                                    tokio::task::spawn_blocking(move || -> Result<Option<String>> {
                                        st.write(&root, |db| {
                                            let (_, orphaned_agy) =
                                                clear_attempt_task_run(db, &attempt)?;
                                            log_cross_task_fork_fallback(
                                                db, &s, &tid, &attempt, &fallback,
                                            )?;
                                            set_task_stage(db, &s, &tid, &attempt, fallback_stage)?;
                                            Ok(orphaned_agy)
                                        })
                                    })
                                    .await
                                    .context("记录跨任务热 fork 降级事件任务异常退出")??
                                };
                                if let Some(agy_thread) = orphaned_agy {
                                    st.agent.clean_agy_conversations(&[agy_thread]);
                                }
                                if provider == "codex"
                                    && let Some(th) = parent_thread
                                {
                                    abandoned_codex_threads.insert(th);
                                }
                                active_session_plan = TaskSessionPlan::New;
                                is_fresh = true;
                                resuming = false;
                                topics = next_topics;
                                let (
                                    next_images,
                                    next_system,
                                    next_prompt,
                                    next_board_id,
                                    next_skills,
                                    reloaded_inputs,
                                ) = rebuild_fresh_prompt_bundle(
                                    &st,
                                    &root,
                                    &s,
                                    &tid,
                                    &attempt,
                                    &dir,
                                    image_dir
                                        .as_ref()
                                        .expect("image dir")
                                        .path()
                                        .join("fork-fallback"),
                                    &spec,
                                    &provider,
                                    nsh_restrictions,
                                    has_handoff_from,
                                    &allowed_user_skills,
                                    repair.as_ref(),
                                    crate::prompts::WorkerBudgetMode::Normal,
                                    "",
                                    "重建降级新会话提示词任务异常退出",
                                )
                                .await?;
                                images = next_images;
                                system_prompt = next_system;
                                prompt = next_prompt;
                                initial_board_post_id = next_board_id;
                                effective_skills = next_skills;
                                has_inputs = has_inputs || reloaded_inputs;
                                current_control = Some(rebound);
                                continue;
                            }
                            if coordinator::is_context_overflow_error(&local_err)
                                && compact_recoveries < MAX_WORKER_COMPACT_RECOVERIES
                            {
                                compact_recoveries += 1;
                                let parent_thread = match &active_session_plan {
                                    TaskSessionPlan::Resume(run)
                                    | TaskSessionPlan::Fork { run, .. } => {
                                        run["thread"].as_str().map(str::to_owned)
                                    }
                                    TaskSessionPlan::New => None,
                                };
                                let mut rebound = st
                                    .rebind_task_control(&s, &tid, &attempt)
                                    .ok_or_else(|| anyhow::anyhow!("任务已停止"))?;
                                attach_stop_recorder(&mut rebound, &st, &tid, &attempt, &provider);
                                let workspace_state = collect_workspace_rollover_state(
                                    &st,
                                    &root,
                                    &s,
                                    &tid,
                                    &attempt,
                                    &dir,
                                    &base,
                                    origin_prev_task.as_deref(),
                                    origin_prev_attempt.as_deref(),
                                    &workspace,
                                    crate::prompts::WorkerBudgetMode::Compact,
                                    &cancel,
                                )
                                .await?;
                                let handoff_summary = {
                                    let st = Arc::clone(&st);
                                    let s = s.clone();
                                    let tid = tid.clone();
                                    let task_key = spec.key.clone();
                                    let attempt = attempt.clone();
                                    let fb_task = origin_prev_task.clone();
                                    let fb_attempt = origin_prev_attempt.clone();
                                    tokio::task::spawn_blocking(move || {
                                        st.read(|db| {
                                            let fallback = fb_attempt.as_deref().map(|att| {
                                                (fb_task.as_deref().unwrap_or(&tid), att)
                                            });
                                            build_deterministic_worker_summary(
                                                db,
                                                &s,
                                                &tid,
                                                &task_key,
                                                &tid,
                                                Some(&attempt),
                                                fallback,
                                                attempt_start_board_watermark,
                                                true,
                                                crate::prompts::WorkerBudgetMode::Compact,
                                            )
                                        })
                                    })
                                    .await
                                    .context("合成超限紧凑交接摘要任务异常退出")??
                                };
                                let reason_label = format!(
                                    "上下文超限触发紧凑恢复（第 {compact_recoveries}/{MAX_WORKER_COMPACT_RECOVERIES} 次）"
                                );
                                let rollover_section =
                                    crate::prompts::format_worker_rollover_section(
                                        &crate::prompts::WorkerRolloverSection {
                                            reason_label: &reason_label,
                                            workspace_state: &workspace_state,
                                            handoff_summary: &handoff_summary,
                                            budget_mode: crate::prompts::WorkerBudgetMode::Compact,
                                        },
                                    );
                                let err_text = format!("{local_err:#}");
                                let recorded_old = {
                                    let st = Arc::clone(&st);
                                    let root = root.clone();
                                    let s = s.clone();
                                    let tid = tid.clone();
                                    let attempt = attempt.clone();
                                    let ws = spec.workspace;
                                    let recovery_count = compact_recoveries;
                                    let parent_thread = parent_thread.clone();
                                    tokio::task::spawn_blocking(move || {
                                        record_worker_rollover(
                                            &st,
                                            &root,
                                            &s,
                                            &tid,
                                            &attempt,
                                            &RolloverRecordParams {
                                                trigger: "compact_recovery",
                                                source: "deterministic",
                                                reason: "context_overflow",
                                                stage_label: "上下文超限压缩续作",
                                                workspace: ws,
                                                used: None,
                                                size: None,
                                                previous_thread: parent_thread.as_deref(),
                                                recovery_count,
                                                error: Some(&err_text),
                                            },
                                        )
                                    })
                                    .await
                                    .context("记录上下文超限恢复事件任务异常退出")??
                                };
                                if provider == "codex" {
                                    if let Some(th) = parent_thread {
                                        abandoned_codex_threads.insert(th);
                                    }
                                    if let Some(th) = recorded_old {
                                        abandoned_codex_threads.insert(th);
                                    }
                                }
                                active_session_plan = TaskSessionPlan::New;
                                is_fresh = true;
                                resuming = false;
                                topics = next_topics;
                                let (
                                    next_images,
                                    next_system,
                                    next_prompt,
                                    next_board_id,
                                    next_skills,
                                    reloaded_inputs,
                                ) = rebuild_fresh_prompt_bundle(
                                    &st,
                                    &root,
                                    &s,
                                    &tid,
                                    &attempt,
                                    &dir,
                                    image_dir
                                        .as_ref()
                                        .expect("image dir")
                                        .path()
                                        .join(format!("compact-{compact_recoveries}")),
                                    &spec,
                                    &provider,
                                    nsh_restrictions,
                                    has_handoff_from,
                                    &allowed_user_skills,
                                    repair.as_ref(),
                                    crate::prompts::WorkerBudgetMode::Compact,
                                    &rollover_section,
                                    "重建超限恢复提示词任务异常退出",
                                )
                                .await?;
                                images = next_images;
                                system_prompt = next_system;
                                prompt = next_prompt;
                                initial_board_post_id = next_board_id;
                                effective_skills = next_skills;
                                has_inputs = has_inputs || reloaded_inputs;
                                current_control = Some(rebound);
                                continue;
                            }
                            if run_error == Some(process::TaskRunError::NotStarted) {
                                bail!("{local_err:#}");
                            }
                            return Err(local_err);
                        }
                    }
                };
                let initial_board_post_id = final_initial_board_post_id;
                resuming = false;
                let (decision, reply) = {
                    let st = Arc::clone(&st);
                    let root = root.clone();
                    let s = s.clone();
                    let tid = tid.clone();
                    let attempt = attempt.clone();
                    let cancel = cancel.clone();
                    let post_stage = match spec.workspace {
                        TaskWorkspace::Readonly => "整理摘要",
                        TaskWorkspace::Direct => "整理变更快照",
                        TaskWorkspace::Worktree => "整理提交",
                    };
                    tokio::task::spawn_blocking(move || -> Result<_> {
                        let mut reply = reply;
                        let decision = st.write(&root, |db| {
                            ensure!(!cancel.is_cancelled(), "任务已停止");
                            if has_inputs && !received {
                                acknowledge_task_inputs(db, &s, &tid, &attempt)?;
                            }
                            if !received {
                                board::mark_live_mentions_delivered(db, &s, &tid, &attempt, initial_board_post_id)?;
                            }
                            let decision = check_reports(db, &s, &tid, &attempt, &mut reply)?;
                            if decision.is_some() {
                                board::clear_sleep_state(db, &s, &tid)?;
                                return Ok(decision);
                            }
                            if board::pending_important(db, &s, &tid)? {
                                return Ok(Some(AttemptEnd::RetryBoard));
                            }
                            if board::cursor(db, &s, &tid)?
                                .as_ref()
                                .is_some_and(board::BoardCursor::is_sleeping)
                            {
                                return Ok(Some(AttemptEnd::Sleeping));
                            }
                            set_task_stage(db, &s, &tid, &attempt, post_stage)?;
                            Ok(None)
                        })?;
                        Ok((decision, reply))
                    })
                    .await
                    .context("核对任务修正回报任务异常退出")??
                };
                if let Some(end) = decision {
                    return Ok(end);
                }
                match workspace {
                    WorkerWorkspace::Readonly => {
                        let summary = reply.replace("\r\n", "\n").trim().to_owned();
                        {
                            let st = Arc::clone(&st);
                            let root = root.clone();
                            let s = s.clone();
                            let tid = tid.clone();
                            let attempt = attempt.clone();
                            tokio::task::spawn_blocking(move || {
                                st.write(&root, |db| {
                                    log(
                                        db,
                                        &s,
                                        Some(&tid),
                                        Some(&attempt),
                                        &json!({"kind": "summary", "text": summary}),
                                    )?;
                                    Ok(())
                                })
                            })
                            .await
                            .context("记录只读任务摘要任务异常退出")??;
                        }
                        Ok(AttemptEnd::Completed(None))
                    }
                    WorkerWorkspace::Direct(DirectBaseline {
                        before_tree,
                        snapshot_id,
                        paths,
                        clip_paths,
                        turn_before_tree,
                        ..
                    }) => {
                        let summary = reply.replace("\r\n", "\n").trim().to_owned();
                        {
                            let st = Arc::clone(&st);
                            let root = root.clone();
                            let s = s.clone();
                            let tid = tid.clone();
                            let attempt = attempt.clone();
                            let cancel = cancel.clone();
                            tokio::task::spawn_blocking(move || -> Result<()> {
                                ensure!(!cancel.is_cancelled(), "任务已停止");
                                let snapshot_gate = st.gate("direct-snapshot", &root);
                                let _snapshot_guard = snapshot_gate
                                    .lock()
                                    .expect("direct snapshot lock poisoned");
                                ensure!(!cancel.is_cancelled(), "任务已停止");
                                let repo_root = Path::new(&root);
                                let after_tree = project::snapshot_working_tree(repo_root)?;
                                let after_ref = direct_snapshot_ref(&attempt, "after");
                                project::git(
                                    repo_root,
                                    &["update-ref", &after_ref, &after_tree],
                                )?;
                                let base_scope = if paths.is_none()
                                    && has_concurrent_direct_activity(
                                        &st, &root, &tid, &attempt, snapshot_id,
                                    )?
                                {
                                    clip_paths
                                } else {
                                    paths
                                };
                                let scope_paths = expand_direct_turn_scope(
                                    repo_root,
                                    base_scope,
                                    turn_before_tree.as_deref(),
                                    &after_tree,
                                )?;
                                let changed_files = project::diff_trees_name_status(
                                    repo_root,
                                    &before_tree,
                                    &after_tree,
                                    scope_paths.as_deref(),
                                )?;
                                st.write(&root, |db| {
                                    ensure!(!cancel.is_cancelled(), "任务已停止");
                                    let mut event = json!({
                                        "kind": "direct_snapshot",
                                        "beforeTree": before_tree,
                                        "afterTree": after_tree,
                                    });
                                    if let Some(paths) = &scope_paths {
                                        event["paths"] = json!(paths);
                                    }
                                    log(db, &s, Some(&tid), Some(&attempt), &event)?;
                                    let inserted_id = db.last_insert_rowid();
                                    db.execute(
                                        "DELETE FROM timeline
                                         WHERE requirement=?1 AND task=?2 AND attempt=?3
                                           AND json_extract(event,'$.kind')='direct_snapshot'
                                           AND id < ?4",
                                        params![s, tid, attempt, inserted_id],
                                    )?;
                                    if !changed_files.is_empty()
                                        || has_attempt_files_event(db, &s, &tid, &attempt)?
                                    {
                                        log(
                                            db,
                                            &s,
                                            Some(&tid),
                                            Some(&attempt),
                                            &json!({
                                                "kind": "files",
                                                "files": changed_files,
                                                "replace": true,
                                            }),
                                        )?;
                                    }
                                    log(
                                        db,
                                        &s,
                                        Some(&tid),
                                        Some(&attempt),
                                        &json!({"kind": "summary", "text": summary}),
                                    )?;
                                    Ok(())
                                })
                            })
                            .await
                            .context("记录直改任务快照任务异常退出")??;
                        }
                        Ok(AttemptEnd::Completed(None))
                    }
                    WorkerWorkspace::Worktree {
                        commands: _commands,
                        before,
                        start_head,
                        task_base_head,
                    } => {
                        let check_base = if fresh_without_reuse {
                            &start_head
                        } else {
                            &base
                        };
                        let summary = {
                            let st = Arc::clone(&st);
                            let worker = worker.clone();
                            let dir = dir.clone();
                            let cancel = cancel.clone();
                            tokio::task::spawn_blocking(move || {
                                commit::finish_task(&st, &worker, &dir, &before, &reply, &cancel)
                            })
                            .await
                            .context("提交任务改动任务异常退出")??
                        };
                        let sha =
                            project::git_cancellable_async(&dir, &["rev-parse", "HEAD"], &cancel)
                                .await?;
                        {
                            let dir = dir.clone();
                            let base = base.clone();
                            let start_head = start_head.clone();
                            let sha = sha.clone();
                            let cancel = cancel.clone();
                            tokio::task::spawn_blocking(move || {
                                merge::check_history(
                                    &dir,
                                    &base,
                                    std::slice::from_ref(&start_head),
                                    &sha,
                                    &cancel,
                                )
                                .context("任务提交未包含派工基线或工作区集成结果")
                            })
                            .await
                            .context("校验任务提交历史任务异常退出")??;
                        }
                        let changed_files = if task_base_head == sha {
                            Vec::new()
                        } else {
                            parse_name_status(
                                &project::git_cancellable_async(
                                    &dir,
                                    &[
                                        "diff",
                                        "--name-status",
                                        "-z",
                                        "--no-renames",
                                        &task_base_head,
                                        &sha,
                                        "--",
                                    ],
                                    &cancel,
                                )
                                .await?,
                            )
                        };
                        let check_files = if check_base == &task_base_head {
                            None
                        } else if check_base == &sha {
                            Some(Vec::new())
                        } else {
                            Some(parse_name_status(
                                &project::git_cancellable_async(
                                    &dir,
                                    &[
                                        "diff",
                                        "--name-status",
                                        "-z",
                                        "--no-renames",
                                        check_base,
                                        &sha,
                                        "--",
                                    ],
                                    &cancel,
                                )
                                .await?,
                            ))
                        };
                        {
                            let st = Arc::clone(&st);
                            let root = root.clone();
                            let s = s.clone();
                            let tid = tid.clone();
                            let attempt = attempt.clone();
                            let dir = dir.clone();
                            let sha = sha.clone();
                            let cancel = cancel.clone();
                            tokio::task::spawn_blocking(move || -> Result<()> {
                                let check_slice =
                                    check_files.as_deref().unwrap_or(&changed_files);
                                let mut cache = typecheck::DeclarationCache::new(&dir, &cancel);
                                for app in typecheck::projects(&dir, check_slice)? {
                                    let passed = cache.check(&app)?;
                                    let text = if passed {
                                        "tsc 类型检查通过"
                                    } else {
                                        "类型检查待候选验证"
                                    };
                                    st.write(&root, |db| {
                                        log(
                                            db,
                                            &s,
                                            Some(&tid),
                                            Some(&attempt),
                                            &json!({"kind":"stage","text":text,"typecheck":if passed {"passed"} else {"deferred"},"app":app,"artifact":sha}),
                                        )
                                    })?;
                                }
                                st.write(&root, |db| {
                                    if !changed_files.is_empty()
                                        || has_attempt_files_event(db, &s, &tid, &attempt)?
                                    {
                                        log(
                                            db,
                                            &s,
                                            Some(&tid),
                                            Some(&attempt),
                                            &json!({"kind":"files","files":changed_files,"replace":true}),
                                        )?;
                                    }
                                    log(
                                        db,
                                        &s,
                                        Some(&tid),
                                        Some(&attempt),
                                        &json!({"kind":"summary","text":summary}),
                                    )?;
                                    Ok(())
                                })
                            })
                            .await
                            .context("记录任务交付结果任务异常退出")??;
                        }
                        Ok(AttemptEnd::Completed(Some(sha)))
                    }
                }
            }
            .await;
            drop(tree_guard);
            let _ = tokio::task::spawn_blocking(move || {
                drop(image_dir);
                let finish_outcome = st.write(&root, |db| {
                    finish_task_attempt_detailed(db, &s, &tid, &attempt, resuming, result)
                });
                let _ = active_slot.release_quietly();
                if let Ok(outcome) = finish_outcome {
                    if let Some(reason) = outcome.pause_notice {
                        st.notify("attention");
                        crate::gateway::repo_notice(&root, &s, "仓库任务修正已暂停", Some(reason));
                    }
                    if let Some(post) = outcome.auto_handoff {
                        st.emit_board_event(board::BoardEvent::PostCreated {
                            root: root.clone(),
                            post,
                        });
                    }
                }
                let _ = schedule(&st, &root, &s);
                if spec.workspace == TaskWorkspace::Direct {
                    wake_repo_direct_waiters(&st, &root, Some(&s));
                }
                wake_waiting_sessions(&st);
            })
            .await;
        });
    }
    if build {
        candidate(st, root, s, CandidateAction::Merge)?;
    }
    drop(_guard);
    for event in board_events {
        st.emit_board_event(event);
    }
    if check_watchdog {
        watchdog::on_transition(st, root, s);
    }
    if wake_others {
        wake_waiting_sessions(st);
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod memory_tests {
    use super::*;

    #[test]
    fn worker_injects_only_pinned_active_repo_memories_and_preserves_guidance_and_tail_lines()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        git(
            &repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
        let mut st = State::open(&tmp.path().join("db"))?;
        let seen = Arc::new(std::sync::Mutex::new(None::<(Option<String>, String)>));
        {
            let seen = Arc::clone(&seen);
            Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
                *seen.lock().unwrap() = Some((
                    invocation.system_prompt.map(str::to_owned),
                    invocation.prompt.to_owned(),
                ));
                Ok("只读排查完成".into())
            }));
        }
        refresh_meta(&st, &root)?;
        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute("INSERT INTO projects VALUES('/other-repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
                 VALUES('s_mem',?,'验证记忆注入','main',?,'running',1,1)",
                params![root, base],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s_mem','user','检查记忆')",
                [],
            )?;
            let src = db.last_insert_rowid();
            let spec = json!({
                "key": "audit",
                "title": "调研",
                "delivery": "只读排查",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES('t_audit','s_mem',?1,'audit',?2,0,'waiting')",
                params![src, spec.to_string()],
            )?;
            memory::create(
                db,
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Architecture,
                    title: "核心置顶记忆".into(),
                    body: "PINNED_CORE_INVARIANT".into(),
                    tags: vec!["core".into()],
                    pinned: true,
                    status: Some(memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            memory::create(
                db,
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Convention,
                    title: "普通生效记忆".into(),
                    body: "UNPINNED_ACTIVE_MUST_NOT_BE_INJECTED".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            memory::create(
                db,
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Pitfall,
                    title: "待审提议".into(),
                    body: "PROPOSED_MUST_NOT_BE_INJECTED".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(memory::RepoMemoryStatus::Proposed),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            memory::create(
                db,
                "/other-repo",
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Contract,
                    title: "其他仓库置顶".into(),
                    body: "OTHER_REPO_MUST_NOT_BE_INJECTED".into(),
                    tags: vec![],
                    pinned: true,
                    status: Some(memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            Ok(())
        })?;

        schedule(&st, &root, "s_mem")?;
        st.drain("s_mem");

        let (system_prompt, prompt) = seen
            .lock()
            .unwrap()
            .clone()
            .context("worker was not invoked")?;
        let full = match system_prompt {
            Some(sys) => format!("{sys}\n{prompt}"),
            None => prompt.clone(),
        };
        assert!(prompt.contains("仓库核心记忆"));
        assert!(prompt.contains("核心置顶记忆"));
        assert!(prompt.contains("PINNED_CORE_INVARIANT"));
        assert!(!full.contains("UNPINNED_ACTIVE_MUST_NOT_BE_INJECTED"));
        assert!(!full.contains("PROPOSED_MUST_NOT_BE_INJECTED"));
        assert!(!full.contains("OTHER_REPO_MUST_NOT_BE_INJECTED"));
        assert!(full.contains("memory_read"));
        assert!(full.contains("memory_propose"));
        assert!(full.contains("attachments"));
        assert!(full.contains("截图"));
        let tail: Value = serde_json::from_str(prompt.lines().last().context("tail spec")?)?;
        assert_eq!(tail["key"], "audit");
        Ok(())
    }
}

#[cfg(test)]
mod session_purpose_tests {
    use super::*;

    #[test]
    fn worker_session_purpose_maps_workspace_and_simplify_skill() {
        let simplify = vec!["simplify".to_owned()];
        let other = vec!["review".to_owned()];

        assert_eq!(
            worker_session_purpose(TaskWorkspace::Worktree, &simplify),
            process::SessionPurpose::Simplify
        );
        assert_eq!(
            worker_session_purpose(TaskWorkspace::Direct, &simplify),
            process::SessionPurpose::Simplify
        );
        for workspace in [TaskWorkspace::Worktree, TaskWorkspace::Direct] {
            for skills in [&[][..], &other[..]] {
                assert_eq!(
                    worker_session_purpose(workspace, skills),
                    process::SessionPurpose::Standard(process::CodexPolicy::Worker(
                        process::Subagents::Disabled
                    ))
                );
            }
        }
        for skills in [&[][..], &simplify[..]] {
            assert_eq!(
                worker_session_purpose(TaskWorkspace::Readonly, skills),
                process::SessionPurpose::Standard(process::CodexPolicy::ReadOnly)
            );
        }
    }
}

#[cfg(test)]
mod observation_tests {
    use super::*;

    fn setup_db() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../schema.sql"))?;
        db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s1', '/repo', 'Worker 观察钩子测试', 'running', 1, 'main', 'base1')",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, current_attempt)
             VALUES('t-api', 's1', 'api', '{\"title\":\"后端接口\"}', 0, 'running', 'att-1')",
            [],
        )?;
        Ok(db)
    }

    #[test]
    fn worker_summary_and_error_hooks_record_dedup_and_never_block() -> Result<()> {
        let db = setup_db()?;

        // Summary hook records Progress observation and deduplicates on (task, attempt, summary).
        record_worker_summary_observation(&db, "s1", "t-api", "att-1", "   ");
        assert!(capsule::load_active_observations(&db, "s1")?.is_empty());

        record_worker_summary_observation(&db, "s1", "t-api", "att-1", "已完成 REST 接口实现");
        record_worker_summary_observation(&db, "s1", "t-api", "att-1", "已完成 REST 接口实现");
        let obs = capsule::load_active_observations(&db, "s1")?;
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].kind, capsule::ObservationKind::Progress);
        assert_eq!(obs[0].priority, capsule::ObservationPriority::Normal);
        assert_eq!(obs[0].source_type, capsule::ObservationSourceType::Task);
        assert_eq!(obs[0].source_ref.as_deref(), Some("task:t-api:att-1:summary"));
        assert!(obs[0].content.contains("api(后端接口)"));
        assert!(obs[0].content.contains("已完成 REST 接口实现"));

        // Failing attempt records High Pitfall observation without overwriting summary.
        finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-1",
            false,
            Err(anyhow::anyhow!("类型校验失败：缺少导出字段")),
        )?;
        let obs = capsule::load_active_observations(&db, "s1")?;
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[1].kind, capsule::ObservationKind::Pitfall);
        assert_eq!(obs[1].priority, capsule::ObservationPriority::High);
        assert_eq!(obs[1].source_ref.as_deref(), Some("task:t-api:att-1:error"));
        assert!(obs[1].content.contains("类型校验失败：缺少导出字段"));

        // Resume failure via pause_resume also records Pitfall observation.
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='att-2', error=NULL WHERE id='t-api'",
            [],
        )?;
        finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-2",
            true,
            Err(anyhow::anyhow!("原工作区已清理")),
        )?;
        let obs = capsule::load_active_observations(&db, "s1")?;
        assert_eq!(obs.len(), 3);
        assert_eq!(obs[2].kind, capsule::ObservationKind::Pitfall);
        assert_eq!(obs[2].source_ref.as_deref(), Some("task:t-api:att-2:error"));
        assert!(obs[2].content.contains("恢复任务会话失败"));

        // Simulated DB error on session_observations must not block finish_task_attempt_detailed.
        db.execute_batch(
            "CREATE TRIGGER fail_worker_obs BEFORE INSERT ON session_observations
             BEGIN
                 SELECT RAISE(ABORT, 'simulated worker observation failure');
             END;",
        )?;
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='att-3', error=NULL WHERE id='t-api'",
            [],
        )?;
        finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-3",
            false,
            Err(anyhow::anyhow!("网络超时")),
        )?;
        let (state, err): (String, Option<String>) = db.query_row(
            "SELECT state, error FROM tasks WHERE id='t-api'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(state, "failed");
        assert_eq!(err.as_deref(), Some("网络超时"));
        Ok(())
    }

    #[test]
    fn auto_and_manual_handoff_completions_each_record_single_progress_observation() -> Result<()> {
        let db = setup_db()?;

        // 1. Auto-handoff completion: even if a summary timeline event (or stale summary obs) exists,
        // finishing into artifact_ready leaves exactly 1 active Progress observation (the board_post handoff).
        log(
            &db,
            "s1",
            Some("t-api"),
            Some("att-1"),
            &json!({"kind": "summary", "text": "自动交接摘要：已完成 API 实现"}),
        )?;
        record_worker_summary_observation(&db, "s1", "t-api", "att-1", "待去重的旧摘要观察");
        let auto_outcome = finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-1",
            false,
            Ok(AttemptEnd::Completed(Some("abc12345".into()))),
        )?;
        let auto_post = auto_outcome
            .auto_handoff
            .context("expected auto handoff post")?;
        let active = capsule::load_active_observations(&db, "s1")?;
        let progress_obs: Vec<_> = active
            .iter()
            .filter(|o| o.kind == capsule::ObservationKind::Progress)
            .collect();
        assert_eq!(progress_obs.len(), 1);
        assert_eq!(progress_obs[0].source_type, capsule::ObservationSourceType::BoardPost);
        assert_eq!(
            progress_obs[0].source_ref.as_deref(),
            Some(format!("post:{}", auto_post.id).as_str())
        );
        assert!(progress_obs[0].content.contains("自动交接摘要：已完成 API 实现"));
        assert!(
            active
                .iter()
                .all(|o| o.source_ref.as_deref() != Some("task:t-api:att-1:summary"))
        );

        // 2. Manual handoff completion: worker posts handoff manually, then finishes into artifact_ready.
        // Only the manual board_post handoff Progress observation exists (no task summary duplicate).
        db.execute(
            "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, current_attempt)
             VALUES('t-ui', 's1', 'ui', '{\"title\":\"前端组件\"}', 1, 'running', 'att-ui-1')",
            [],
        )?;
        let manual_post = board::create_post(
            &db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t-ui".into()),
                author_key: "ui".into(),
                author_attempt: Some("att-ui-1".into()),
                kind: board::BoardPostKind::Handoff,
                body: "手动交接：前端组件联调完成".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &board::BoardCircuitLimits::default(),
        )?;
        log(
            &db,
            "s1",
            Some("t-ui"),
            Some("att-ui-1"),
            &json!({"kind": "summary", "text": "前端执行摘要"}),
        )?;
        let manual_outcome = finish_task_attempt_detailed(
            &db,
            "s1",
            "t-ui",
            "att-ui-1",
            false,
            Ok(AttemptEnd::Completed(Some("def67890".into()))),
        )?;
        assert!(manual_outcome.auto_handoff.is_none());

        let active = capsule::load_active_observations(&db, "s1")?;
        let ui_progress: Vec<_> = active
            .iter()
            .filter(|o| {
                o.kind == capsule::ObservationKind::Progress
                    && (o.source_ref.as_deref() == Some(format!("post:{}", manual_post.id).as_str())
                        || o.source_ref.as_deref() == Some("task:t-ui:att-ui-1:summary"))
            })
            .collect();
        assert_eq!(ui_progress.len(), 1);
        assert_eq!(ui_progress[0].source_type, capsule::ObservationSourceType::BoardPost);
        assert_eq!(
            ui_progress[0].source_ref.as_deref(),
            Some(format!("post:{}", manual_post.id).as_str())
        );
        Ok(())
    }

    #[test]
    fn pause_and_intermediate_waiting_without_handoff_preserve_task_summary_observation()
    -> Result<()> {
        let db = setup_db()?;

        // 1. commit::Pause without a handoff post preserves task summary Progress + Pitfall error observations.
        let pause_err: anyhow::Error = commit::Pause {
            summary: "已完成核心代码修改但提交说明格式待补齐".into(),
            reason: "缺少提交分隔符".into(),
        }
        .into();
        let outcome = finish_task_attempt_detailed(&db, "s1", "t-api", "att-1", false, Err(pause_err))?;
        assert!(outcome.auto_handoff.is_none());
        let active = capsule::load_active_observations(&db, "s1")?;
        assert!(active.iter().any(|o| {
            o.kind == capsule::ObservationKind::Progress
                && o.source_type == capsule::ObservationSourceType::Task
                && o.source_ref.as_deref() == Some("task:t-api:att-1:summary")
                && o.content.contains("已完成核心代码修改但提交说明格式待补齐")
        }));
        assert!(active.iter().any(|o| {
            o.kind == capsule::ObservationKind::Pitfall
                && o.source_ref.as_deref() == Some("task:t-api:att-1:error")
        }));

        // 2. Intermediate Completed -> waiting (queued task message, no handoff post) preserves task summary observation.
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='att-2', error=NULL WHERE id='t-api'",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement, role, content, target_task_id, delivery_status)
             VALUES('s1', 'user', '补充检查边界条件', 't-api', 'queuedForNextRun')",
            [],
        )?;
        log(
            &db,
            "s1",
            Some("t-api"),
            Some("att-2"),
            &json!({"kind": "summary", "text": "初版实现完成，等待补充要求"}),
        )?;
        let waiting_outcome = finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-2",
            false,
            Ok(AttemptEnd::Completed(Some("sha-wait".into()))),
        )?;
        assert!(waiting_outcome.auto_handoff.is_none());
        let state: String =
            db.query_row("SELECT state FROM tasks WHERE id='t-api'", [], |r| r.get(0))?;
        assert_eq!(state, "waiting");
        assert!(
            capsule::load_active_observations(&db, "s1")?.iter().any(|o| {
                o.kind == capsule::ObservationKind::Progress
                    && o.source_type == capsule::ObservationSourceType::Task
                    && o.source_ref.as_deref() == Some("task:t-api:att-2:summary")
                    && o.content.contains("初版实现完成，等待补充要求")
            })
        );

        // 3. commit::Pause AFTER worker already posted a manual handoff post does NOT write a duplicate summary obs.
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='att-3', error=NULL WHERE id='t-api'",
            [],
        )?;
        let manual = board::create_post(
            &db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t-api".into()),
                author_key: "api".into(),
                author_attempt: Some("att-3".into()),
                kind: board::BoardPostKind::Handoff,
                body: "已在暂停前手动交接".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &board::BoardCircuitLimits::default(),
        )?;
        let pause_after_handoff: anyhow::Error = commit::Pause {
            summary: "暂停摘要不应重复写入".into(),
            reason: "提交说明待修正".into(),
        }
        .into();
        finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-3",
            false,
            Err(pause_after_handoff),
        )?;
        let active = capsule::load_active_observations(&db, "s1")?;
        assert!(
            active
                .iter()
                .all(|o| o.source_ref.as_deref() != Some("task:t-api:att-3:summary"))
        );
        assert!(
            active
                .iter()
                .any(|o| o.source_ref.as_deref() == Some(format!("post:{}", manual.id).as_str()))
        );
        Ok(())
    }

    #[test]
    fn scheduled_readonly_worker_completion_writes_single_progress_observation_for_auto_and_manual_handoff()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        git(
            &repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
        let mut st = State::open(&tmp.path().join("db"))?;
        let state_slot: Arc<std::sync::OnceLock<std::sync::Weak<State>>> =
            Arc::new(std::sync::OnceLock::new());
        {
            let state_slot = Arc::clone(&state_slot);
            Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
                let tail: Value = serde_json::from_str(
                    invocation.prompt.lines().last().context("tail spec")?,
                )?;
                let key = tail["key"].as_str().context("missing task key")?;
                if key == "manual_ro" {
                    let st_ref = state_slot
                        .get()
                        .and_then(std::sync::Weak::upgrade)
                        .context("missing test state")?;
                    st_ref.write_silent(|db| {
                        board::create_post(
                            db,
                            &board::BoardPostInput {
                                requirement: "s_obs_dedup".into(),
                                rev: Some(1),
                                author_kind: board::BoardAuthorKind::Worker,
                                author_task_id: Some("t_manual".into()),
                                author_key: "manual_ro".into(),
                                author_attempt: None,
                                kind: board::BoardPostKind::Handoff,
                                body: "手动交接：调研结论已整理".into(),
                                mentions: vec![],
                                reply_to: None,
                                supersedes: None,
                                pinned: false,
                            },
                            &board::BoardCircuitLimits::default(),
                        )?;
                        Ok(())
                    })?;
                    return Ok("手动交接任务执行摘要".into());
                }
                Ok("自动交接任务执行摘要".into())
            }));
        }
        let _ = state_slot.set(Arc::downgrade(&st));
        refresh_meta(&st, &root)?;
        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
                 VALUES('s_obs_dedup',?,'验证子任务完成观察去重','main',?,'running',1,1)",
                params![root, base],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s_obs_dedup','user','执行只读任务')",
                [],
            )?;
            let src = db.last_insert_rowid();
            let auto_spec = json!({
                "key": "auto_ro",
                "title": "自动交接调研",
                "delivery": "输出只读摘要",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            let manual_spec = json!({
                "key": "manual_ro",
                "title": "手动交接调研",
                "delivery": "发 handoff 帖并输出摘要",
                "dependsOn": ["auto_ro"],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES('t_auto','s_obs_dedup',?1,'auto_ro',?2,0,'waiting'),
                       ('t_manual','s_obs_dedup',?1,'manual_ro',?3,1,'waiting')",
                params![src, auto_spec.to_string(), manual_spec.to_string()],
            )?;
            Ok(())
        })?;

        schedule(&st, &root, "s_obs_dedup")?;
        st.drain("s_obs_dedup");

        st.read(|db| {
            let active = capsule::load_active_observations(db, "s_obs_dedup")?;
            let progress: Vec<_> = active
                .iter()
                .filter(|o| o.kind == capsule::ObservationKind::Progress)
                .collect();
            // Exactly 2 Progress observations total: 1 auto handoff (t_auto) + 1 manual handoff (t_manual).
            assert_eq!(
                progress.len(),
                2,
                "expected 1 Progress observation per completed task, got {progress:?}"
            );
            assert!(
                progress
                    .iter()
                    .all(|o| o.source_type == capsule::ObservationSourceType::BoardPost),
                "completed tasks with handoff posts must not keep duplicate task summary observations"
            );
            assert!(progress.iter().any(|o| o.content.contains("自动交接任务执行摘要")));
            assert!(progress.iter().any(|o| o.content.contains("手动交接：调研结论已整理")));
            Ok(())
        })
    }
}
