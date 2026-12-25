use super::*;

/// Stable error code emitted when rolling back a direct task hits secondary user edits.
pub(crate) const DIRECT_ROLLBACK_CONFLICT_CODE: &str = "ERR_DIRECT_ROLLBACK_CONFLICT";
/// Single-line canonical marker carrying serialized [`DirectRollbackConflictError`] JSON.
pub(crate) const DIRECT_ROLLBACK_CONFLICT_MARKER: &str = "[ERR_DIRECT_ROLLBACK_CONFLICT] ";

/// Structured conflict error returned when files modified by a direct task were edited again after `afterTree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectRollbackConflictError {
    pub(crate) code: &'static str,
    pub(crate) conflicts: Vec<String>,
    pub(crate) detail: String,
}

impl DirectRollbackConflictError {
    pub(crate) fn new(conflicts: Vec<String>, detail: impl Into<String>) -> Self {
        let mut seen = HashSet::new();
        let mut deduped = Vec::new();
        for raw in conflicts {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                deduped.push(trimmed.to_owned());
            }
        }
        Self {
            code: DIRECT_ROLLBACK_CONFLICT_CODE,
            conflicts: deduped,
            detail: detail.into().trim().to_owned(),
        }
    }

    pub(crate) fn summary(&self) -> String {
        if self.conflicts.is_empty() {
            "无法回滚直改任务：目标文件在任务完成后被再次修改".to_owned()
        } else {
            format!(
                "无法回滚直改任务：{} 个文件在任务完成后被再次修改",
                self.conflicts.len()
            )
        }
    }
}

impl fmt::Display for DirectRollbackConflictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let summary = self.summary();
        match serde_json::to_string(self) {
            Ok(payload) => write!(f, "{summary}\n{DIRECT_ROLLBACK_CONFLICT_MARKER}{payload}"),
            Err(_) => f.write_str(&summary),
        }
    }
}

impl std::error::Error for DirectRollbackConflictError {}

pub(super) struct RollbackOutcome {
    pub(super) task_id: String,
    pub(super) paths: Vec<String>,
}

pub(super) struct PromoteOutcome {
    pub(super) candidate: String,
    pub(super) task_ids: Vec<String>,
}

struct DirectTaskRecord {
    id: String,
    plan_key: String,
    title: String,
    attempt: String,
    before_tree: String,
    after_tree: String,
    scope_paths: Option<Vec<String>>,
    rolled_back: bool,
    promoted: bool,
}

struct PreparedPromotion {
    record: DirectTaskRecord,
    patch: Vec<u8>,
    paths: Vec<String>,
}

struct WorktreeCleanupGuard<'a> {
    st: &'a State,
    root: &'a Path,
    dir: &'a Path,
    armed: bool,
}

impl Drop for WorktreeCleanupGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_worktree_dir(self.st, self.root, self.dir);
            let _ = git(self.root, &["worktree", "prune"]);
        }
    }
}

fn parse_scope_paths(value: Option<&Value>) -> Option<Vec<String>> {
    let raw: Vec<String> = value?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    project::normalize_scope_paths(&raw)
}

fn parse_expected_rev(b: &Value) -> Result<Option<i64>> {
    match b.get("expectedRev") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(v.as_i64().context("expectedRev 格式无效")?)),
    }
}

fn verify_tree_exists(repo_root: &Path, tree: &str, label: &str) -> Result<()> {
    ensure!(
        !tree.trim().is_empty() && !tree.starts_with('-'),
        "{label}快照标识无效"
    );
    let kind = git(repo_root, &["--no-replace-objects", "cat-file", "-t", tree])
        .with_context(|| format!("{label}对应的 Git 树对象已丢失"))?;
    ensure!(kind == "tree", "{label}不是有效的 Git 树对象");
    Ok(())
}

fn load_direct_task_record(db: &Connection, s: &str, row: &Value) -> Result<DirectTaskRecord> {
    let task_id = field(row, "id")?.to_owned();
    let plan_key = field(row, "plan_key")?.to_owned();
    let workspace = row["workspace"].as_str().unwrap_or("worktree");
    ensure!(workspace == "direct", "仅主工作区直改任务支持此操作");
    ensure!(row["state"] == "artifact_ready", "直改任务尚未完成，暂不可操作");
    let attempt = row["current_attempt"]
        .as_str()
        .filter(|a| !a.is_empty())
        .context("缺少直改任务运行标识")?
        .to_owned();
    let title = row["definition"]["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(&plan_key)
        .to_owned();

    let (snapshot_id, snap): (i64, Value) = db
        .query_row(
            "SELECT id, event FROM timeline
             WHERE requirement=?1 AND task=?2 AND attempt=?3
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            params![s, task_id, attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("缺少主工作区直改快照")?;

    let before_tree = snap["beforeTree"]
        .as_str()
        .filter(|v| !v.is_empty())
        .context("直改快照缺少 beforeTree")?
        .to_owned();
    let after_tree = snap["afterTree"]
        .as_str()
        .filter(|v| !v.is_empty())
        .context("直改快照尚未完成，缺少 afterTree")?
        .to_owned();
    let scope_paths = parse_scope_paths(snap.get("paths"));

    let rolled_back: bool = db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM timeline
             WHERE requirement=?1 AND task=?2 AND attempt=?3 AND id>?4
               AND json_extract(event,'$.kind')='direct_rollback'
         )",
        params![s, task_id, attempt, snapshot_id],
        |r| r.get(0),
    )?;
    let promoted: bool = db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM timeline
             WHERE requirement=?1 AND task=?2 AND attempt=?3 AND id>?4
               AND json_extract(event,'$.kind')='direct_promoted'
         )",
        params![s, task_id, attempt, snapshot_id],
        |r| r.get(0),
    )?;

    Ok(DirectTaskRecord {
        id: task_id,
        plan_key,
        title,
        attempt,
        before_tree,
        after_tree,
        scope_paths,
        rolled_back,
        promoted,
    })
}

