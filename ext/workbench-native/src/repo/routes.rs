use super::*;

const CODE_SESSION_ONLY_ACTIONS: &[&str] = &[
    "merge",
    "apply",
    "test-and-merge",
    "skip-test-and-merge",
    "rebase",
    "resolve",
    "verify",
    "review",
    "stop-review",
    "submit-findings",
    "simplify",
    "start",
    "confirm-discussion",
    "plan-discussion",
    "stop-task",
    "retry",
    "new-task-session",
    "pause",
    "stop",
    "resume",
    "set-reviewer-config",
    "wake-task",
    "rollback-direct-task",
    "promote-direct",
];

pub(super) fn parse_scope_paths(value: Option<&Value>) -> Option<Vec<String>> {
    let raw: Vec<String> = value?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    project::normalize_scope_paths(&raw)
}

fn ensure_native_direct_action_allowed(r: &Value, action: &str) -> Result<()> {
    if session_read_only(r) && CODE_SESSION_ONLY_ACTIONS.contains(&action) {
        bail!("原生对话会话不支持操作 {action}");
    }
    Ok(())
}

fn clear_stale_native_analysis_state(db: &Connection, session: &str) -> Result<()> {
    db.execute(
        "UPDATE messages SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence)
         WHERE requirement=? AND analysis_state IN ('queued','running')",
        [session],
    )?;
    Ok(())
}

fn check_agent_baseline(
    stored: &crate::SessionAgents,
    expected: &crate::SessionAgents,
) -> Result<()> {
    ensure!(
        stored == expected,
        "角色配置已由其他设备更新，请重新载入后编辑"
    );
    Ok(())
}

fn latest_verification_is_full(
    db: &Connection,
    s: &str,
    candidate: &str,
    rev: i64,
) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT coalesce(json_extract(event,'$.full'),0) != 0
             FROM timeline
             WHERE requirement=?1
               AND json_extract(event,'$.kind')='verification'
               AND json_extract(event,'$.candidate')=?2
               AND (json_extract(event,'$.rev') IS NULL OR json_extract(event,'$.rev')=?3)
             ORDER BY id DESC LIMIT 1",
            params![s, candidate, rev],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

