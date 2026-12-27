use crate::process::{self, Cancellation};
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fmt, fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// Stable bridge error code emitted when `git apply` fails due to working-tree or index conflicts.
pub const DELIVERY_CONFLICT_CODE: &str = "ERR_DELIVERY_CONFLICT";
/// Single-line canonical marker prefix carrying serialized [`DeliveryConflictError`] JSON.
pub const DELIVERY_CONFLICT_MARKER: &str = "[ERR_DELIVERY_CONFLICT] ";

/// Structured conflict error returned by [`apply_patch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryConflictError {
    pub code: &'static str,
    pub conflicts: Vec<String>,
    pub detail: String,
}

impl DeliveryConflictError {
    pub fn new(conflicts: Vec<String>, detail: impl Into<String>) -> Self {
        let mut seen = HashSet::new();
        let mut deduped = Vec::new();
        for raw in conflicts {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                deduped.push(trimmed.to_owned());
            }
        }
        Self {
            code: DELIVERY_CONFLICT_CODE,
            conflicts: deduped,
            detail: detail.into().trim().to_owned(),
        }
    }

    pub fn summary(&self) -> String {
        if self.conflicts.is_empty() {
            "无法应用到工作区：补丁与当前本地改动冲突".to_owned()
        } else {
            format!(
                "无法应用到工作区：{} 个文件与本地改动冲突",
                self.conflicts.len()
            )
        }
    }
}

impl fmt::Display for DeliveryConflictError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let summary = self.summary();
        match serde_json::to_string(self) {
            Ok(payload) => write!(f, "{summary}\n{DELIVERY_CONFLICT_MARKER}{payload}"),
            Err(_) => f.write_str(&summary),
        }
    }
}

impl std::error::Error for DeliveryConflictError {}

fn base_git_command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

fn git_process(root: &Path, args: &[&str]) -> Command {
    let mut cmd = base_git_command(root);
    cmd.args([
        "-c",
        "core.quotepath=false",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "user.name=Avalonz",
        "-c",
        "user.email=workbench@localhost",
    ])
    .args(args);
    cmd
}

fn git_config_nonempty(root: &Path, key: &str) -> bool {
    base_git_command(root)
        .args(["config", "--get", key])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| {
            out.status.success() && !String::from_utf8_lossy(&out.stdout).trim().is_empty()
        })
}

fn run_git_command(mut cmd: Command, input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut p = cmd
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = std::thread::scope(|scope| -> Result<_> {
        let writer = input.map(|bytes| {
            let mut w = p.stdin.take().expect("git stdin piped");
            scope.spawn(move || w.write_all(bytes))
        });
        let output = p.wait_with_output()?;
        ensure!(
            output.status.success(),
            "{}",
            process::command_failure(output.status, &output.stdout, &output.stderr)
        );
        if let Some(w) = writer {
            w.join().expect("git input writer panicked")?
        }
        Ok(output)
    })?;
    Ok(out.stdout)
}

pub async fn git_cancellable_async(
    root: &Path,
    args: &[&str],
    cancel: &Cancellation,
) -> Result<String> {
    let bytes = git_bytes_cancellable_async(root, args, cancel).await?;
    Ok(String::from_utf8(bytes)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

pub(crate) async fn git_bytes_cancellable_async(
    root: &Path,
    args: &[&str],
    cancel: &Cancellation,
) -> Result<Vec<u8>> {
    process::cancellable_output_async(git_process(root, args), cancel).await
}

pub fn git_cancellable(root: &Path, args: &[&str], cancel: &Cancellation) -> Result<String> {
    let bytes = git_bytes_cancellable(root, args, cancel)?;
    Ok(String::from_utf8(bytes)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

pub(crate) fn git_bytes_cancellable(
    root: &Path,
    args: &[&str],
    cancel: &Cancellation,
) -> Result<Vec<u8>> {
    process::cancellable_output(git_process(root, args), cancel)
}

fn git_command(
    root: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    index: Option<&Path>,
) -> Result<Vec<u8>> {
    let mut cmd = git_process(root, args);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    run_git_command(cmd, input)
}

pub(crate) fn git_bytes_with_index(
    root: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    index: Option<&Path>,
) -> Result<Vec<u8>> {
    git_command(root, args, input, index)
}

pub(crate) fn git_bytes(root: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    git_bytes_with_index(root, args, input, None)
}

/// Runs a Git command preserving configured `user.name`/`user.email`, falling back to Avalonz
/// defaults only when unset, with optional UTF-8 stdin payload and `GIT_INDEX_FILE` override.
pub(crate) fn git_user_bytes_with_index(
    root: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    index: Option<&Path>,
) -> Result<Vec<u8>> {
    let mut cmd = base_git_command(root);
    cmd.args(["-c", "core.quotepath=false", "-c", "commit.gpgsign=false"]);
    if !git_config_nonempty(root, "user.name") {
        cmd.args(["-c", "user.name=Avalonz"]);
    }
    if !git_config_nonempty(root, "user.email") {
        cmd.args(["-c", "user.email=workbench@localhost"]);
    }
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    cmd.args(args);
    run_git_command(cmd, input)
}

/// Runs a Git command preserving configured `user.name`/`user.email`, falling back to Avalonz
/// defaults only when unset, with optional UTF-8 stdin payload (e.g. `git commit -F -`).
pub(crate) fn git_user_bytes(root: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    git_user_bytes_with_index(root, args, input, None)
}

pub fn export_binary_patch(root: &Path, base: &str, sha: &str) -> Result<(Vec<u8>, Vec<String>)> {
    export_binary_patch_scoped(root, base, sha, None)
}

pub fn export_binary_patch_scoped(
    root: &Path,
    from_tree: &str,
    to_tree: &str,
    scope_paths: Option<&[String]>,
) -> Result<(Vec<u8>, Vec<String>)> {
    let patch = run_commit_diff(
        root,
        from_tree,
        to_tree,
        &["--binary", "--full-index", "--no-renames"],
        None,
        scope_paths,
    )?;
    let changed = run_commit_diff(
        root,
        from_tree,
        to_tree,
        &["--no-renames", "--name-only", "-z"],
        None,
        scope_paths,
    )?;
    let files = changed
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).replace('\\', "/"))
        .collect();
    Ok((patch, files))
}

fn parse_patch_paths(patch: &[u8]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut paths = Vec::new();
    for line in String::from_utf8_lossy(patch).lines() {
        let candidate = line
            .strip_prefix("+++ b/")
            .or_else(|| line.strip_prefix("--- a/"))
            .or_else(|| {
                line.strip_prefix("diff --git a/")?
                    .split_once(" b/")
                    .map(|(_, b)| b)
            });
        if let Some(path) = candidate
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "/dev/null")
            && seen.insert(path.to_owned())
        {
            paths.push(path.to_owned());
        }
    }
    paths
}

fn strip_outer_quotes(s: &str) -> &str {
    let s = s.trim();
    s.strip_prefix('\'')
        .and_then(|inner| inner.strip_suffix('\''))
        .or_else(|| s.strip_prefix('"').and_then(|inner| inner.strip_suffix('"')))
        .unwrap_or(s)
}

fn parse_unmerged_ls_files(raw: &[u8]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for entry in raw.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let Some(tab) = entry.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let path = String::from_utf8_lossy(&entry[tab + 1..]).into_owned();
        if !path.is_empty() && seen.insert(path.clone()) {
            paths.push(path);
        }
    }
    paths
}

