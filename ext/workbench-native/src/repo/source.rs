use super::*;
use std::path::Component;

fn parse_optional_requirement(body: &Value) -> Result<Option<&str>> {
    match body.get("requirement") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let s = v.as_str().context("字段 requirement 无效")?.trim();
            Ok((!s.is_empty()).then_some(s))
        }
    }
}

fn resolve_registered_root(st: &State, raw_root: &str) -> Result<String> {
    let trimmed = raw_root.trim();
    ensure!(!trimmed.is_empty(), "缺少字段 root");
    let raw_path = Path::new(trimmed);
    ensure!(raw_path.is_absolute(), "仓库根目录必须是绝对路径");

    let lookup_exact = |candidate: &str| -> Result<Option<String>> {
        st.read_snapshot(|db| {
            Ok(db
                .query_row(
                    "SELECT root FROM listed_projects WHERE root = ?",
                    [candidate],
                    |r| r.get::<_, String>(0),
                )
                .optional()?)
        })
    };

    let mut resolved = lookup_exact(trimmed)?;
    let top = project::git(raw_path, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("无法定位仓库 {trimmed}"))?;
    let canon_input =
        fs::canonicalize(raw_path).with_context(|| format!("无法访问仓库根目录 {trimmed}"))?;
    let canon_top = fs::canonicalize(&top).with_context(|| format!("无法访问仓库根目录 {top}"))?;
    ensure!(canon_input == canon_top, "请选择仓库根目录");

    if resolved.is_none() {
        resolved = lookup_exact(&top)?;
    }
    if resolved.is_none() {
        let all_listed: Vec<String> = st.read_snapshot(|db| {
            let mut stmt = db.prepare("SELECT root FROM listed_projects ORDER BY root")?;
            let roots = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(roots)
        })?;
        resolved = all_listed
            .into_iter()
            .find(|entry| fs::canonicalize(entry).ok().as_ref() == Some(&canon_top));
    }

    resolved.context("仓库不在桌面列表中")
}

fn normalize_relative_source_path(raw: &str, for_write: bool) -> Result<String> {
    diff::validate_file_path(raw)?;
    let normalized = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_str().context("无效的仓库相对路径")?;
                ensure!(!s.is_empty(), "文件路径无效");
                if for_write {
                    ensure!(!s.eq_ignore_ascii_case(".git"), "禁止直接修改 .git 目录");
                }
                parts.push(s);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("需要仓库内的相对路径: {raw}");
            }
        }
    }
    ensure!(!parts.is_empty(), "文件路径无效");
    Ok(parts.join("/"))
}

fn valid_candidate_worktree(root: &Path, dir_raw: &str) -> Option<PathBuf> {
    let trimmed = dir_raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let dir = Path::new(trimmed);
    if !dir.is_absolute() || !dir.is_dir() {
        return None;
    }
    let canon_root = fs::canonicalize(root).ok()?;
    let canon_dir = fs::canonicalize(dir).ok()?;
    if canon_dir == canon_root {
        return None;
    }
    let top = project::git(dir, &["rev-parse", "--show-toplevel"]).ok()?;
    if fs::canonicalize(top).ok()? != canon_dir {
        return None;
    }
    let root_common = project::git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()?;
    let dir_common = project::git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()?;
    if fs::canonicalize(root_common).ok()? != fs::canonicalize(dir_common).ok()? {
        return None;
    }
    Some(dir.to_path_buf())
}

fn effective_session_state<'a>(st: &State, rid: &str, r: &'a Value) -> &'a str {
    let raw_state = r["state"].as_str().unwrap_or("");
    let analyzing = r["analyzing"].as_i64().unwrap_or(0) != 0;
    if matches!(raw_state, "handed_off" | "handing_off") {
        raw_state
    } else if st.is_busy(rid, "candidate") && !matches!(raw_state, "delivering" | "deleting") {
        "building"
    } else if analyzing {
        "planning"
    } else {
        raw_state
    }
}

fn is_write_forbidden_state(state: &str) -> bool {
    matches!(
        state,
        "planning"
            | "running"
            | "building"
            | "delivering"
            | "deleting"
            | "handing_off"
            | "handed_off"
    )
}

