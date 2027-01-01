//! Local Git workflow routes (`/git/*`) and sandboxed read-only single-file reader (`/git/file`).

use super::{
    REMOTE_PAYLOAD_BYTES, diff, refresh_meta, session, truncate_remote_diff, workspace_commit,
};
use crate::{
    files,
    project::{self, WorkspaceChangeEntry},
    state::{State, field},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::OptionalExtension;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

/// Maximum file size served by `/git/file` (2 MiB).
const MAX_GIT_FILE_READ_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_LOG_LIMIT: usize = 50;
const MAX_LOG_LIMIT: usize = 200;

const ROUTE_STATUS: &str = "/git/status";
const ROUTE_DIFF: &str = "/git/diff";
const ROUTE_FILE: &str = "/git/file";
const ROUTE_STAGE: &str = "/git/stage";
const ROUTE_UNSTAGE: &str = "/git/unstage";
const ROUTE_DISCARD: &str = "/git/discard";
const ROUTE_COMMIT: &str = "/git/commit";
const ROUTE_BRANCHES: &str = "/git/branches";
const ROUTE_CHECKOUT: &str = "/git/checkout";
const ROUTE_BRANCH_DELETE: &str = "/git/branch-delete";
const ROUTE_FETCH: &str = "/git/fetch";
const ROUTE_PULL: &str = "/git/pull";
const ROUTE_PUSH: &str = "/git/push";
const ROUTE_LOG: &str = "/git/log";
const ROUTE_COMMIT_DIFF: &str = "/git/commit-diff";

pub(crate) fn is_route(route: &str) -> bool {
    matches!(
        route,
        ROUTE_STATUS
            | ROUTE_DIFF
            | ROUTE_FILE
            | ROUTE_STAGE
            | ROUTE_UNSTAGE
            | ROUTE_DISCARD
            | ROUTE_COMMIT
            | ROUTE_BRANCHES
            | ROUTE_CHECKOUT
            | ROUTE_BRANCH_DELETE
            | ROUTE_FETCH
            | ROUTE_PULL
            | ROUTE_PUSH
            | ROUTE_LOG
            | ROUTE_COMMIT_DIFF
    )
}

pub(crate) fn is_replayable_route(route: &str) -> bool {
    matches!(
        route,
        ROUTE_STATUS
            | ROUTE_DIFF
            | ROUTE_FILE
            | ROUTE_BRANCHES
            | ROUTE_LOG
            | ROUTE_COMMIT_DIFF
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitHubRemoteRef {
    owner: String,
    repo: String,
    html_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitRemoteInfo {
    name: String,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    github: Option<GitHubRemoteRef>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitStatusResponse {
    root: String,
    branch: String,
    head: String,
    detached: bool,
    upstream: Option<String>,
    ahead: usize,
    behind: usize,
    merging: bool,
    rebasing: bool,
    default_remote: Option<String>,
    staged_count: usize,
    unstaged_count: usize,
    untracked_count: usize,
    conflict_count: usize,
    has_changes: bool,
    has_conflicts: bool,
    write_blocked_reason: Option<String>,
    can_commit: bool,
    can_push: bool,
    needs_upstream: bool,
    can_pull: bool,
    remotes: Vec<GitRemoteInfo>,
    entries: Vec<WorkspaceChangeEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitLocalBranch {
    name: String,
    head: String,
    upstream: Option<String>,
    ahead: usize,
    behind: usize,
    is_current: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree_path: Option<String>,
    can_delete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    delete_blocked_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitRemoteBranch {
    name: String,
    remote: String,
    short_name: String,
    head: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitCommitItem {
    sha: String,
    short_sha: String,
    subject: String,
    body: String,
    author_name: String,
    author_email: String,
    authored_at: String,
    refs: Vec<String>,
}

fn optional_trimmed_str<'a>(body: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let s = v
                .as_str()
                .with_context(|| format!("字段 {key} 无效"))?
                .trim();
            Ok((!s.is_empty()).then_some(s))
        }
    }
}

fn optional_bool(body: &Value, key: &str) -> Result<bool> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v
            .as_bool()
            .with_context(|| format!("字段 {key} 必须为布尔值")),
    }
}

fn optional_usize(body: &Value, key: &str) -> Result<Option<usize>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let raw = v
                .as_u64()
                .with_context(|| format!("字段 {key} 必须为非负整数"))?;
            Ok(Some(
                usize::try_from(raw).with_context(|| format!("字段 {key} 超出范围"))?,
            ))
        }
    }
}

fn parse_validated_paths(body: &Value, key: &str) -> Result<Option<Vec<String>>> {
    let Some(val) = body.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .with_context(|| format!("字段 {key} 必须为数组"))?;
    let mut seen = HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let raw = item
            .as_str()
            .with_context(|| format!("字段 {key} 元素必须为字符串"))?;
        let norm = workspace_commit::validate_commit_path(raw)?;
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    Ok(Some(out))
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
    let canon_input = files::canonicalize_local_path(raw_path)
        .with_context(|| format!("无法访问仓库根目录 {trimmed}"))?;
    let canon_top = files::canonicalize_local_path(Path::new(&top))
        .with_context(|| format!("无法访问仓库根目录 {top}"))?;
    ensure!(
        files::canonical_paths_equal(&canon_input, &canon_top),
        "请选择仓库根目录"
    );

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
        resolved = all_listed.into_iter().find(|entry| {
            files::canonicalize_local_path(Path::new(entry))
                .is_ok_and(|canon| files::canonical_paths_equal(&canon, &canon_top))
        });
    }

    resolved.context("仓库不在桌面列表中")
}

fn with_workspace_write_lock<T>(
    st: &State,
    root: &str,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let delivery_gate = st.gate("delivery", root);
    let _delivery_guard = delivery_gate.lock().expect("delivery lock poisoned");
    let snapshot_gate = st.gate("direct-snapshot", root);
    let _snapshot_guard = snapshot_gate
        .lock()
        .expect("direct snapshot lock poisoned");

    st.read(|db| workspace_commit::check_repo_commit_guards(db, root, &[]))?;
    match f() {
        Ok(val) => {
            refresh_meta(st, root)?;
            st.notify(root);
            Ok(val)
        }
        Err(err) => {
            let _ = refresh_meta(st, root);
            st.notify(root);
            Err(err)
        }
    }
}