fn find_enabled_task_by_ref(db: &Connection, s: &str, task_ref: &str) -> Result<Value> {
    let trimmed = task_ref.trim();
    ensure!(!trimmed.is_empty(), "缺少目标任务标识");
    let normalized = board::normalize_key(trimmed).ok().flatten();
    rows(
        db,
        "SELECT rowid AS row_order, id, plan_key, ordinal, state, current_attempt,
                definition AS 'definition:json',
                coalesce(json_extract(definition,'$.workspace'),'worktree') AS workspace
         FROM tasks
         WHERE requirement=?1 AND enabled=1 AND (id=?2 OR plan_key=?3)
         ORDER BY (id=?2) DESC, ordinal, rowid LIMIT 1",
        params![s, trimmed, normalized.as_deref().unwrap_or(trimmed)],
    )?
    .pop()
    .context("任务不存在或已停用")
}

fn ensure_no_conflicting_running_direct(
    db: &Connection,
    root: &str,
    target_paths: &[String],
) -> Result<()> {
    let active = rows(
        db,
        "SELECT t.definition
         FROM tasks t JOIN sessions s ON s.id=t.requirement
         WHERE s.root=?1 AND t.enabled=1
           AND (t.state='running' OR (t.state='resume_failed' AND t.stage='停止核验暂停'))
           AND coalesce(json_extract(t.definition,'$.workspace'),'worktree')='direct'",
        [root],
    )?;
    for row in active {
        let def: Value = serde_json::from_str(field(&row, "definition")?)?;
        let paths: Vec<String> = def["paths"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        ensure!(
            !worker::direct_paths_conflict(&paths, target_paths),
            "当前有运行中的直改任务占用相关文件，请等待其完成后再回滚"
        );
    }
    Ok(())
}

pub(super) fn rollback_direct_task(
    st: &State,
    root: &str,
    s: &str,
    b: &Value,
    request_id: &str,
) -> Result<RollbackOutcome> {
    let task_ref = field(b, "task")?.trim();
    ensure!(!task_ref.is_empty(), "缺少目标任务标识");
    let force = match b.get("force") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().context("字段 force 必须为布尔值")?,
    };
    let expected_rev = parse_expected_rev(b)?;

    let record = st.read(|db| -> Result<DirectTaskRecord> {
        let r = session(db, s)?;
        ensure!(!session_read_only(&r), "原生对话会话不支持操作 rollback-direct-task");
        ensure!(
            !matches!(
                r["state"].as_str(),
                Some(
                    "building"
                        | "delivering"
                        | "delivery_interrupted"
                        | "deleting"
                        | "handing_off"
                        | "handed_off"
                        | "merged"
                        | "applied"
                )
            ),
            "当前会话状态不允许回滚直改任务"
        );
        if let Some(expected) = expected_rev {
            ensure!(
                r["rev"].as_i64() == Some(expected),
                "会话状态已由其他设备更新，请刷新后重试"
            );
        }
        let row = find_enabled_task_by_ref(db, s, task_ref)?;
        let rec = load_direct_task_record(db, s, &row)?;
        ensure!(!rec.rolled_back, "该直改任务已回滚");
        Ok(rec)
    })?;

    let snapshot_gate = st.gate("direct-snapshot", root);
    let _snapshot_guard = snapshot_gate
        .lock()
        .expect("direct snapshot lock poisoned");

    let repo_root = Path::new(root);
    verify_tree_exists(repo_root, &record.before_tree, "直改前快照")?;
    verify_tree_exists(repo_root, &record.after_tree, "直改后快照")?;

    let task_changes = project::diff_trees_name_status(
        repo_root,
        &record.before_tree,
        &record.after_tree,
        record.scope_paths.as_deref(),
    )?;
    ensure!(!task_changes.is_empty(), "该直改任务没有可回滚的文件改动");

    let mut target_paths = Vec::with_capacity(task_changes.len());
    let mut restore_paths = Vec::new();
    let mut delete_paths = Vec::new();
    for change in task_changes {
        target_paths.push(change.path.clone());
        if change.kind == "add" {
            delete_paths.push(change.path);
        } else {
            restore_paths.push(change.path);
        }
    }

    st.read(|db| ensure_no_conflicting_running_direct(db, root, &target_paths))?;

    let current_tree = project::snapshot_working_tree(repo_root)?;
    let post_changes = project::diff_trees_name_status(
        repo_root,
        &record.after_tree,
        &current_tree,
        Some(&target_paths),
    )?;
    let conflicts: Vec<String> = post_changes.into_iter().map(|c| c.path).collect();
    if !conflicts.is_empty() && !force {
        let detail = format!("存在二次修改的文件：{}", conflicts.join(", "));
        return Err(DirectRollbackConflictError::new(conflicts, detail).into());
    }

    project::restore_paths_from_tree(
        repo_root,
        &record.before_tree,
        &restore_paths,
        &delete_paths,
    )?;

    st.write(root, |db| {
        let r = session(db, s)?;
        if let Some(expected) = expected_rev {
            ensure!(
                r["rev"].as_i64() == Some(expected),
                "会话状态已由其他设备更新，请刷新后重试"
            );
        }
        log(
            db,
            s,
            Some(&record.id),
            Some(&record.attempt),
            &json!({
                "kind": "direct_rollback",
                "beforeTree": record.before_tree,
                "afterTree": record.after_tree,
                "force": force,
                "paths": target_paths,
                "conflicts": conflicts,
            }),
        )?;
        db.execute(
            "UPDATE tasks SET stage='已回滚直改' WHERE id=? AND current_attempt=?",
            params![record.id, record.attempt],
        )?;
        if !request_id.is_empty() {
            db.execute(
                "INSERT INTO receipts VALUES(?,?,?)",
                params![request_id, b.to_string(), s],
            )?;
        }
        Ok(())
    })?;

    Ok(RollbackOutcome {
        task_id: record.id,
        paths: target_paths,
    })
}