fn unmerged_index_paths(root: &Path, index: &Path) -> Vec<String> {
    if !index.exists() {
        return Vec::new();
    }
    let Ok(raw) = git_command(root, &["ls-files", "--unmerged", "-z"], None, Some(index)) else {
        return Vec::new();
    };
    parse_unmerged_ls_files(&raw)
}

fn extract_apply_conflicts(detail: &str) -> (Vec<String>, bool) {
    let mut seen = HashSet::new();
    let mut conflicts = Vec::new();
    let mut push_path = |raw: &str| {
        let path = raw.trim();
        if !path.is_empty() && seen.insert(path.to_owned()) {
            conflicts.push(path.to_owned());
        }
    };
    let mut has_signal = false;

    for line in detail.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("U ") {
            has_signal = true;
            push_path(rest);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Applied patch to ")
            && let Some((inner, _)) = rest.split_once(" with conflicts")
        {
            has_signal = true;
            push_path(strip_outer_quotes(inner));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("error: ") {
            if let Some(target) = rest.strip_prefix("patch failed: ") {
                has_signal = true;
                if let Some((path, line_no)) = target.rsplit_once(':')
                    && !line_no.is_empty()
                    && line_no.bytes().all(|b| b.is_ascii_digit())
                {
                    push_path(strip_outer_quotes(path));
                } else {
                    push_path(strip_outer_quotes(target));
                }
                continue;
            }
            if let Some(path) = rest.strip_prefix("binary patch does not apply to ") {
                has_signal = true;
                push_path(strip_outer_quotes(path));
                continue;
            }
            if let Some(path) = rest.strip_prefix("cannot apply binary patch to ") {
                has_signal = true;
                let path = path.split(" without ").next().unwrap_or(path);
                push_path(strip_outer_quotes(path));
                continue;
            }
            if let Some(path) = rest.strip_prefix("cannot merge binary files: ") {
                has_signal = true;
                let path = path.split(" (").next().unwrap_or(path);
                push_path(strip_outer_quotes(path));
                continue;
            }
            if let Some((path, reason)) = rest.split_once(": ") {
                let reason_lower = reason.to_ascii_lowercase();
                if reason_lower.starts_with("patch does not apply")
                    || reason_lower.starts_with("already exists in working directory")
                    || reason_lower.starts_with("already exists in index")
                    || reason_lower.starts_with("does not exist in index")
                    || reason_lower.starts_with("does not exist in working tree")
                    || reason_lower.starts_with("does not match index")
                    || reason_lower.starts_with("cannot apply binary patch")
                {
                    has_signal = true;
                    push_path(strip_outer_quotes(path));
                    continue;
                }
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("with conflicts")
            || lower.contains("patch does not apply")
            || lower.contains("patch failed")
            || lower.contains("already exists in working directory")
            || lower.contains("already exists in index")
            || lower.contains("does not exist in index")
            || lower.contains("does not exist in working tree")
            || lower.contains("does not match index")
        {
            has_signal = true;
        }
    }

    (conflicts, has_signal)
}

fn run_git_apply(root: &Path, args: &[&str], patch: &[u8], index: &Path) -> Result<()> {
    let mut cmd = git_process(root, args);
    cmd.env("GIT_INDEX_FILE", index)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("LANGUAGE", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let output = std::thread::scope(|scope| -> Result<_> {
        let mut stdin = child.stdin.take().expect("git apply stdin piped");
        let writer = scope.spawn(move || stdin.write_all(patch));
        let output = child.wait_with_output()?;
        if output.status.success() {
            writer.join().expect("git apply input writer panicked")?;
        }
        Ok(output)
    })?;
    if output.status.success() {
        return Ok(());
    }
    let detail = process::command_failure(output.status, &output.stdout, &output.stderr);
    let mut conflicts = unmerged_index_paths(root, index);
    let (parsed_conflicts, has_conflict_signal) = extract_apply_conflicts(&detail);
    let mut seen: HashSet<String> = conflicts.iter().cloned().collect();
    for path in parsed_conflicts {
        if seen.insert(path.clone()) {
            conflicts.push(path);
        }
    }
    if !conflicts.is_empty() || has_conflict_signal {
        return Err(DeliveryConflictError::new(conflicts, detail).into());
    }
    bail!("{detail}");
}

pub fn apply_patch(
    root: &Path,
    patch: &[u8],
    affected_paths: Option<&[String]>,
) -> Result<Vec<String>> {
    if patch.is_empty() {
        return Ok(Vec::new());
    }
    let extracted;
    let affected_list: &[String] = match affected_paths {
        Some(paths) if !paths.is_empty() => paths,
        _ => {
            extracted = parse_patch_paths(patch);
            &extracted
        }
    };
    let temp = tempfile::tempdir()?;
    let current = temp.path().join("current");
    let check = temp.path().join("check");
    let index = git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    if Path::new(&index).exists() {
        fs::copy(index, &current)?;
    }
    // Snapshot only tracked files whose unstaged content would participate in the merge.
    let dirty = git_bytes(
        root,
        &["diff", "--no-renames", "--name-only", "-z", "--"],
        None,
    )?;
    let affected: HashSet<&[u8]> = affected_list.iter().map(String::as_bytes).collect();
    let mut paths = Vec::new();
    for path in dirty
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty() && affected.contains(p))
    {
        paths.extend_from_slice(path);
        paths.push(0);
    }
    if !paths.is_empty() {
        git_command(
            root,
            &[
                "--literal-pathspecs",
                "add",
                "-u",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ],
            Some(&paths),
            Some(&current),
        )?;
    }
    if current.exists() {
        fs::copy(&current, &check)?;
    }
    // Detect conflicts without writing markers to the user's tree or changing their index.
    run_git_apply(root, &["apply", "--cached", "--3way", "-"], patch, &check)?;
    run_git_apply(root, &["apply", "--3way", "-"], patch, &current)?;
    Ok(affected_list.to_vec())
}

/// Applies a binary patch onto an isolated worktree's working tree and index using 3-way merge.
pub fn apply_patch_to_index(dir: &Path, patch: &[u8]) -> Result<()> {
    if patch.is_empty() {
        return Ok(());
    }
    let index = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    run_git_apply(
        dir,
        &["apply", "--index", "--3way", "-"],
        patch,
        Path::new(&index),
    )
}

pub fn git(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git_bytes(root, args, None)?)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

/// Creates a commit object pointing to `tree` with `parent` and UTF-8 `message` via stdin.
pub fn commit_tree(root: &Path, tree: &str, parent: &str, message: &str) -> Result<String> {
    let out = git_bytes(
        root,
        &["--no-replace-objects", "commit-tree", tree, "-p", parent],
        Some(message.as_bytes()),
    )?;
    let sha = String::from_utf8(out)?
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    ensure!(!sha.is_empty(), "未能生成压缩合并提交");
    Ok(sha)
}

pub(crate) fn is_pytest_test_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py"))
        })
}