fn is_valid_github_ident(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn parse_github_owner_repo(path: &str) -> Option<GitHubRemoteRef> {
    let trimmed = path.trim_matches('/');
    let (owner, raw_repo) = trimmed.split_once('/')?;
    if raw_repo.contains('/') {
        return None;
    }
    let repo = raw_repo
        .strip_suffix(".git")
        .or_else(|| raw_repo.strip_suffix(".GIT"))
        .unwrap_or(raw_repo);
    if !is_valid_github_ident(owner) || !is_valid_github_ident(repo) {
        return None;
    }
    Some(GitHubRemoteRef {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        html_url: format!("https://github.com/{owner}/{repo}"),
    })
}

fn parse_github_remote(raw_url: &str) -> Option<GitHubRemoteRef> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = url::Url::parse(trimmed)
        && matches!(parsed.scheme(), "https" | "http" | "ssh" | "git")
    {
        let host = parsed.host_str()?;
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        return parse_github_owner_repo(parsed.path());
    }
    // SCP-like SSH syntax: git@github.com:owner/repo(.git)
    let (user_host, path) = trimmed.split_once(':')?;
    let (_, host) = user_host.split_once('@')?;
    if !host.eq_ignore_ascii_case("github.com") || user_host.contains(['/', '\\', ' ']) {
        return None;
    }
    parse_github_owner_repo(path)
}

fn list_remotes(repo_root: &Path) -> Result<Vec<GitRemoteInfo>> {
    let raw = project::git(repo_root, &["remote", "-v"])?;
    let mut order: Vec<String> = Vec::new();
    let mut urls: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for line in raw.lines() {
        let Some((name_raw, rest)) = line.split_once('\t') else {
            continue;
        };
        let name = name_raw.trim();
        if name.is_empty() {
            continue;
        }
        let rest = rest.trim();
        let (url, is_fetch) = if let Some(u) = rest.strip_suffix(" (fetch)") {
            (u.trim(), true)
        } else if let Some(u) = rest.strip_suffix(" (push)") {
            (u.trim(), false)
        } else {
            (rest, true)
        };
        if !urls.contains_key(name) {
            order.push(name.to_owned());
        }
        let entry = urls.entry(name.to_owned()).or_default();
        if is_fetch {
            if entry.0.is_none() {
                entry.0 = Some(url.to_owned());
            }
        } else if entry.1.is_none() {
            entry.1 = Some(url.to_owned());
        }
    }
    let mut out = Vec::with_capacity(order.len());
    for name in order {
        if let Some((fetch_url, push_url)) = urls.remove(&name) {
            let url = fetch_url.or(push_url).unwrap_or_default();
            let github = parse_github_remote(&url);
            out.push(GitRemoteInfo { name, url, github });
        }
    }
    if let Some(pos) = out.iter().position(|r| r.name == "origin")
        && pos > 0
    {
        let origin = out.remove(pos);
        out.insert(0, origin);
    }
    Ok(out)
}

fn list_remote_names(repo_root: &Path) -> Result<Vec<String>> {
    let raw = project::git(repo_root, &["remote"])?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}

fn validate_existing_remote(repo_root: &Path, remote: &str) -> Result<String> {
    ensure!(
        !remote.is_empty()
            && !remote.starts_with('-')
            && !remote.chars().any(char::is_control),
        "无效的远端名称: {remote}"
    );
    let remotes = list_remote_names(repo_root)?;
    ensure!(
        remotes.iter().any(|r| r == remote),
        "远端不存在: {remote}"
    );
    Ok(remote.to_owned())
}

fn parse_ahead_behind_counts(raw: &str) -> (usize, usize) {
    let mut parts = raw.split_whitespace();
    let ahead = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let behind = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    (ahead, behind)
}

fn compute_write_blocked_reason(st: &State, root: &str) -> Option<String> {
    match st.read_snapshot(|db| workspace_commit::check_repo_commit_guards(db, root, &[])) {
        Ok(()) => None,
        Err(err) => Some(err.to_string()),
    }
}

fn build_git_status(st: &State, root: &str) -> Result<GitStatusResponse> {
    let repo_root = Path::new(root);
    let head = project::git(repo_root, &["rev-parse", "--verify", "HEAD"]).unwrap_or_default();
    let branch = project::git(repo_root, &["branch", "--show-current"]).unwrap_or_default();
    let detached = !head.is_empty() && branch.is_empty();

    let upstream = if !detached && !head.is_empty() {
        project::git(
            repo_root,
            &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"],
        )
        .ok()
        .filter(|s| !s.is_empty())
    } else {
        None
    };
    let (ahead, behind) = if upstream.is_some() {
        project::git(
            repo_root,
            &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
        )
        .map(|out| parse_ahead_behind_counts(&out))
        .unwrap_or((0, 0))
    } else {
        (0, 0)
    };

    let git_dir_str =
        project::git(repo_root, &["rev-parse", "--path-format=absolute", "--git-dir"])?;
    let git_dir = Path::new(&git_dir_str);
    let merging = git_dir.join("MERGE_HEAD").exists();
    let rebasing = ["REBASE_HEAD", "rebase-merge", "rebase-apply"]
        .iter()
        .any(|marker| git_dir.join(marker).exists());
    let in_progress_op = merging
        || rebasing
        || git_dir.join("CHERRY_PICK_HEAD").exists()
        || git_dir.join("REVERT_HEAD").exists();

    let remotes = list_remotes(repo_root)?;
    let default_remote = remotes
        .iter()
        .find(|r| r.name == "origin")
        .or_else(|| remotes.first())
        .map(|r| r.name.clone());

    let (_, mut entries) = project::status_porcelain_entries(repo_root)?;
    entries.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.orig_path.cmp(&b.orig_path)));

    let mut staged_count = 0usize;
    let mut unstaged_count = 0usize;
    let mut untracked_count = 0usize;
    let mut conflict_count = 0usize;
    for entry in &entries {
        if entry.status == "U" {
            conflict_count += 1;
        } else if entry.status == "?" {
            untracked_count += 1;
        } else {
            if entry.staged {
                staged_count += 1;
            }
            if entry.unstaged {
                unstaged_count += 1;
            }
        }
    }
    let has_changes = !entries.is_empty();
    let has_conflicts = conflict_count > 0;
    let write_blocked_reason = compute_write_blocked_reason(st, root);

    let on_named_branch = !detached && !branch.is_empty();
    let can_commit =
        on_named_branch && !has_conflicts && !in_progress_op && write_blocked_reason.is_none() && has_changes;
    let needs_upstream =
        on_named_branch && !head.is_empty() && upstream.is_none() && default_remote.is_some();
    let can_push = on_named_branch && !head.is_empty() && default_remote.is_some();
    let can_pull = on_named_branch
        && !has_conflicts
        && !in_progress_op
        && write_blocked_reason.is_none()
        && upstream.is_some()
        && !remotes.is_empty();

    Ok(GitStatusResponse {
        root: root.to_owned(),
        branch,
        head,
        detached,
        upstream,
        ahead,
        behind,
        merging,
        rebasing,
        default_remote,
        staged_count,
        unstaged_count,
        untracked_count,
        conflict_count,
        has_changes,
        has_conflicts,
        write_blocked_reason,
        can_commit,
        can_push,
        needs_upstream,
        can_pull,
        remotes,
        entries,
    })
}