#[cfg(test)]
pub fn request(st: &Arc<State>, route: &str, b: &Value) -> Result<Value> {
    request_for(st, route, b, None)
}
pub(crate) fn request_for(
    st: &Arc<State>,
    route: &str,
    b: &Value,
    device: Option<&str>,
) -> Result<Value> {
    if route == "/source/read" {
        return super::source::source_read(st, b, device);
    }
    if route == "/source/write" {
        return super::source::source_write(st, b, device);
    }
    if route == "/coordinator" && b["action"] == "stop-candidate" {
        return stop_candidate(st, b);
    }
    let root = if route == "/open" {
        let info = refresh_meta(st, field(b, "path")?)?;
        field(&info, "root")?.to_owned()
    } else {
        field(b, "root")?.to_owned()
    };
    if route == "/open" {
        if device.is_some() || b["listedOnly"] == true {
            ensure!(root == field(b, "path")?, "仓库根目录已更改");
            st.read(|db| {
                Ok(db.query_row(
                    "SELECT 1 FROM listed_projects WHERE root=?",
                    [&root],
                    |_| Ok(()),
                )?)
            })?;
        } else {
            let added = st.read(|db| {
                let tx = db.unchecked_transaction()?;
                tx.execute("INSERT OR IGNORE INTO projects(root) VALUES(?)", [&root])?;
                let added = tx.execute(
                    "INSERT OR IGNORE INTO listed_projects(root) VALUES(?)",
                    [&root],
                )?;
                tx.commit()?;
                Ok(added)
            })?;
            if added != 0 {
                st.auth_cache.invalidate_listed_projects();
                st.terminals.prewarm_root(&root);
                st.notify("*");
            }
        }
        let _ = crate::handoff::ensure_repo_identity(st, Path::new(&root));
        let pending = st.read(|db| {
            rows(
                db,
                "SELECT DISTINCT s.id FROM sessions s JOIN messages m ON m.requirement=s.id
            WHERE s.root=? AND s.read_only=0 AND s.analyzing=0 AND m.analysis_state='queued'",
                [&root],
            )
        })?;
        for session in pending {
            next_pending_analysis(st, field(&session, "id")?, &root)?;
        }
        return snapshot_response(st, &root, b, device.is_some());
    }
    if device.is_some()
        && !st
            .repos
            .lock()
            .expect("repository cache lock poisoned")
            .contains_key(&root)
    {
        let meta = refresh_meta(st, &root)?;
        ensure!(meta["root"] == root, "仓库根目录已更改");
    }
    if route == "/snapshot" {
        return snapshot_response(st, &root, b, device.is_some());
    }
    let rid = b["requirement"].as_str().unwrap_or("");
    let request_id = b["id"].as_str().unwrap_or("");
    let action = field(b, "action")?;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum NativeDiscussMode {
        Queue,
        Interrupt,
    }
    let discuss_mode = if action == "discuss" {
        match b.get("mode") {
            None | Some(Value::Null) => None,
            Some(v) => Some(match v.as_str() {
                Some("queue") => NativeDiscussMode::Queue,
                Some("interrupt") => NativeDiscussMode::Interrupt,
                _ => bail!("无效的发送模式"),
            }),
        }
    } else {
        None
    };
    let read_only = match action {
        "discuss" => b.get("readOnly"),
        "set-read-only" => b.get("readOnly").or_else(|| b.get("enabled")),
        _ => None,
    }
    .map(|v| v.as_bool().context("只读模式必须为布尔值"))
    .transpose()?;
    let request_gate = (!request_id.is_empty()).then(|| st.gate("request", request_id));
    let _request_guard = request_gate
        .as_ref()
        .map(|g| g.lock().expect("receipt lock poisoned"));
    let s = if rid.is_empty() { id() } else { rid.to_owned() };
    let gate = st.gate("session", &s);
    let guard = gate.lock().expect("request lock poisoned");
    let existing = if request_id.is_empty() {
        None
    } else {
        st.read(|db| Ok(rows(db, "SELECT * FROM receipts WHERE id=?", [request_id])?.pop()))?
    };
    if let Some(old) = existing {
        ensure!(
            serde_json::from_str::<Value>(field(&old, "request")?)? == *b,
            "请求标识冲突"
        );
        let mut next = snapshot_response(st, &root, b, device.is_some())?;
        next["requirement"] = old["owner"].clone();
        if action == "submit-findings" {
            next["submission"] = json!("alreadySubmitted");
        }
        return Ok(next);
    }
    if matches!(action, "remove-worktree" | "prune-worktrees") {
        drop(guard);
        let target = if action == "remove-worktree" {
            Some(field(b, "worktree")?)
        } else {
            None
        };
        let spaces = st.read(|db| query_spaces(db, st, &root, None))?;
        if let Some(target) = target {
            ensure!(
                spaces.iter().any(|space| space["id"] == target),
                "工作区不存在或已清理"
            );
        }
        let mut failed = Vec::new();
        for space in spaces {
            let wid = field(&space, "id")?;
            if target.is_some_and(|id| id != wid) || (target.is_none() && space["idle"] != 1) {
                continue;
            }
            let owner_gate = st.gate("session", field(&space, "requirement")?);
            let _owner = owner_gate.lock().expect("session lock poisoned");
            let current = st.read(|db| Ok(query_spaces(db, st, &root, Some(wid))?.pop()))?;
            let Some(current) = current else { continue };
            if current["active"] != 0 || (target.is_none() && current["idle"] != 1) {
                ensure!(target.is_none(), "工作区正在运行中，无法清理");
                continue;
            }
            let dir = field(&current, "dir")?;
            match remove_worktree_dir(st, Path::new(&root), Path::new(dir)) {
                Ok(()) => delete_worktree_rows(st, &root, &[(wid.to_owned(), dir.to_owned())])?,
                Err(e) => failed.push(format!("{dir}: {e}")),
            }
        }
        ensure!(failed.is_empty(), "工作区清理失败：\n{}", failed.join("\n"));
        return snapshot_response(st, &root, b, device.is_some());
    }
    enum DesktopAttachment<'a> {
        RepoFile(&'a str),
        LocalImage {
            path: &'a Path,
            content: String,
            mime: String,
            bytes: i64,
        },
        LocalPath {
            path: &'a Path,
            bytes: i64,
        },
    }
    let mut desktop_attachments = Vec::new();
    if action == "discuss"
        && device.is_none()
        && let Some(items) = b.get("attachments").filter(|v| !v.is_null())
    {
        let items = items.as_array().context("附件列表无效")?;
        ensure!(
            items.len() <= crate::uploads::MAX_ATTACHMENTS,
            "最多 16 个附件"
        );
        let mut local_total: i64 = 0;
        for item in items {
            let raw = item.as_str().context("附件路径无效")?;
            if let Some(fid) = raw.strip_prefix(crate::uploads::REPO_FILE_PREFIX) {
                ensure!(!fid.is_empty(), "复用附件标识无效");
                ensure!(!rid.is_empty(), "复用附件仅限当前会话");
                desktop_attachments.push(DesktopAttachment::RepoFile(fid));
                continue;
            }
            let path = Path::new(raw);
            if files::image_mime(path).is_some() {
                let meta = fs::metadata(path)
                    .with_context(|| format!("无法读取图片 {}", path.display()))?;
                let file_bytes = i64::try_from(meta.len())?;
                local_total = local_total.saturating_add(file_bytes);
                ensure!(
                    local_total <= crate::uploads::MAX_TOTAL_BYTES,
                    "附件合计超过 32 MiB"
                );
                if path.is_absolute() && meta.len() <= 8 * 1024 * 1024 {
                    let data = files::read_attachment(path)?;
                    let bytes = i64::try_from(data.len())?;
                    let (content, mime, _) = files::decode(path, data)?;
                    desktop_attachments.push(DesktopAttachment::LocalImage {
                        path,
                        content,
                        mime,
                        bytes,
                    });
                } else {
                    files::validate_image_file(path, path)?;
                    desktop_attachments.push(DesktopAttachment::LocalPath {
                        path,
                        bytes: file_bytes,
                    });
                }
            } else {
                let file_bytes = match fs::metadata(path) {
                    Ok(meta) if meta.is_file() => i64::try_from(meta.len())?,
                    _ => 0,
                };
                local_total = local_total.saturating_add(file_bytes);
                ensure!(
                    local_total <= crate::uploads::MAX_TOTAL_BYTES,
                    "附件合计超过 32 MiB"
                );
                desktop_attachments.push(DesktopAttachment::LocalPath {
                    path,
                    bytes: file_bytes,
                });
            }
        }
    }
    ensure!(!rid.is_empty() || action == "discuss", "请先选择会话");
    let meta = if rid.is_empty() || matches!(action, "rebase" | "resolve") {
        let meta = refresh_meta(st, &root)?;
        st.notify(&root);
        meta
    } else {
        Value::Null
    };
    let mut schedule_next = false;
    let mut analysis = None;
    let mut analysis_kind = AnalysisKind::Normal;
    let mut discarded_thread = None;
    let mut stop = vec![];
    let mut build = None;
    let mut delivered = false;
    let mut consumed = vec![];
    let mut queued_delivery = None;
    let mut pending_delivery = None;
    let mut pending_simplification = None;
    let mut pending_review = None;
    let mut existing_read_only = false;
    let mut board_events: Vec<board::BoardEvent> = Vec::new();
    let mut response_board_post: Option<board::BoardPost> = None;
    let mut response_woken_task: Option<String> = None;
    let mut response_recalled: Option<native_queue::RecalledNativeMessage> = None;
    let mut reset_watchdog = false;
    if rid.is_empty()
        && let Some(expected_val) = b.get("expectedRev").filter(|v| !v.is_null())
    {
        let expected = expected_val.as_i64().context("expectedRev 格式无效")?;
        ensure!(expected == 0, "会话状态已由其他设备更新，请刷新后重试");
    }
    if rid.is_empty() && action == "discuss" && read_only == Some(true) {
        ensure!(
            b.get("targetTaskId").is_none_or(Value::is_null),
            "原生对话会话不支持指定任务"
        );
    }
    if !rid.is_empty() {
        let r = if action == "delete" {
            let Some(r) = st
                .read(|db| Ok(rows(db, "SELECT root,rev,state FROM sessions WHERE id=?", [&s])?.pop()))?
            else {
                return snapshot_response(st, &root, b, device.is_some());
            };
            r
        } else {
            st.read(|db| session(db, &s))?
        };
        ensure!(r["root"] == root, "会话不属于此仓库");
        if action != "diff"
            && let Some(expected_val) = b.get("expectedRev").filter(|v| !v.is_null())
        {
            let expected = expected_val.as_i64().context("expectedRev 格式无效")?;
            ensure!(
                r["rev"].as_i64() == Some(expected),
                "会话状态已由其他设备更新，请刷新后重试"
            );
        }
        if action != "diff" {
            ensure!(
                r["state"] != "handing_off",
                "当前会话正在迁移至其他电脑，暂不可操作，请等待迁移完成"
            );
        }
        if !matches!(action, "diff" | "delete") {
            ensure!(
                r["state"] != "handed_off",
                "当前会话已迁移至其他电脑，处于只读锁定状态；请先迁回本机后再操作"
            );
        }
        if let Some(rev) = b["rev"].as_i64() {
            ensure!(r["rev"] == rev, "会话版本已更新");
        }
        if matches!(
            action,
            "merge" | "apply" | "simplify" | "test-and-merge" | "skip-test-and-merge"
        ) && let Some(version) = b.get("candidateVersion")
        {
            let review = st.read(|db| review::current(db, &r))?;
            ensure!(version == &review["version"], "候选已更新，请重新确认");
        }
        if action == "diff" {
            enum DiffTarget {
                Trees {
                    dir: PathBuf,
                    from: String,
                    to: String,
                    scope_paths: Option<Vec<String>>,
                },
                Worktree {
                    dir: PathBuf,
                    base: String,
                },
                DirectWorkingTree {
                    root: PathBuf,
                    before_tree: String,
                    scope_paths: Option<Vec<String>>,
                    turn_before_tree: Option<String>,
                },
            }

            let file = match b.get("file") {
                None | Some(Value::Null) => None,
                Some(v) => Some(diff::validate_file_path(
                    v.as_str().context("文件路径无效")?,
                )?),
            };
            let index_only = b["indexOnly"].as_bool().unwrap_or(false);
            let target = if let Some(task) = b["task"].as_str() {
                let (t, direct_snapshot, direct_scope) = st.read(|db| -> Result<_> {
                    let t = one(
                        db,
                        "SELECT t.state, t.current_attempt,
                                t.definition AS 'definition:json',
                                coalesce(json_extract(t.definition,'$.workspace'),'worktree') workspace,
                                coalesce(w.base,s.base) base,
                                w.artifact attempt_artifact,
                                t.artifact task_artifact,
                                coalesce(w.dir,t.dir) dir
                         FROM tasks t
                         JOIN sessions s ON s.id=t.requirement
                         LEFT JOIN worktrees w ON t.current_attempt=w.id
                         WHERE t.id=? AND t.requirement=?",
                        params![task, s],
                    )?;
                    let direct_snapshot = if t["workspace"] == "direct"
                        && let Some(attempt) = t["current_attempt"].as_str()
                    {
                        db.query_row(
                            "SELECT id, event FROM timeline
                             WHERE requirement=?1 AND task=?2 AND attempt=?3
                               AND json_extract(event,'$.kind')='direct_snapshot'
                             ORDER BY id DESC LIMIT 1",
                            params![s, task, attempt],
                            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Value>(1)?)),
                        )
                        .optional()?
                    } else {
                        None
                    };
                    let direct_scope = if let Some((snap_id, ref snap)) = direct_snapshot {
                        let snap_scope = parse_scope_paths(snap.get("paths"));
                        if snap_scope.is_some()
                            || snap["afterTree"].as_str().is_some_and(|v| !v.is_empty())
                        {
                            snap_scope
                        } else if let Some(attempt) = t["current_attempt"].as_str()
                            && worker::has_concurrent_direct_activity_in(
                                db, &root, task, attempt, snap_id,
                            )?
                        {
                            parse_scope_paths(snap.get("clipPaths"))
                                .or_else(|| parse_scope_paths(t["definition"].get("paths")))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    Ok((t, direct_snapshot, direct_scope))
                })?;
                match t["workspace"].as_str() {
                    Some("readonly") => return Ok(diff::empty_response(file)),
                    Some("direct") => {
                        let Some((_, snap)) = direct_snapshot else {
                            return Ok(diff::empty_response(file));
                        };
                        let Some(before_tree) =
                            snap["beforeTree"].as_str().filter(|v| !v.is_empty())
                        else {
                            return Ok(diff::empty_response(file));
                        };
                        if let Some(after_tree) =
                            snap["afterTree"].as_str().filter(|v| !v.is_empty())
                        {
                            DiffTarget::Trees {
                                dir: PathBuf::from(&root),
                                from: before_tree.to_owned(),
                                to: after_tree.to_owned(),
                                scope_paths: direct_scope,
                            }
                        } else {
                            let turn_before_tree = snap["turnBeforeTree"]
                                .as_str()
                                .filter(|v| !v.trim().is_empty())
                                .map(str::to_owned);
                            DiffTarget::DirectWorkingTree {
                                root: PathBuf::from(&root),
                                before_tree: before_tree.to_owned(),
                                scope_paths: direct_scope,
                                turn_before_tree,
                            }
                        }
                    }
                    _ => {
                        let attempt_artifact = t["attempt_artifact"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        let task_artifact = t["task_artifact"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        let worktree_dir = t["dir"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(PathBuf::from);
                        if let Some(sha) = attempt_artifact {
                            DiffTarget::Trees {
                                dir: PathBuf::from(&root),
                                from: field(&t, "base")?.to_owned(),
                                to: sha,
                                scope_paths: None,
                            }
                        } else if t["state"] != "artifact_ready"
                            && let Some(path) = worktree_dir.as_ref().filter(|p| p.exists())
                        {
                            DiffTarget::Worktree {
                                dir: path.clone(),
                                base: field(&t, "base")?.to_owned(),
                            }
                        } else if let Some(sha) = task_artifact {
                            DiffTarget::Trees {
                                dir: PathBuf::from(&root),
                                from: field(&t, "base")?.to_owned(),
                                to: sha,
                                scope_paths: None,
                            }
                        } else {
                            let Some(path) = worktree_dir else {
                                return Ok(diff::empty_response(file));
                            };
                            if !path.exists() {
                                if t["state"] == "running" {
                                    return Ok(diff::empty_response(file));
                                }
                                bail!("任务工作区已清理");
                            }
                            DiffTarget::Worktree {
                                dir: path,
                                base: field(&t, "base")?.to_owned(),
                            }
                        }
                    }
                }
            } else {
                let Some(cand) = r["candidate"].as_str() else {
                    return Ok(diff::empty_response(file));
                };
                DiffTarget::Trees {
                    dir: PathBuf::from(&root),
                    from: field(&r, "base")?.to_owned(),
                    to: cand.to_owned(),
                    scope_paths: None,
                }
            };
            drop(guard);
            if index_only {
                let raw = match &target {
                    DiffTarget::Trees {
                        dir,
                        from,
                        to,
                        scope_paths,
                    } => project::diff_commit_numstat_scoped(
                        dir,
                        from,
                        to,
                        file,
                        scope_paths.as_deref(),
                    )?,
                    DiffTarget::Worktree { dir, base } => {
                        project::diff_worktree_numstat(dir, base, file)?
                    }
                    DiffTarget::DirectWorkingTree {
                        root,
                        before_tree,
                        scope_paths,
                        turn_before_tree,
                    } => {
                        let current_tree = project::snapshot_working_tree(root)?;
                        let effective_scope = worker::expand_direct_turn_scope(
                            root,
                            scope_paths.clone(),
                            turn_before_tree.as_deref(),
                            &current_tree,
                        )?;
                        project::diff_commit_numstat_scoped(
                            root,
                            before_tree,
                            &current_tree,
                            file,
                            effective_scope.as_deref(),
                        )?
                    }
                };
                let stats = diff::parse_numstat_z(&raw);
                return diff::build_response(
                    String::new(),
                    stats,
                    file,
                    None,
                    truncate_remote_diff,
                );
            }
            let patch = match &target {
                DiffTarget::Trees {
                    dir,
                    from,
                    to,
                    scope_paths,
                } => project::diff_commit_scoped(dir, from, to, file, scope_paths.as_deref())?,
                DiffTarget::Worktree { dir, base } => project::diff_worktree(dir, base, file)?,
                DiffTarget::DirectWorkingTree {
                    root,
                    before_tree,
                    scope_paths,
                    turn_before_tree,
                } => {
                    let current_tree = project::snapshot_working_tree(root)?;
                    let effective_scope = worker::expand_direct_turn_scope(
                        root,
                        scope_paths.clone(),
                        turn_before_tree.as_deref(),
                        &current_tree,
                    )?;
                    project::diff_commit_scoped(
                        root,
                        before_tree,
                        &current_tree,
                        file,
                        effective_scope.as_deref(),
                    )?
                }
            };
            let stats = diff::parse_diff_stats(&patch);
            return diff::build_response(
                patch,
                stats,
                file,
                device.map(|_| REMOTE_PAYLOAD_BYTES),
                truncate_remote_diff,
            );
        }
        if action == "delete" {
            st.write(&root, |db| {
                db.execute(
                    "UPDATE sessions SET state='deleting',plan=NULL,analysis=NULL WHERE id=?",
                    [&s],
                )?;
                db.execute("UPDATE tasks SET enabled=0 WHERE requirement=?", [&s])?;
                Ok(())
            })?;
            st.cancel(&s, None);
            drop(guard);
            st.drain(&s);
            let guard = gate.lock().expect("request lock poisoned");
            let (trees, direct_attempts) = st.read(|db| -> Result<_> {
                let trees = rows(db, "SELECT dir FROM worktrees WHERE requirement=?", [&s])?;
                let mut stmt = db.prepare(
                    "SELECT DISTINCT attempt FROM timeline
                      WHERE requirement=?1 AND attempt IS NOT NULL
                        AND json_extract(event,'$.kind')='direct_snapshot'
                     UNION
                     SELECT DISTINCT current_attempt FROM tasks
                      WHERE requirement=?1 AND current_attempt IS NOT NULL
                        AND coalesce(json_extract(definition,'$.workspace'),'worktree')='direct'
                     UNION
                     SELECT DISTINCT c.attempt FROM task_runs c
                      JOIN tasks t ON t.id = c.task
                      WHERE t.requirement=?1
                        AND coalesce(json_extract(t.definition,'$.workspace'),'worktree')='direct'",
                )?;
                let attempts = stmt
                    .query_map([&s], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((trees, attempts))
            })?;
            for t in trees {
                let dir = field(&t, "dir")?;
                remove_worktree_dir(st, Path::new(&root), Path::new(dir))?;
            }
            let _ = git(Path::new(&root), &["worktree", "prune"]);
            for attempt in &direct_attempts {
                if attempt.is_empty() || attempt.contains("..") || attempt.starts_with('-') {
                    continue;
                }
                for phase in ["before", "after", "turn-before"] {
                    let ref_name = worker::direct_snapshot_ref(attempt, phase);
                    let _ = git(Path::new(&root), &["update-ref", "-d", &ref_name]);
                }
            }
            let threads = st.write(&root, |db| {
                let mut threads = {
                    let mut stmt = db.prepare(
                        "SELECT DISTINCT c.thread FROM task_runs c JOIN tasks t ON t.id = c.task WHERE t.requirement = ? AND c.provider = 'antigravity'",
                    )?;
                    stmt.query_map([&s], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                if let Some((provider, thread)) = coordinator::storage::delete(db, &s, None)?
                    && provider == "antigravity"
                {
                    threads.push(thread);
                }
                db.execute("DELETE FROM sessions WHERE id=?", [&s])?;
                db.execute("DELETE FROM receipts WHERE owner=?", [&s])?;
                Ok(threads)
            })?;
            drop(guard);
            st.agent.clean_agy_conversations(&threads);
            return snapshot_response(st, &root, b, device.is_some());
        }
        ensure!(r["state"] != "deleting", "正在清理工作区");
        existing_read_only = session_read_only(&r);
        ensure!(
            r["state"] != "delivering"
                && (r["state"] != "delivery_interrupted"
                    || matches!(
                        action,
                        "verify"
                            | "resume"
                            | "rename"
                            | "set-skip-verification"
                            | "set-reviewer-enabled"
                            | "set-reviewer-config"
                    )),
            "请先核对工作区的交付结果"
        );
        ensure_native_direct_action_allowed(&r, action)?;
        if action == "rollback-direct-task" {
            let outcome = direct_ops::rollback_direct_task(st, &root, &s, b, request_id)?;
            drop(guard);
            refresh_meta(st, &root)?;
            let mut next = snapshot_response(st, &root, b, device.is_some())?;
            next["requirement"] = json!(s);
            next["task"] = json!(outcome.task_id);
            next["rolledBackPaths"] = json!(outcome.paths);
            return Ok(next);
        }
        if action == "promote-direct" {
            let outcome = direct_ops::promote_direct(st, &root, &s, b, request_id)?;
            candidate(st, &root, &s, CandidateAction::PromoteDirect)?;
            drop(guard);
            let mut next = snapshot_response(st, &root, b, device.is_some())?;
            next["requirement"] = json!(s);
            next["candidate"] = json!(outcome.candidate);
            next["promotedTasks"] = json!(outcome.task_ids);
            return Ok(next);
        }
        if action == "set-reviewer-config" {
            ensure!(
                !matches!(r["state"].as_str(), Some("merged" | "applied")),
                "候选已交付"
            );
        }
        if action == "discuss" {
            ensure!(
                read_only.is_none_or(|mode| mode == existing_read_only),
                "会话只读模式已变化，请刷新后重试"
            );
            if existing_read_only {
                ensure!(
                    b.get("targetTaskId").is_none_or(Value::is_null),
                    "原生对话会话不支持指定任务"
                );
            }
        }
        if matches!(action, "apply" | "merge") {
            ensure!(
                r["state"] == "artifact_ready" && r["plan"].is_null() && r["analyzing"] == 0,
                "候选不可交付"
            );
            if let Some(candidate) = b.get("candidate") {
                ensure!(candidate == &r["candidate"], "候选已更新，请重新确认");
            }
            if action == "merge" {
                let meta = refresh_meta(st, &root)?;
                ensure!(meta["branch"] == r["branch"], "当前不是目标分支");
                if !meta["changes"].as_array().is_some_and(Vec::is_empty) {
                    let head = field(&meta, "head")?;
                    let candidate = field(&r, "candidate")?;
                    let included = st.read(|db| {
                        delivery::delivered_commit_on_head(
                            db,
                            Path::new(&root),
                            &s,
                            head,
                            candidate,
                        )
                    })?;
                    ensure!(included.is_some(), "工作区有未提交改动");
                }
            } else {
                deliver(st, &root, &s, &r, true)?;
            }
        }
    }
    let agents = if action == "discuss" {
        b.get("agents")
            .map(process::AgentSelection::deserialize)
            .transpose()?
    } else {
        None
    };
    let reviewer_config = match action {
        "set-reviewer-config" => {
            let raw = b.get("reviewerConfig").context("缺少审查员配置")?;
            if raw.is_null() {
                None
            } else {
                Some(crate::AgentConfig::deserialize(raw).context("审查员配置格式无效")?)
            }
        }
        "discuss" if rid.is_empty() && read_only != Some(true) => b
            .get("reviewerConfig")
            .filter(|v| !v.is_null())
            .map(crate::AgentConfig::deserialize)
            .transpose()
            .context("审查员配置格式无效")?,
        _ => None,
    };
    let session_ref = crate::SessionRef::Repository(&s);
    let mut edit_baseline = None;
    if action == "discuss" && !rid.is_empty() {
        let stored = st.read(|db| session_ref.read_agents(db))?;
        if let Some(selection) = &agents {
            let expected = crate::SessionAgents::deserialize(&b["expectedAgents"])
                .context("缺少有效的角色配置编辑基线")?;
            check_agent_baseline(&stored, &expected)?;
            if existing_read_only {
                ensure!(
                    selection.lead.provider == stored.lead.provider,
                    "已有会话不能切换代理引擎"
                );
            } else {
                selection.check_providers(&stored)?;
            }
            edit_baseline = Some(expected);
        }
        if existing_read_only {
            let lead = agents
                .as_ref()
                .map_or(&stored.lead, |selection| &selection.lead);
            st.agent
                .validate_roles(Path::new(&root), std::iter::once(lead))?;
        } else {
            let saved = process::AgentSelection {
                lead: stored.lead,
                worker: Some(stored.worker),
            };
            let roles = agents.as_ref().unwrap_or(&saved).roles();
            st.agent.validate_roles(Path::new(&root), roles)?;
        }
    } else if action == "discuss" {
        if read_only == Some(true) {
            if let Some(selection) = &agents {
                st.agent
                    .validate_roles(Path::new(&root), std::iter::once(&selection.lead))?;
            }
        } else {
            let roles = agents
                .iter()
                .flat_map(process::AgentSelection::roles)
                .chain(reviewer_config.as_ref());
            st.agent.validate_roles(Path::new(&root), roles)?;
        }
    } else if let Some(reviewer) = &reviewer_config {
        st.agent
            .validate_roles(Path::new(&root), std::iter::once(reviewer))?;
    }
    st.write(&root, |db| {
        if rid.is_empty() {
            db.execute(
                "INSERT INTO sessions(id,root,goal,base,branch,reviewer_enabled,read_only)
                 VALUES(?,?,?,?,?,?,?)",
                params![
                    s,
                    root,
                    "新仓库会话",
                    meta["head"].as_str(),
                    meta["branch"].as_str(),
                    b["reviewerEnabled"] == true,
                    read_only.unwrap_or(false),
                ],
            )?;
            if let Some(reviewer) = &reviewer_config {
                session_ref.write_reviewer_config(db, Some(reviewer))?;
            }
        }
        if let Some(selection) = &agents {
            if let Some(expected) = &edit_baseline {
                check_agent_baseline(&session_ref.read_agents(db)?, expected)?;
            }
            session_ref.write_agents(db, &selection.lead, selection.worker.as_ref())?;
        }
        let r = session(db, &s)?;
        if !rid.is_empty()
            && action != "diff"
            && let Some(expected_val) = b.get("expectedRev").filter(|v| !v.is_null())
        {
            let expected = expected_val.as_i64().context("expectedRev 格式无效")?;
            ensure!(
                r["rev"].as_i64() == Some(expected),
                "会话状态已由其他设备更新，请刷新后重试"
            );
        }
        ensure_native_direct_action_allowed(&r, action)?;
        if matches!(action, "stop-analysis" | "stop" | "pause")
            && !(action == "stop-analysis" && session_read_only(&r))
            && let Some(token) = r["analysis"].as_str()
        {
            discarded_thread = coordinator::storage::discard_unconfirmed(db, &s, token)?;
        }
        match action {
            "discuss" => {
                let is_native_direct = session_read_only(&r);
                ensure!(
                    read_only.is_none_or(|mode| mode == is_native_direct),
                    "会话只读模式已变化，请刷新后重试"
                );
                let text = b["text"].as_str().unwrap_or("");
                let explicit_target = b.get("targetTaskId").filter(|v| !v.is_null())
                    .map(|v| v.as_str().context("目标任务 ID 无效")).transpose()?;
                if is_native_direct {
                    ensure!(explicit_target.is_none(), "原生对话会话不支持指定任务");
                    let (author_device, author_name) = resolve_author(db, b, device)?;
                    let mut queued_attachments = Vec::new();
                    if let Some(device) = device {
                        let raw_items = b
                            .get("attachments")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let claimed = crate::uploads::claim(db, st, device, &root, &s, b)?;
                        for (idx, file) in claimed.into_iter().enumerate() {
                            let reused_fid = raw_items
                                .get(idx)
                                .and_then(Value::as_str)
                                .and_then(|raw| raw.strip_prefix(crate::uploads::REPO_FILE_PREFIX));
                            if let Some(fid) = reused_fid
                                && file.handle.is_none()
                            {
                                queued_attachments.push(
                                    native_queue::QueuedAttachmentInput::ReusedRepoFile {
                                        fid: fid.to_owned(),
                                        name: file.name,
                                        mime: file.mime,
                                        bytes: file.bytes,
                                    },
                                );
                            } else {
                                if let Some(handle) = file.handle.clone() {
                                    consumed.push(handle);
                                }
                                queued_attachments.push(
                                    native_queue::QueuedAttachmentInput::Stored(
                                        native_queue::QueuedFileInput::from(file),
                                    ),
                                );
                            }
                        }
                    } else {
                        let mut total: i64 = 0;
                        for attachment in desktop_attachments {
                            match attachment {
                                DesktopAttachment::RepoFile(fid) => {
                                    let file = crate::uploads::load_reused_file(db, &root, &s, fid)?;
                                    total = total.saturating_add(file.bytes);
                                    ensure!(
                                        total <= crate::uploads::MAX_TOTAL_BYTES,
                                        "附件合计超过 32 MiB"
                                    );
                                    queued_attachments.push(
                                        native_queue::QueuedAttachmentInput::ReusedRepoFile {
                                            fid: fid.to_owned(),
                                            name: file.name,
                                            mime: file.mime,
                                            bytes: file.bytes,
                                        },
                                    );
                                }
                                DesktopAttachment::LocalImage {
                                    path,
                                    content,
                                    mime,
                                    bytes,
                                } => {
                                    total = total.saturating_add(bytes);
                                    ensure!(
                                        total <= crate::uploads::MAX_TOTAL_BYTES,
                                        "附件合计超过 32 MiB"
                                    );
                                    let name = path
                                        .file_name()
                                        .unwrap_or(path.as_os_str())
                                        .to_string_lossy()
                                        .into_owned();
                                    queued_attachments.push(
                                        native_queue::QueuedAttachmentInput::Stored(
                                            native_queue::QueuedFileInput {
                                                name,
                                                mime,
                                                content,
                                                bytes,
                                            },
                                        ),
                                    );
                                }
                                DesktopAttachment::LocalPath { path, bytes } => {
                                    total = total.saturating_add(bytes);
                                    ensure!(
                                        total <= crate::uploads::MAX_TOTAL_BYTES,
                                        "附件合计超过 32 MiB"
                                    );
                                    let raw_path = path.to_string_lossy().into_owned();
                                    let name = path
                                        .file_name()
                                        .unwrap_or(path.as_os_str())
                                        .to_string_lossy()
                                        .into_owned();
                                    ensure!(
                                        !raw_path.trim().is_empty() && !name.trim().is_empty(),
                                        "附件路径无效"
                                    );
                                    queued_attachments.push(
                                        native_queue::QueuedAttachmentInput::LocalPath {
                                            path: raw_path,
                                            name,
                                            mime: None,
                                            bytes: (bytes > 0).then_some(bytes),
                                        },
                                    );
                                }
                            }
                        }
                    }
                    ensure!(
                        !text.trim().is_empty() || !queued_attachments.is_empty(),
                        "请输入消息"
                    );
                    let enqueue_input = native_queue::EnqueueInput {
                        requirement: s.clone(),
                        content: text.to_owned(),
                        attachments: queued_attachments,
                        author_device,
                        author_name,
                    };
                    if r["analyzing"] == 1 {
                        match discuss_mode.unwrap_or(NativeDiscussMode::Queue) {
                            NativeDiscussMode::Queue => {
                                native_queue::enqueue(db, &enqueue_input)?;
                            }
                            NativeDiscussMode::Interrupt => {
                                match st.notify_native_interrupt(
                                    &s,
                                    crate::state::NativeInterruptTarget::Direct(enqueue_input),
                                ) {
                                    crate::state::NativeInterruptOutcome::Accepted {
                                        displaced_direct,
                                    } => {
                                        if let Some(displaced) = displaced_direct {
                                            push_front_native_queue(db, &displaced, None)?;
                                        }
                                    }
                                    crate::state::NativeInterruptOutcome::NotActive(
                                        crate::state::NativeInterruptTarget::Direct(input),
                                    ) => {
                                        if let Some(token) = r["analysis"].as_str() {
                                            discarded_thread =
                                                coordinator::storage::discard_unconfirmed(
                                                    db, &s, token,
                                                )?;
                                        }
                                        clear_stale_native_analysis_state(db, &s)?;
                                        let source = insert_native_input_to_message(
                                            db,
                                            &input,
                                            native_queue::PromotedAnalysisState::Running,
                                        )?;
                                        analysis = Some((id(), source, process::runtime()?));
                                    }
                                    crate::state::NativeInterruptOutcome::NotActive(_) => {
                                        unreachable!("direct interrupt target returned non-direct variant")
                                    }
                                }
                            }
                        }
                    } else {
                        clear_stale_native_analysis_state(db, &s)?;
                        let source = insert_native_input_to_message(
                            db,
                            &enqueue_input,
                            native_queue::PromotedAnalysisState::Running,
                        )?;
                        analysis = Some((id(), source, process::runtime()?));
                    }
                } else {
                ensure!(discuss_mode.is_none(), "仅原生对话会话支持发送模式设置");
                let question = &r["question"];
                let choices = text.split("\n\n").next().unwrap_or("").trim();
                let target = explicit_target.or_else(|| {
                    let id = question["targetTaskId"].as_str()?;
                    let options = question["options"].as_array()?;
                    (!choices.is_empty() && choices.lines().all(|line| {
                        let choice = line.trim().trim_start_matches("- ");
                        options.iter().any(|v| v == choice)
                    })).then_some(id)
                });
                if let Some(target) = target {
                    ensure!(db.prepare("SELECT 1 FROM tasks WHERE id=? AND requirement=?")?
                        .exists(params![target, s])?, "目标任务不属于当前会话");
                }
                let (author_device, author_name) = resolve_author(db, b, device)?;
                db.execute(
                    "INSERT INTO messages(requirement,role,content,author_device,author_name,target_task_id,delivery_status,created_at)
                     VALUES(?,'user',?,?,?,?,?,?)",
                    params![s, text, author_device, author_name, target, target.map(|_| "coordinatorReceived"), now()],
                )?;
                let message = db.last_insert_rowid();
                if let Some(target) = target && question["targetTaskId"] == target
                    && question["sourceMessages"].is_array() {
                    log(db, &s, Some(target), None, &json!({"kind":"clarification_answer",
                        "answerMessage":message,"sourceMessages":question["sourceMessages"]}))?;
                }
                let mut paths = vec![];
                if let Some(device) = device {
                    for file in crate::uploads::claim(db, st, device, &root, &s, b)? {
                        paths.push(save_message_file(db, message, &file.name, &file.mime, &file.content, file.bytes)?);
                        if let Some(handle) = file.handle {
                            consumed.push(handle);
                        }
                    }
                } else {
                    let mut total: i64 = 0;
                    for attachment in desktop_attachments {
                        match attachment {
                            DesktopAttachment::RepoFile(fid) => {
                                let file = crate::uploads::load_reused_file(db, &root, &s, fid)?;
                                total = total.saturating_add(file.bytes);
                                ensure!(
                                    total <= crate::uploads::MAX_TOTAL_BYTES,
                                    "附件合计超过 32 MiB"
                                );
                                paths.push(save_message_file(
                                    db,
                                    message,
                                    &file.name,
                                    &file.mime,
                                    &file.content,
                                    file.bytes,
                                )?);
                            }
                            DesktopAttachment::LocalImage {
                                path,
                                content,
                                mime,
                                bytes,
                            } => {
                                total = total.saturating_add(bytes);
                                ensure!(
                                    total <= crate::uploads::MAX_TOTAL_BYTES,
                                    "附件合计超过 32 MiB"
                                );
                                let name =
                                    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                                paths.push(save_message_file(
                                    db, message, &name, &mime, &content, bytes,
                                )?);
                            }
                            DesktopAttachment::LocalPath { path, bytes } => {
                                total = total.saturating_add(bytes);
                                ensure!(
                                    total <= crate::uploads::MAX_TOTAL_BYTES,
                                    "附件合计超过 32 MiB"
                                );
                                let name =
                                    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                                paths.push(json!({"path":path,"name":name}));
                            }
                        }
                    }
                }
                ensure!(!text.trim().is_empty() || !paths.is_empty(), "请输入消息");
                let paused = if task_analysis_paused(&r) {
                    let target_blocks = match target {
                        Some(target) => !db
                            .prepare(
                                "SELECT 1 FROM tasks WHERE id=? AND requirement=? AND enabled=1 AND state='resume_failed'",
                            )?
                            .exists(params![target, s])?,
                        None => false,
                    };
                    target_blocks
                        || db
                            .prepare("SELECT 1 FROM messages WHERE requirement=? AND analysis_state IS NOT NULL")?
                            .exists([&s])?
                } else {
                    false
                };
                db.execute(
                    "UPDATE messages SET attachments=?,analysis_state='queued',delivery_seq=(SELECT n+1 FROM sequence) WHERE id=?",
                    params![Value::Array(paths), message],
                )?;
                if r["analyzing"] == 0 && !paused {
                    let source = db.query_row("UPDATE messages SET analysis_state='running',delivery_seq=(SELECT n+1 FROM sequence) WHERE id=(SELECT min(id) FROM messages WHERE requirement=? AND analysis_state='queued') RETURNING id", [&s], |r| r.get(0))?;
                    analysis = Some((id(), source, process::runtime()?));
                }
                }
            }
            "promote-queued" => {
                ensure!(session_read_only(&r), "仅原生对话会话支持待发送队列操作");
                let queue_id = b["queueId"].as_i64().context("缺少队列消息标识")?;
                ensure!(
                    db.prepare_cached(
                        "SELECT 1 FROM native_queued_messages WHERE id=?1 AND requirement=?2",
                    )?
                    .exists(params![queue_id, s])?,
                    "待发送消息不存在或已处理"
                );
                if r["analyzing"] == 1 {
                    match st.notify_native_interrupt(
                        &s,
                        crate::state::NativeInterruptTarget::Queued(queue_id),
                    ) {
                        crate::state::NativeInterruptOutcome::Accepted { displaced_direct } => {
                            if let Some(displaced) = displaced_direct {
                                let (_, remapped) =
                                    push_front_native_queue(db, &displaced, Some(queue_id))?;
                                if let Some(new_id) = remapped
                                    && new_id != queue_id
                                {
                                    st.remap_native_interrupt_queued_id(&s, queue_id, new_id);
                                }
                            }
                        }
                        crate::state::NativeInterruptOutcome::NotActive(_) => {
                            if let Some(token) = r["analysis"].as_str() {
                                discarded_thread =
                                    coordinator::storage::discard_unconfirmed(db, &s, token)?;
                            }
                            clear_stale_native_analysis_state(db, &s)?;
                            let promoted = native_queue::promote_to_message(
                                db,
                                &s,
                                queue_id,
                                native_queue::PromotedAnalysisState::Running,
                            )?
                            .context("待发送消息不存在或已处理")?;
                            analysis = Some((id(), promoted.message_id, process::runtime()?));
                        }
                    }
                } else {
                    clear_stale_native_analysis_state(db, &s)?;
                    let promoted = native_queue::promote_to_message(
                        db,
                        &s,
                        queue_id,
                        native_queue::PromotedAnalysisState::Running,
                    )?
                    .context("待发送消息不存在或已处理")?;
                    analysis = Some((id(), promoted.message_id, process::runtime()?));
                }
            }
            "recall-queued" => {
                ensure!(session_read_only(&r), "仅原生对话会话支持待发送队列操作");
                let queue_id = b["queueId"].as_i64().context("缺少队列消息标识")?;
                let recalled = native_queue::recall(db, st, &s, queue_id, device)?;
                st.clear_native_interrupt_if_queued(&s, queue_id);
                response_recalled = Some(recalled);
            }
            "delete-queued" => {
                ensure!(session_read_only(&r), "仅原生对话会话支持待发送队列操作");
                let queue_id = b["queueId"].as_i64().context("缺少队列消息标识")?;
                ensure!(
                    native_queue::delete(db, &s, queue_id)?,
                    "待发送消息不存在或已处理"
                );
                st.clear_native_interrupt_if_queued(&s, queue_id);
            }
            "submit-findings" => {
                if let Some((source, version)) = submit_findings(db, &r, b, device)? {
                    analysis_kind = AnalysisKind::ReviewFindings(version);
                    analysis = Some((id(), source, process::runtime()?));
                }
            }
            "test-and-merge" | "skip-test-and-merge" => {
                if action == "skip-test-and-merge" && r["state"] == "artifact_ready" {
                    ensure!(r["candidate"].is_string() && r["plan"].is_null() && r["analyzing"] == 0, "候选不可交付");
                } else {
                    ensure!(awaiting_merge_command(&r) && r["analyzing"] == 0, "当前没有待确认的补测");
                }
                ensure!(b["candidate"] == r["candidate"] && b["rev"] == r["rev"], "候选已更新，请重新确认");
                let message = if action == "test-and-merge" {
                    let command = field(b, "command")?;
                    ensure!(!command.trim().is_empty(), "请输入测试命令");
                    queued_delivery = Some(delivery::Checks::Command(command.to_owned()));
                    format!("补测通过后合并\n{command}")
                } else {
                    queued_delivery = Some(delivery::Checks::Skip);
                    "跳过本次测试并合并当前候选".into()
                };
                let (author_device, author_name) = resolve_author(db, b, device)?;
                db.execute(
                    "INSERT INTO messages(requirement,role,content,author_device,author_name,created_at) VALUES(?,'user',?,?,?,?)",
                    params![s, message, author_device, author_name, now()],
                )?;
            }
            "rename" => {
                let title = field(b, "text")?.trim();
                ensure!(!title.is_empty(), "标题不能为空");
                db.execute("UPDATE sessions SET goal=? WHERE id=?", params![title, s])?;
            }
            "set-read-only" => {
                let mode = read_only.context("缺少只读模式设置")?;
                if mode != session_read_only(&r) {
                    let state = r["state"].as_str().unwrap_or("");
                    let has_pending_analysis = db
                        .prepare(
                            "SELECT 1 FROM messages WHERE requirement=? AND analysis_state IS NOT NULL",
                        )?
                        .exists([&s])?;
                    let has_native_queued = db
                        .prepare("SELECT 1 FROM native_queued_messages WHERE requirement=?")?
                        .exists([&s])?;
                    let has_active_tasks = db
                        .prepare(
                            "SELECT 1 FROM tasks WHERE requirement=? AND enabled=1 AND state IN ('running','waiting','sleeping')",
                        )?
                        .exists([&s])?;
                    ensure!(
                        r["analyzing"] == 0
                            && r["plan"].is_null()
                            && !st.is_busy(&s, "candidate")
                            && !has_pending_analysis
                            && !has_native_queued
                            && !matches!(
                                state,
                                "running"
                                    | "building"
                                    | "delivering"
                                    | "delivery_interrupted"
                                    | "deleting"
                                    | "handing_off"
                                    | "handed_off"
                            )
                            && !has_active_tasks,
                        "仅空闲且没有进行中的分析、计划或任务时可切换会话模式，请等待当前操作结束"
                    );
                    let has_candidate = r["candidate"]
                        .as_str()
                        .is_some_and(|candidate| !candidate.trim().is_empty());
                    if mode {
                        ensure!(
                            !has_candidate || matches!(state, "merged" | "applied" | "completed"),
                            "存在未交付的候选提交，请先合并或应用后再切回原生对话"
                        );
                    }
                    let (next_branch, next_base) = if !mode
                        && !has_candidate
                        && (r["branch"].as_str().is_none_or(str::is_empty)
                            || r["base"].as_str().is_none_or(str::is_empty))
                    {
                        match refresh_meta(st, &root) {
                            Ok(meta) => (
                                meta["branch"].as_str().unwrap_or_default().to_owned(),
                                meta["head"].as_str().unwrap_or_default().to_owned(),
                            ),
                            Err(err) => {
                                log::warn!("切入编排模式时刷新仓库分支基线失败: {err}");
                                (
                                    r["branch"].as_str().unwrap_or_default().to_owned(),
                                    r["base"].as_str().unwrap_or_default().to_owned(),
                                )
                            }
                        }
                    } else {
                        (
                            r["branch"].as_str().unwrap_or_default().to_owned(),
                            r["base"].as_str().unwrap_or_default().to_owned(),
                        )
                    };
                    let next_state =
                        if mode && !has_candidate && !matches!(state, "merged" | "applied") {
                            "draft"
                        } else {
                            state
                        };
                    discarded_thread = coordinator::storage::reset_idle(db, &s)?;
                    db.execute(
                        "UPDATE sessions
                         SET read_only=?1,
                             state=?2,
                             question=CASE WHEN ?1 THEN NULL ELSE question END,
                             branch=?3,
                             base=?4
                         WHERE id=?5",
                        params![mode, next_state, next_branch, next_base, s],
                    )?;
                }
            }
            "set-reviewer-enabled" => {
                let enabled = b["enabled"].as_bool().context("缺少审查员设置")?;
                ensure!(!matches!(r["state"].as_str(), Some("merged" | "applied")), "候选已交付");
                db.execute("UPDATE sessions SET reviewer_enabled=? WHERE id=?", params![enabled, s])?;
                if enabled
                    && r["state"] == "artifact_ready"
                    && !session_read_only(&r)
                    && r["plan"].is_null()
                    && r["analyzing"] == 0
                {
                    pending_review = review::claim_auto(db, &s)?;
                }
            }
            "set-reviewer-config" => {
                ensure!(!matches!(r["state"].as_str(), Some("merged" | "applied")), "候选已交付");
                session_ref.write_reviewer_config(db, reviewer_config.as_ref())?;
            }
            "set-skip-verification" => {
                let parse_flag = |key: &str| -> Result<Option<bool>> {
                    match b.get(key) {
                        None | Some(Value::Null) => Ok(None),
                        Some(v) => Ok(Some(
                            v.as_bool()
                                .with_context(|| format!("字段 {key} 必须为布尔值"))?,
                        )),
                    }
                };
                let module = parse_flag("module")?;
                let full = parse_flag("full")?;
                let legacy = parse_flag("skip")?;
                ensure!(
                    module.is_some() || full.is_some() || legacy.is_some(),
                    "缺少跳过验证参数"
                );
                ensure!(
                    !matches!(r["state"].as_str(), Some("merged" | "applied" | "deleting")),
                    "会话已交付或正在删除，无法修改跳过验证设置"
                );
                let next_module = module
                    .or(legacy)
                    .unwrap_or(r["skip_module_verification"] == 1);
                let next_full = full
                    .or(legacy)
                    .unwrap_or(r["skip_full_verification"] == 1);
                let enabled_module = module.or(legacy) == Some(true);
                let enabled_full = full.or(legacy) == Some(true);
                let clear_merge_prompt = enabled_full && awaiting_merge_command(&r);
                let current_review = review::current(db, &r)?;
                let rev = r["rev"].as_i64().context("缺少会话版本")?;
                let restore_candidate = if let Some(candidate) = r["candidate"].as_str() {
                    let last_is_full = latest_verification_is_full(db, &s, candidate, rev)?;
                    let matching_enabled = if last_is_full {
                        enabled_full
                    } else {
                        enabled_module
                    };
                    matching_enabled
                        && (matches!(r["state"].as_str(), Some("stopped" | "failed"))
                            || (r["state"] == "paused" && r["question"].is_null()))
                        && !full_test_requested(db, &s, rev)?
                        && review::allows_delivery(&r["state"], &current_review)
                } else {
                    false
                };
                let restore_ready = clear_merge_prompt || restore_candidate;
                db.execute(
                    "UPDATE sessions
                     SET skip_module_verification=?,skip_full_verification=?,
                         question=CASE WHEN ? THEN NULL ELSE question END,
                         state=CASE WHEN ? THEN 'artifact_ready' ELSE state END,
                         error=CASE WHEN ? THEN NULL ELSE error END
                     WHERE id=?",
                    params![
                        i64::from(next_module),
                        i64::from(next_full),
                        clear_merge_prompt,
                        restore_ready,
                        restore_ready,
                        s
                    ],
                )?;
                if restore_ready {
                    pending_review = review::claim_auto(db, &s)?;
                }
            }
            "confirm-discussion" => {
                ensure!(r["analyzing"] == 0 && r["plan"].is_null(), "请查看最新讨论或确认当前计划");
                confirm_discussion(db, &s, b, false)?;
            }
            "plan-discussion" => {
                let source = prepare_plan_from_discussion(db, &r, b, device)?;
                analysis_kind = AnalysisKind::PlanFromDiscussion;
                analysis = Some((id(), source, process::runtime()?));
            }
            "start" => {
                ensure!(r["analyzing"] == 0, "请等待本轮讨论完成");
                let (d, source) = pending_plan(db, &r)?;
                if d.discussion.is_some() {
                    confirm_discussion(db, &s, b, true)?;
                } else {
                    ensure!(b["discussionMessage"].is_null(), "计划已更新，请重新查看");
                }
                let (stopped, created_posts) = install_with_posts(db, &s, &d, source)?;
                stop = stopped;
                for post in created_posts {
                    board_events.push(board::BoardEvent::PostCreated {
                        root: root.clone(),
                        post,
                    });
                }
                if d.verify_existing(&r) {
                    build = Some(CandidateAction::Verify);
                } else {
                    schedule_next = true;
                }
            }
            "stop-analysis" => {
                ensure!(r["analyzing"] == 1, "当前没有进行中的分析");
                if let Some(expected) = b
                    .get("analysis")
                    .filter(|v| !v.is_null() && v.as_str() != Some(""))
                {
                    ensure!(expected == &r["analysis"], "当前分析已更新");
                }
                if session_read_only(&r) {
                    match st.pure_stop(&s) {
                        crate::state::NativeInterruptOutcome::Accepted { displaced_direct } => {
                            if let Some(displaced) = displaced_direct {
                                push_front_native_queue(db, &displaced, None)?;
                            }
                        }
                        crate::state::NativeInterruptOutcome::NotActive(_) => {
                            if let Some(token) = r["analysis"].as_str() {
                                discarded_thread =
                                    coordinator::storage::discard_unconfirmed(db, &s, token)?;
                            }
                            db.execute(
                                "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL WHERE id=?",
                                [&s],
                            )?;
                            clear_stale_native_analysis_state(db, &s)?;
                            stop.push("analysis".to_owned());
                        }
                    }
                } else {
                    db.execute(
                        "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL WHERE id=?",
                        [&s],
                    )?;
                    db.execute("UPDATE messages SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence) WHERE requirement=? AND analysis_state='running'", [&s])?;
                    db.execute(
                        "UPDATE candidate_reviews SET submission=json_set(submission,'$.status','failed')
                         WHERE requirement=? AND rev=? AND candidate=? AND json_extract(submission,'$.status')='pending'",
                        params![s, r["rev"], r["candidate"]],
                    )?;
                    stop.push("analysis".to_owned());
                }
            }
            "stop-task" | "retry" | "new-task-session" => {
                let task = field(b, "task")?;
                let t = one(db, "SELECT * FROM tasks WHERE id=? AND requirement=? AND enabled=1", params![task, s])?;
                if let Some(attempt) = b.get("attempt") {
                    ensure!(attempt == &t["current_attempt"], "任务运行已更新");
                }
                if let Some(a) = t["current_attempt"].as_str() {
                    stop.push(a.to_owned());
                }
                let (state, stage) = if action != "stop-task" {
                    if action == "new-task-session" {
                        ensure!(t["state"] == "resume_failed", "任务没有等待新会话");
                    } else {
                        ensure!(matches!(t["state"].as_str(), Some("failed" | "stopped" | "resume_failed")), "任务无法重试");
                    }
                    reset_watchdog = true;
                    ("waiting", "等待依赖")
                } else {
                    ensure!(matches!(t["state"].as_str(), Some("running" | "waiting" | "sleeping")), "任务已经结束");
                    ("stopped", "已停止")
                };
                board::clear_sleep_state(db, &s, task)?;
                db.execute("UPDATE tasks SET state=?,stage=?,fresh_session=?,error=NULL WHERE id=?", params![state, stage, action == "new-task-session", task])?;
                db.execute("UPDATE sessions SET state='running',error=NULL WHERE id=?", [&s])?;
                schedule_next = true;
            }
            "wake-task" => {
                ensure!(!matches!(r["state"].as_str(), Some("merged" | "applied")), "候选已交付");
                let task_ref = field(b, "task")?.trim();
                ensure!(!task_ref.is_empty(), "缺少目标任务标识");
                let normalized_ref = board::normalize_key(task_ref).ok().flatten();
                let t = rows(
                    db,
                    "SELECT * FROM tasks WHERE requirement=?1 AND enabled=1 AND (id=?2 OR plan_key=?3) ORDER BY (id=?2) DESC LIMIT 1",
                    params![s, task_ref, normalized_ref.as_deref().unwrap_or(task_ref)],
                )?
                .pop()
                .context("任务不存在或已停用")?;
                let task_id = field(&t, "id")?.to_owned();
                let task_key = field(&t, "plan_key")?.to_owned();
                let task_state = field(&t, "state")?;
                let note = match b.get("note") {
                    None | Some(Value::Null) => None,
                    Some(v) => {
                        let text = v.as_str().context("字段 note 必须为字符串")?.trim();
                        (!text.is_empty()).then(|| text.to_owned())
                    }
                };
                match task_state {
                    "sleeping" | "artifact_ready" | "waiting" => {
                        if task_state == "artifact_ready" {
                            ensure!(
                                r["candidate"].is_null() && !st.is_busy(&s, "candidate"),
                                "候选已进入合成阶段，请通过对话发起返修"
                            );
                        }
                        board::record_manual_wake(db, &s, &task_id)?;
                        match task_state {
                            "sleeping" => {
                                db.execute(
                                    "UPDATE tasks SET state='waiting',stage='等待人工唤醒',error=NULL WHERE id=?",
                                    [&task_id],
                                )?;
                                board_events.push(board::BoardEvent::SleepStateCleared {
                                    root: root.clone(),
                                    requirement: s.clone(),
                                    task_id: task_id.clone(),
                                });
                            }
                            "artifact_ready" => {
                                db.execute(
                                    "UPDATE tasks SET state='waiting',stage='等待人工返工',error=NULL WHERE id=?",
                                    [&task_id],
                                )?;
                                board::invalidate_ready_downstream_tasks(db, &s, &task_id)?;
                            }
                            _ => {}
                        }
                        db.execute(
                            "UPDATE sessions SET state='running',error=NULL WHERE id=?",
                            [&s],
                        )?;
                        schedule_next = true;
                        reset_watchdog = true;
                    }
                    "running" => {}
                    _ => bail!("任务当前状态不可唤醒，请使用重试操作"),
                }
                if let Some(note_body) = note {
                    let post = board::create_post(
                        db,
                        &board::BoardPostInput {
                            requirement: s.clone(),
                            rev: None,
                            author_kind: board::BoardAuthorKind::User,
                            author_task_id: None,
                            author_key: String::new(),
                            author_attempt: None,
                            kind: board::BoardPostKind::Notice,
                            body: note_body,
                            mentions: vec![task_key],
                            reply_to: None,
                            supersedes: None,
                            pinned: false,
                        },
                        &st.board_limits(),
                    )?;
                    response_board_post = Some(post.clone());
                    board_events.push(board::BoardEvent::PostCreated {
                        root: root.clone(),
                        post,
                    });
                }
                response_woken_task = Some(task_id);
            }
            "stop" | "pause" => {
                ensure!(!matches!(r["state"].as_str(), Some("merged" | "applied")), "候选已交付");
                db.execute("UPDATE sessions SET state=?,analysis=NULL,analyzing=0,analysis_started_at=NULL,plan=NULL,question=CASE WHEN ? THEN NULL ELSE question END WHERE id=?", params![if action == "pause" { "paused" } else { "stopped" }, awaiting_merge_command(&r), s])?;
                if action == "pause" {
                    db.execute("UPDATE messages SET analysis_state='queued',delivery_seq=(SELECT n+1 FROM sequence) WHERE requirement=? AND analysis_state='running'", [&s])?;
                    db.execute("UPDATE tasks SET state='stopped',stage='已停止' WHERE requirement=? AND enabled=1 AND state IN ('waiting','running')", [&s])?;
                } else {
                    db.execute("UPDATE messages SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence) WHERE requirement=? AND analysis_state IS NOT NULL", [&s])?;
                    let sleeping_ids: Vec<String> = db
                        .prepare("SELECT id FROM tasks WHERE requirement=? AND enabled=1 AND state='sleeping'")?
                        .query_map([&s], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    for tid in sleeping_ids {
                        board::clear_sleep_state(db, &s, &tid)?;
                    }
                    db.execute("UPDATE tasks SET state='stopped',stage='已停止' WHERE requirement=? AND enabled=1 AND state IN ('waiting','running','sleeping')", [&s])?;
                }
                reset_watchdog = true;
                st.cancel(&s, None);
            }
            "verify" if r["candidate"].is_string() && matches!(r["state"].as_str(), Some("artifact_ready" | "failed" | "stopped" | "paused" | "delivery_interrupted")) => {
                review::require_processed(db, &r)?;
                build = Some(CandidateAction::Verify);
            }
            "review" => {
                if let Some(rev) = b.get("rev").filter(|v| !v.is_null()) {
                    ensure!(rev.as_i64().is_some_and(|v| r["rev"] == v), "会话版本已更新");
                }
                if let Some(candidate) = b.get("candidate").filter(|v| !v.is_null()) {
                    ensure!(candidate == &r["candidate"], "候选已更新，请重新确认");
                }
                pending_review = Some(review::claim_manual(db, &r)?);
                stop.push("candidate-review".to_owned());
            }
            "stop-review" => {
                if let Some(rev) = b.get("rev").filter(|v| !v.is_null()) {
                    ensure!(rev.as_i64().is_some_and(|v| r["rev"] == v), "会话版本已更新");
                }
                let expected_version = match b.get("candidateVersion") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_str().context("字段 candidateVersion 无效")?),
                };
                review::stop_running(db, &r, expected_version)?;
                stop.push("candidate-review".to_owned());
            }
            "simplify" => {
                ensure!(b["candidate"] == r["candidate"] && b["rev"] == r["rev"], "候选已更新，请重新确认");
                pending_simplification = Some(delivery::reserve_simplification(st, db, &root, &s, &r)?);
            }
            "resume" if r["candidate"].is_string() && matches!(r["state"].as_str(), Some("failed" | "stopped" | "paused" | "delivery_interrupted")) => {
                let candidate = field(&r, "candidate")?;
                if r["state"] == "delivery_interrupted" {
                    let branch = r["branch"].as_str().unwrap_or("");
                    let meta = refresh_meta(st, &root)?;
                    if !branch.is_empty()
                        && meta["branch"].as_str() == Some(branch)
                        && let Some(head) = meta["head"].as_str().filter(|h| !h.is_empty())
                        && let Some(delivered_commit) = delivery::delivered_commit_on_head(
                            db,
                            Path::new(&root),
                            &s,
                            head,
                            candidate,
                        )?
                    {
                        db.execute(
                            "UPDATE sessions SET state='merged',error=NULL,question=NULL,candidate=?,base=coalesce(?,base) WHERE id=?",
                            params![delivered_commit.sha, delivered_commit.base, s],
                        )?;
                        delivered = true;
                    }
                }
                if !delivered {
                    let rev = r["rev"].as_i64().context("缺少会话版本")?;
                    let review = review::current(db, &r)?;
                    let needs_full = awaiting_merge_command(&r)
                        || latest_verification_is_full(db, &s, candidate, rev)?;
                    let skip_matches = if needs_full {
                        r["skip_full_verification"] == 1
                    } else {
                        r["skip_module_verification"] == 1
                    };
                    if skip_matches
                        && !full_test_requested(db, &s, rev)?
                        && review::allows_delivery(&r["state"], &review)
                    {
                        db.execute(
                            "UPDATE sessions SET state='artifact_ready',error=NULL,question=NULL WHERE id=?",
                            [&s],
                        )?;
                        pending_review = review::claim_auto(db, &s)?;
                    } else {
                        build = Some(CandidateAction::Resume);
                    }
                }
            }
            "resume" => {
                ensure!(can_resume_tasks(db, &s)?, "请先为暂停的任务选择重试恢复或新开会话");
                db.execute("UPDATE tasks SET state='waiting',stage='等待依赖' WHERE requirement=? AND enabled=1 AND state='stopped'", [&s])?;
                db.execute("UPDATE sessions SET state='running',error=NULL WHERE id=?", [&s])?;
                reset_watchdog = true;
                schedule_next = true;
            }
            "resolve" if r["state"] == "integration_conflict" => {
                queued_delivery = Some(delivery::Checks::Resolve);
            }
            "rebase" | "resolve" => {
                review::require_processed(db, &r)?;
                ensure!(r["branch"] == meta["branch"] && !field(&meta, "branch")?.is_empty(), "目标分支已切换");
                ensure!(matches!(r["state"].as_str(), Some("failed" | "artifact_ready")), "当前不能重建候选");
                if action == "rebase" {
                    field(&r, "candidate")?;
                    build = Some(CandidateAction::Rebase { head: field(&meta, "head")?.to_owned() });
                } else {
                    build = Some(CandidateAction::Resolve);
                }
            }
            "merge" => queued_delivery = Some(delivery::Checks::Standard(false)),
            "apply" => {
                db.execute("UPDATE sessions SET state='applied' WHERE id=?", [&s])?;
                delivered = true;
            }
            _ => bail!("未知仓库操作 {action}"),
        }
        if let Some((token, _, _)) = &analysis {
            db.execute("UPDATE sessions SET analyzing=1,analysis=?,analysis_started_at=?,error=NULL WHERE id=?",
                params![token, now(), s])?;
        }
        if let Some(checks) = queued_delivery.take() {
            pending_delivery = Some(delivery::reserve(st, db, &root, &s, &r, checks)?);
        }
        if !request_id.is_empty() {
            db.execute("INSERT INTO receipts VALUES(?,?,?)", params![request_id, b.to_string(), s])?;
        }
        Ok(())
    })?;
    if let Some(delivery) = pending_delivery {
        delivery.start();
    }
    if let Some(simplification) = pending_simplification {
        simplification.start();
    }
    for handle in consumed {
        crate::uploads::unlink(st, &handle);
    }
    for k in stop {
        st.cancel(&s, Some(&k));
    }
    coordinator::cleanup(st, discarded_thread);
    let newly_submitted = matches!(analysis_kind, AnalysisKind::ReviewFindings(_));
    if let Some((token, source, runtime)) = analysis {
        coordinator::analyze(
            st,
            &runtime,
            s.clone(),
            root.clone(),
            token,
            source,
            analysis_kind,
        )
    }
    if let Some(action) = build {
        candidate(st, &root, &s, action)?
    }
    if let Some(run) = pending_review {
        run.spawn(st, &root, &s);
    }
    if delivered {
        cleanup_delivery(st, &root, &s, None)?;
    }
    drop(guard);
    if reset_watchdog {
        st.watchdog.reset_session(&s);
    }
    for event in board_events {
        st.emit_board_event(event);
    }
    if action == "resume" || schedule_next {
        next_pending_analysis(st, &s, &root)?;
    }
    if delivered {
        refresh_meta(st, &root)?;
    }
    if schedule_next {
        schedule(st, &root, &s)?;
        st.watchdog.ensure_started(st);
    }
    let mut next = snapshot_response(st, &root, b, device.is_some())?;
    next["requirement"] = json!(s);
    if action == "submit-findings" {
        next["submission"] = json!(if newly_submitted {
            "submitted"
        } else {
            "alreadySubmitted"
        });
    }
    if let Some(post) = response_board_post {
        next["post"] = serde_json::to_value(post)?;
    }
    if let Some(task_id) = response_woken_task {
        next["task"] = json!(task_id);
    }
    if let Some(recalled) = response_recalled {
        next["recalled"] = serde_json::to_value(recalled)?;
    }
    Ok(next)
}

#[cfg(test)]
mod board_readonly_route_tests {
    use super::*;

    #[test]
    fn desktop_coordinator_rejects_board_post_and_board_pin() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("repo").to_string_lossy().into_owned();
        let st = State::open(&tmp.path().join("state"))?;
        st.repos
            .lock()
            .expect("repos lock")
            .insert(root.clone(), json!({"root": root, "branch": "main"}));

        let seeded = st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only) VALUES
                 ('s1',?,'主会话','running',1,'main','base',0),
                 ('s_ro',?,'原生对话','draft',1,'main','base',1)",
                [&root, &root],
            )?;
            board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s1".into(),
                    rev: Some(1),
                    author_kind: board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Contract,
                    body: "活跃契约".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &st.board_limits(),
            )
        })?;

        let req_id = id();
        let post_err = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s1",
                "action": "board-post",
                "kind": "notice",
                "body": "用户侧发帖应被拒绝",
                "id": req_id
            }),
        )
        .unwrap_err();
        assert_eq!(post_err.to_string(), "未知仓库操作 board-post");

        let pin_err = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s1",
                "action": "board-pin",
                "postId": seeded.id,
                "pinned": true
            }),
        )
        .unwrap_err();
        assert_eq!(pin_err.to_string(), "未知仓库操作 board-pin");

        for action in ["board-post", "board-pin"] {
            let ro_err = request(
                &st,
                "/coordinator",
                &json!({
                    "root": root,
                    "requirement": "s_ro",
                    "action": action,
                    "kind": "notice",
                    "body": "native direct",
                    "postId": seeded.id,
                    "pinned": true
                }),
            )
            .unwrap_err();
            assert_eq!(ro_err.to_string(), format!("未知仓库操作 {action}"));
        }

        st.read(|db| {
            let posts = board::list_all_posts(db, "s1")?;
            assert_eq!(posts.len(), 1);
            assert_eq!(posts[0].id, seeded.id);
            assert!(!posts[0].pinned);
            let receipt_exists: bool = db
                .prepare("SELECT 1 FROM receipts WHERE id=?")?
                .exists([&req_id])?;
            assert!(!receipt_exists);
            Ok(())
        })
    }
}

