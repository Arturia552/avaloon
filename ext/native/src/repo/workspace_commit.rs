use super::*;

const MAX_COMMIT_MESSAGE_CHARS: usize = 8192;
const GIT_IN_PROGRESS_MARKERS: [&str; 6] = [
    "MERGE_HEAD",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "rebase-merge",
    "rebase-apply",
];

pub(super) struct WorkspaceCommitOutcome {
    pub(super) commit: String,
    pub(super) short_commit: String,
    pub(super) branch: String,
    pub(super) committed_paths: Vec<String>,
    pub(super) remaining_changes: usize,
}

pub(super) fn validate_commit_message(b: &Value) -> Result<String> {
    let raw = b
        .get("message")
        .and_then(Value::as_str)
        .context("请输入提交说明")?;
    let normalized = raw.replace("\r\n", "\n");
    let trimmed_end = normalized.trim_end_matches('\n');
    ensure!(!trimmed_end.trim().is_empty(), "请输入提交说明");
    ensure!(
        trimmed_end.chars().count() <= MAX_COMMIT_MESSAGE_CHARS,
        "提交说明不能超过 {MAX_COMMIT_MESSAGE_CHARS} 个字符"
    );
    ensure!(
        !trimmed_end
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t')),
        "提交说明不能包含控制字符"
    );
    Ok(trimmed_end.to_owned())
}

pub(super) fn validate_commit_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "提交文件路径不能为空");
    ensure!(
        !trimmed.chars().any(char::is_control),
        "提交文件路径包含非法控制字符"
    );
    let bytes = trimmed.as_bytes();
    let has_drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    ensure!(
        !trimmed.starts_with('/')
            && !trimmed.starts_with('\\')
            && !has_drive_prefix
            && !Path::new(trimmed).is_absolute(),
        "提交文件路径必须为仓库相对路径: {raw}"
    );
    let slash = trimmed.replace('\\', "/");
    ensure!(
        !slash.split('/').any(|seg| seg == ".."),
        "提交文件路径不能包含上级目录引用: {raw}"
    );
    let norm = project::normalize_repo_rel_path(&slash)
        .with_context(|| format!("非法的提交文件路径: {raw}"))?;
    ensure!(
        !norm.split('/').any(|seg| seg.eq_ignore_ascii_case(".git")),
        "禁止提交 .git 目录内路径: {raw}"
    );
    Ok(norm)
}

fn parse_commit_paths(b: &Value) -> Result<Option<Vec<String>>> {
    let Some(val) = b.get("paths").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = val.as_array().context("字段 paths 必须为数组")?;
    if arr.is_empty() {
        return Ok(None);
    }
    let mut seen = HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let raw = item.as_str().context("字段 paths 元素必须为字符串")?;
        let norm = validate_commit_path(raw)?;
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    Ok(Some(out))
}

fn paths_overlap(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/'))
}

fn resolve_effective_paths(
    requested: &[String],
    entries: &[project::WorkspaceChangeEntry],
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_unique = |path: String| {
        if seen.insert(path.clone()) {
            out.push(path);
        }
    };
    for req in requested {
        let mut matched_req = false;
        for entry in entries {
            let Some(entry_path) = project::normalize_repo_rel_path(&entry.path) else {
                continue;
            };
            let entry_orig = entry
                .orig_path
                .as_deref()
                .and_then(project::normalize_repo_rel_path);
            let hits_path = paths_overlap(req, &entry_path);
            let hits_orig = entry_orig
                .as_deref()
                .is_some_and(|orig| paths_overlap(req, orig));
            if hits_path || hits_orig {
                if !matched_req {
                    matched_req = true;
                    push_unique(req.clone());
                }
                if let Some(orig) = entry_orig {
                    if hits_path {
                        push_unique(orig);
                    }
                    if hits_orig {
                        push_unique(entry_path);
                    }
                }
            }
        }
    }
    out
}