fn diff_with_untracked(repo_root: &Path, path: Option<&str>) -> Result<Vec<u8>> {
    let mut ls_args: Vec<&str> = Vec::with_capacity(7);
    if path.is_some() {
        ls_args.push("--literal-pathspecs");
    }
    ls_args.extend(["ls-files", "--others", "--exclude-standard", "-z"]);
    if let Some(rel) = path {
        ls_args.push("--");
        ls_args.push(rel);
    }
    let untracked = project::git_bytes(repo_root, &ls_args, None)?;

    let mut diff_args: Vec<&str> = Vec::with_capacity(7);
    if path.is_some() {
        diff_args.push("--literal-pathspecs");
    }
    diff_args.extend(["diff", "--no-ext-diff", "--no-color"]);
    if let Some(rel) = path {
        diff_args.push("--");
        diff_args.push(rel);
    }

    if untracked.is_empty() {
        return project::git_bytes(repo_root, &diff_args, None);
    }

    let temp = tempfile::tempdir()?;
    let tmp_index = temp.path().join("index");
    let real_index = project::git(
        repo_root,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    if Path::new(&real_index).exists() {
        fs::copy(&real_index, &tmp_index)?;
    }
    project::git_bytes_with_index(
        repo_root,
        &[
            "--literal-pathspecs",
            "add",
            "-N",
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ],
        Some(&untracked),
        Some(&tmp_index),
    )?;
    project::git_bytes_with_index(repo_root, &diff_args, None, Some(&tmp_index))
}

fn handle_diff(root: &str, body: &Value, device: Option<&str>) -> Result<Value> {
    let repo_root = Path::new(root);
    let path = match optional_trimmed_str(body, "path")? {
        Some(raw) => Some(workspace_commit::validate_commit_path(raw)?),
        None => None,
    };
    let staged = optional_bool(body, "staged")?;
    let untracked = optional_bool(body, "untracked")?;

    let raw_bytes = if staged {
        let mut args: Vec<&str> = Vec::with_capacity(8);
        if path.is_some() {
            args.push("--literal-pathspecs");
        }
        args.extend(["diff", "--cached", "--no-ext-diff", "--no-color"]);
        if let Some(rel) = path.as_deref() {
            args.push("--");
            args.push(rel);
        }
        project::git_bytes(repo_root, &args, None)?
    } else if untracked {
        diff_with_untracked(repo_root, path.as_deref())?
    } else {
        let mut args: Vec<&str> = Vec::with_capacity(7);
        if path.is_some() {
            args.push("--literal-pathspecs");
        }
        args.extend(["diff", "--no-ext-diff", "--no-color"]);
        if let Some(rel) = path.as_deref() {
            args.push("--");
            args.push(rel);
        }
        let tracked = project::git_bytes(repo_root, &args, None)?;
        if tracked.is_empty() && path.is_some() {
            diff_with_untracked(repo_root, path.as_deref())?
        } else {
            tracked
        }
    };

    let patch = String::from_utf8_lossy(&raw_bytes)
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    let stats = diff::parse_diff_stats(&patch);
    diff::build_response(
        patch,
        stats,
        None,
        device.map(|_| REMOTE_PAYLOAD_BYTES),
        truncate_remote_diff,
    )
}

fn relative_has_git_component(canon_base: &Path, canon_target: &Path) -> bool {
    let mut base_it = canon_base.components();
    let mut target_it = canon_target.components();
    for b_comp in &mut base_it {
        let Some(t_comp) = target_it.next() else {
            return false;
        };
        #[cfg(windows)]
        let matched = b_comp.as_os_str().eq_ignore_ascii_case(t_comp.as_os_str());
        #[cfg(not(windows))]
        let matched = b_comp == t_comp;
        if !matched {
            return false;
        }
    }
    target_it.any(|part| matches!(part, Component::Normal(name) if name.eq_ignore_ascii_case(".git")))
}

fn read_sandboxed_repo_file(base_dir: &Path, norm_path: &str) -> Result<String> {
    ensure!(base_dir.is_absolute(), "仓库根目录必须是绝对路径");
    let top = project::git(base_dir, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("无法定位仓库 {}", base_dir.display()))?;
    let canon_base = files::canonicalize_local_path(base_dir)
        .with_context(|| format!("无法访问仓库根目录 {}", base_dir.display()))?;
    let canon_top = files::canonicalize_local_path(Path::new(&top))
        .with_context(|| format!("无法访问仓库根目录 {top}"))?;
    ensure!(
        files::canonical_paths_equal(&canon_base, &canon_top),
        "请选择仓库根目录"
    );

    let rel = Path::new(norm_path);
    ensure!(
        rel.components().all(|part| match part {
            Component::Normal(seg) => !seg.eq_ignore_ascii_case(".git"),
            _ => false,
        }),
        "需要仓库内的合法相对路径: {norm_path}"
    );

    let target = files::canonicalize_local_path(&canon_base.join(rel))
        .with_context(|| format!("无法访问仓库文件 {norm_path}"))?;
    ensure!(
        files::canonical_path_within(&canon_base, &target),
        "路径位于仓库外: {norm_path}"
    );
    ensure!(
        !relative_has_git_component(&canon_base, &target),
        "禁止读取 .git 内部文件: {norm_path}"
    );

    let meta = fs::metadata(&target).with_context(|| format!("无法读取文件信息 {norm_path}"))?;
    ensure!(meta.is_file(), "不是普通文件: {norm_path}");
    ensure!(
        meta.len() <= MAX_GIT_FILE_READ_BYTES,
        "文件超过 2 MiB 上限: {norm_path}"
    );

    let file =
        fs::File::open(&target).with_context(|| format!("无法读取文件 {norm_path}"))?;
    let capacity = usize::try_from(meta.len().min(MAX_GIT_FILE_READ_BYTES)).unwrap_or(0);
    let mut buf = Vec::with_capacity(capacity);
    file.take(MAX_GIT_FILE_READ_BYTES + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("无法读取文件 {norm_path}"))?;
    ensure!(
        (buf.len() as u64) <= MAX_GIT_FILE_READ_BYTES,
        "文件超过 2 MiB 上限: {norm_path}"
    );
    String::from_utf8(buf).with_context(|| format!("文件不是有效的 UTF-8 文本: {norm_path}"))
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
    let canon_root = files::canonicalize_local_path(root).ok()?;
    let canon_dir = files::canonicalize_local_path(dir).ok()?;
    if files::canonical_paths_equal(&canon_dir, &canon_root) {
        return None;
    }
    let top = project::git(dir, &["rev-parse", "--show-toplevel"]).ok()?;
    let canon_top = files::canonicalize_local_path(Path::new(&top)).ok()?;
    if !files::canonical_paths_equal(&canon_top, &canon_dir) {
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
    let canon_root_common = files::canonicalize_local_path(Path::new(&root_common)).ok()?;
    let canon_dir_common = files::canonicalize_local_path(Path::new(&dir_common)).ok()?;
    if !files::canonical_paths_equal(&canon_root_common, &canon_dir_common) {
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

fn handle_file(st: &State, registered_root: &str, body: &Value) -> Result<Value> {
    let raw_path = field(body, "path")?;
    diff::validate_file_path(raw_path)?;
    let norm_path = workspace_commit::validate_commit_path(raw_path)?;
    let requirement = optional_trimmed_str(body, "requirement")?;

    if let Some(rid) = requirement {
        let r = st.read_snapshot(|db| {
            let r = session(db, rid).context("会话不存在")?;
            ensure!(r["root"] == registered_root, "会话不属于此仓库");
            Ok(r)
        })?;
        let state = effective_session_state(st, rid, &r);
        let has_candidate = r["candidate"]
            .as_str()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if has_candidate
            && !matches!(
                state,
                "running" | "building" | "delivering" | "deleting" | "handing_off" | "handed_off"
            )
            && let Some(cand_dir) = r["dir"]
                .as_str()
                .and_then(|d| valid_candidate_worktree(Path::new(registered_root), d))
        {
            let content = read_sandboxed_repo_file(&cand_dir, &norm_path)?;
            return Ok(json!({
                "content": content,
                "target": "candidate",
            }));
        }
    }

    let content = read_sandboxed_repo_file(Path::new(registered_root), &norm_path)?;
    Ok(json!({
        "content": content,
        "target": "workspace",
    }))
}

fn handle_stage(st: &State, root: &str, body: &Value) -> Result<Value> {
    let all = optional_bool(body, "all")?;
    let paths = parse_validated_paths(body, "paths")?;
    ensure!(
        all || paths.as_ref().is_some_and(|p| !p.is_empty()),
        "请指定要暂存的文件或设置 all"
    );

    let status = with_workspace_write_lock(st, root, || {
        let repo_root = Path::new(root);
        if all {
            project::git(repo_root, &["add", "-A", "--", "."])?;
        } else if let Some(ref rels) = paths {
            let mut args = Vec::with_capacity(4 + rels.len());
            args.extend(["--literal-pathspecs", "add", "-A", "--"]);
            args.extend(rels.iter().map(String::as_str));
            project::git(repo_root, &args)?;
        }
        build_git_status(st, root)
    })?;
    Ok(json!({ "status": status }))
}

fn expand_staged_rename_origins(
    repo_root: &Path,
    paths: &[String],
) -> Result<Vec<String>> {
    let (_, entries) = project::status_porcelain_entries(repo_root)?;
    let mut seen: HashSet<String> = HashSet::with_capacity(paths.len());
    let mut out: Vec<String> = Vec::with_capacity(paths.len());
    let mut push = |p: String| {
        if seen.insert(p.clone()) {
            out.push(p);
        }
    };
    for req in paths {
        push(req.clone());
        for entry in &entries {
            if entry.staged
                && matches!(entry.status.as_str(), "R" | "C")
                && project::normalize_repo_rel_path(&entry.path).as_deref() == Some(req.as_str())
                && let Some(orig) = entry
                    .orig_path
                    .as_deref()
                    .and_then(project::normalize_repo_rel_path)
            {
                push(orig);
            }
        }
    }
    Ok(out)
}

fn handle_unstage(st: &State, root: &str, body: &Value) -> Result<Value> {
    let all = optional_bool(body, "all")?;
    let paths = parse_validated_paths(body, "paths")?;
    ensure!(
        all || paths.as_ref().is_some_and(|p| !p.is_empty()),
        "请指定要取消暂存的文件或设置 all"
    );

    let status = with_workspace_write_lock(st, root, || {
        let repo_root = Path::new(root);
        let has_head = project::git(repo_root, &["rev-parse", "--verify", "HEAD"]).is_ok();
        if all {
            if has_head {
                project::git(repo_root, &["reset", "-q", "HEAD", "--"])?;
            } else {
                project::git(
                    repo_root,
                    &["rm", "-r", "--cached", "--ignore-unmatch", "-q", "--", "."],
                )?;
            }
        } else if let Some(ref rels) = paths {
            let expanded = expand_staged_rename_origins(repo_root, rels)?;
            if has_head {
                let mut args = Vec::with_capacity(5 + expanded.len());
                args.extend(["--literal-pathspecs", "reset", "-q", "HEAD", "--"]);
                args.extend(expanded.iter().map(String::as_str));
                project::git(repo_root, &args)?;
            } else {
                let mut args = Vec::with_capacity(7 + expanded.len());
                args.extend([
                    "--literal-pathspecs",
                    "rm",
                    "-r",
                    "--cached",
                    "--ignore-unmatch",
                    "-q",
                    "--",
                ]);
                args.extend(expanded.iter().map(String::as_str));
                project::git(repo_root, &args)?;
            }
        }
        build_git_status(st, root)
    })?;
    Ok(json!({ "status": status }))
}

fn remove_untracked_entry_safely(canon_root: &Path, repo_root: &Path, rel: &str) -> Result<()> {
    let norm = workspace_commit::validate_commit_path(rel)?;
    let rel_path = Path::new(&norm);
    let mut cur = repo_root.to_path_buf();
    if let Some(parent) = rel_path.parent() {
        for comp in parent.components() {
            let Component::Normal(seg) = comp else {
                bail!("非法的仓库相对路径: {rel}");
            };
            cur.push(seg);
            if let Ok(meta) = fs::symlink_metadata(&cur)
                && meta.file_type().is_symlink()
            {
                let resolved = files::canonicalize_local_path(&cur)?;
                ensure!(
                    files::canonical_path_within(canon_root, &resolved),
                    "路径位于仓库外: {rel}"
                );
            }
        }
    }

    let full = repo_root.join(&norm);
    match fs::symlink_metadata(&full) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                if let Err(err) = fs::remove_file(&full) {
                    fs::remove_dir(&full).map_err(|_| err)?;
                }
            } else if meta.is_dir() {
                let resolved = files::canonicalize_local_path(&full)?;
                ensure!(
                    files::canonical_path_within(canon_root, &resolved)
                        && !files::canonical_paths_equal(canon_root, &resolved),
                    "路径位于仓库外: {rel}"
                );
                ensure!(
                    !relative_has_git_component(canon_root, &resolved),
                    "禁止修改 .git 目录内路径: {rel}"
                );
                fs::remove_dir_all(&full)?;
            } else {
                fs::remove_file(&full)?;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }

    let mut parent = full.parent();
    while let Some(dir) = parent {
        if dir == repo_root {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
}

fn handle_discard(st: &State, root: &str, body: &Value) -> Result<Value> {
    let paths = parse_validated_paths(body, "paths")?
        .filter(|p| !p.is_empty())
        .context("请指定要放弃改动的文件")?;

    let status = with_workspace_write_lock(st, root, || {
        let repo_root = Path::new(root);
        let canon_root = files::canonicalize_local_path(repo_root)?;
        let has_head = project::git(repo_root, &["rev-parse", "--verify", "HEAD"]).is_ok();
        let (_, entries) = project::status_porcelain_entries(repo_root)?;

        for rel in &paths {
            let cached = project::git_bytes(
                repo_root,
                &["--literal-pathspecs", "ls-files", "--cached", "-z", "--", rel],
                None,
            )?;
            let untracked_raw = project::git_bytes(
                repo_root,
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "-z",
                    "--",
                    rel,
                ],
                None,
            )?;

            let matching_entry = entries
                .iter()
                .find(|e| project::normalize_repo_rel_path(&e.path).as_deref() == Some(rel.as_str()));

            if !cached.is_empty() {
                let staged_only = matching_entry.is_some_and(|e| e.staged && !e.unstaged);
                if staged_only {
                    let exists_in_head = has_head
                        && project::git(
                            repo_root,
                            &["cat-file", "-e", &format!("HEAD:{rel}")],
                        )
                        .is_ok();
                    if exists_in_head {
                        project::git(
                            repo_root,
                            &["--literal-pathspecs", "checkout", "HEAD", "--", rel],
                        )?;
                    } else {
                        project::git(
                            repo_root,
                            &["--literal-pathspecs", "rm", "-r", "--cached", "-q", "--", rel],
                        )?;
                        remove_untracked_entry_safely(&canon_root, repo_root, rel)?;
                    }
                    if let Some(orig) = matching_entry
                        .and_then(|e| {
                            matches!(e.status.as_str(), "R" | "C")
                                .then_some(e.orig_path.as_deref())
                                .flatten()
                        })
                        .and_then(project::normalize_repo_rel_path)
                        && has_head
                        && project::git(
                            repo_root,
                            &["cat-file", "-e", &format!("HEAD:{orig}")],
                        )
                        .is_ok()
                    {
                        project::git(
                            repo_root,
                            &["--literal-pathspecs", "checkout", "HEAD", "--", &orig],
                        )?;
                    }
                } else {
                    project::git(
                        repo_root,
                        &["--literal-pathspecs", "checkout", "--", rel],
                    )?;
                }
            } else if !untracked_raw.is_empty() {
                for raw_item in untracked_raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
                    let item = String::from_utf8_lossy(raw_item).replace('\\', "/");
                    remove_untracked_entry_safely(&canon_root, repo_root, &item)?;
                }
            } else if has_head
                && project::git(repo_root, &["cat-file", "-e", &format!("HEAD:{rel}")]).is_ok()
            {
                // Staged deletion (`D  rel`) is no longer in `--cached`, restore from HEAD.
                project::git(
                    repo_root,
                    &["--literal-pathspecs", "checkout", "HEAD", "--", rel],
                )?;
            }
        }
        build_git_status(st, root)
    })?;
    Ok(json!({ "status": status }))
}

fn handle_commit(st: &State, root: &str, body: &Value) -> Result<Value> {
    let message = workspace_commit::validate_commit_message(body)?;
    let stage_all = optional_bool(body, "stageAll")?;

    let (commit, short_commit, branch, status) = with_workspace_write_lock(st, root, || {
        let repo_root = Path::new(root);
        let branch = project::git(repo_root, &["branch", "--show-current"])?;
        ensure!(
            !branch.trim().is_empty(),
            "当前处于游离 HEAD，请先切换到目标分支后再提交"
        );
        workspace_commit::ensure_clean_git_operation_state(repo_root)?;

        if stage_all {
            project::git(repo_root, &["add", "-A", "--", "."])?;
        }

        let has_head = project::git(repo_root, &["rev-parse", "--verify", "HEAD"]).is_ok();
        let has_staged = if has_head {
            !project::git_bytes(repo_root, &["diff", "--cached", "--name-only", "-z"], None)?
                .is_empty()
        } else {
            !project::git_bytes(repo_root, &["ls-files", "--cached", "-z"], None)?.is_empty()
        };
        ensure!(has_staged, "暂存区没有可提交的改动");

        project::git_user_bytes(repo_root, &["commit", "-F", "-"], Some(message.as_bytes()))?;

        let commit = project::git(repo_root, &["rev-parse", "HEAD"])?;
        let short_commit = project::git(repo_root, &["rev-parse", "--short", "HEAD"])
            .unwrap_or_else(|_| commit.chars().take(7).collect());
        let status = build_git_status(st, root)?;
        Ok((commit, short_commit, branch, status))
    })?;

    Ok(json!({
        "commit": commit,
        "shortCommit": short_commit,
        "branch": branch,
        "status": status,
    }))
}

fn worktree_branch_paths(repo_root: &Path) -> Result<HashMap<String, String>> {
    let raw = project::git(repo_root, &["worktree", "list", "--porcelain"])?;
    let mut map = HashMap::new();
    let mut cur_path: Option<String> = None;
    let mut cur_branch: Option<String> = None;

    let flush = |map: &mut HashMap<String, String>,
                 path: &mut Option<String>,
                 branch: &mut Option<String>| {
        if let (Some(p), Some(b)) = (path.take(), branch.take()) {
            map.insert(b, p);
        } else {
            *path = None;
            *branch = None;
        }
    };

    for line in raw.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            flush(&mut map, &mut cur_path, &mut cur_branch);
        } else if let Some(p) = trimmed.strip_prefix("worktree ") {
            cur_path = Some(p.to_owned());
        } else if let Some(b) = trimmed.strip_prefix("branch refs/heads/") {
            cur_branch = Some(b.to_owned());
        }
    }
    flush(&mut map, &mut cur_path, &mut cur_branch);
    Ok(map)
}

fn parse_track_counts(track: &str) -> (usize, usize) {
    let mut ahead = 0usize;
    let mut behind = 0usize;
    for part in track.split(',') {
        let seg = part.trim();
        if let Some(n) = seg.strip_prefix("ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
        } else if let Some(n) = seg.strip_prefix("behind ") {
            behind = n.trim().parse().unwrap_or(0);
        }
    }
    (ahead, behind)
}

fn split_remote_branch<'a>(full_name: &'a str, known_remotes: &[String]) -> Option<(&'a str, &'a str)> {
    for remote in known_remotes {
        if let Some(rest) = full_name.strip_prefix(remote.as_str())
            && let Some(short) = rest.strip_prefix('/')
            && !short.is_empty()
        {
            return Some((&full_name[..remote.len()], short));
        }
    }
    let (remote, short) = full_name.split_once('/')?;
    (!remote.is_empty() && !short.is_empty()).then_some((remote, short))
}