fn write_sandboxed_source_file(base_dir: &Path, norm_path: &str, content: &str) -> Result<PathBuf> {
    ensure!(base_dir.is_absolute(), "仓库根目录必须是绝对路径");
    ensure!(
        content.len() as u64 <= files::MAX_SOURCE_READ_BYTES,
        "源码文件超过 2 MiB 上限: {norm_path}"
    );
    let top = project::git(base_dir, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("无法定位仓库 {}", base_dir.display()))?;
    let canon_base = fs::canonicalize(base_dir)?;
    ensure!(fs::canonicalize(top)? == canon_base, "请选择仓库根目录");

    let rel = Path::new(norm_path);
    let mut cur = canon_base.clone();
    if let Some(parent_rel) = rel.parent()
        && !parent_rel.as_os_str().is_empty()
    {
        for comp in parent_rel.components() {
            let Component::Normal(seg) = comp else {
                bail!("需要仓库内的相对路径: {norm_path}");
            };
            cur.push(seg);
            if let Ok(meta) = fs::symlink_metadata(&cur) {
                if meta.file_type().is_symlink() {
                    let resolved = fs::canonicalize(&cur)?;
                    ensure!(
                        resolved.starts_with(&canon_base),
                        "路径位于仓库外: {norm_path}"
                    );
                    ensure!(resolved.is_dir(), "父路径不是目录: {norm_path}");
                } else {
                    ensure!(meta.is_dir(), "父路径不是目录: {norm_path}");
                }
            }
        }
        fs::create_dir_all(&cur).with_context(|| format!("无法创建目录 {}", cur.display()))?;
        let canon_parent = fs::canonicalize(&cur)?;
        ensure!(
            canon_parent.starts_with(&canon_base),
            "路径位于仓库外: {norm_path}"
        );
    }

    let file_name = rel.file_name().context("文件路径无效")?;
    let target = cur.join(file_name);
    if let Ok(meta) = fs::symlink_metadata(&target) {
        ensure!(!meta.is_dir(), "不是普通文件: {norm_path}");
        if meta.file_type().is_symlink() {
            let resolved = fs::canonicalize(&target)
                .with_context(|| format!("无法解析符号链接 {norm_path}"))?;
            ensure!(
                resolved.starts_with(&canon_base),
                "路径位于仓库外: {norm_path}"
            );
            ensure!(
                !fs::metadata(&resolved)?.is_dir(),
                "不是普通文件: {norm_path}"
            );
        }
    }
    fs::write(&target, content).with_context(|| format!("无法写入源码文件 {norm_path}"))?;
    Ok(target)
}