fn pyproject_has_pytest_config(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let Ok(doc) = toml_edit::ImDocument::parse(text) else {
        return false;
    };
    doc.get("tool")
        .and_then(|tool| tool.get("pytest"))
        .is_some()
}

fn ini_has_pytest_section(path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    raw.lines().any(|line| {
        matches!(
            line.trim_start_matches('\u{feff}').trim(),
            "[pytest]" | "[tool:pytest]"
        )
    })
}

pub(crate) fn has_pytest_config(dir: &Path) -> bool {
    dir.join("pytest.ini").is_file()
        || dir.join(".pytest.ini").is_file()
        || dir.join("conftest.py").is_file()
        || dir.join("tests/conftest.py").is_file()
        || (dir.join("pyproject.toml").is_file()
            && pyproject_has_pytest_config(&dir.join("pyproject.toml")))
        || (dir.join("tox.ini").is_file() && ini_has_pytest_section(&dir.join("tox.ini")))
        || (dir.join("setup.cfg").is_file() && ini_has_pytest_section(&dir.join("setup.cfg")))
}

pub(crate) fn has_python_project_marker(dir: &Path) -> bool {
    const MARKERS: &[&str] = &[
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "requirements.txt",
        "requirements-dev.txt",
        "Pipfile",
        "poetry.lock",
        "uv.lock",
    ];
    MARKERS.iter().any(|name| dir.join(name).is_file())
}

fn is_root_pytest_test_path(path: &Path) -> bool {
    is_pytest_test_file(path)
        && (path.parent().is_none_or(|p| p.as_os_str().is_empty())
            || path.starts_with("tests")
            || path.starts_with("test"))
}

pub(crate) fn is_python_pytest_root_with_files<'a>(
    dir: &Path,
    tracked_py_files: impl IntoIterator<Item = &'a str>,
) -> bool {
    if has_pytest_config(dir) {
        return true;
    }
    let has_marker = has_python_project_marker(dir);
    for file in tracked_py_files {
        let path = Path::new(file);
        if !is_pytest_test_file(path) {
            continue;
        }
        if has_marker || is_root_pytest_test_path(path) {
            return true;
        }
    }
    false
}

fn is_python_pytest_root(dir: &Path, cancel: &Cancellation) -> Result<bool> {
    if has_pytest_config(dir) {
        return Ok(true);
    }
    let tracked = git_cancellable(dir, &["ls-files", "-z", "--", "*.py"], cancel)?;
    Ok(is_python_pytest_root_with_files(
        dir,
        tracked.split_terminator('\0'),
    ))
}

pub fn verification_command(dir: &Path, cancel: &Cancellation) -> Result<Option<String>> {
    let configured = git_cancellable(
        dir,
        &[
            "config",
            "--local",
            "--default",
            "",
            "--get",
            "workbench.verify",
        ],
        cancel,
    )?;
    let command = if !configured.trim().is_empty() {
        configured
    } else if dir.join("nsh.json").is_file() {
        "nsh test".into()
    } else if dir.join("Cargo.toml").is_file() {
        "cargo test".into()
    } else if dir.join("package.json").is_file()
        && serde_json::from_slice::<Value>(&fs::read(dir.join("package.json"))?)?["scripts"]["test"]
            .is_string()
    {
        "npm test".into()
    } else if is_python_pytest_root(dir, cancel)? {
        "pytest".into()
    } else {
        return Ok(None);
    };
    Ok(Some(command))
}

pub fn check_candidate(dir: &Path, sha: &str, cancel: &Cancellation) -> Result<()> {
    ensure!(
        git_cancellable(dir, &["rev-parse", "HEAD"], cancel)? == sha,
        "候选工作区 HEAD 已改变"
    );
    git_cancellable(dir, &["diff", "--quiet", sha, "--"], cancel)
        .context("候选工作区有未提交的修改")?;
    Ok(())
}

pub fn verification_environment(dir: &Path, cancel: &Cancellation) -> Result<String> {
    git_cancellable(
        dir,
        &[
            "config",
            "--local",
            "--default",
            "",
            "--get",
            "workbench.verifyEnvironment",
        ],
        cancel,
    )
}

pub fn verification_shell(command: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/s", "/c"])
            .raw_arg(format!("\"{command}\""));
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command]);
        cmd
    }
}