fn handle_branches(st: &State, root: &str) -> Result<Value> {
    let repo_root = Path::new(root);
    let canon_root = files::canonicalize_local_path(repo_root)?;
    let head = project::git(repo_root, &["rev-parse", "--verify", "HEAD"]).unwrap_or_default();
    let current = project::git(repo_root, &["branch", "--show-current"]).unwrap_or_default();
    let detached = !head.is_empty() && current.is_empty();
    let write_blocked_reason = compute_write_blocked_reason(st, root);

    let wt_branches = worktree_branch_paths(repo_root)?;

    let local_raw = project::git_bytes_c_locale(
        repo_root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%00%(objectname)%00%(upstream:short)%00%(upstream:track,nobracket)%00%(HEAD)",
            "refs/heads",
        ],
    )?;
    let local_text = String::from_utf8_lossy(&local_raw);
    let mut local: Vec<GitLocalBranch> = Vec::new();
    for line in local_text.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.split('\0');
        let Some(name) = fields
            .next()
            .and_then(|s| s.strip_prefix("refs/heads/"))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let head_sha = fields.next().unwrap_or_default().to_owned();
        let upstream = fields
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let track = fields.next().unwrap_or_default();
        let (ahead, behind) = parse_track_counts(track);
        let is_current = !detached && name == current;
        let worktree_path = wt_branches.get(name).and_then(|wt| {
            let is_main = files::canonicalize_local_path(Path::new(wt))
                .is_ok_and(|canon| files::canonical_paths_equal(&canon, &canon_root));
            (!is_main).then(|| wt.clone())
        });
        let (can_delete, delete_blocked_reason) = if is_current {
            (false, Some("当前所在分支不可删除".to_owned()))
        } else if worktree_path.is_some() || wt_branches.contains_key(name) {
            (false, Some("分支正被工作区占用，无法删除".to_owned()))
        } else if let Some(ref reason) = write_blocked_reason {
            (false, Some(reason.clone()))
        } else {
            (true, None)
        };
        local.push(GitLocalBranch {
            name: name.to_owned(),
            head: head_sha,
            upstream,
            ahead,
            behind,
            is_current,
            worktree_path,
            can_delete,
            delete_blocked_reason,
        });
    }
    if local.is_empty() && !detached && !current.is_empty() {
        local.push(GitLocalBranch {
            name: current.clone(),
            head: String::new(),
            upstream: None,
            ahead: 0,
            behind: 0,
            is_current: true,
            worktree_path: None,
            can_delete: false,
            delete_blocked_reason: Some("当前所在分支不可删除".to_owned()),
        });
    }
    if let Some(pos) = local.iter().position(|b| b.is_current)
        && pos > 0
    {
        let cur = local.remove(pos);
        local.insert(0, cur);
    }

    let mut known_remotes = list_remote_names(repo_root)?;
    known_remotes.sort_by(|a, b| b.len().cmp(&a.len()));

    let remote_raw = project::git_bytes_c_locale(
        repo_root,
        &[
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname)%00%(objectname)%00%(symref)",
            "refs/remotes",
        ],
    )?;
    let remote_text = String::from_utf8_lossy(&remote_raw);
    let mut remote: Vec<GitRemoteBranch> = Vec::new();
    for line in remote_text.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.split('\0');
        let Some(refname) = fields.next() else {
            continue;
        };
        let head_sha = fields.next().unwrap_or_default().to_owned();
        let symref = fields.next().unwrap_or_default();
        if !symref.is_empty() {
            continue;
        }
        let Some(full_name) = refname.strip_prefix("refs/remotes/") else {
            continue;
        };
        let Some((remote_name, short_name)) = split_remote_branch(full_name, &known_remotes) else {
            continue;
        };
        if short_name == "HEAD" {
            continue;
        }
        remote.push(GitRemoteBranch {
            name: full_name.to_owned(),
            remote: remote_name.to_owned(),
            short_name: short_name.to_owned(),
            head: head_sha,
        });
    }

    Ok(json!({
        "current": current,
        "detached": detached,
        "writeBlockedReason": write_blocked_reason,
        "local": local,
        "remote": remote,
    }))
}