fn resolve_candidate_target(registered_root: &str, r: &Value) -> Option<(PathBuf, String)> {
    let cand_sha = r["candidate"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let cand_dir = r["dir"]
        .as_str()
        .and_then(|d| valid_candidate_worktree(Path::new(registered_root), d))?;
    Some((cand_dir, cand_sha))
}

fn candidate_worktree_writable(cand_dir: &Path, cand_sha: &str) -> bool {
    project::git(cand_dir, &["rev-parse", "HEAD"])
        .ok()
        .as_deref()
        == Some(cand_sha)
        && project::git(cand_dir, &["ls-files", "-u"]).is_ok_and(|out| out.trim().is_empty())
}

pub(crate) fn source_read(st: &Arc<State>, body: &Value, _device: Option<&str>) -> Result<Value> {
    let raw_root = field(body, "root")?;
    let raw_path = field(body, "path")?;
    let requirement = parse_optional_requirement(body)?;
    let registered_root = resolve_registered_root(st, raw_root)?;
    let norm_path = normalize_relative_source_path(raw_path, false)?;

    let Some(rid) = requirement else {
        let content = files::read_source_file(Path::new(&registered_root), Path::new(&norm_path))?;
        return Ok(json!({
            "content": content,
            "target": "workspace",
            "writable": true,
        }));
    };

    let r = st.read_snapshot(|db| {
        let r = session(db, rid).context("会话不存在")?;
        ensure!(r["root"] == registered_root, "会话不属于此仓库");
        Ok(r)
    })?;

    let state = effective_session_state(st, rid, &r);
    let writable = !is_write_forbidden_state(state);

    if !matches!(state, "running" | "building" | "delivering" | "deleting")
        && let Some((cand_dir, cand_sha)) = resolve_candidate_target(&registered_root, &r)
    {
        let content = files::read_source_file(&cand_dir, Path::new(&norm_path))?;
        let cand_writable = writable && candidate_worktree_writable(&cand_dir, &cand_sha);
        return Ok(json!({
            "content": content,
            "target": "candidate",
            "writable": cand_writable,
        }));
    }

    let content = files::read_source_file(Path::new(&registered_root), Path::new(&norm_path))?;
    Ok(json!({
        "content": content,
        "target": "workspace",
        "writable": writable,
    }))
}

pub(crate) fn source_write(st: &Arc<State>, body: &Value, _device: Option<&str>) -> Result<Value> {
    let raw_root = field(body, "root")?;
    let raw_path = field(body, "path")?;
    let content = field(body, "content")?;
    ensure!(
        content.len() as u64 <= files::MAX_SOURCE_READ_BYTES,
        "源码文件超过 2 MiB 上限: {raw_path}"
    );
    let requirement = parse_optional_requirement(body)?;
    let registered_root = resolve_registered_root(st, raw_root)?;
    let norm_path = normalize_relative_source_path(raw_path, true)?;

    let session_gate = requirement.map(|rid| st.gate("session", rid));
    let _session_guard = session_gate
        .as_ref()
        .map(|g| g.lock().expect("session lock poisoned"));

    let candidate_target = if let Some(rid) = requirement {
        let r = st.read(|db| {
            let r = session(db, rid).context("会话不存在")?;
            ensure!(r["root"] == registered_root, "会话不属于此仓库");
            Ok(r)
        })?;
        let state = effective_session_state(st, rid, &r);
        ensure!(
            !is_write_forbidden_state(state),
            "当前会话正忙或处于锁定状态 ({state})，暂不可直接修改源码"
        );
        resolve_candidate_target(&registered_root, &r).map(|(dir, sha)| (rid, dir, sha, r))
    } else {
        None
    };

    if let Some((rid, cand_dir, old_sha, r)) = candidate_target {
        let head_before = project::git(&cand_dir, &["rev-parse", "HEAD"])?;
        ensure!(
            head_before == old_sha,
            "候选工作区 HEAD 已改变，请刷新后重试"
        );
        ensure!(
            project::git(&cand_dir, &["ls-files", "-u"])?
                .trim()
                .is_empty(),
            "候选工作区存在未解决的合并冲突，暂不可直接修改源码"
        );
        write_sandboxed_source_file(&cand_dir, &norm_path, content)?;
        let status = project::git(
            &cand_dir,
            &[
                "--literal-pathspecs",
                "status",
                "--porcelain=v1",
                "-z",
                "--",
                &norm_path,
            ],
        )?;
        let new_sha = if !status.is_empty() {
            project::git(&cand_dir, &["--literal-pathspecs", "add", "--", &norm_path])?;
            let staged = project::git(
                &cand_dir,
                &[
                    "--literal-pathspecs",
                    "diff",
                    "--cached",
                    "--name-only",
                    "--",
                    &norm_path,
                ],
            )?;
            if !staged.trim().is_empty() {
                let commit_msg = format!("Manual edit: {norm_path}");
                project::git(&cand_dir, &["commit", "-m", &commit_msg])?;
                project::git(&cand_dir, &["rev-parse", "HEAD"])?
            } else {
                old_sha.clone()
            }
        } else {
            old_sha.clone()
        };

        if new_sha != old_sha {
            let rev = r["rev"].as_i64().unwrap_or(0);
            let dir_str = r["dir"].as_str().unwrap_or_default();
            let build_attempt = r["candidate_run"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|run| format!("build:{run}"));
            st.write(&registered_root, |db| {
                db.execute(
                    "UPDATE timeline
                     SET event = json_remove(
                         json_set(event, '$.passed', json('false'), '$.status', 'unverified'),
                         '$.signature'
                     )
                     WHERE requirement = ?1
                       AND json_extract(event, '$.kind') = 'verification'
                       AND json_extract(event, '$.candidate') = ?2
                       AND coalesce(json_extract(event, '$.passed'), 0) != 0",
                    params![rid, old_sha],
                )?;
                db.execute(
                    "DELETE FROM timeline
                     WHERE requirement = ?1
                       AND json_extract(event, '$.kind') = 'candidate_typecheck'
                       AND json_extract(event, '$.candidate') = ?2",
                    params![rid, old_sha],
                )?;
                db.execute(
                    "UPDATE sessions
                     SET candidate = ?1,
                         state = 'artifact_ready',
                         error = NULL,
                         question = CASE
                             WHEN json_extract(question, '$.mergeCandidate') IS NOT NULL THEN NULL
                             ELSE question
                         END
                     WHERE id = ?2",
                    params![new_sha, rid],
                )?;
                db.execute(
                    "UPDATE worktrees SET artifact = ?1 WHERE requirement = ?2 AND dir = ?3",
                    params![new_sha, rid, dir_str],
                )?;
                log(
                    db,
                    rid,
                    None,
                    build_attempt.as_deref(),
                    &json!({
                        "kind": "stage",
                        "text": format!("已手动编辑候选文件：{norm_path}，待重新验证"),
                        "candidate": new_sha,
                        "rev": rev,
                    }),
                )?;
                log(
                    db,
                    rid,
                    None,
                    build_attempt.as_deref(),
                    &json!({
                        "kind": "verification",
                        "candidate": new_sha,
                        "rev": rev,
                        "passed": false,
                        "status": "unverified",
                        "complete": false,
                        "full": false,
                    }),
                )?;
                Ok(())
            })?;
            st.notify("attention");
        } else {
            st.notify(&registered_root);
        }

        return Ok(json!({
            "ok": true,
            "target": "candidate",
            "candidate": new_sha,
        }));
    }

    write_sandboxed_source_file(Path::new(&registered_root), &norm_path, content)?;
    let _ = refresh_meta(st, &registered_root);
    st.write(&registered_root, |_| Ok(()))?;
    Ok(json!({
        "ok": true,
        "target": "workspace",
        "candidate": Value::Null,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_registered_repo() -> Result<(
        tempfile::TempDir,
        tempfile::TempDir,
        Arc<State>,
        String,
        String,
    )> {
        let state_dir = tempfile::tempdir()?;
        let repo_dir = tempfile::tempdir()?;
        let st = State::open(state_dir.path())?;
        project::git(repo_dir.path(), &["init", "-b", "main"])?;
        fs::create_dir_all(repo_dir.path().join("src"))?;
        fs::write(
            repo_dir.path().join("src/lib.rs"),
            "pub fn answer() -> u32 {\n    41\n}\n",
        )?;
        project::git(repo_dir.path(), &["add", "src/lib.rs"])?;
        project::git(repo_dir.path(), &["commit", "-m", "initial"])?;
        let base_sha = project::git(repo_dir.path(), &["rev-parse", "HEAD"])?;
        let raw_root = repo_dir.path().to_string_lossy().into_owned();
        crate::repo::request(&st, "/open", &json!({ "path": raw_root }))?;
        let registered_root = st.read(|db| {
            Ok(
                db.query_row("SELECT root FROM listed_projects LIMIT 1", [], |r| {
                    r.get::<_, String>(0)
                })?,
            )
        })?;
        Ok((state_dir, repo_dir, st, registered_root, base_sha))
    }

    #[test]
    fn source_read_and_write_reject_unregistered_roots_traversal_and_oversized_files() -> Result<()>
    {
        let (_state_dir, repo_dir, st, root, _base_sha) = setup_registered_repo()?;
        let outside_dir = tempfile::tempdir()?;
        fs::write(outside_dir.path().join("secret.txt"), "secret\n")?;
        project::git(outside_dir.path(), &["init", "-b", "main"])?;

        // Unregistered root must be rejected.
        let unreg = outside_dir.path().to_string_lossy().into_owned();
        assert!(
            crate::bridge::dispatch(
                &st,
                "/source/read",
                &json!({ "root": unreg, "path": "secret.txt" }),
                None,
            )
            .is_err()
        );
        assert!(
            crate::bridge::dispatch(
                &st,
                "/source/write",
                &json!({ "root": unreg, "path": "secret.txt", "content": "hacked" }),
                None,
            )
            .is_err()
        );

        // Path traversal, absolute paths, and .git modifications must be rejected.
        for bad_path in [
            "",
            ".",
            "../secret.txt",
            "..\\secret.txt",
            "src/../../secret.txt",
            "/etc/passwd",
            "\\Windows\\win.ini",
        ] {
            assert!(
                crate::bridge::dispatch(
                    &st,
                    "/source/read",
                    &json!({ "root": root, "path": bad_path }),
                    None,
                )
                .is_err(),
                "expected /source/read to reject {bad_path:?}"
            );
            assert!(
                crate::bridge::dispatch(
                    &st,
                    "/source/write",
                    &json!({ "root": root, "path": bad_path, "content": "x" }),
                    None,
                )
                .is_err(),
                "expected /source/write to reject {bad_path:?}"
            );
        }
        assert!(
            crate::bridge::dispatch(
                &st,
                "/source/write",
                &json!({ "root": root, "path": ".git/config", "content": "x" }),
                None,
            )
            .is_err()
        );

        // Oversized (> 2 MiB) read and write must be rejected.
        let oversized = "a".repeat(2 * 1024 * 1024 + 1);
        assert!(
            crate::bridge::dispatch(
                &st,
                "/source/write",
                &json!({ "root": root, "path": "src/lib.rs", "content": oversized }),
                None,
            )
            .is_err()
        );
        fs::write(repo_dir.path().join("src/huge.txt"), oversized.as_bytes())?;
        assert!(
            crate::bridge::dispatch(
                &st,
                "/source/read",
                &json!({ "root": root, "path": "src/huge.txt" }),
                None,
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn source_write_commits_candidate_updates_sha_and_invalidates_cached_verification() -> Result<()>
    {
        let (_state_dir, repo_dir, st, root, base_sha) = setup_registered_repo()?;
        let wt_parent = tempfile::tempdir()?;
        let cand_dir = wt_parent.path().join("cand-1");
        let cand_dir_str = cand_dir.to_string_lossy().into_owned();
        project::git(
            Path::new(&root),
            &["worktree", "add", "--detach", &cand_dir_str, &base_sha],
        )?;
        fs::write(
            cand_dir.join("src/lib.rs"),
            "pub fn answer() -> u32 {\n    42\n}\n",
        )?;
        project::git(&cand_dir, &["add", "src/lib.rs"])?;
        project::git(&cand_dir, &["commit", "-m", "candidate v1"])?;
        let old_sha = project::git(&cand_dir, &["rev-parse", "HEAD"])?;

        st.write(&root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate,dir,candidate_run)
                 VALUES('req-1',?,'测试候选直改','artifact_ready',1,'main',?,?,?,'run-1')",
                params![root, base_sha, old_sha, cand_dir_str],
            )?;
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base,artifact)
                 VALUES('run-1','req-1',?,?,?)",
                params![cand_dir_str, base_sha, old_sha],
            )?;
            log(
                db,
                "req-1",
                None,
                Some("build:run-1"),
                &json!({
                    "kind": "verification",
                    "candidate": old_sha,
                    "rev": 1,
                    "passed": true,
                    "status": "passed",
                    "command": "cargo test",
                    "complete": true,
                    "full": true,
                }),
            )?;
            log(
                db,
                "req-1",
                None,
                Some("build:run-1"),
                &json!({
                    "kind": "candidate_typecheck",
                    "reportVersion": 1,
                    "app": "",
                    "candidate": old_sha,
                }),
            )?;
            Ok(())
        })?;

        // /source/read reads from candidate worktree (not workspace 41).
        let read_cand = crate::bridge::dispatch(
            &st,
            "/source/read",
            &json!({ "root": root, "requirement": "req-1", "path": "src/lib.rs" }),
            None,
        )?;
        assert_eq!(read_cand["target"], json!("candidate"));
        assert_eq!(read_cand["writable"], json!(true));
        assert!(read_cand["content"].as_str().unwrap().contains("42"));

        // Subscribe to repo change notifications before /source/write.
        let mut events = st.events.subscribe();
        let edited_content = "pub fn answer() -> u32 {\n    100\n}\n";
        let write_res = crate::bridge::dispatch(
            &st,
            "/source/write",
            &json!({
                "root": root,
                "requirement": "req-1",
                "path": "src/lib.rs",
                "content": edited_content,
            }),
            None,
        )?;
        assert_eq!(write_res["ok"], json!(true));
        assert_eq!(write_res["target"], json!("candidate"));
        let new_sha = write_res["candidate"]
            .as_str()
            .expect("new candidate sha")
            .to_owned();
        assert_ne!(new_sha, old_sha);
        assert_eq!(project::git(&cand_dir, &["rev-parse", "HEAD"])?, new_sha);
        assert_eq!(
            project::git(&cand_dir, &["log", "-1", "--format=%s"])?,
            "Manual edit: src/lib.rs"
        );
        // Workspace file remains untouched.
        assert!(fs::read_to_string(repo_dir.path().join("src/lib.rs"))?.contains("41"));

        // Repo change notification fired.
        let mut saw_root_event = false;
        while let Ok(topic) = events.try_recv() {
            if topic == root {
                saw_root_event = true;
            }
        }
        assert!(
            saw_root_event,
            "expected repo change notification for {root}"
        );

        // SQLite candidate SHA updated, state remains artifact_ready, old verification pass invalidated.
        st.read(|db| {
            let (db_state, db_cand): (String, String) = db.query_row(
                "SELECT state, candidate FROM sessions WHERE id = 'req-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(db_state, "artifact_ready");
            assert_eq!(db_cand, new_sha);

            let wt_artifact: String = db.query_row(
                "SELECT artifact FROM worktrees WHERE id = 'run-1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(wt_artifact, new_sha);

            let passing_count: i64 = db.query_row(
                "SELECT COUNT(*) FROM timeline
                 WHERE requirement = 'req-1'
                   AND json_extract(event, '$.kind') = 'verification'
                   AND coalesce(json_extract(event, '$.passed'), 0) != 0",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(passing_count, 0, "cached verification pass must be cleared");

            let typecheck_count: i64 = db.query_row(
                "SELECT COUNT(*) FROM timeline
                 WHERE requirement = 'req-1'
                   AND json_extract(event, '$.kind') = 'candidate_typecheck'
                   AND json_extract(event, '$.candidate') = ?",
                [&old_sha],
                |r| r.get(0),
            )?;
            assert_eq!(typecheck_count, 0);
            Ok(())
        })?;

        // Active / locked states must reject /source/write and report writable: false.
        for blocked_state in [
            "running",
            "building",
            "delivering",
            "deleting",
            "handing_off",
            "handed_off",
        ] {
            st.write(&root, |db| {
                db.execute(
                    "UPDATE sessions SET state = ? WHERE id = 'req-1'",
                    [blocked_state],
                )?;
                Ok(())
            })?;
            let read_blocked = crate::bridge::dispatch(
                &st,
                "/source/read",
                &json!({ "root": root, "requirement": "req-1", "path": "src/lib.rs" }),
                None,
            )?;
            assert_eq!(
                read_blocked["writable"],
                json!(false),
                "expected writable=false in {blocked_state}"
            );
            if matches!(blocked_state, "running" | "building" | "delivering") {
                assert_eq!(read_blocked["target"], json!("workspace"));
            }
            assert!(
                crate::bridge::dispatch(
                    &st,
                    "/source/write",
                    &json!({
                        "root": root,
                        "requirement": "req-1",
                        "path": "src/lib.rs",
                        "content": "pub fn answer() -> u32 { 0 }\n",
                    }),
                    None,
                )
                .is_err(),
                "expected /source/write rejection in {blocked_state}"
            );
        }

        // Analyzing (planning) also rejects /source/write.
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET state = 'artifact_ready', analyzing = 1 WHERE id = 'req-1'",
                [],
            )?;
            Ok(())
        })?;
        assert!(
            crate::bridge::dispatch(
                &st,
                "/source/write",
                &json!({
                    "root": root,
                    "requirement": "req-1",
                    "path": "src/lib.rs",
                    "content": "pub fn answer() -> u32 { 0 }\n",
                }),
                None,
            )
            .is_err()
        );

        // Failed worktree with candidate IS NULL falls back to workspace in /source/read too.
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET state = 'failed', analyzing = 0, candidate = NULL WHERE id = 'req-1'",
                [],
            )?;
            Ok(())
        })?;
        let read_null_cand = crate::bridge::dispatch(
            &st,
            "/source/read",
            &json!({ "root": root, "requirement": "req-1", "path": "src/lib.rs" }),
            None,
        )?;
        assert_eq!(read_null_cand["target"], json!("workspace"));
        assert!(read_null_cand["content"].as_str().unwrap().contains("41"));

        // Mismatched HEAD (such as paused integration_conflict worktree) sets writable=false and rejects /source/write.
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET state = 'integration_conflict', candidate = ? WHERE id = 'req-1'",
                [&base_sha],
            )?;
            Ok(())
        })?;
        let read_conflict = crate::bridge::dispatch(
            &st,
            "/source/read",
            &json!({ "root": root, "requirement": "req-1", "path": "src/lib.rs" }),
            None,
        )?;
        assert_eq!(read_conflict["target"], json!("candidate"));
        assert_eq!(read_conflict["writable"], json!(false));
        assert!(
            crate::bridge::dispatch(
                &st,
                "/source/write",
                &json!({
                    "root": root,
                    "requirement": "req-1",
                    "path": "src/lib.rs",
                    "content": "pub fn answer() -> u32 { 0 }\n",
                }),
                None,
            )
            .is_err()
        );
        Ok(())
    }
}