fn sanitize_commit_fragment(raw: &str) -> String {
    let cleaned = raw
        .replace(commit::SEPARATOR, "")
        .replace("```", "")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['。', '.', '！', '!', '？', '?'])
        .trim()
        .to_owned()
}

fn build_promote_commit_message(items: &[PreparedPromotion]) -> Result<String> {
    let candidate = if items.len() == 1 {
        let prefix = "转正直改任务：";
        let fragment = sanitize_commit_fragment(&items[0].record.title);
        if fragment.is_empty() {
            "转正直改任务改动".to_owned()
        } else {
            let max_tail = commit::TITLE_LIMIT.saturating_sub(prefix.chars().count());
            let tail: String = fragment.chars().take(max_tail).collect();
            let tail = tail
                .trim_end_matches(['。', '.', '！', '!', '？', '?'])
                .trim_end();
            if tail.is_empty() {
                "转正直改任务改动".to_owned()
            } else {
                format!("{prefix}{tail}")
            }
        }
    } else {
        let title = format!("转正 {} 项直改任务改动", items.len());
        let mut body_lines = Vec::with_capacity(items.len());
        for item in items {
            let key = sanitize_commit_fragment(&item.record.plan_key);
            let name = sanitize_commit_fragment(&item.record.title);
            if !key.is_empty() && !name.is_empty() {
                body_lines.push(format!("- {key}: {name}"));
            } else if !name.is_empty() {
                body_lines.push(format!("- {name}"));
            }
        }
        if body_lines.is_empty() {
            title
        } else {
            format!("{title}\n\n{}", body_lines.join("\n"))
        }
    };
    commit::validate(&candidate)?;
    Ok(candidate)
}

fn parse_promote_task_refs(b: &Value) -> Result<Vec<String>> {
    let mut refs = Vec::new();
    if let Some(val) = b.get("task").filter(|v| !v.is_null()) {
        let s = val.as_str().context("字段 task 必须为字符串")?.trim();
        ensure!(!s.is_empty(), "字段 task 不能为空");
        refs.push(s.to_owned());
    }
    if let Some(val) = b.get("tasks").filter(|v| !v.is_null()) {
        let arr = val.as_array().context("字段 tasks 必须为数组")?;
        for item in arr {
            let s = item.as_str().context("字段 tasks 元素必须为字符串")?.trim();
            ensure!(!s.is_empty(), "字段 tasks 不能包含空任务标识");
            refs.push(s.to_owned());
        }
    }
    Ok(refs)
}

fn ensure_session_promotable(st: &State, db: &Connection, s: &str, r: &Value) -> Result<()> {
    ensure!(
        !session_read_only(r),
        "原生对话会话不支持操作 promote-direct"
    );
    ensure!(
        r["analyzing"] == 0 && r["plan"].is_null(),
        "当前有进行中的分析或待确认计划，请先处理后再转入候选"
    );
    ensure!(
        !st.is_busy(s, "candidate")
            && !matches!(
                r["state"].as_str(),
                Some(
                    "running"
                        | "building"
                        | "delivering"
                        | "delivery_interrupted"
                        | "deleting"
                        | "handing_off"
                        | "handed_off"
                        | "merged"
                        | "applied"
                )
            ),
        "当前会话状态不允许转入候选"
    );
    let has_active_tasks: bool = db
        .prepare(
            "SELECT 1 FROM tasks WHERE requirement=? AND enabled=1 AND state IN ('running','waiting','sleeping')",
        )?
        .exists([s])?;
    ensure!(
        !has_active_tasks,
        "仍有运行中、等待中或休眠中的任务，请等待结束或停止后再转入候选"
    );
    Ok(())
}