fn validate_ref_token(raw: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty()
            && !trimmed.starts_with('-')
            && !trimmed.chars().any(char::is_control),
        "无效的{label}: {raw}"
    );
    Ok(trimmed.to_owned())
}

fn handle_checkout(st: &State, root: &str, body: &Value) -> Result<Value> {
    let branch = validate_ref_token(field(body, "branch")?, "分支名称")?;
    let create = optional_bool(body, "create")?;
    let start_point = match optional_trimmed_str(body, "startPoint")? {
        Some(raw) => Some(validate_ref_token(raw, "起始点")?),
        None => None,
    };

    let status = with_workspace_write_lock(st, root, || {
        let repo_root = Path::new(root);
        workspace_commit::ensure_clean_git_operation_state(repo_root)?;

        if create {
            project::git(repo_root, &["check-ref-format", "--branch", &branch])
                .with_context(|| format!("无效的分支名称: {branch}"))?;
            if let Some(ref sp) = start_point {
                project::git(
                    repo_root,
                    &["rev-parse", "--verify", "--quiet", &format!("{sp}^{{commit}}")],
                )
                .with_context(|| format!("起始点提交不存在: {sp}"))?;
                project::git(repo_root, &["checkout", "-b", &branch, sp])?;
            } else {
                project::git(repo_root, &["checkout", "-b", &branch])?;
            }
        } else {
            let local_ref = format!("refs/heads/{branch}");
            let is_local =
                project::git(repo_root, &["show-ref", "--verify", "--quiet", &local_ref]).is_ok();
            if is_local {
                let canon_root = files::canonicalize_local_path(repo_root)?;
                let wt_branches = worktree_branch_paths(repo_root)?;
                if let Some(wt_path) = wt_branches.get(&branch) {
                    let is_same = files::canonicalize_local_path(Path::new(wt_path))
                        .is_ok_and(|canon| files::canonical_paths_equal(&canon, &canon_root));
                    ensure!(is_same, "分支「{branch}」正被其他工作区占用，无法切换");
                }
                project::git(repo_root, &["checkout", &branch, "--"])?;
            } else {
                let remote_ref = format!("refs/remotes/{branch}");
                let is_remote =
                    project::git(repo_root, &["show-ref", "--verify", "--quiet", &remote_ref])
                        .is_ok();
                if is_remote {
                    let mut known_remotes = list_remote_names(repo_root)?;
                    known_remotes.sort_by(|a, b| b.len().cmp(&a.len()));
                    let (_, short_name) = split_remote_branch(&branch, &known_remotes)
                        .with_context(|| format!("无法解析远端分支名称: {branch}"))?;
                    let short_local = format!("refs/heads/{short_name}");
                    ensure!(
                        project::git(
                            repo_root,
                            &["show-ref", "--verify", "--quiet", &short_local],
                        )
                        .is_err(),
                        "本地已存在同名分支「{short_name}」，请直接切换该分支或使用新名称创建"
                    );
                    project::git(repo_root, &["checkout", "-b", short_name, "--track", &branch])?;
                } else {
                    project::git(
                        repo_root,
                        &[
                            "rev-parse",
                            "--verify",
                            "--quiet",
                            &format!("{branch}^{{commit}}"),
                        ],
                    )
                    .with_context(|| format!("找不到分支或提交: {branch}"))?;
                    project::git(repo_root, &["checkout", &branch, "--"])?;
                }
            }
        }
        build_git_status(st, root)
    })?;
    Ok(json!({ "status": status }))
}