fn run_worktree_diff(
    dir: &Path,
    base: &str,
    diff_args: &[&str],
    file: Option<&str>,
) -> Result<Vec<u8>> {
    let mut ls_args: Vec<&str> = Vec::with_capacity(7);
    if file.is_some() {
        ls_args.push("--literal-pathspecs");
    }
    ls_args.extend(["ls-files", "--others", "--exclude-standard", "-z"]);
    if let Some(path) = file {
        ls_args.push("--");
        ls_args.push(path);
    }
    let untracked = git_bytes(dir, &ls_args, None)?;

    let mut args: Vec<&str> = Vec::with_capacity(diff_args.len() + 5);
    if file.is_some() {
        args.push("--literal-pathspecs");
    }
    args.push("diff");
    args.extend_from_slice(diff_args);
    args.push(base);
    args.push("--");
    if let Some(path) = file {
        args.push(path);
    }

    if untracked.is_empty() {
        return git_bytes(dir, &args, None);
    }
    let temp = tempfile::tempdir()?;
    let tmp_index = temp.path().join("index");
    let index = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    if Path::new(&index).exists() {
        fs::copy(&index, &tmp_index)?;
    }
    git_command(
        dir,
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
    git_command(dir, &args, None, Some(&tmp_index))
}

pub fn diff_worktree(dir: &Path, base: &str, file: Option<&str>) -> Result<String> {
    let out = run_worktree_diff(dir, base, &["--no-ext-diff", "--no-color"], file)?;
    Ok(String::from_utf8_lossy(&out)
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

pub fn diff_worktree_numstat(dir: &Path, base: &str, file: Option<&str>) -> Result<Vec<u8>> {
    run_worktree_diff(dir, base, &["--no-ext-diff", "--numstat", "-z"], file)
}

/// Returns NUL-delimited `git diff --name-status` bytes relative to `base`, including untracked files.
pub fn diff_worktree_name_status(dir: &Path, base: &str) -> Result<Vec<u8>> {
    run_worktree_diff(
        dir,
        base,
        &["--no-ext-diff", "--name-status", "-z", "--no-renames"],
        None,
    )
}

fn run_commit_diff(
    dir: &Path,
    base: &str,
    sha: &str,
    diff_args: &[&str],
    file: Option<&str>,
    scope_paths: Option<&[String]>,
) -> Result<Vec<u8>> {
    if base == sha {
        return Ok(Vec::new());
    }
    let pathspecs = match resolve_diff_pathspecs(file, scope_paths) {
        ResolvedDiffPathspecs::All => Vec::new(),
        ResolvedDiffPathspecs::Empty => return Ok(Vec::new()),
        ResolvedDiffPathspecs::Paths(paths) => paths,
    };
    let mut args: Vec<&str> = Vec::with_capacity(diff_args.len() + 5 + pathspecs.len());
    if !pathspecs.is_empty() {
        args.push("--literal-pathspecs");
    }
    args.push("diff");
    args.extend_from_slice(diff_args);
    args.push(base);
    args.push(sha);
    args.push("--");
    args.extend(pathspecs.iter().map(String::as_str));
    git_bytes(dir, &args, None)
}

pub fn diff_commit_scoped(
    dir: &Path,
    base: &str,
    sha: &str,
    file: Option<&str>,
    scope_paths: Option<&[String]>,
) -> Result<String> {
    let out = run_commit_diff(
        dir,
        base,
        sha,
        &["--no-ext-diff", "--no-color"],
        file,
        scope_paths,
    )?;
    Ok(String::from_utf8_lossy(&out)
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

pub fn diff_commit_numstat_scoped(
    dir: &Path,
    base: &str,
    sha: &str,
    file: Option<&str>,
    scope_paths: Option<&[String]>,
) -> Result<Vec<u8>> {
    run_commit_diff(
        dir,
        base,
        sha,
        &["--no-ext-diff", "--numstat", "-z"],
        file,
        scope_paths,
    )
}

/// Single file status change returned by [`diff_trees_name_status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TreeFileChange {
    pub path: String,
    pub kind: &'static str,
}

/// Normalizes a repo-relative scope path to forward slashes without leading `./` or trailing `/`.
/// Returns `None` when the path refers to the repository root (empty, `.`, `/`, or escapes root).
pub(crate) fn normalize_repo_rel_path(raw: &str) -> Option<String> {
    let normalized = raw.trim().replace('\\', "/");
    let mut parts = Vec::new();
    for seg in normalized.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Normalizes and deduplicates repo-relative scope paths.
/// Returns `None` when empty or when any entry covers the entire repository.
pub(crate) fn normalize_scope_paths(raw_paths: &[String]) -> Option<Vec<String>> {
    if raw_paths.is_empty() {
        return None;
    }
    let mut filter = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_paths {
        let norm = normalize_repo_rel_path(raw)?;
        if seen.insert(norm.clone()) {
            filter.push(norm);
        }
    }
    (!filter.is_empty()).then_some(filter)
}

fn path_in_scope(path: &str, scope: &str) -> bool {
    path == scope || path.strip_prefix(scope).is_some_and(|rest| rest.starts_with('/'))
}

enum ResolvedDiffPathspecs {
    All,
    Empty,
    Paths(Vec<String>),
}

fn resolve_diff_pathspecs(
    file: Option<&str>,
    scope_paths: Option<&[String]>,
) -> ResolvedDiffPathspecs {
    let normalized_scope = scope_paths.and_then(normalize_scope_paths);
    match (file, normalized_scope) {
        (None, None) => ResolvedDiffPathspecs::All,
        (None, Some(scope)) => ResolvedDiffPathspecs::Paths(scope),
        (Some(path), None) => ResolvedDiffPathspecs::Paths(vec![path.to_owned()]),
        (Some(path), Some(scope)) => {
            let Some(norm_file) = normalize_repo_rel_path(path) else {
                return ResolvedDiffPathspecs::Empty;
            };
            if scope.iter().any(|entry| path_in_scope(&norm_file, entry)) {
                ResolvedDiffPathspecs::Paths(vec![norm_file])
            } else {
                ResolvedDiffPathspecs::Empty
            }
        }
    }
}

/// Captures the full working tree (including unstaged and non-ignored untracked files)
/// into a Git tree object using a temporary `GIT_INDEX_FILE`, leaving the real index
/// and working tree untouched.
pub fn snapshot_working_tree(root: &Path) -> Result<String> {
    let temp = tempfile::tempdir()?;
    let tmp_index = temp.path().join("index");
    let index = git(
        root,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    if Path::new(&index).exists() {
        fs::copy(&index, &tmp_index)?;
    }
    git_command(root, &["add", "-A"], None, Some(&tmp_index))?;
    let out = git_command(root, &["write-tree"], None, Some(&tmp_index))?;
    let tree = String::from_utf8(out)?
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    ensure!(!tree.is_empty(), "工作区快照未能生成树对象");
    Ok(tree)
}

/// Compares two Git tree SHAs and returns per-file status changes, optionally filtered by repo paths.
pub fn diff_trees_name_status(
    root: &Path,
    from_tree: &str,
    to_tree: &str,
    paths: Option<&[String]>,
) -> Result<Vec<TreeFileChange>> {
    if from_tree == to_tree {
        return Ok(Vec::new());
    }
    let filter = paths.and_then(normalize_scope_paths).unwrap_or_default();
    let mut args: Vec<&str> = Vec::with_capacity(9 + filter.len());
    if !filter.is_empty() {
        args.push("--literal-pathspecs");
    }
    args.extend([
        "diff-tree",
        "-r",
        "--no-renames",
        "--name-status",
        "-z",
        from_tree,
        to_tree,
        "--",
    ]);
    args.extend(filter.iter().map(String::as_str));
    let out = git_bytes(root, &args, None)?;
    let mut parts = out.split(|&b| b == 0);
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
            b"A" => "add",
            b"D" => "delete",
            _ => "update",
        };
        files.push(TreeFileChange {
            path: String::from_utf8_lossy(path).replace('\\', "/"),
            kind,
        });
    }
    Ok(files)
}

fn validate_worktree_rel_path(raw: &str) -> Result<String> {
    let norm =
        normalize_repo_rel_path(raw).with_context(|| format!("非法的仓库相对路径: {raw}"))?;
    ensure!(
        !norm.split('/').any(|seg| seg.eq_ignore_ascii_case(".git")),
        "禁止修改 .git 目录内路径: {raw}"
    );
    Ok(norm)
}

fn dedupe_worktree_rel_paths(paths: &[String]) -> Result<Vec<String>> {
    let mut seen = HashSet::with_capacity(paths.len());
    let mut out = Vec::with_capacity(paths.len());
    for raw in paths {
        let norm = validate_worktree_rel_path(raw)?;
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    Ok(out)
}

/// Restores `restore_paths` from `tree` and deletes `delete_paths` in the working tree
/// without modifying the repository's real Git index or any other files.
pub fn restore_paths_from_tree(
    root: &Path,
    tree: &str,
    restore_paths: &[String],
    delete_paths: &[String],
) -> Result<()> {
    let norm_delete = dedupe_worktree_rel_paths(delete_paths)?;
    let norm_restore = dedupe_worktree_rel_paths(restore_paths)?;

    for rel in &norm_delete {
        let full = root.join(rel);
        match fs::symlink_metadata(&full) {
            Ok(meta) => {
                if meta.is_dir() {
                    fs::remove_dir_all(&full)?;
                } else if let Err(err) = fs::remove_file(&full) {
                    if fs::remove_dir(&full).is_err() {
                        return Err(err.into());
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let mut parent = full.parent();
        while let Some(dir) = parent {
            if dir == root {
                break;
            }
            if fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }

    if !norm_restore.is_empty() {
        for rel in &norm_restore {
            let segments: Vec<&str> = rel.split('/').collect();
            let mut ancestor = root.to_path_buf();
            for seg in &segments[..segments.len().saturating_sub(1)] {
                ancestor.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&ancestor)
                    && !meta.is_dir()
                {
                    fs::remove_file(&ancestor)?;
                    break;
                }
            }
            let full = root.join(rel);
            if let Ok(meta) = fs::symlink_metadata(&full)
                && meta.is_dir()
            {
                fs::remove_dir_all(&full)?;
            }
        }
        let temp = tempfile::tempdir()?;
        let tmp_index = temp.path().join("index");
        git_command(root, &["read-tree", tree], None, Some(&tmp_index))?;
        let mut input = Vec::new();
        for rel in &norm_restore {
            input.extend_from_slice(rel.as_bytes());
            input.push(0);
        }
        git_command(
            root,
            &["checkout-index", "--force", "--stdin", "-z"],
            Some(&input),
            Some(&tmp_index),
        )?;
    }

    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceChangeEntry {
    pub status: String,
    pub staged: bool,
    pub unstaged: bool,
    pub path: String,
    pub orig_path: Option<String>,
}

fn normalize_porcelain_status(x: char, y: char) -> (&'static str, bool, bool) {
    if x == '?' && y == '?' {
        return ("?", false, true);
    }
    if x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D') {
        return ("U", true, true);
    }
    let staged = x != ' ';
    let unstaged = y != ' ';
    let status = if x == 'R' || y == 'R' {
        "R"
    } else if x == 'C' || y == 'C' {
        "C"
    } else if y == 'D' || x == 'D' {
        "D"
    } else if x == 'A' || y == 'A' {
        "A"
    } else {
        "M"
    };
    (status, staged, unstaged)
}

pub(crate) fn parse_porcelain_v1_z(raw: &[u8]) -> (Vec<String>, Vec<WorkspaceChangeEntry>) {
    let mut parts = raw.split(|&b| b == 0);
    let mut changes = Vec::new();
    let mut entries = Vec::new();
    while let Some(rec) = parts.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0] as char;
        let y = rec[1] as char;
        if x == '!' && y == '!' {
            continue;
        }
        let path = String::from_utf8_lossy(&rec[3..]).replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        let has_orig = matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C');
        let orig_path = if has_orig {
            parts
                .next()
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
        } else {
            None
        };
        let legacy = match &orig_path {
            Some(orig) => format!("{x}{y} {orig} -> {path}"),
            None => format!("{x}{y} {path}"),
        };
        let (status, staged, unstaged) = normalize_porcelain_status(x, y);
        changes.push(legacy);
        entries.push(WorkspaceChangeEntry {
            status: status.to_owned(),
            staged,
            unstaged,
            path,
            orig_path,
        });
    }
    (changes, entries)
}

pub(crate) fn status_porcelain_entries(
    root: &Path,
) -> Result<(Vec<String>, Vec<WorkspaceChangeEntry>)> {
    let raw = git_bytes(root, &["status", "--porcelain=v1", "-z"], None)?;
    Ok(parse_porcelain_v1_z(&raw))
}

pub fn inspect(root: &Path) -> Result<Value> {
    ensure!(root.is_absolute(), "请选择绝对路径");
    let root = git(root, &["rev-parse", "--show-toplevel"])?;
    let path = Path::new(&root);
    let head = git(path, &["rev-parse", "--verify", "HEAD"]).unwrap_or_default();
    let (changes, change_entries) = status_porcelain_entries(path)?;
    Ok(json!({
        "root": root,
        "commonDir": git(path, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?,
        "branch": git(path, &["branch", "--show-current"])?,
        "head": head,
        "changes": changes,
        "changeEntries": change_entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo() -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        git(dir.path(), &["init", "-b", "main"])?;
        Ok(dir)
    }

    #[test]
    fn apply_patch_reports_structured_deduplicated_conflicts_without_touching_tree() -> Result<()> {
        let dir = init_repo()?;
        let root = dir.path();
        let seed = "one\n2\n3\n4\n5\n";
        fs::write(root.join("a.txt"), seed)?;
        fs::write(root.join("b.txt"), seed)?;
        git(root, &["add", "a.txt", "b.txt"])?;
        git(root, &["commit", "-m", "seed"])?;
        let base = git(root, &["rev-parse", "HEAD"])?;

        git(root, &["checkout", "-b", "candidate"])?;
        fs::write(root.join("a.txt"), seed.replace("one", "cand-a"))?;
        fs::write(root.join("b.txt"), seed.replace("one", "cand-b"))?;
        git(root, &["commit", "-am", "candidate edit"])?;
        let sha = git(root, &["rev-parse", "HEAD"])?;

        git(root, &["checkout", "main"])?;
        let local_a = seed.replace("one", "local-a");
        let local_b = seed.replace("one", "local-b");
        fs::write(root.join("a.txt"), &local_a)?;
        fs::write(root.join("b.txt"), &local_b)?;
        let tree_before = git(root, &["write-tree"])?;

        let (patch, files) = export_binary_patch(root, &base, &sha)?;
        let err =
            apply_patch(root, &patch, Some(&files)).expect_err("conflicting apply should fail");
        let conflict = err
            .downcast_ref::<DeliveryConflictError>()
            .expect("error should downcast to DeliveryConflictError");
        assert_eq!(conflict.code, DELIVERY_CONFLICT_CODE);
        assert_eq!(conflict.conflicts, vec!["a.txt", "b.txt"]);
        assert!(!conflict.detail.is_empty());

        let formatted = err.to_string();
        let payload_line = formatted
            .lines()
            .find_map(|line| line.strip_prefix(DELIVERY_CONFLICT_MARKER))
            .expect("formatted error must include canonical structured marker");
        let parsed: Value = serde_json::from_str(payload_line)?;
        assert_eq!(parsed["code"], json!(DELIVERY_CONFLICT_CODE));
        assert_eq!(parsed["conflicts"], json!(["a.txt", "b.txt"]));
        assert_eq!(parsed["detail"], json!(conflict.detail));

        assert_eq!(fs::read_to_string(root.join("a.txt"))?, local_a);
        assert_eq!(fs::read_to_string(root.join("b.txt"))?, local_b);
        assert_eq!(git(root, &["write-tree"])?, tree_before);
        Ok(())
    }

    #[test]
    fn snapshot_working_tree_preserves_index_and_diffs_with_path_filter() -> Result<()> {
        let dir = init_repo()?;
        let root = dir.path();
        fs::write(root.join(".gitignore"), "*.ignored\n")?;
        fs::write(root.join("a.txt"), "base-a\n")?;
        fs::write(root.join("b.txt"), "base-b\n")?;
        fs::write(root.join("c.txt"), "base-c\n")?;
        fs::create_dir_all(root.join("dir2"))?;
        fs::write(root.join("dir2/y.txt"), "base-y\n")?;
        git(root, &["add", "."])?;
        git(root, &["commit", "-m", "seed"])?;

        // Prepare dirty working tree: staged-then-edited, unstaged, deleted, untracked, and ignored.
        fs::write(root.join("a.txt"), "staged-a\n")?;
        git(root, &["add", "a.txt"])?;
        fs::write(root.join("a.txt"), "worktree-a\n")?;
        fs::write(root.join("b.txt"), "worktree-b\n")?;
        fs::remove_file(root.join("c.txt"))?;
        fs::write(root.join("untracked.txt"), "keep-me\n")?;
        fs::write(root.join("cache.ignored"), "ignored-data\n")?;

        let real_index_before = git(root, &["write-tree"])?;
        let status_before = git(root, &["status", "--porcelain=v1", "-z"])?;

        let snap_before = snapshot_working_tree(root)?;

        // Real index, status, and working tree must remain untouched.
        assert_eq!(git(root, &["write-tree"])?, real_index_before);
        assert_eq!(git(root, &["status", "--porcelain=v1", "-z"])?, status_before);
        assert_eq!(fs::read_to_string(root.join("a.txt"))?, "worktree-a\n");
        assert_eq!(git(root, &["show", ":a.txt"])?, "staged-a");

        // Snapshot reflects full disk working tree and excludes deleted/ignored files.
        assert_eq!(
            git(root, &["show", &format!("{snap_before}:a.txt")])?,
            "worktree-a"
        );
        assert_eq!(
            git(root, &["show", &format!("{snap_before}:untracked.txt")])?,
            "keep-me"
        );
        assert!(git(root, &["cat-file", "-e", &format!("{snap_before}:c.txt")]).is_err());
        assert!(
            git(
                root,
                &["cat-file", "-e", &format!("{snap_before}:cache.ignored")]
            )
            .is_err()
        );

        // Apply incremental changes and capture a second snapshot.
        fs::create_dir_all(root.join("dir1"))?;
        fs::write(root.join("dir1/x.txt"), "new-x\n")?;
        fs::write(root.join("dir2/y.txt"), "updated-y\n")?;
        fs::remove_file(root.join("untracked.txt"))?;

        let snap_after = snapshot_working_tree(root)?;
        assert_eq!(
            diff_trees_name_status(root, &snap_before, &snap_before, None)?,
            Vec::new()
        );
        assert_eq!(
            diff_trees_name_status(root, &snap_before, &snap_after, None)?,
            vec![
                TreeFileChange {
                    path: "dir1/x.txt".into(),
                    kind: "add",
                },
                TreeFileChange {
                    path: "dir2/y.txt".into(),
                    kind: "update",
                },
                TreeFileChange {
                    path: "untracked.txt".into(),
                    kind: "delete",
                },
            ]
        );
        assert_eq!(
            diff_trees_name_status(
                root,
                &snap_before,
                &snap_after,
                Some(&["./dir1\\".into()])
            )?,
            vec![TreeFileChange {
                path: "dir1/x.txt".into(),
                kind: "add",
            }]
        );
        assert_eq!(
            diff_trees_name_status(root, &snap_before, &snap_after, Some(&[".".into()]))?.len(),
            3
        );
        Ok(())
    }

    #[test]
    fn snapshot_working_tree_works_on_unborn_repo() -> Result<()> {
        let dir = init_repo()?;
        let root = dir.path();

        let empty_snap = snapshot_working_tree(root)?;
        assert!(!empty_snap.is_empty());

        fs::write(root.join("first.txt"), "hello\n")?;
        let next_snap = snapshot_working_tree(root)?;
        assert_eq!(
            diff_trees_name_status(root, &empty_snap, &next_snap, None)?,
            vec![TreeFileChange {
                path: "first.txt".into(),
                kind: "add",
            }]
        );
        assert!(git(root, &["rev-parse", "--verify", "HEAD"]).is_err());
        assert_eq!(
            git(root, &["status", "--porcelain=v1"])?,
            "?? first.txt"
        );
        Ok(())
    }

    #[test]
    fn diff_commit_scoped_filters_patches_numstat_and_rejects_out_of_scope_files() -> Result<()> {
        let dir = init_repo()?;
        let root = dir.path();
        fs::create_dir_all(root.join("dir_a/sub"))?;
        fs::create_dir_all(root.join("dir_ab"))?;
        fs::create_dir_all(root.join("dir_b"))?;
        fs::write(root.join("dir_a/a.txt"), "a1\n")?;
        fs::write(root.join("dir_a/sub/nested.txt"), "n1\n")?;
        fs::write(root.join("dir_ab/sibling.txt"), "ab1\n")?;
        fs::write(root.join("dir_b/b.txt"), "b1\n")?;
        git(root, &["add", "."])?;
        git(root, &["commit", "-m", "seed"])?;
        let before = snapshot_working_tree(root)?;

        fs::write(root.join("dir_a/a.txt"), "a1\na2\n")?;
        fs::write(root.join("dir_a/sub/nested.txt"), "n1\nn2\n")?;
        fs::write(root.join("dir_ab/sibling.txt"), "ab1\nab2\n")?;
        fs::write(root.join("dir_b/b.txt"), "b1\nb2\n")?;
        let after = snapshot_working_tree(root)?;

        assert_eq!(normalize_scope_paths(&[]), None);
        assert_eq!(normalize_scope_paths(&[".".into(), "dir_a".into()]), None);
        assert_eq!(
            normalize_scope_paths(&["./dir_a\\".into(), "dir_a/".into(), "dir_b/b.txt".into()]),
            Some(vec!["dir_a".into(), "dir_b/b.txt".into()])
        );

        let scope_a = vec!["./dir_a\\".to_owned()];
        let patch_a = diff_commit_scoped(root, &before, &after, None, Some(&scope_a))?;
        assert!(patch_a.contains("dir_a/a.txt"));
        assert!(patch_a.contains("dir_a/sub/nested.txt"));
        assert!(!patch_a.contains("dir_ab/sibling.txt"));
        assert!(!patch_a.contains("dir_b/b.txt"));

        let numstat_a = String::from_utf8_lossy(&diff_commit_numstat_scoped(
            root,
            &before,
            &after,
            None,
            Some(&scope_a),
        )?)
        .into_owned();
        assert!(numstat_a.contains("dir_a/a.txt"));
        assert!(numstat_a.contains("dir_a/sub/nested.txt"));
        assert!(!numstat_a.contains("dir_ab/sibling.txt"));
        assert!(!numstat_a.contains("dir_b/b.txt"));

        // Single file inside directory scope (including backslash normalization) succeeds.
        let single_in = diff_commit_scoped(
            root,
            &before,
            &after,
            Some("./dir_a\\sub/nested.txt"),
            Some(&scope_a),
        )?;
        assert!(single_in.contains("dir_a/sub/nested.txt"));
        assert!(!single_in.contains("dir_a/a.txt"));
        let single_in_stat = String::from_utf8_lossy(&diff_commit_numstat_scoped(
            root,
            &before,
            &after,
            Some("dir_a/sub/nested.txt"),
            Some(&scope_a),
        )?)
        .into_owned();
        assert!(single_in_stat.contains("dir_a/sub/nested.txt"));
        assert!(!single_in_stat.contains("dir_a/a.txt"));

        // Out-of-scope file, sibling prefix, root '.', and broader parent dir all return empty.
        for leaked in ["dir_b/b.txt", "dir_ab/sibling.txt", "."] {
            assert_eq!(
                diff_commit_scoped(root, &before, &after, Some(leaked), Some(&scope_a))?,
                "",
                "patch must block out-of-scope {leaked}"
            );
            assert!(
                diff_commit_numstat_scoped(root, &before, &after, Some(leaked), Some(&scope_a))?
                    .is_empty(),
                "numstat must block out-of-scope {leaked}"
            );
        }
        let file_scope = vec!["dir_a/a.txt".to_owned()];
        assert_eq!(
            diff_commit_scoped(root, &before, &after, Some("dir_a"), Some(&file_scope))?,
            ""
        );
        assert!(
            diff_commit_numstat_scoped(root, &before, &after, Some("dir_a"), Some(&file_scope))?
                .is_empty()
        );
        assert!(
            diff_commit_scoped(root, &before, &after, Some("dir_a/a.txt"), Some(&file_scope))?
                .contains("+a2")
        );

        // Empty or whole-repo scope leaves diff unrestricted.
        let full_from_dot =
            diff_commit_scoped(root, &before, &after, None, Some(&[".".to_owned()]))?;
        assert!(full_from_dot.contains("dir_a/a.txt"));
        assert!(full_from_dot.contains("dir_b/b.txt"));
        assert!(full_from_dot.contains("dir_ab/sibling.txt"));
        Ok(())
    }

    #[test]
    fn restore_paths_from_tree_preserves_real_index_and_untouched_files() -> Result<()> {
        let dir = init_repo()?;
        let root = dir.path();
        fs::write(root.join("keep.txt"), "base-keep\n")?;
        fs::write(root.join("staged.txt"), "base-staged\n")?;
        fs::write(root.join("target.txt"), "base-target\n")?;
        fs::write(root.join("deleted.txt"), "base-deleted\n")?;
        git(root, &["add", "."])?;
        git(root, &["commit", "-m", "seed"])?;

        // User pre-existing dirty & staged changes.
        fs::write(root.join("staged.txt"), "user-staged\n")?;
        git(root, &["add", "staged.txt"])?;
        fs::write(root.join("staged.txt"), "user-staged-worktree\n")?;
        fs::write(root.join("keep.txt"), "user-keep\n")?;
        fs::write(root.join("target.txt"), "user-pre-target\n")?;
        fs::write(root.join("user_untracked.txt"), "stay\n")?;

        let index_before = git(root, &["write-tree"])?;
        let before_tree = snapshot_working_tree(root)?;

        // Direct task edits target.txt, deletes deleted.txt, adds nested/added.txt.
        fs::write(root.join("target.txt"), "task-target\n")?;
        fs::remove_file(root.join("deleted.txt"))?;
        fs::create_dir_all(root.join("nested/sub"))?;
        fs::write(root.join("nested/sub/added.txt"), "added\n")?;

        restore_paths_from_tree(
            root,
            &before_tree,
            &["target.txt".into(), "deleted.txt".into()],
            &["nested/sub/added.txt".into()],
        )?;

        assert_eq!(fs::read_to_string(root.join("target.txt"))?, "user-pre-target\n");
        assert_eq!(fs::read_to_string(root.join("deleted.txt"))?, "base-deleted\n");
        assert!(!root.join("nested/sub/added.txt").exists());
        assert!(!root.join("nested").exists());
        assert_eq!(fs::read_to_string(root.join("keep.txt"))?, "user-keep\n");
        assert_eq!(
            fs::read_to_string(root.join("staged.txt"))?,
            "user-staged-worktree\n"
        );
        assert_eq!(fs::read_to_string(root.join("user_untracked.txt"))?, "stay\n");
        assert_eq!(git(root, &["write-tree"])?, index_before);
        assert_eq!(git(root, &["show", ":staged.txt"])?, "user-staged");
        Ok(())
    }

    #[test]
    fn export_binary_patch_scoped_and_apply_to_index_respect_scope_and_detect_conflicts()
    -> Result<()> {
        let dir = init_repo()?;
        let root = dir.path();
        fs::write(root.join("a.txt"), "1\n2\n3\n4\n5\n")?;
        fs::write(root.join("b.txt"), "b1\n")?;
        git(root, &["add", "."])?;
        git(root, &["commit", "-m", "seed"])?;
        let base = git(root, &["rev-parse", "HEAD"])?;

        let before = snapshot_working_tree(root)?;
        fs::write(root.join("a.txt"), "1\n2\n3\n4\n5-direct\n")?;
        fs::write(root.join("b.txt"), "b2-out-of-scope\n")?;
        fs::write(root.join("added.txt"), "new-file\n")?;
        let after = snapshot_working_tree(root)?;

        let scope = vec!["a.txt".to_owned(), "added.txt".to_owned()];
        let (patch, files) = export_binary_patch_scoped(root, &before, &after, Some(&scope))?;
        assert_eq!(files, vec!["a.txt", "added.txt"]);

        let wt = tempfile::tempdir()?;
        let wt_path = wt.path().join("cand");
        git(
            root,
            &["worktree", "add", "--detach", wt_path.to_str().unwrap(), &base],
        )?;
        apply_patch_to_index(&wt_path, &patch)?;
        assert_eq!(
            fs::read_to_string(wt_path.join("a.txt"))?,
            "1\n2\n3\n4\n5-direct\n"
        );
        assert_eq!(fs::read_to_string(wt_path.join("b.txt"))?, "b1\n");
        assert_eq!(fs::read_to_string(wt_path.join("added.txt"))?, "new-file\n");
        let staged = git(&wt_path, &["diff", "--cached", "--name-only"])?;
        assert_eq!(staged.lines().collect::<Vec<_>>(), vec!["a.txt", "added.txt"]);
        git(
            root,
            &["worktree", "remove", "--force", wt_path.to_str().unwrap()],
        )?;
        Ok(())
    }

    #[test]
    fn diff_worktree_name_status_includes_committed_unstaged_deleted_and_untracked_without_touching_index()
    -> Result<()> {
        let dir = init_repo()?;
        let root = dir.path();
        fs::write(root.join(".gitignore"), "*.ignored\n")?;
        fs::write(root.join("a.txt"), "base-a\n")?;
        fs::write(root.join("b.txt"), "base-b\n")?;
        git(root, &["add", "."])?;
        git(root, &["commit", "-m", "base"])?;
        let base = git(root, &["rev-parse", "HEAD"])?;

        // Committed change relative to base.
        fs::write(root.join("committed.txt"), "c1\n")?;
        git(root, &["add", "committed.txt"])?;
        git(root, &["commit", "-m", "committed add"])?;

        // Working tree edits: modified, deleted, untracked, and ignored.
        fs::write(root.join("a.txt"), "edited-a\n")?;
        fs::remove_file(root.join("b.txt"))?;
        fs::write(root.join("untracked.txt"), "u1\n")?;
        fs::write(root.join("skip.ignored"), "ignored\n")?;

        let index_before = git(root, &["write-tree"])?;
        let raw = diff_worktree_name_status(root, &base)?;
        assert_eq!(git(root, &["write-tree"])?, index_before);

        let text = String::from_utf8_lossy(&raw);
        let mut parts = text.split_terminator('\0');
        let mut entries = Vec::new();
        while let Some(status) = parts.next() {
            if status.is_empty() {
                continue;
            }
            let path = parts.next().context("missing path")?;
            entries.push((status.to_owned(), path.replace('\\', "/")));
        }
        entries.sort();
        assert_eq!(
            entries,
            vec![
                ("A".into(), "committed.txt".into()),
                ("A".into(), "untracked.txt".into()),
                ("D".into(), "b.txt".into()),
                ("M".into(), "a.txt".into()),
            ]
        );
        Ok(())
    }
}
