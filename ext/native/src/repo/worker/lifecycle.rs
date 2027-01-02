//! Worker task attempt lifecycle: signal watching, stop recheck, inputs, observations, and completion.

use super::super::*;
use super::{direct, schedule};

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

pub(super) fn record_worker_summary_observation(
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

pub(super) fn record_worker_error_observation(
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

pub(super) fn pause_resume(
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

pub(super) fn check_resume_dir(
    st: &State,
    root: &Path,
    dir: &Path,
    artifact: Option<&str>,
) -> Result<()> {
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

pub(super) fn check_codex_worktree(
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

pub(super) fn collect_codex_baseline_rows(
    rows: &mut rusqlite::Rows<'_>,
) -> Result<Option<process::CodexUsageCounters>> {
    let mut merged = process::CodexUsageCounters::default();
    while let Some(row) = rows.next()? {
        let Some(raw) = row.get::<_, Option<String>>(0)? else {
            continue;
        };
        let Some(counters) = process::CodexUsageCounters::from_json_str(&raw) else {
            continue;
        };
        merged = merged.merge_older(counters);
        if merged.has_all() {
            break;
        }
    }
    Ok(merged.has_any().then_some(merged))
}

pub(super) fn load_codex_thread_baseline(
    db: &Connection,
    thread: &str,
    before_rowid: Option<i64>,
) -> Result<Option<process::CodexUsageCounters>> {
    if thread.trim().is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare_cached(
        "SELECT usage FROM task_runs
         WHERE provider='codex' AND thread=?1 AND usage IS NOT NULL
           AND (?2 IS NULL OR rowid < ?2)
         ORDER BY rowid DESC",
    )?;
    let mut rows = stmt.query(params![thread, before_rowid])?;
    collect_codex_baseline_rows(&mut rows)
}

pub(super) fn load_codex_attempt_baseline(
    db: &Connection,
    attempt: &str,
) -> Result<Option<process::CodexUsageCounters>> {
    let current: Option<(i64, String, Option<String>)> = db
        .prepare_cached(
            "SELECT rowid, thread, usage FROM task_runs WHERE attempt=?1 AND provider='codex'",
        )?
        .query_row([attempt], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((rowid, thread, usage)) = current else {
        return Ok(None);
    };
    let mut merged = usage
        .as_deref()
        .and_then(process::CodexUsageCounters::from_json_str)
        .unwrap_or_default();
    if !merged.has_all()
        && let Some(older) = load_codex_thread_baseline(db, &thread, Some(rowid))?
    {
        merged = merged.merge_older(older);
    }
    Ok(merged.has_any().then_some(merged))
}

pub(super) fn is_codex_usage_duplicate(
    db: &Connection,
    session: &str,
    event: &Value,
) -> Result<bool> {
    let Some(thread) = event["thread"].as_str().filter(|s| !s.trim().is_empty()) else {
        return Ok(false);
    };
    let Some(turn_id) = event["turnId"].as_str().filter(|s| !s.trim().is_empty()) else {
        return Ok(false);
    };
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(
                 SELECT 1 FROM timeline
                 WHERE requirement=?1
                   AND event->>'$.kind'='usage'
                   AND event->>'$.thread'=?2
                   AND event->>'$.turnId'=?3
             )",
        )?
        .query_row(params![session, thread, turn_id], |r| r.get(0))?)
}

pub(super) fn save_codex_usage(db: &Connection, attempt: &str, usage_json: &Value) -> Result<()> {
    db.prepare_cached("UPDATE task_runs SET usage=?1 WHERE attempt=?2 AND provider='codex'")?
        .execute(params![usage_json.to_string(), attempt])?;
    Ok(())
}

pub(super) fn task_usage(
    db: &Connection,
    attempt: &str,
    event: &mut Value,
    baseline: process::CodexBaseline,
    stored_usage: Option<process::CodexUsageCounters>,
) -> Result<()> {
    let outcome = process::apply_codex_usage_delta(event, baseline);
    let persisted = match stored_usage {
        Some(stored) => stored.merge_baseline(outcome.next_baseline),
        None => outcome.next_baseline,
    };
    if persisted.has_any() {
        let persisted_json = persisted.to_json();
        save_codex_usage(db, attempt, &persisted_json)?;
        event["threadTotal"] = persisted_json;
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

pub(super) fn file_changes<'a>(
    dir: &Path,
    base: &str,
    start: &str,
    end: &str,
    scope: Option<&[String]>,
    excluded: &str,
    paths: impl Iterator<Item = &'a str>,
) -> Option<Value> {
    let total: HashSet<_> = paths.collect();
    if start == base {
        return Some(json!({"current": total.len(), "inherited": 0}));
    }
    let changes = project::diff_trees_name_status(dir, start, end, scope)
        .inspect_err(|err| log::warn!("无法统计本轮改动: {err:#}"))
        .ok()?;
    let excluded: HashSet<_> = excluded.split_terminator('\0').collect();
    let current: HashSet<_> = changes
        .iter()
        .map(|file| file.path.as_str())
        .filter(|path| !excluded.contains(path) || total.contains(path))
        .collect();
    // A path restored to the task base changed this turn but has no cumulative diff.
    Some(json!({"current": current.len(), "inherited": total.difference(&current).count()}))
}

pub(super) fn has_attempt_files_event(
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

pub(super) fn has_attempt_direct_snapshot(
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

pub(super) fn latest_other_direct_snapshot_attempt(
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

pub(super) fn collect_attempt_changed_files(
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

pub(super) fn carry_forward_changed_files(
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

pub(super) fn claim_task_inputs(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<Vec<Value>> {
    ensure!(
        db.prepare("SELECT 1 FROM tasks WHERE requirement=? AND id=? AND current_attempt=? AND enabled=1 AND state='running'")?
            .exists(params![s, task, attempt])?,
        "任务运行已更新"
    );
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
    db.execute(
        "UPDATE messages SET delivery_status='agentReceived',delivery_seq=(SELECT n+1 FROM sequence)
        WHERE requirement=?1 AND target_task_id=?2 AND delivery_attempt=?3 AND delivery_status='queuedForNextRun'
        AND EXISTS(SELECT 1 FROM tasks WHERE requirement=?1 AND id=?2 AND current_attempt=?3 AND enabled=1 AND state='running')",
        params![s, task, attempt],
    )?;
    Ok(())
}

pub(super) fn effective_task_skills(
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

pub(super) fn worker_session_purpose(
    workspace: TaskWorkspace,
    effective_skills: &[String],
) -> process::SessionPurpose {
    match workspace {
        TaskWorkspace::Readonly | TaskWorkspace::Canvas => {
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

pub(super) fn append_task_inputs(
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

pub(super) fn received_task_inputs(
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

pub(super) fn current_attempt_task_inputs(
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

pub(super) fn board_delivery_watermark(db: &Connection, s: &str, tid: &str) -> Result<i64> {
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

pub(super) enum AttemptEnd {
    Completed(Option<String>),
    Sleeping,
    Retry,
    RetryBoard(i64),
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

pub(super) fn latest_attempt_summary(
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

fn truncate_summary_preserving_distill(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let truncated = crate::prompts::truncate_head_tail_counted(text, max_chars).0;
    let Some(distill_section) = memory_auto::extract_distill_section(text) else {
        return truncated.into_owned();
    };
    if truncated.contains(distill_section.as_str()) {
        return truncated.into_owned();
    }
    let section_chars = distill_section.chars().count();
    if section_chars >= max_chars {
        return crate::prompts::truncate_chars_counted(&distill_section, max_chars)
            .0
            .into_owned();
    }
    let separator = "\n\n";
    let prefix_budget = max_chars.saturating_sub(section_chars + separator.len());
    if prefix_budget == 0 {
        return distill_section;
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let without_section = normalized.replacen(distill_section.as_str(), "", 1);
    let body_src = without_section.trim();
    if body_src.is_empty() {
        return distill_section;
    }
    let (prefix, _) = crate::prompts::truncate_head_tail_counted(body_src, prefix_budget);
    format!("{}{separator}{distill_section}", prefix.trim_end())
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
        return Ok(truncate_summary_preserving_distill(
            text,
            board::MAX_POST_BODY_CHARS,
        ));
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
        .map_or_else(|| plan_key.clone(), |t| format!("{t}（{plan_key}）"));
    Ok(match sha.filter(|v| !v.is_empty()) {
        Some(commit) => format!(
            "任务 {label} 已完成（提交 {}）。",
            &commit[..commit.len().min(8)]
        ),
        None => format!("任务 {label} 已完成。"),
    })
}

pub(super) struct FinishAttemptOutcome {
    pub(super) pause_notice: Option<String>,
    pub(super) auto_handoff: Option<board::BoardPost>,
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
        matches!(
            key.as_str(),
            "id" | "content" | "instruction" | "attachments"
        )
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
pub(super) async fn watch_task_signals(
    st: &Arc<State>,
    root: &str,
    s: &str,
    task: &str,
    task_key: &str,
    provider: &str,
    attempt: &str,
    dir: &Path,
    initial_board_post_id: i64,
    slot: &mut schedule::ActiveWorkerSlot,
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

pub(super) async fn await_stop_after_interrupt(
    mut receipt: process::TaskReceipt,
) -> Option<AttemptEnd> {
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
    slot: &mut schedule::ActiveWorkerSlot,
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
        schedule::wake_waiting_sessions(&st);
        if let Err(error) = schedule::schedule(&st, &root, &s) {
            log::error!("停止期间调度其他任务失败: {error:#}");
        }
        Ok(())
    })
    .await
    .context("更新任务等待停止阶段任务异常退出")?
}

pub(super) fn check_reports(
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

pub(super) fn finish_task_attempt_detailed(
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
    let mut board_resume = None;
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
        Ok(AttemptEnd::RetryBoard(post_id)) => {
            board::clear_sleep_state(db, s, task)?;
            clear_expected_head = true;
            if has_pending_messages()? {
                ("waiting", "等待依赖".to_owned(), None, None)
            } else {
                board_resume = Some(("pending_post", Some(post_id)));
                ("waiting", "等待公告板新帖续跑".to_owned(), None, None)
            }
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
            if has_pending_messages()? {
                board::clear_sleep_state(db, s, task)?;
                ("waiting", "等待依赖".to_owned(), None, None)
            } else {
                match board::verify_sleep_before_commit(db, s, task)? {
                    board::SleepCommitCheck::Confirmed(_)
                        if let Some(post_id) = board::pending_important(db, s, task)? =>
                    {
                        board::clear_sleep_state(db, s, task)?;
                        board_resume = Some(("pending_post", Some(post_id)));
                        ("waiting", "等待公告板新帖续跑".to_owned(), None, None)
                    }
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
                    board::SleepCommitCheck::Aborted(post_id) => {
                        board_resume = Some(("sleep_aborted", post_id));
                        ("waiting", "等待公告板新帖续跑".to_owned(), None, None)
                    }
                }
            }
        }
        Ok(AttemptEnd::Completed(sha)) => {
            board::clear_sleep_state(db, s, task)?;
            if has_pending_messages()? {
                record_attempt_summary_observation_if_no_handoff(db, s, task, attempt)?;
                ("waiting", "等待依赖".to_owned(), sha, None)
            } else if let Some(post_id) = board::pending_important(db, s, task)? {
                record_attempt_summary_observation_if_no_handoff(db, s, task, attempt)?;
                board_resume = Some(("pending_post", Some(post_id)));
                ("waiting", "等待公告板新帖续跑".to_owned(), sha, None)
            } else {
                if !board::has_attempt_handoff_post(db, s, task, attempt)? {
                    let body = auto_handoff_body(db, s, task, attempt, sha.as_deref())?;
                    auto_handoff =
                        Some(board::create_auto_handoff_post(db, s, task, attempt, body)?);
                }
                ("artifact_ready", "已完成".to_owned(), sha, None)
            }
        }
        Err(e) if resuming => {
            board::clear_sleep_state(db, s, task)?;
            pause_resume(
                db,
                s,
                task,
                Some(attempt),
                &format!("恢复任务会话失败: {e}"),
            )?;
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
    if let Some((reason, post_id)) = board_resume {
        log(
            db,
            s,
            Some(task),
            Some(attempt),
            &json!({"kind":"board_resume","reason":reason,"postId":post_id}),
        )?;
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
pub(super) fn finish_task_attempt(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    resuming: bool,
    result: Result<AttemptEnd>,
) -> Result<Option<String>> {
    Ok(finish_task_attempt_detailed(db, s, task, attempt, resuming, result)?.pause_notice)
}

pub(super) fn set_task_stage(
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

pub(super) async fn set_task_stage_async(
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

pub(super) fn attach_stop_recorder(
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

pub(super) fn record_stop_target(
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

pub(super) enum StopCheck {
    Confirmed,
    Missing,
    Pending(process::Cli, process::StopTarget),
}

pub(super) fn stop_check(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<Option<StopCheck>> {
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

pub(super) fn finish_stop_check(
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

pub(super) async fn recheck_stop(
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
                    || !st.write(&root, |db| {
                        finish_stop_check(db, &s, &task, &attempt, confirmed)
                    })?
                {
                    return Ok(());
                }
                drop(guard);
                if !confirmed {
                    st.notify("attention");
                }
                schedule::schedule(&st, &root, &s)?;
                direct::wake_repo_direct_waiters(&st, &root, Some(&s));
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