fn handle_branch_delete(st: &State, root: &str, body: &Value) -> Result<Value> {
    let branch = validate_ref_token(field(body, "branch")?, "分支名称")?;
    let force = optional_bool(body, "force")?;

    let status = with_workspace_write_lock(st, root, || {
        let repo_root = Path::new(root);
        let current = project::git(repo_root, &["branch", "--show-current"])?;
        ensure!(current != branch, "不能删除当前所在分支: {branch}");

        let wt_branches = worktree_branch_paths(repo_root)?;
        ensure!(
            !wt_branches.contains_key(&branch),
            "分支「{branch}」正被工作区占用，无法删除"
        );

        let local_ref = format!("refs/heads/{branch}");
        ensure!(
            project::git(repo_root, &["show-ref", "--verify", "--quiet", &local_ref]).is_ok(),
            "本地分支不存在: {branch}"
        );

        let flag = if force { "-D" } else { "-d" };
        project::git(repo_root, &["branch", flag, "--", &branch])?;
        build_git_status(st, root)
    })?;
    Ok(json!({ "status": status }))
}

fn handle_fetch(st: &State, root: &str, body: &Value) -> Result<Value> {
    let repo_root = Path::new(root);
    let remote = match optional_trimmed_str(body, "remote")? {
        Some(raw) => Some(validate_existing_remote(repo_root, raw)?),
        None => None,
    };

    if let Some(ref r) = remote {
        project::git_remote(repo_root, &["fetch", "--prune", r])?;
    } else {
        let remotes = list_remote_names(repo_root)?;
        ensure!(!remotes.is_empty(), "当前仓库尚未配置远端");
        project::git_remote(repo_root, &["fetch", "--all", "--prune"])?;
    }

    let _ = refresh_meta(st, root);
    st.notify(root);
    let status = build_git_status(st, root)?;
    Ok(json!({ "status": status }))
}