#[cfg(test)]
mod restart_sleeping_resume_tests {
    use super::*;
    use std::time::Duration;

    fn init_temp_git_repo(repo_dir: &Path) -> Result<String> {
        fs::create_dir_all(repo_dir)?;
        git(repo_dir, &["init", "-b", "main"])?;
        fs::write(repo_dir.join("README.md"), "hello\n")?;
        git(repo_dir, &["add", "."])?;
        git(
            repo_dir,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
        )?;
        git(repo_dir, &["rev-parse", "HEAD"])
    }

    fn setup_mock_repo_state() -> Result<(tempfile::TempDir, String, String, Arc<State>)> {
        let tmp = tempfile::tempdir()?;
        let repo_dir = tmp.path().join("repo");
        let base = init_temp_git_repo(&repo_dir)?;
        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let runner = &mut Arc::get_mut(&mut st)
                .expect("fresh state is unique")
                .agent;
            runner.mock_session = Some(Box::new(|_, _, _, _, _, _, _| Ok("任务完成".to_owned())));
            runner.mock_models = Some(json!([{
                "model": "fixture-worker",
                "displayName": "Worker",
                "hidden": false,
                "isDefault": true,
                "defaultReasoningEffort": "low",
                "inputModalities": ["text", "image"],
                "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "Low"}]
            }]));
        }
        let opened = request(&st, "/open", &json!({"path": repo_dir}))?;
        let root = field(&opened["repo"], "root")?.to_owned();
        Ok((tmp, root, base, st))
    }

    fn seed_sleeping_session(
        st: &Arc<State>,
        root: &str,
        base: &str,
        sid: &str,
        session_state: &str,
        error: Option<&str>,
    ) -> Result<()> {
        let limits = st.board_limits();
        st.write(root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,error,skip_module_verification,skip_full_verification)
                 VALUES(?1,?2,'sleep recovery',?3,1,'main',?4,?5,1,1)",
                params![sid, root, session_state, base, error],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','继续协作')",
                [sid],
            )?;
            let src = db.last_insert_rowid();
            let def = json!({
                "key": "worker-sleep",
                "title": "休眠任务",
                "delivery": "读取契约并完成",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            })
            .to_string();
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,stage,enabled)
                 VALUES(?1,?2,?3,'worker-sleep',?4,0,'sleeping','等待公告板回复',1)",
                params![format!("{sid}-sleep"), sid, src, def],
            )?;
            board::record_sleep_intent(
                db,
                &board::BoardSleepInput {
                    requirement: sid.into(),
                    task_id: format!("{sid}-sleep"),
                    after_post_id: Some(0),
                    reason: "等待契约更新".into(),
                    wait_for: vec!["coordinator".into()],
                },
            )?;
            board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: sid.into(),
                    rev: Some(1),
                    author_kind: board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Decision,
                    body: "契约已确认，可以继续".into(),
                    mentions: vec!["worker-sleep".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            Ok(())
        })
    }

    #[test]
    fn resume_on_stopped_sleeping_session_resets_watchdog_and_wakes_missed_posts() -> Result<()> {
        let (_tmp, root, base, st) = setup_mock_repo_state()?;
        seed_sleeping_session(
            &st,
            &root,
            &base,
            "s_stopped",
            "stopped",
            Some("Watchdog L3 已暂停会话：历史异常"),
        )?;

        let before = snapshots::snapshot(&st, &root)?;
        let req_before = before["requirements"]
            .as_array()
            .context("requirements")?
            .iter()
            .find(|r| r["id"] == "s_stopped")
            .context("s_stopped before resume")?;
        assert_eq!(req_before["sleepingCount"], 1);
        assert_eq!(req_before["restartSleepingRecovery"], true);

        let after = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_stopped", "action": "resume"}),
        )?;
        assert!(
            st.watchdog.is_background_running(),
            "resume must arm Watchdog background scan"
        );
        let req_after = after["requirements"]
            .as_array()
            .context("requirements")?
            .iter()
            .find(|r| r["id"] == "s_stopped")
            .context("s_stopped after resume")?;
        assert_eq!(req_after["restartSleepingRecovery"], false);
        assert!(req_after["error"].is_null());

        assert!(st.drain_timeout("s_stopped", Duration::from_secs(15)));
        st.read(|db| {
            assert_eq!(session(db, "s_stopped")?["state"], "completed");
            let task_state: String = db.query_row(
                "SELECT state FROM tasks WHERE id='s_stopped-sleep'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(task_state, "artifact_ready");
            Ok(())
        })
    }

    #[test]
    fn recover_task_sessions_wakes_missed_posts_and_arms_watchdog() -> Result<()> {
        let (_tmp, root, base, st) = setup_mock_repo_state()?;
        seed_sleeping_session(&st, &root, &base, "s_recover", "running", None)?;

        worker::recover_task_sessions(&st)?;
        assert!(
            st.watchdog.is_background_running(),
            "recover_task_sessions must arm Watchdog for sleeping sessions"
        );
        assert!(st.drain_timeout("s_recover", Duration::from_secs(15)));
        st.read(|db| {
            assert_eq!(session(db, "s_recover")?["state"], "completed");
            let task_state: String = db.query_row(
                "SELECT state FROM tasks WHERE id='s_recover-sleep'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(task_state, "artifact_ready");
            Ok(())
        })
    }
}