fn is_staged_delete_only(rel: &str, entries: &[project::WorkspaceChangeEntry]) -> bool {
    let mut saw_staged_delete = false;
    for entry in entries {
        let Some(entry_path) = project::normalize_repo_rel_path(&entry.path) else {
            continue;
        };
        if paths_overlap(rel, &entry_path) {
            if entry.unstaged {
                return false;
            }
            if entry.status == "D" && entry.staged {
                saw_staged_delete = true;
            } else {
                return false;
            }
            continue;
        }
        if entry.status == "R"
            && entry.staged
            && let Some(orig) = entry
                .orig_path
                .as_deref()
                .and_then(project::normalize_repo_rel_path)
            && paths_overlap(rel, &orig)
        {
            saw_staged_delete = true;
        }
    }
    saw_staged_delete
}

fn commit_staged_paths_with_temp_index(
    repo_root: &Path,
    staged_paths: &[String],
    message: &str,
) -> Result<()> {
    let temp = tempfile::tempdir().context("无法创建临时提交索引目录")?;
    let tmp_index = temp.path().join("index");

    project::git_bytes_with_index(repo_root, &["read-tree", "HEAD"], None, Some(&tmp_index))?;

    let mut stage_args = Vec::with_capacity(5 + staged_paths.len());
    stage_args.extend(["--literal-pathspecs", "ls-files", "--stage", "-z", "--"]);
    stage_args.extend(staged_paths.iter().map(String::as_str));
    let stage_info = project::git_bytes(repo_root, &stage_args, None)?;

    let mut present_in_index = HashSet::with_capacity(staged_paths.len());
    for rec in stage_info.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        if let Some(tab) = rec.iter().position(|&b| b == b'\t') {
            let path = String::from_utf8_lossy(&rec[tab + 1..]).replace('\\', "/");
            present_in_index.insert(path);
        }
    }

    let mut remove_stdin = Vec::new();
    for path in staged_paths {
        if !present_in_index.contains(path) {
            remove_stdin.extend_from_slice(path.as_bytes());
            remove_stdin.push(0);
        }
    }

    // Remove deleted entries before applying --index-info so file/directory type transitions succeed.
    if !remove_stdin.is_empty() {
        project::git_bytes_with_index(
            repo_root,
            &["update-index", "--force-remove", "-z", "--stdin"],
            Some(&remove_stdin),
            Some(&tmp_index),
        )?;
    }

    if !stage_info.is_empty() {
        project::git_bytes_with_index(
            repo_root,
            &["update-index", "-z", "--index-info"],
            Some(&stage_info),
            Some(&tmp_index),
        )?;
    }

    project::git_user_bytes_with_index(
        repo_root,
        &["commit", "-F", "-"],
        Some(message.as_bytes()),
        Some(&tmp_index),
    )?;
    Ok(())
}

pub(super) fn ensure_clean_git_operation_state(repo_root: &Path) -> Result<()> {
    let unmerged = project::git_bytes(repo_root, &["ls-files", "--unmerged", "-z"], None)?;
    ensure!(
        unmerged.is_empty(),
        "当前仓库存在未解决的冲突文件，请先处理后再提交"
    );
    for marker in GIT_IN_PROGRESS_MARKERS {
        let resolved = git(
            repo_root,
            &["rev-parse", "--path-format=absolute", "--git-path", marker],
        )?;
        ensure!(
            !Path::new(&resolved).exists(),
            "当前仓库存在未完成的合并或变基操作，请先处理后再提交"
        );
    }
    Ok(())
}

fn cached_index_paths(repo_root: &Path, filter: Option<&[String]>) -> Result<Vec<String>> {
    let mut args = Vec::with_capacity(filter.map_or(3, |p| 5 + p.len()));
    if let Some(paths) = filter {
        args.push("--literal-pathspecs");
        args.extend(["ls-files", "--cached", "-z", "--"]);
        args.extend(paths.iter().map(String::as_str));
    } else {
        args.extend(["ls-files", "--cached", "-z"]);
    }
    let out = project::git_bytes(repo_root, &args, None)?;
    Ok(out
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
        .collect())
}

fn committed_paths_for(repo_root: &Path, sha: &str) -> Result<Vec<String>> {
    if sha.is_empty() || sha.starts_with('-') {
        return Ok(Vec::new());
    }
    let out = project::git_bytes(
        repo_root,
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "--root",
            "-z",
            sha,
        ],
        None,
    )?;
    Ok(out
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
        .collect())
}