fn handle_pull(st: &State, root: &str, body: &Value) -> Result<Value> {
    let repo_root = Path::new(root);
    let remote = match optional_trimmed_str(body, "remote")? {
        Some(raw) => Some(validate_existing_remote(repo_root, raw)?),
        None => None,
    };

    let status = with_workspace_write_lock(st, root, || {
        workspace_commit::ensure_clean_git_operation_state(repo_root)?;
        let branch = project::git(repo_root, &["branch", "--show-current"])?;
        ensure!(
            !branch.trim().is_empty(),
            "当前处于游离 HEAD，请先切换到目标分支后再拉取"
        );
        let remotes = list_remote_names(repo_root)?;
        ensure!(!remotes.is_empty(), "当前仓库尚未配置远端");

        let has_upstream = project::git(
            repo_root,
            &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"],
        )
        .is_ok();
        let upstream_remote = project::git(
            repo_root,
            &["config", "--get", &format!("branch.{branch}.remote")],
        )
        .ok()
        .filter(|s| !s.is_empty());

        if let Some(ref r) = remote {
            if has_upstream && upstream_remote.as_deref() == Some(r.as_str()) {
                project::git_remote(repo_root, &["pull"])?;
            } else {
                project::git_remote(repo_root, &["pull", r, &branch])?;
            }
        } else {
            ensure!(has_upstream, "当前分支尚未关联上游分支，请指定远端或先设置上游分支");
            project::git_remote(repo_root, &["pull"])?;
        }
        build_git_status(st, root)
    })?;
    Ok(json!({ "status": status }))
}

fn handle_push(st: &State, root: &str, body: &Value) -> Result<Value> {
    let repo_root = Path::new(root);
    let remote = match optional_trimmed_str(body, "remote")? {
        Some(raw) => Some(validate_existing_remote(repo_root, raw)?),
        None => None,
    };
    let set_upstream = optional_bool(body, "setUpstream")?;

    let branch = project::git(repo_root, &["branch", "--show-current"])?;
    ensure!(
        !branch.trim().is_empty(),
        "当前处于游离 HEAD，请先切换到目标分支后再推送"
    );
    ensure!(
        project::git(repo_root, &["rev-parse", "--verify", "HEAD"]).is_ok(),
        "当前分支尚无任何提交，无法推送"
    );

    let remotes = list_remote_names(repo_root)?;
    ensure!(!remotes.is_empty(), "当前仓库尚未配置远端");

    let has_upstream = project::git(
        repo_root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"],
    )
    .is_ok();

    let pick_target_remote = || -> Result<String> {
        if let Some(ref r) = remote {
            return Ok(r.clone());
        }
        if let Ok(cfg) = project::git(
            repo_root,
            &["config", "--get", &format!("branch.{branch}.remote")],
        ) && remotes.iter().any(|r| r == &cfg)
        {
            return Ok(cfg);
        }
        if remotes.iter().any(|r| r == "origin") {
            return Ok("origin".to_owned());
        }
        if remotes.len() == 1 {
            return Ok(remotes[0].clone());
        }
        bail!("仓库存在多个远端，请指定推送目标远端");
    };

    if set_upstream {
        let target = pick_target_remote()?;
        project::git_remote(repo_root, &["push", "--set-upstream", &target, &branch])?;
    } else if let Some(ref r) = remote {
        project::git_remote(repo_root, &["push", r, &branch])?;
    } else if has_upstream {
        project::git_remote(repo_root, &["push"])?;
    } else {
        let auto_setup = project::git(repo_root, &["config", "--bool", "--get", "push.autoSetupRemote"])
            .ok()
            .as_deref()
            == Some("true");
        if auto_setup {
            project::git_remote(repo_root, &["push"])?;
        } else {
            bail!("当前分支尚未关联上游分支，请设置上游分支后再推送");
        }
    }

    let _ = refresh_meta(st, root);
    st.notify(root);
    let status = build_git_status(st, root)?;
    Ok(json!({ "status": status }))
}

