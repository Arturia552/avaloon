//! Direct-workspace path scope conflict detection, snapshot refs, and baseline tracking.

use super::super::*;
use super::{fork, lifecycle, schedule};

pub(crate) const DIRECT_REF_PREFIX: &str = "refs/avaloon/direct/";

pub(crate) fn direct_snapshot_ref(attempt: &str, phase: &str) -> String {
    format!("{DIRECT_REF_PREFIX}{attempt}-{phase}")
}

fn path_prefix_overlaps(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn direct_paths_conflict(a: &[String], b: &[String]) -> bool {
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
pub(super) struct DirectScopeInput<'a> {
    pub(super) paths: &'a [String],
    pub(super) reuse_paths: &'a [String],
    pub(super) reuse_attempt: Option<&'a str>,
}

#[derive(Default)]
pub(super) struct DirectScopes {
    pub(super) running: Vec<Vec<String>>,
    pub(super) retrying: Vec<Vec<String>>,
    pub(super) paused_here: Vec<Vec<String>>,
}

pub(super) fn direct_scopes(db: &Connection, root: &str, session: &str) -> Result<DirectScopes> {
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
                    let current = task["current_attempt"].as_str().filter(|a| !a.is_empty());
                    let baseline = if let Some(prev_att) =
                        lifecycle::latest_other_direct_snapshot_attempt(
                            db, task_req, task_id, current,
                        )? {
                        load_direct_baseline_for_attempt(
                            db,
                            task_req,
                            task_id,
                            &prev_att,
                            &def.paths,
                            def.reuse_attempt.is_some(),
                        )?
                    } else if def.reuse_paths.is_empty()
                        && let Some(reuse) = def.reuse_attempt.as_deref().filter(|a| !a.is_empty())
                        && let Some(src_task) = fork::resolve_attempt_task(db, task_req, reuse)?
                    {
                        load_direct_baseline_for_attempt(
                            db, task_req, &src_task, reuse, &def.paths, true,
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

pub(crate) fn has_concurrent_direct_activity_in(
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

pub(super) fn has_concurrent_direct_activity(
    st: &State,
    root: &str,
    tid: &str,
    attempt: &str,
    start_snapshot_id: i64,
) -> Result<bool> {
    st.read(|db| has_concurrent_direct_activity_in(db, root, tid, attempt, start_snapshot_id))
}

pub(super) fn wake_repo_direct_waiters(st: &Arc<State>, root: &str, exclude_session: Option<&str>) {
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
        let _ = schedule::schedule(st, root, &sid);
    }
}

pub(super) struct DirectBaseline {
    pub(super) snapshot_id: i64,
    pub(super) before_tree: String,
    initial_tree: Option<String>,
    pub(super) paths: Option<Vec<String>>,
    pub(super) clip_paths: Option<Vec<String>>,
    pub(super) persist_clip_paths: bool,
    pub(super) src_after_tree: Option<String>,
    pub(super) turn_before_tree: Option<String>,
    pub(super) needs_turn_before_tree: bool,
}

pub(super) fn is_valid_git_tree(repo_root: &Path, tree: &str) -> bool {
    !tree.trim().is_empty()
        && !tree.starts_with('-')
        && project::git(repo_root, &["--no-replace-objects", "cat-file", "-t", tree])
            .is_ok_and(|kind| kind.trim() == "tree")
}

pub(super) fn merge_unique_paths(dst: &mut Vec<String>, extra: impl IntoIterator<Item = String>) {
    for path in extra {
        if !dst.contains(&path) {
            dst.push(path);
        }
    }
}

pub(super) fn append_tree_diff_paths(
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

pub(crate) fn expand_direct_turn_scope(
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

pub(super) fn load_direct_baseline_for_attempt(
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
                for file in lifecycle::collect_attempt_changed_files(db, s, src_task, src_attempt)?
                {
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
        initial_tree: None,
        paths,
        clip_paths,
        persist_clip_paths,
        src_after_tree,
        turn_before_tree,
        needs_turn_before_tree,
    }))
}

pub(super) fn merge_direct_scope(
    def_paths: &[String],
    baseline: Option<&DirectBaseline>,
) -> Vec<String> {
    if let Some(mut bounded) = project::normalize_scope_paths(def_paths) {
        if let Some(extra) = baseline.and_then(|b| b.paths.as_ref().or(b.clip_paths.as_ref())) {
            merge_unique_paths(&mut bounded, extra.iter().cloned());
        }
        bounded
    } else {
        def_paths.to_vec()
    }
}

pub(super) struct ResolvedDirectContext {
    pub(super) previous_run: Option<(String, Value)>,
    pub(super) baseline_source: Option<(String, String)>,
    pub(super) baseline: Option<DirectBaseline>,
    pub(super) scope: Vec<String>,
}

pub(super) fn resolve_direct_schedule_context(
    db: &Connection,
    s: &str,
    tid: &str,
    task: &Value,
    input: DirectScopeInput<'_>,
) -> Result<ResolvedDirectContext> {
    let previous_run =
        fork::resolve_previous_run(db, s, tid, task, input.reuse_paths, input.reuse_attempt)?;
    let prev_run_source = previous_run.as_ref().map(|(previous, run)| {
        let src_task = run["task"]
            .as_str()
            .filter(|t| !t.is_empty())
            .unwrap_or(tid);
        (src_task, previous.as_str())
    });
    let baseline_source = if task["fresh_session"] == 0 {
        let current = task["current_attempt"].as_str().filter(|a| !a.is_empty());
        if let Some(current) = current
            && lifecycle::has_attempt_direct_snapshot(db, s, tid, current)?
        {
            Some((tid.to_owned(), current.to_owned()))
        } else if let Some((src_task, previous)) = prev_run_source
            && lifecycle::has_attempt_direct_snapshot(db, s, src_task, previous)?
        {
            Some((src_task.to_owned(), previous.to_owned()))
        } else if let Some(prev_att) =
            lifecycle::latest_other_direct_snapshot_attempt(db, s, tid, current)?
        {
            Some((tid.to_owned(), prev_att))
        } else if input.reuse_paths.is_empty()
            && let Some(reuse) = input.reuse_attempt.filter(|a| !a.is_empty())
        {
            fork::resolve_attempt_task(db, s, reuse)?.map(|src_task| (src_task, reuse.to_owned()))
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

#[expect(
    clippy::too_many_arguments,
    reason = "direct baseline capture spans snapshot locking, inherited baseline validation, git refs, and initial diff sync"
)]
pub(super) async fn capture_direct_baseline(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    spec_paths: &[String],
    direct_baseline: Option<DirectBaseline>,
    stage_label: &'static str,
    cancel: &Cancellation,
) -> Result<DirectBaseline> {
    lifecycle::set_task_stage_async(st, root, s, tid, attempt, "捕获主工作区快照").await?;
    let st = Arc::clone(st);
    let root = root.to_owned();
    let s = s.to_owned();
    let tid = tid.to_owned();
    let attempt = attempt.to_owned();
    let spec_paths = spec_paths.to_vec();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> Result<DirectBaseline> {
        ensure!(!cancel.is_cancelled(), "任务已停止");
        let snapshot_gate = st.gate("direct-snapshot", &root);
        let _snapshot_guard = snapshot_gate
            .lock()
            .expect("direct snapshot lock poisoned");
        ensure!(!cancel.is_cancelled(), "任务已停止");
        let repo_root = Path::new(&root);
        let default_clip_paths = project::normalize_scope_paths(&spec_paths);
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
            Some(baseline) if is_valid_git_tree(repo_root, &baseline.before_tree) => {
                let current_tree = project::snapshot_working_tree(repo_root)?;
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
        if paths.is_some() && (needs_turn_before_tree || turn_before_tree.is_some()) {
            let valid_existing = turn_before_tree
                .as_deref()
                .is_some_and(|t| is_valid_git_tree(repo_root, t));
            if !valid_existing {
                turn_before_tree = current_tree.clone();
            }
            if let Some(ref turn_tree) = turn_before_tree {
                let turn_ref = direct_snapshot_ref(&attempt, "turn-before");
                project::git(repo_root, &["update-ref", &turn_ref, turn_tree])?;
            }
        }
        if paths.is_none()
            && persist_clip_paths
            && let Some(ref mut clip) = clip_paths
        {
            if let Some(ref after) = src_after_tree
                && is_valid_git_tree(repo_root, after)
            {
                append_tree_diff_paths(repo_root, &before_tree, after, clip)?;
            } else if let Some(ref cur) = current_tree
                && !st.read(|db| {
                    has_concurrent_direct_activity_in(db, &root, &tid, &attempt, prior_id)
                })?
            {
                append_tree_diff_paths(repo_root, &before_tree, cur, clip)?;
            }
        }
        let before_ref = direct_snapshot_ref(&attempt, "before");
        project::git(repo_root, &["update-ref", &before_ref, &before_tree])?;
        let snapshot_id = st.write(&root, |db| {
            ensure!(!cancel.is_cancelled(), "任务已停止");
            if paths.is_none()
                && has_concurrent_direct_activity_in(db, &root, &tid, &attempt, prior_id)?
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
            lifecycle::set_task_stage(db, &s, &tid, &attempt, stage_label)?;
            if current_tree.is_none()
                && lifecycle::has_attempt_files_event(db, &s, &tid, &attempt)?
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
        if let Some(ref current_tree) = current_tree {
            ensure!(!cancel.is_cancelled(), "任务已停止");
            let initial_scope = expand_direct_turn_scope(
                repo_root,
                paths.clone(),
                turn_before_tree.as_deref(),
                current_tree,
            )?;
            let initial_files = project::diff_trees_name_status(
                repo_root,
                &before_tree,
                current_tree,
                initial_scope.as_deref(),
            )?;
            if !initial_files.is_empty()
                || st.read(|db| lifecycle::has_attempt_files_event(db, &s, &tid, &attempt))?
            {
                st.write(&root, |db| {
                    ensure!(!cancel.is_cancelled(), "任务已停止");
                    if !initial_files.is_empty()
                        || lifecycle::has_attempt_files_event(db, &s, &tid, &attempt)?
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
                                "fileChanges": {"inherited": initial_files.len()},
                            }),
                        )?;
                    }
                    Ok(())
                })?;
            }
        }
        Ok(DirectBaseline {
            before_tree,
            initial_tree: current_tree,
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
    .context("捕获主工作区基线快照任务异常退出")?
}

#[expect(
    clippy::too_many_arguments,
    reason = "direct finalization captures post-turn git tree snapshot, computes scoped diff, and records timeline summary"
)]
pub(super) async fn finalize_direct_attempt(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    baseline: DirectBaseline,
    reply: String,
    cancel: &Cancellation,
) -> Result<()> {
    let DirectBaseline {
        before_tree,
        initial_tree,
        snapshot_id,
        paths,
        clip_paths,
        turn_before_tree,
        ..
    } = baseline;
    let st = Arc::clone(st);
    let root = root.to_owned();
    let s = s.to_owned();
    let tid = tid.to_owned();
    let attempt = attempt.to_owned();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        ensure!(!cancel.is_cancelled(), "任务已停止");
        let snapshot_gate = st.gate("direct-snapshot", &root);
        let _snapshot_guard = snapshot_gate.lock().expect("direct snapshot lock poisoned");
        ensure!(!cancel.is_cancelled(), "任务已停止");
        let repo_root = Path::new(&root);
        let after_tree = project::snapshot_working_tree(repo_root)?;
        let after_ref = direct_snapshot_ref(&attempt, "after");
        project::git(repo_root, &["update-ref", &after_ref, &after_tree])?;
        let base_scope = if paths.is_none()
            && has_concurrent_direct_activity(&st, &root, &tid, &attempt, snapshot_id)?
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
        let file_changes = lifecycle::file_changes(
            repo_root,
            &before_tree,
            initial_tree.as_deref().unwrap_or(&before_tree),
            &after_tree,
            scope_paths.as_deref(),
            "",
            changed_files.iter().map(|file| file.path.as_str()),
        );
        let (summary, draft) = commit::split_reply(&reply);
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
            if !changed_files.is_empty() && !draft.trim().is_empty() {
                event["commitDraft"] = json!(draft);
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
                || lifecycle::has_attempt_files_event(db, &s, &tid, &attempt)?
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
                &json!({"kind": "summary", "text": summary, "fileChanges": file_changes}),
            )?;
            Ok(())
        })?;
        let _ = refresh_meta(&st, &root);
        st.notify(&root);
        Ok(())
    })
    .await
    .context("记录直改任务快照任务异常退出")?
}