pub(super) fn check_repo_commit_guards(db: &Connection, root: &str, scope_paths: &[String]) -> Result<()> {
    let delivering: bool = db
        .prepare_cached("SELECT 1 FROM sessions WHERE root=?1 AND state='delivering'")?
        .exists([root])?;
    ensure!(!delivering, "当前有候选正在交付合并，请等待完成后再提交");
    direct_ops::ensure_no_conflicting_running_direct_for(db, root, scope_paths, "提交")
}

pub(super) fn commit_workspace(
    st: &State,
    root: &str,
    rid: &str,
    b: &Value,
    request_id: &str,
) -> Result<WorkspaceCommitOutcome> {
    let message = validate_commit_message(b)?;
    let requested_paths = parse_commit_paths(b)?;
    let exact = b["exactPaths"] == true;
    if exact {
        ensure!(requested_paths.is_some(), "请先选择要提交的任务文件");
    }

    // Session gate is released by routes.rs before entering; acquire delivery -> direct-snapshot.
    let delivery_gate = st.gate("delivery", root);
    let _delivery_guard = delivery_gate.lock().expect("delivery lock poisoned");
    let snapshot_gate = st.gate("direct-snapshot", root);
    let _snapshot_guard = snapshot_gate.lock().expect("direct snapshot lock poisoned");

    let initial_scope = requested_paths.as_deref().unwrap_or(&[]);
    st.read(|db| check_repo_commit_guards(db, root, initial_scope))?;

    let repo_root = Path::new(root);
    let branch = git(repo_root, &["branch", "--show-current"])?;
    ensure!(
        !branch.trim().is_empty(),
        "当前处于游离 HEAD，请先切换到目标分支后再提交"
    );
    ensure_clean_git_operation_state(repo_root)?;

    let (_, entries) = if exact {
        let raw = project::git_bytes(
            repo_root,
            &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
            None,
        )?;
        project::parse_porcelain_v1_z(&raw)
    } else {
        project::status_porcelain_entries(repo_root)?
    };
    ensure!(!entries.is_empty(), "当前工作区没有可提交的改动");
    ensure!(
        entries.iter().all(|entry| entry.status != "U"),
        "当前仓库存在未解决的冲突文件，请先处理后再提交"
    );

    let has_head = git(repo_root, &["rev-parse", "--verify", "HEAD"]).is_ok();

    match requested_paths {
        None => {
            git(repo_root, &["add", "-A", "--", "."])?;
            let has_staged = if has_head {
                !project::git_bytes(repo_root, &["diff", "--cached", "--name-only", "-z"], None)?
                    .is_empty()
            } else {
                !cached_index_paths(repo_root, None)?.is_empty()
            };
            if !has_staged {
                let _ = refresh_meta(st, root);
                bail!("当前工作区没有可提交的改动");
            }
            if let Err(err) =
                project::git_user_bytes(repo_root, &["commit", "-F", "-"], Some(message.as_bytes()))
            {
                let _ = refresh_meta(st, root);
                return Err(err);
            }
        }
        Some(req_paths) => {
            let effective_paths = if exact {
                let selected: HashSet<_> = req_paths.iter().map(String::as_str).collect();
                let mut matched = HashSet::new();
                for entry in &entries {
                    let path = entry.path.as_str();
                    let orig = entry.orig_path.as_deref();
                    if selected.contains(path) || orig.is_some_and(|p| selected.contains(p)) {
                        matched.insert(path);
                        matched.extend(orig);
                    }
                }
                ensure!(matched == selected, "所选任务文件已变化，请刷新后重新选择");
                req_paths.clone()
            } else {
                resolve_effective_paths(&req_paths, &entries)
            };
            ensure!(!effective_paths.is_empty(), "所选路径没有可提交的改动");
            if effective_paths != req_paths {
                st.read(|db| check_repo_commit_guards(db, root, &effective_paths))?;
            }

            let mut add_paths = Vec::with_capacity(effective_paths.len());
            for rel in &effective_paths {
                if is_staged_delete_only(rel, &entries) {
                    continue;
                }
                let on_disk = repo_root.join(rel).symlink_metadata().is_ok();
                let in_index = on_disk
                    || !cached_index_paths(repo_root, Some(std::slice::from_ref(rel)))?.is_empty();
                if in_index {
                    add_paths.push(rel.as_str());
                }
            }

            if !has_head {
                let staged_before = cached_index_paths(repo_root, None)?;
                let has_unrelated_staged = staged_before.iter().any(|staged| {
                    let norm = project::normalize_repo_rel_path(staged);
                    norm.as_deref()
                        .is_none_or(|p| !effective_paths.iter().any(|req| {
                            if exact { req == p } else { paths_overlap(req, p) }
                        }))
                });
                ensure!(
                    !has_unrelated_staged,
                    "首次提交前暂存区存在其他已暂存文件，请全选提交或先取消暂存其他文件"
                );
                if !add_paths.is_empty() {
                    let mut add_args = Vec::with_capacity(4 + add_paths.len());
                    add_args.extend(["--literal-pathspecs", "add", "-A", "--"]);
                    add_args.extend(add_paths);
                    git(repo_root, &add_args)?;
                }
                if cached_index_paths(repo_root, Some(&effective_paths))?.is_empty() {
                    let _ = refresh_meta(st, root);
                    bail!("所选路径没有可提交的改动");
                }
                if let Err(err) = project::git_user_bytes(
                    repo_root,
                    &["commit", "-F", "-"],
                    Some(message.as_bytes()),
                ) {
                    let _ = refresh_meta(st, root);
                    return Err(err);
                }
            } else {
                if !add_paths.is_empty() {
                    let mut add_args = Vec::with_capacity(4 + add_paths.len());
                    add_args.extend(["--literal-pathspecs", "add", "-A", "--"]);
                    add_args.extend(add_paths);
                    git(repo_root, &add_args)?;
                }

                let mut check_args = Vec::with_capacity(8 + effective_paths.len());
                check_args.extend([
                    "--literal-pathspecs",
                    "diff",
                    "--cached",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    "HEAD",
                    "--",
                ]);
                check_args.extend(effective_paths.iter().map(String::as_str));
                let staged_for_paths = project::git_bytes(repo_root, &check_args, None)?;
                let staged_paths: Vec<String> = staged_for_paths
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
                    .collect();
                if staged_paths.is_empty() {
                    let _ = refresh_meta(st, root);
                    bail!("所选路径没有可提交的改动");
                }
                if exact {
                    ensure!(
                        staged_paths.iter().all(|p| effective_paths.contains(p)),
                        "暂存范围已变化，请刷新后重新选择任务文件"
                    );
                }

                if let Err(err) =
                    commit_staged_paths_with_temp_index(repo_root, &staged_paths, &message)
                {
                    let _ = refresh_meta(st, root);
                    return Err(err);
                }
            }
        }
    }

    let commit = git(repo_root, &["rev-parse", "HEAD"])?;
    let short_commit: String = commit.chars().take(12).collect();
    let committed_paths = committed_paths_for(repo_root, &commit)?;

    // Refresh cached repo metadata before bumping sequence / notifying subscribers.
    let meta = refresh_meta(st, root)?;
    let remaining_changes = meta["changes"].as_array().map_or(0, Vec::len);
    st.write(root, |db| {
        if !request_id.is_empty() {
            db.execute(
                "INSERT INTO receipts VALUES(?,?,?)",
                params![request_id, b.to_string(), rid],
            )?;
        }
        Ok(())
    })?;

    Ok(WorkspaceCommitOutcome {
        commit,
        short_commit,
        branch,
        committed_paths,
        remaining_changes,
    })
}

pub(super) fn attach_replay_fields(next: &mut Value, root: &str, meta: &Value) {
    let commit = meta["head"].as_str().unwrap_or_default();
    let short_commit: String = commit.chars().take(12).collect();
    let branch = meta["branch"].as_str().unwrap_or_default();
    let remaining_changes = meta["changes"].as_array().map_or(0, Vec::len);
    let committed_paths = committed_paths_for(Path::new(root), commit).unwrap_or_default();
    next["commit"] = json!(commit);
    next["shortCommit"] = json!(short_commit);
    next["branch"] = json!(branch);
    next["committedPaths"] = json!(committed_paths);
    next["remainingChanges"] = json!(remaining_changes);
}