fn handle_log(root: &str, body: &Value) -> Result<Value> {
    let repo_root = Path::new(root);
    let limit = optional_usize(body, "limit")?
        .unwrap_or(DEFAULT_LOG_LIMIT)
        .clamp(1, MAX_LOG_LIMIT);
    let skip = optional_usize(body, "skip")?.unwrap_or(0);
    let branch = match optional_trimmed_str(body, "branch")? {
        Some(raw) => Some(validate_ref_token(raw, "分支或提交引用")?),
        None => None,
    };

    let has_head = project::git(repo_root, &["rev-parse", "--verify", "HEAD"]).is_ok();
    if let Some(ref b) = branch {
        let resolves = project::git(
            repo_root,
            &["rev-parse", "--verify", "--quiet", &format!("{b}^{{commit}}")],
        )
        .is_ok();
        if !resolves {
            let current = project::git(repo_root, &["branch", "--show-current"]).unwrap_or_default();
            if !has_head && b == &current {
                return Ok(json!({ "commits": [], "hasMore": false }));
            }
            bail!("找不到分支或提交: {b}");
        }
    } else if !has_head {
        return Ok(json!({ "commits": [], "hasMore": false }));
    }

    let max_count = format!("--max-count={}", limit + 1);
    let skip_arg = format!("--skip={skip}");
    let mut args = vec![
        "log",
        "--decorate=short",
        "-z",
        "--format=%H%x1f%h%x1f%s%x1f%an%x1f%ae%x1f%aI%x1f%D%x1f%b",
        &max_count,
        &skip_arg,
    ];
    if let Some(ref b) = branch {
        args.push(b);
    }
    args.push("--");

    let raw = project::git_bytes(repo_root, &args, None)?;
    let mut commits: Vec<GitCommitItem> = Vec::new();
    for rec in raw.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let text = String::from_utf8_lossy(rec);
        let mut parts = text.splitn(8, '\x1f');
        let Some(sha) = parts.next().filter(|s| !s.is_empty()) else {
            continue;
        };
        let short_sha = parts.next().unwrap_or_default().to_owned();
        let subject = parts.next().unwrap_or_default().to_owned();
        let author_name = parts.next().unwrap_or_default().to_owned();
        let author_email = parts.next().unwrap_or_default().to_owned();
        let authored_at = parts.next().unwrap_or_default().to_owned();
        let refs_raw = parts.next().unwrap_or_default();
        let body_text = parts
            .next()
            .unwrap_or_default()
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        let refs: Vec<String> = refs_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        commits.push(GitCommitItem {
            sha: sha.to_owned(),
            short_sha,
            subject,
            body: body_text,
            author_name,
            author_email,
            authored_at,
            refs,
        });
    }

    let has_more = commits.len() > limit;
    if has_more {
        commits.truncate(limit);
    }

    Ok(json!({
        "commits": commits,
        "hasMore": has_more,
    }))
}

fn handle_commit_diff(root: &str, body: &Value, device: Option<&str>) -> Result<Value> {
    let repo_root = Path::new(root);
    let raw_sha = validate_ref_token(field(body, "sha")?, "提交哈希")?;
    ensure!(
        !raw_sha.chars().any(char::is_whitespace),
        "无效的提交哈希: {raw_sha}"
    );
    let full_sha = project::git(
        repo_root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{raw_sha}^{{commit}}"),
        ],
    )
    .with_context(|| format!("找不到提交: {raw_sha}"))?;

    let file = match optional_trimmed_str(body, "file")? {
        Some(raw) => Some(workspace_commit::validate_commit_path(raw)?),
        None => None,
    };

    let meta_raw = project::git_bytes(
        repo_root,
        &[
            "show",
            "-s",
            "--format=%H%x1f%h%x1f%s%x1f%an%x1f%aI%x1f%b",
            &full_sha,
        ],
        None,
    )?;
    let meta_text = String::from_utf8_lossy(&meta_raw);
    let mut meta_parts = meta_text.splitn(6, '\x1f');
    let sha = meta_parts
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&full_sha)
        .to_owned();
    let short_sha = meta_parts.next().unwrap_or_default().to_owned();
    let subject = meta_parts.next().unwrap_or_default().to_owned();
    let author_name = meta_parts.next().unwrap_or_default().to_owned();
    let authored_at = meta_parts.next().unwrap_or_default().to_owned();
    let commit_body = meta_parts
        .next()
        .unwrap_or_default()
        .trim_end_matches(['\r', '\n'])
        .to_owned();

    let mut diff_args: Vec<&str> = Vec::with_capacity(11);
    if file.is_some() {
        diff_args.push("--literal-pathspecs");
    }
    diff_args.extend([
        "show",
        "--format=",
        "--patch",
        "-m",
        "--first-parent",
        "--no-ext-diff",
        "--no-color",
        &full_sha,
    ]);
    if let Some(rel) = file.as_deref() {
        diff_args.push("--");
        diff_args.push(rel);
    }
    let patch_bytes = project::git_bytes(repo_root, &diff_args, None)?;
    let patch = String::from_utf8_lossy(&patch_bytes)
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    let stats = diff::parse_diff_stats(&patch);

    let meta_overhead = serde_json::to_vec(&json!({
        "sha": &sha,
        "shortSha": &short_sha,
        "subject": &subject,
        "body": &commit_body,
        "authorName": &author_name,
        "authoredAt": &authored_at,
    }))?
    .len();
    let budget = device.map(|_| REMOTE_PAYLOAD_BYTES.saturating_sub(meta_overhead));
    let mut response = diff::build_response(patch, stats, None, budget, truncate_remote_diff)?;
    response["sha"] = json!(sha);
    response["shortSha"] = json!(short_sha);
    response["subject"] = json!(subject);
    response["body"] = json!(commit_body);
    response["authorName"] = json!(author_name);
    response["authoredAt"] = json!(authored_at);
    Ok(response)
}

pub(crate) fn handle_route(
    st: &Arc<State>,
    route: &str,
    body: &Value,
    device: Option<&str>,
) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let registered_root = resolve_registered_root(st, field(body, "root")?)?;
    match route {
        ROUTE_STATUS => Ok(serde_json::to_value(build_git_status(st, &registered_root)?)?),
        ROUTE_DIFF => handle_diff(&registered_root, body, device),
        ROUTE_FILE => handle_file(st, &registered_root, body),
        ROUTE_STAGE => handle_stage(st, &registered_root, body),
        ROUTE_UNSTAGE => handle_unstage(st, &registered_root, body),
        ROUTE_DISCARD => handle_discard(st, &registered_root, body),
        ROUTE_COMMIT => handle_commit(st, &registered_root, body),
        ROUTE_BRANCHES => handle_branches(st, &registered_root),
        ROUTE_CHECKOUT => handle_checkout(st, &registered_root, body),
        ROUTE_BRANCH_DELETE => handle_branch_delete(st, &registered_root, body),
        ROUTE_FETCH => handle_fetch(st, &registered_root, body),
        ROUTE_PULL => handle_pull(st, &registered_root, body),
        ROUTE_PUSH => handle_push(st, &registered_root, body),
        ROUTE_LOG => handle_log(&registered_root, body),
        ROUTE_COMMIT_DIFF => handle_commit_diff(&registered_root, body, device),
        _ => bail!("不支持的 Git 路由: {route}"),
    }
}