pub(super) fn promote_direct(
    st: &State,
    root: &str,
    s: &str,
    b: &Value,
    request_id: &str,
) -> Result<PromoteOutcome> {
    let requested_refs = parse_promote_task_refs(b)?;
    let explicit_selection = !requested_refs.is_empty();
    let expected_rev = parse_expected_rev(b)?;

    let (base, prev_candidate, records) = st.read(|db| -> Result<_> {
        let r = session(db, s)?;
        ensure_session_promotable(st, db, s, &r)?;
        if let Some(expected) = expected_rev {
            ensure!(
                r["rev"].as_i64() == Some(expected),
                "会话状态已由其他设备更新，请刷新后重试"
            );
        }
        let base = r["base"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .context("会话缺少基线提交，无法转入候选")?
            .to_owned();
        let prev_candidate = r["candidate"]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned);

        let records = if explicit_selection {
            let mut seen_ids = HashSet::new();
            let mut matched_rows: Vec<(i64, i64, Value)> = Vec::new();
            for task_ref in &requested_refs {
                let row = find_enabled_task_by_ref(db, s, task_ref)?;
                let tid = field(&row, "id")?.to_owned();
                if seen_ids.insert(tid) {
                    let ordinal = row["ordinal"].as_i64().unwrap_or(0);
                    let row_order = row["row_order"].as_i64().unwrap_or(0);
                    matched_rows.push((ordinal, row_order, row));
                }
            }
            matched_rows.sort_by_key(|(ordinal, row_order, _)| (*ordinal, *row_order));
            let mut out = Vec::with_capacity(matched_rows.len());
            for (_, _, row) in matched_rows {
                let rec = load_direct_task_record(db, s, &row)?;
                ensure!(!rec.rolled_back, "直改任务「{}」已回滚，无法转入候选", rec.title);
                ensure!(!rec.promoted, "直改任务「{}」已转入候选", rec.title);
                out.push(rec);
            }
            out
        } else {
            let all_direct = rows(
                db,
                "SELECT id, plan_key, ordinal, state, current_attempt,
                        definition AS 'definition:json',
                        coalesce(json_extract(definition,'$.workspace'),'worktree') AS workspace
                 FROM tasks
                 WHERE requirement=?1 AND enabled=1 AND state='artifact_ready'
                   AND coalesce(json_extract(definition,'$.workspace'),'worktree')='direct'
                 ORDER BY ordinal, rowid",
                [s],
            )?;
            let mut out = Vec::new();
            for row in all_direct {
                let Ok(rec) = load_direct_task_record(db, s, &row) else {
                    continue;
                };
                if !rec.rolled_back && !rec.promoted {
                    out.push(rec);
                }
            }
            ensure!(!out.is_empty(), "没有可转入候选的已完成直改任务");
            out
        };
        Ok((base, prev_candidate, records))
    })?;

    let repo_root = Path::new(root);
    ensure!(!base.starts_with('-'), "会话基线提交无效");
    git(
        repo_root,
        &[
            "--no-replace-objects",
            "cat-file",
            "-e",
            &format!("{base}^{{commit}}"),
        ],
    )
    .context("会话基线提交不存在，无法转入候选")?;

    let mut prepared = Vec::with_capacity(records.len());
    for rec in records {
        verify_tree_exists(repo_root, &rec.before_tree, "直改前快照")?;
        verify_tree_exists(repo_root, &rec.after_tree, "直改后快照")?;
        let (patch, paths) = project::export_binary_patch_scoped(
            repo_root,
            &rec.before_tree,
            &rec.after_tree,
            rec.scope_paths.as_deref(),
        )?;
        if patch.is_empty() || paths.is_empty() {
            ensure!(
                !explicit_selection,
                "直改任务「{}」没有可转入候选的文件改动",
                rec.title
            );
            continue;
        }
        prepared.push(PreparedPromotion {
            record: rec,
            patch,
            paths,
        });
    }
    ensure!(!prepared.is_empty(), "没有可转入候选的直改改动");

    let start_commit = match prev_candidate.as_deref() {
        Some(prev)
            if !prev.starts_with('-')
                && git(
                    repo_root,
                    &[
                        "--no-replace-objects",
                        "cat-file",
                        "-e",
                        &format!("{prev}^{{commit}}"),
                    ],
                )
                .is_ok()
                && git(
                    repo_root,
                    &["merge-base", "--is-ancestor", &base, prev],
                )
                .is_ok() =>
        {
            prev.to_owned()
        }
        _ => base.clone(),
    };

    let wid = id();
    let dir = worktree_dir(st, repo_root, "candidate", "candidate", &wid);
    let dir_str = dir.to_str().context("候选工作区路径无效")?.to_owned();
    fs::create_dir_all(dir.parent().context("缺少工作区父目录")?)?;
    git(
        repo_root,
        &["worktree", "add", "--detach", &dir_str, &start_commit],
    )?;
    let mut guard = WorktreeCleanupGuard {
        st,
        root: repo_root,
        dir: &dir,
        armed: true,
    };

    for item in &prepared {
        project::apply_patch_to_index(&dir, &item.patch)?;
    }
    let staged = git(&dir, &["diff", "--cached", "--name-only"])?;
    ensure!(
        !staged.trim().is_empty(),
        "所选直改任务相对基线没有可提交的净改动"
    );

    let commit_msg = build_promote_commit_message(&prepared)?;
    git(&dir, &["commit", "-m", &commit_msg])?;
    let sha = git(&dir, &["rev-parse", "HEAD"])?;

    st.cancel(s, Some("candidate-review"));

    let task_ids: Vec<String> = prepared.iter().map(|p| p.record.id.clone()).collect();
    st.write(root, |db| {
        let r = session(db, s)?;
        ensure_session_promotable(st, db, s, &r)?;
        if let Some(expected) = expected_rev {
            ensure!(
                r["rev"].as_i64() == Some(expected),
                "会话状态已由其他设备更新，请刷新后重试"
            );
        }
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES(?,?,?,?,?)",
            params![wid, s, dir_str, base, sha],
        )?;
        db.execute(
            "UPDATE sessions SET dir=?,candidate=?,error=NULL,question=NULL WHERE id=?",
            params![dir_str, sha, s],
        )?;
        for item in &prepared {
            log(
                db,
                s,
                Some(&item.record.id),
                Some(&item.record.attempt),
                &json!({
                    "kind": "direct_promoted",
                    "candidate": sha,
                    "base": base,
                    "beforeTree": item.record.before_tree,
                    "afterTree": item.record.after_tree,
                    "paths": item.paths,
                    "tasks": task_ids,
                }),
            )?;
        }
        if !request_id.is_empty() {
            db.execute(
                "INSERT INTO receipts VALUES(?,?,?)",
                params![request_id, b.to_string(), s],
            )?;
        }
        Ok(())
    })?;

    guard.armed = false;

    Ok(PromoteOutcome {
        candidate: sha,
        task_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_direct_repo() -> Result<(tempfile::TempDir, PathBuf, String, String, Arc<State>)> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        fs::write(repo.join("keep.txt"), "base-keep\n")?;
        fs::write(repo.join("a.txt"), "line1\nline2\nline3\n")?;
        fs::write(repo.join("b.txt"), "b-base\n")?;
        fs::write(repo.join("del.txt"), "delete-me\n")?;
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "-m", "seed"])?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
        let st = State::open(&tmp.path().join("db"))?;
        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            Ok(())
        })?;
        refresh_meta(&st, &root)?;
        Ok((tmp, repo, root, base, st))
    }

    fn seed_direct_task(
        st: &State,
        root: &str,
        session_id: &str,
        base: &str,
        task_id: &str,
        plan_key: &str,
        title: &str,
        ordinal: i64,
        attempt: &str,
        before_tree: &str,
        after_tree: &str,
        paths: Option<&[&str]>,
        changed_files: &[project::TreeFileChange],
    ) -> Result<()> {
        let spec = json!({
            "key": plan_key,
            "title": title,
            "delivery": "主工作区原地修改",
            "dependsOn": [],
            "paths": paths.unwrap_or(&[]),
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "direct"
        });
        st.write(root, |db| {
            db.execute(
                "INSERT OR IGNORE INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification,reviewer_enabled)
                 VALUES(?1,?2,'直改安全网测试','main',?3,'completed',1,1,0)",
                params![session_id, root, base],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,stage,current_attempt,dir)
                 VALUES(?1,?2,?3,?4,?5,'artifact_ready','已完成',?6,?7)",
                params![task_id, session_id, plan_key, spec.to_string(), ordinal, attempt, root],
            )?;
            let mut snap = json!({
                "kind": "direct_snapshot",
                "beforeTree": before_tree,
                "afterTree": after_tree,
            });
            if let Some(scope) = paths {
                snap["paths"] = json!(scope);
            }
            log(db, session_id, Some(task_id), Some(attempt), &snap)?;
            if !changed_files.is_empty() {
                log(
                    db,
                    session_id,
                    Some(task_id),
                    Some(attempt),
                    &json!({"kind": "files", "files": changed_files}),
                )?;
            }
            log(
                db,
                session_id,
                Some(task_id),
                Some(attempt),
                &json!({"kind": "summary", "text": "直改已完成"}),
            )?;
            Ok(())
        })
    }

    #[test]
    fn rollback_direct_task_restores_scoped_files_and_preserves_user_edits() -> Result<()> {
        let (_tmp, repo, root, base, st) = init_direct_repo()?;

        // User has pre-existing dirty/staged/untracked edits before task runs.
        fs::write(repo.join("keep.txt"), "user-staged\n")?;
        git(&repo, &["add", "keep.txt"])?;
        fs::write(repo.join("keep.txt"), "user-unstaged\n")?;
        fs::write(repo.join("a.txt"), "line1-user\nline2\nline3\n")?;
        fs::write(repo.join("user_untracked.txt"), "keep-untracked\n")?;
        let index_before = git(&repo, &["write-tree"])?;

        let before = project::snapshot_working_tree(&repo)?;
        // Task edits a.txt, deletes del.txt, adds new_dir/added.txt; also b.txt changed outside scope.
        fs::write(repo.join("a.txt"), "line1-user\nline2-task\nline3\n")?;
        fs::remove_file(repo.join("del.txt"))?;
        fs::create_dir_all(repo.join("new_dir"))?;
        fs::write(repo.join("new_dir/added.txt"), "from-task\n")?;
        fs::write(repo.join("b.txt"), "b-concurrent-other-task\n")?;
        let after = project::snapshot_working_tree(&repo)?;

        let scope = ["a.txt", "del.txt", "new_dir/added.txt"];
        let changed = project::diff_trees_name_status(
            &repo,
            &before,
            &after,
            Some(&scope.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()),
        )?;
        seed_direct_task(
            &st, &root, "s_rb", &base, "t_rb", "direct-a", "修改核心文件", 0, "att-1",
            &before, &after, Some(&scope), &changed,
        )?;

        // User edits an unrelated file after afterTree — must NOT trigger false conflict.
        fs::write(repo.join("later_unrelated.txt"), "later\n")?;

        let snap_before = snapshot(&st, &root)?;
        let task_before = snap_before["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "t_rb")
            .unwrap();
        assert_eq!(task_before["view"]["directSafety"]["canRollback"], json!(true));
        assert_eq!(task_before["view"]["directSafety"]["canPromote"], json!(true));
        assert_eq!(task_before["view"]["directSafety"]["rolledBack"], json!(false));
        assert_eq!(task_before["view"]["directSafety"]["changedCount"], json!(3));

        let resp = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_rb",
                "action": "rollback-direct-task",
                "task": "t_rb",
            }),
        )?;
        assert_eq!(resp["task"], json!("t_rb"));
        assert_eq!(
            fs::read_to_string(repo.join("a.txt"))?,
            "line1-user\nline2\nline3\n"
        );
        assert_eq!(fs::read_to_string(repo.join("del.txt"))?, "delete-me\n");
        assert!(!repo.join("new_dir/added.txt").exists());
        // Out-of-scope file, pre-existing edits, real index, and later unrelated file stay intact.
        assert_eq!(
            fs::read_to_string(repo.join("b.txt"))?,
            "b-concurrent-other-task\n"
        );
        assert_eq!(fs::read_to_string(repo.join("keep.txt"))?, "user-unstaged\n");
        assert_eq!(git(&repo, &["show", ":keep.txt"])?, "user-staged");
        assert_eq!(git(&repo, &["write-tree"])?, index_before);
        assert_eq!(
            fs::read_to_string(repo.join("user_untracked.txt"))?,
            "keep-untracked\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("later_unrelated.txt"))?,
            "later\n"
        );

        let task_after = resp["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "t_rb")
            .unwrap();
        assert_eq!(task_after["stage"], json!("已回滚直改"));
        assert_eq!(task_after["view"]["directSafety"]["rolledBack"], json!(true));
        assert_eq!(task_after["view"]["directSafety"]["canRollback"], json!(false));
        assert_eq!(task_after["view"]["directSafety"]["canPromote"], json!(false));

        // Timeline contains direct_rollback event.
        let rb_event: Value = st.read(|db| {
            Ok(db.query_row(
                "SELECT event FROM timeline WHERE requirement='s_rb' AND task='t_rb' AND json_extract(event,'$.kind')='direct_rollback'",
                [],
                |r| r.get(0),
            )?)
        })?;
        assert_eq!(rb_event["force"], json!(false));
        assert_eq!(rb_event["beforeTree"], json!(before));
        assert_eq!(rb_event["afterTree"], json!(after));

        // Promoting a rolled-back direct task is rejected.
        let promote_err = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_rb",
                "action": "promote-direct",
                "task": "t_rb",
            }),
        )
        .unwrap_err();
        assert!(promote_err.to_string().contains("已回滚"));
        Ok(())
    }

    #[test]
    fn rollback_direct_task_detects_secondary_edits_and_supports_force() -> Result<()> {
        let (_tmp, repo, root, base, st) = init_direct_repo()?;
        let before = project::snapshot_working_tree(&repo)?;
        fs::write(repo.join("a.txt"), "line1\nline2-direct\nline3\n")?;
        let after = project::snapshot_working_tree(&repo)?;
        let changed = project::diff_trees_name_status(&repo, &before, &after, None)?;
        seed_direct_task(
            &st, &root, "s_cf", &base, "t_cf", "direct-cf", "冲突回滚测试", 0, "att-cf",
            &before, &after, None, &changed,
        )?;

        // User makes a secondary edit after afterTree.
        fs::write(repo.join("a.txt"), "line1\nline2-user-again\nline3\n")?;

        let err = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_cf",
                "action": "rollback-direct-task",
                "task": "t_cf",
            }),
        )
        .unwrap_err();
        let conflict = err
            .downcast_ref::<DirectRollbackConflictError>()
            .expect("expected DirectRollbackConflictError");
        assert_eq!(conflict.code, DIRECT_ROLLBACK_CONFLICT_CODE);
        assert_eq!(conflict.conflicts, vec!["a.txt"]);
        assert!(err.to_string().contains(DIRECT_ROLLBACK_CONFLICT_MARKER));
        // Working tree remains untouched on rejection.
        assert_eq!(
            fs::read_to_string(repo.join("a.txt"))?,
            "line1\nline2-user-again\nline3\n"
        );

        // force=true overrides and restores beforeTree.
        let ok = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_cf",
                "action": "rollback-direct-task",
                "task": "t_cf",
                "force": true,
            }),
        )?;
        assert_eq!(ok["task"], json!("t_cf"));
        assert_eq!(
            fs::read_to_string(repo.join("a.txt"))?,
            "line1\nline2\nline3\n"
        );
        let rb_event: Value = st.read(|db| {
            Ok(db.query_row(
                "SELECT event FROM timeline WHERE requirement='s_cf' AND task='t_cf' AND json_extract(event,'$.kind')='direct_rollback'",
                [],
                |r| r.get(0),
            )?)
        })?;
        assert_eq!(rb_event["force"], json!(true));
        assert_eq!(rb_event["conflicts"], json!(["a.txt"]));
        Ok(())
    }

    #[test]
    fn promote_direct_creates_candidate_commit_runs_verification_and_reaches_artifact_ready()
    -> Result<()> {
        let (_tmp, repo, root, base, st) = init_direct_repo()?;

        // Pre-existing user uncommitted change on keep.txt must NOT leak into candidate commit.
        fs::write(repo.join("keep.txt"), "user-dirty-must-not-leak\n")?;

        let before1 = project::snapshot_working_tree(&repo)?;
        fs::write(repo.join("a.txt"), "line1\nline2-t1\nline3\n")?;
        let after1 = project::snapshot_working_tree(&repo)?;
        let changed1 = project::diff_trees_name_status(&repo, &before1, &after1, None)?;

        let before2 = project::snapshot_working_tree(&repo)?;
        fs::write(repo.join("b.txt"), "b-from-t2\n")?;
        let after2 = project::snapshot_working_tree(&repo)?;
        let changed2 = project::diff_trees_name_status(&repo, &before2, &after2, None)?;

        seed_direct_task(
            &st, &root, "s_prom", &base, "t_p1", "d1", "任务一", 0, "att-p1",
            &before1, &after1, None, &changed1,
        )?;
        seed_direct_task(
            &st, &root, "s_prom", &base, "t_p2", "d2", "任务二", 1, "att-p2",
            &before2, &after2, None, &changed2,
        )?;

        // Promote all eligible direct tasks in session.
        let resp = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_prom",
                "action": "promote-direct",
            }),
        )?;
        let candidate_sha = field(&resp, "candidate")?.to_owned();
        assert_eq!(resp["promotedTasks"], json!(["t_p1", "t_p2"]));
        assert_ne!(candidate_sha, base);

        st.drain("s_prom");

        let final_snap = snapshot(&st, &root)?;
        let req_row = final_snap["requirements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "s_prom")
            .unwrap();
        assert_eq!(req_row["state"], json!("artifact_ready"));
        assert_eq!(req_row["candidate"], json!(candidate_sha));

        // Verify candidate commit contains both direct tasks' changes and excludes keep.txt.
        let committed_files = git(
            &repo,
            &["diff", "--name-only", &base, &candidate_sha],
        )?;
        assert_eq!(committed_files.lines().collect::<Vec<_>>(), vec!["a.txt", "b.txt"]);
        assert_eq!(
            git(&repo, &["show", &format!("{candidate_sha}:keep.txt")])?,
            "base-keep"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{candidate_sha}:a.txt")])?,
            "line1\nline2-t1\nline3"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{candidate_sha}:b.txt")])?,
            "b-from-t2"
        );

        // Both tasks have promoted=true, canPromote=false, and canRollback=true (to clean main tree).
        for tid in ["t_p1", "t_p2"] {
            let task = final_snap["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == tid)
                .unwrap();
            assert_eq!(task["view"]["directSafety"]["promoted"], json!(true));
            assert_eq!(task["view"]["directSafety"]["canPromote"], json!(false));
            assert_eq!(task["view"]["directSafety"]["canRollback"], json!(true));
        }

        // direct_promoted events recorded for each task.
        let promoted_count: i64 = st.read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM timeline WHERE requirement='s_prom' AND json_extract(event,'$.kind')='direct_promoted'",
                [],
                |r| r.get(0),
            )?)
        })?;
        assert_eq!(promoted_count, 2);

        // Native read-only session rejects both actions.
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,read_only) VALUES('s_ro',?,'只读','main',?,'draft',1)",
                params![root, base],
            )?;
            Ok(())
        })?;
        for action in ["rollback-direct-task", "promote-direct"] {
            let err = request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": "s_ro", "action": action, "task": "t_p1"}),
            )
            .unwrap_err();
            assert!(err.to_string().contains("原生对话会话不支持操作"));
        }
        Ok(())
    }

    #[test]
    fn promote_direct_supports_sequential_single_task_and_cleans_up_on_conflict() -> Result<()> {
        let (_tmp, repo, root, base, mut st) = init_direct_repo()?;
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .review_mock = Some(Box::new(|_, _, _| {
            Ok(json!({
                "verdict": "correct",
                "justification": "转正候选审查通过",
                "findings": []
            })
            .to_string())
        }));

        let before1 = project::snapshot_working_tree(&repo)?;
        fs::write(repo.join("a.txt"), "line1\nline2-first\nline3\n")?;
        let after1 = project::snapshot_working_tree(&repo)?;
        let changed1 = project::diff_trees_name_status(&repo, &before1, &after1, None)?;

        let before2 = project::snapshot_working_tree(&repo)?;
        fs::write(repo.join("b.txt"), "b-second\n")?;
        let after2 = project::snapshot_working_tree(&repo)?;
        let changed2 = project::diff_trees_name_status(&repo, &before2, &after2, None)?;

        seed_direct_task(
            &st, &root, "s_seq", &base, "t_s1", "seq1", "顺序任务一", 0, "att-s1",
            &before1, &after1, None, &changed1,
        )?;
        seed_direct_task(
            &st, &root, "s_seq", &base, "t_s2", "seq2", "顺序任务二", 1, "att-s2",
            &before2, &after2, None, &changed2,
        )?;
        st.write(&root, |db| {
            db.execute("UPDATE sessions SET reviewer_enabled=1 WHERE id='s_seq'", [])?;
            Ok(())
        })?;

        // Promote first task alone -> reaches artifact_ready and runs AI review.
        let r1 = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_seq",
                "action": "promote-direct",
                "task": "t_s1",
            }),
        )?;
        let cand1 = field(&r1, "candidate")?.to_owned();
        assert_eq!(r1["promotedTasks"], json!(["t_s1"]));
        st.drain("s_seq");

        let snap1 = snapshot(&st, &root)?;
        let req1 = snap1["requirements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == "s_seq")
            .unwrap();
        assert_eq!(req1["state"], json!("artifact_ready"));
        assert_eq!(req1["candidate"], json!(cand1));
        assert_eq!(req1["candidateReview"]["status"], json!("succeeded"));

        // Promote second task -> stacks cleanly on cand1 so cand2 contains both t_s1 and t_s2.
        let r2 = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_seq",
                "action": "promote-direct",
                "task": "t_s2",
            }),
        )?;
        let cand2 = field(&r2, "candidate")?.to_owned();
        assert_ne!(cand2, cand1);
        st.drain("s_seq");

        let files2 = git(&repo, &["diff", "--name-only", &base, &cand2])?;
        assert_eq!(files2.lines().collect::<Vec<_>>(), vec!["a.txt", "b.txt"]);

        // Conflicting direct patch against base fails cleanly without mutating session or leaking worktrees.
        fs::write(repo.join("a.txt"), "conflict-pre-1\nconflict-pre-2\nconflict-pre-3\n")?;
        let before_cf = project::snapshot_working_tree(&repo)?;
        fs::write(repo.join("a.txt"), "conflict-after-1\nconflict-pre-2\nconflict-pre-3\n")?;
        let after_cf = project::snapshot_working_tree(&repo)?;
        let changed_cf = project::diff_trees_name_status(&repo, &before_cf, &after_cf, None)?;
        seed_direct_task(
            &st, &root, "s_pcf", &base, "t_pcf", "pcf", "冲突转正", 0, "att-pcf",
            &before_cf, &after_cf, None, &changed_cf,
        )?;
        let wt_before = git(&repo, &["worktree", "list", "--porcelain"])?;
        let err = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_pcf",
                "action": "promote-direct",
                "task": "t_pcf",
            }),
        )
        .unwrap_err();
        let conflict = err
            .downcast_ref::<project::DeliveryConflictError>()
            .expect("expected DeliveryConflictError");
        assert_eq!(conflict.conflicts, vec!["a.txt"]);
        assert_eq!(git(&repo, &["worktree", "list", "--porcelain"])?, wt_before);
        let state_after: String = st.read(|db| {
            Ok(db.query_row("SELECT state FROM sessions WHERE id='s_pcf'", [], |r| r.get(0))?)
        })?;
        assert_eq!(state_after, "completed");
        Ok(())
    }
}
