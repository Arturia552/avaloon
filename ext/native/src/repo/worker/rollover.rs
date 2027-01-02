//! Context-window rollover, deterministic handoff summary synthesis, and worker prompt rebuilding.

use super::super::*;
use super::{direct, fork, lifecycle, schedule};
use crate::prompts::{RequestBudget, request_tokens};

pub(crate) const MAX_WORKER_COMPACT_RECOVERIES: usize = 2;

const WORKER_ROLLOVER_STATUS_MAX_CHARS: usize = 450;
const WORKER_ROLLOVER_DIFF_MAX_CHARS: usize = 550;
const WORKER_ROLLOVER_DIFF_SYMBOLS_MAX_CHARS: usize = 550;
const WORKER_COMPACT_STATUS_MAX_CHARS: usize = 200;
const WORKER_COMPACT_DIFF_MAX_CHARS: usize = 220;
const WORKER_COMPACT_DIFF_SYMBOLS_MAX_CHARS: usize = 220;
const WORKER_ROLLOVER_READONLY_STATUS_MAX_LINES: usize = 12;
const WORKER_COMPACT_READONLY_STATUS_MAX_LINES: usize = 6;
const DIRECT_GIT_DIFF_MAX_PATHS: usize = 40;
const WORKER_ROLLOVER_TIMELINE_EVENTS: usize = 12;
const WORKER_ROLLOVER_FILES_SCAN_LIMIT: usize = 200;
const WORKER_ROLLOVER_COMMANDS_SCAN_LIMIT: usize = 400;
const WORKER_HANDOFF_SUMMARY_HEAD_MAX_CHARS: usize = 220;
const WORKER_ROLLOVER_NORMAL_SUMMARY_MAX_CHARS: usize = 2_400;
const WORKER_ROLLOVER_COMPACT_SUMMARY_MAX_CHARS: usize = 1_050;

pub(super) fn run_context_window(run: &Value) -> crate::prompts::context::ContextWindow {
    if run["provider"] == "codex"
        && run["last_turn"].is_string()
        && run["last_turn"] != run["last_context_usage"]["turnId"]
    {
        return Default::default();
    }
    crate::prompts::context::ContextWindow::read(
        &run["last_context_usage"],
        run["provider"].as_str().unwrap_or_default(),
        run["thread"].as_str(),
        run["session_model"].as_str(),
        crate::state::now(),
    )
}

pub(super) fn run_context_window_for(
    run: &Value,
    model: Option<&str>,
) -> crate::prompts::context::ContextWindow {
    let model = process::trim_explicit_model(model);
    if model.is_some_and(|m| run["last_context_usage"]["model"] != m)
        || (model.is_none() && run["model_override"] == 1)
    {
        return Default::default();
    }
    run_context_window(run)
}

pub(super) fn parse_worker_handoff_summary(
    raw: &str,
) -> Result<crate::prompts::WorkerHandoffSummary> {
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

pub(super) struct WorkspaceRolloverSnapshot {
    pub(super) environment_header: String,
    pub(super) workspace_state: String,
}

fn normalize_single_line(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn short_sha_8(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(8).collect())
}

fn short_ref(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 12 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        &trimmed[..8]
    } else {
        trimmed
    }
}

fn bound_status_lines(raw: &str, max_lines: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() || max_lines == 0 || max_chars == 0 {
        return String::new();
    }
    let total = lines.len();
    let mut out = String::new();
    let mut kept = 0usize;
    for &line in lines.iter().take(max_lines) {
        let sep = usize::from(!out.is_empty());
        let used = out.chars().count();
        let remaining = max_chars.saturating_sub(used + sep);
        if remaining == 0 {
            break;
        }
        let clipped = if line.chars().count() <= remaining {
            line.to_owned()
        } else if kept == 0 || remaining >= 24 {
            crate::prompts::truncate_chars_counted(line, remaining)
                .0
                .into_owned()
        } else {
            break;
        };
        if sep > 0 {
            out.push('\n');
        }
        out.push_str(&clipped);
        kept += 1;
    }
    let omitted = total.saturating_sub(kept);
    if omitted > 0 {
        let suffix = format!("\n... (+{omitted} more)");
        if out.chars().count() + suffix.chars().count() <= max_chars {
            out.push_str(&suffix);
        }
    }
    crate::prompts::truncate_chars_counted(&out, max_chars)
        .0
        .into_owned()
}

async fn run_git_readonly_bytes_async(
    dir: &Path,
    args: &[&str],
    cancel: &Cancellation,
) -> Option<Vec<u8>> {
    if !dir.is_dir() {
        return None;
    }
    let mut full_args = Vec::with_capacity(args.len() + 1);
    full_args.push("--no-optional-locks");
    full_args.extend_from_slice(args);
    project::git_bytes_cancellable_async(dir, &full_args, cancel)
        .await
        .ok()
}

async fn run_git_readonly_async(
    dir: &Path,
    args: &[&str],
    cancel: &Cancellation,
) -> Option<String> {
    let bytes = run_git_readonly_bytes_async(dir, args, cancel).await?;
    Some(
        String::from_utf8_lossy(&bytes)
            .trim_end_matches(['\r', '\n'])
            .to_owned(),
    )
}

fn run_git_readonly_bytes_sync(
    dir: &Path,
    args: &[&str],
    cancel: &Cancellation,
) -> Option<Vec<u8>> {
    if !dir.is_dir() {
        return None;
    }
    let mut full_args = Vec::with_capacity(args.len() + 1);
    full_args.push("--no-optional-locks");
    full_args.extend_from_slice(args);
    project::git_bytes_cancellable(dir, &full_args, cancel).ok()
}

fn run_git_readonly_sync(dir: &Path, args: &[&str], cancel: &Cancellation) -> Option<String> {
    let bytes = run_git_readonly_bytes_sync(dir, args, cancel)?;
    Some(
        String::from_utf8_lossy(&bytes)
            .trim_end_matches(['\r', '\n'])
            .to_owned(),
    )
}

fn resolve_git_branch_display(
    live_branch: Option<&str>,
    session_branch: Option<&str>,
) -> Option<String> {
    let live = live_branch.map(str::trim).filter(|s| !s.is_empty());
    let session = session_branch.map(str::trim).filter(|s| !s.is_empty());
    match (live, session) {
        (Some("HEAD"), Some(sb)) => Some(format!("{sb} (detached)")),
        (Some("HEAD"), None) => Some("HEAD (detached)".to_owned()),
        (Some(lb), _) => Some(lb.to_owned()),
        (None, Some(sb)) => Some(sb.to_owned()),
        (None, None) => None,
    }
}

fn format_worker_environment_header(
    workspace_mode: &str,
    dir: &Path,
    branch: Option<&str>,
    head: Option<&str>,
    base: &str,
    nsh_restrictions: bool,
) -> String {
    use std::fmt::Write as _;
    let mut out = format!(
        "- 平台：{}/{} | 模式：{workspace_mode} | 目录：{}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        dir.display()
    );
    let mut git_parts = Vec::new();
    if let Some(branch) = branch.map(str::trim).filter(|s| !s.is_empty()) {
        git_parts.push(format!("分支 {branch}"));
    }
    if let Some(head) = head.and_then(short_sha_8) {
        git_parts.push(format!("HEAD {head}"));
    }
    let base_trimmed = base.trim();
    if !base_trimmed.is_empty() {
        git_parts.push(format!("基线 {}", short_ref(base_trimmed)));
    }
    if !git_parts.is_empty() {
        let _ = write!(out, "\n- Git：{}", git_parts.join(" | "));
    }
    let nsh_note = if nsh_restrictions {
        "nsh_restrictions=true（禁止直接运行 nsh 检查/构建）"
    } else {
        "nsh_restrictions=false"
    };
    let mode_note = match workspace_mode {
        "readonly" => "只读模式（严禁修改文件）",
        "direct" => "主工作区原地读写（保留无关改动，不提交/不合并）",
        "canvas" => "会话画布模式（仓库只读，仅通过画布工具编辑分配的虚拟文件）",
        _ => "隔离工作区（测试留待候选阶段，不自行合并）",
    };
    let _ = write!(out, "\n- 约束：{nsh_note} | {mode_note}");
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "workspace state snapshot spans worktree git commands, direct tree diffs, and readonly fallback"
)]
pub(super) async fn collect_workspace_rollover_state(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    base: &str,
    nsh_restrictions: bool,
    previous_task: Option<&str>,
    previous_attempt: Option<&str>,
    workspace: &schedule::WorkerWorkspace,
    budget_mode: crate::prompts::WorkerBudgetMode,
    cancel: &Cancellation,
) -> Result<WorkspaceRolloverSnapshot> {
    use std::fmt::Write as _;
    let (status_cap, diff_cap, symbols_cap, max_symbol_files, max_symbols_per_file, ro_lines) =
        match budget_mode {
            crate::prompts::WorkerBudgetMode::Normal => (
                WORKER_ROLLOVER_STATUS_MAX_CHARS,
                WORKER_ROLLOVER_DIFF_MAX_CHARS,
                WORKER_ROLLOVER_DIFF_SYMBOLS_MAX_CHARS,
                12usize,
                4usize,
                WORKER_ROLLOVER_READONLY_STATUS_MAX_LINES,
            ),
            crate::prompts::WorkerBudgetMode::Compact => (
                WORKER_COMPACT_STATUS_MAX_CHARS,
                WORKER_COMPACT_DIFF_MAX_CHARS,
                WORKER_COMPACT_DIFF_SYMBOLS_MAX_CHARS,
                6usize,
                3usize,
                WORKER_COMPACT_READONLY_STATUS_MAX_LINES,
            ),
        };
    let session_branch: Option<String> = {
        let st = Arc::clone(st);
        let s = s.to_owned();
        tokio::task::spawn_blocking(move || {
            st.read(|db| {
                Ok(db
                    .query_row("SELECT branch FROM sessions WHERE id = ?1", [&s], |r| {
                        r.get::<_, Option<String>>(0)
                    })
                    .optional()?
                    .flatten())
            })
        })
        .await
        .context("读取会话分支信息任务异常退出")??
    };

    match workspace {
        schedule::WorkerWorkspace::Canvas => {
            let environment_header = format_worker_environment_header(
                "canvas",
                dir,
                None,
                None,
                "",
                false,
            );
            Ok(WorkspaceRolloverSnapshot {
                environment_header,
                workspace_state: "会话画布协作模式（仓库只读，未修改仓库文件），以下结合目标画布虚拟文件与前序进度续作。".to_owned(),
            })
        }
        schedule::WorkerWorkspace::Readonly => {
            let is_git_repo =
                run_git_readonly_async(dir, &["rev-parse", "--is-inside-work-tree"], cancel)
                    .await
                    .is_some_and(|out| out.trim() == "true");
            ensure!(!cancel.is_cancelled(), "任务已停止");
            let (branch, head, status_short) = if is_git_repo {
                let live_branch =
                    run_git_readonly_async(dir, &["rev-parse", "--abbrev-ref", "HEAD"], cancel)
                        .await;
                let head = run_git_readonly_async(dir, &["rev-parse", "HEAD"], cancel)
                    .await
                    .and_then(|s| short_sha_8(&s));
                let status = run_git_readonly_async(
                    dir,
                    &["status", "--short", "--untracked-files=normal"],
                    cancel,
                )
                .await
                .unwrap_or_default();
                ensure!(!cancel.is_cancelled(), "任务已停止");
                (
                    resolve_git_branch_display(live_branch.as_deref(), session_branch.as_deref()),
                    head,
                    status,
                )
            } else {
                (None, None, String::new())
            };
            let environment_header = format_worker_environment_header(
                "readonly",
                dir,
                branch.as_deref(),
                head.as_deref(),
                base,
                nsh_restrictions,
            );
            let mut out = String::new();
            if is_git_repo {
                let mut refs = Vec::new();
                if let Some(ref b) = branch {
                    refs.push(format!("分支 {b}"));
                }
                if let Some(ref h) = head {
                    refs.push(format!("HEAD {h}"));
                }
                if refs.is_empty() {
                    out.push_str("只读工作区模式（未修改仓库文件）。\n");
                } else {
                    let _ = writeln!(
                        out,
                        "只读工作区模式（未修改仓库文件；{}）。",
                        refs.join("，")
                    );
                }
                let bounded_status = bound_status_lines(&status_short, ro_lines, status_cap);
                if bounded_status.is_empty() {
                    out.push_str("git status: 当前无未提交改动。");
                } else {
                    let _ = write!(out, "git status --short（只读参考）：\n{bounded_status}");
                }
            } else {
                out.push_str("只读工作区模式（未修改仓库文件），以下结合前序调研与执行摘要续作。");
            }
            Ok(WorkspaceRolloverSnapshot {
                environment_header,
                workspace_state: out.trim().to_owned(),
            })
        }
        schedule::WorkerWorkspace::Worktree { start_head, .. } => {
            let is_git_repo =
                run_git_readonly_async(dir, &["rev-parse", "--is-inside-work-tree"], cancel)
                    .await
                    .is_some_and(|out| out.trim() == "true");
            ensure!(!cancel.is_cancelled(), "任务已停止");
            let (branch, head, status, diff_since_start, diff_u0_start, diff_since_base, diff_u0_base) =
                if is_git_repo {
                    let live_branch = run_git_readonly_async(
                        dir,
                        &["rev-parse", "--abbrev-ref", "HEAD"],
                        cancel,
                    )
                    .await;
                    let head = run_git_readonly_async(dir, &["rev-parse", "HEAD"], cancel)
                        .await
                        .and_then(|s| short_sha_8(&s));
                    let status = run_git_readonly_async(
                        dir,
                        &["status", "--short", "--untracked-files=normal"],
                        cancel,
                    )
                    .await
                    .unwrap_or_default();
                    let diff_since_start = run_git_readonly_async(
                        dir,
                        &["diff", "--stat", start_head, "--"],
                        cancel,
                    )
                    .await
                    .unwrap_or_default();
                    let diff_u0_start = run_git_readonly_async(
                        dir,
                        &["diff", "-U0", start_head, "--"],
                        cancel,
                    )
                    .await
                    .unwrap_or_default();
                    let (diff_since_base, diff_u0_base) =
                        if !base.is_empty() && base != start_head.as_str() {
                            let stat = run_git_readonly_async(
                                dir,
                                &["diff", "--stat", base, start_head, "--"],
                                cancel,
                            )
                            .await
                            .unwrap_or_default();
                            let u0 = if diff_u0_start.trim().is_empty() {
                                run_git_readonly_async(
                                    dir,
                                    &["diff", "-U0", base, start_head, "--"],
                                    cancel,
                                )
                                .await
                                .unwrap_or_default()
                            } else {
                                String::new()
                            };
                            (stat, u0)
                        } else {
                            (String::new(), String::new())
                        };
                    ensure!(!cancel.is_cancelled(), "任务已停止");
                    (
                        resolve_git_branch_display(
                            live_branch.as_deref(),
                            session_branch.as_deref(),
                        ),
                        head,
                        status,
                        diff_since_start,
                        diff_u0_start,
                        diff_since_base,
                        diff_u0_base,
                    )
                } else {
                    (
                        None,
                        None,
                        String::new(),
                        String::new(),
                        String::new(),
                        String::new(),
                        String::new(),
                    )
                };
            let environment_header = format_worker_environment_header(
                "worktree",
                dir,
                branch.as_deref(),
                head.as_deref(),
                base,
                nsh_restrictions,
            );
            let mut out = String::new();
            let status = status.trim();
            if status.is_empty() {
                out.push_str("git status: 当前无未提交改动。\n");
            } else {
                let (clipped, _) = crate::prompts::truncate_head_tail_counted(status, status_cap);
                let _ = writeln!(out, "git status --short:\n{clipped}");
            }
            let short_head = short_ref(start_head);
            let diff_since_start = diff_since_start.trim();
            if !diff_since_start.is_empty() {
                let (clipped, _) =
                    crate::prompts::truncate_head_tail_counted(diff_since_start, diff_cap);
                let _ = writeln!(
                    out,
                    "相对本轮起点 ({short_head}) 的差异统计 (git diff --stat):\n{clipped}"
                );
            }
            let symbols_from_start = compaction_facts::extract_diff_symbol_summary(
                &diff_u0_start,
                max_symbol_files,
                max_symbols_per_file,
                symbols_cap,
            );
            if !symbols_from_start.is_empty() {
                let _ = writeln!(
                    out,
                    "关键改动符号摘要 (git diff -U0 {short_head}..工作区):\n{symbols_from_start}"
                );
            } else if !diff_u0_base.trim().is_empty() {
                let symbols_from_base = compaction_facts::extract_diff_symbol_summary(
                    &diff_u0_base,
                    max_symbol_files,
                    max_symbols_per_file,
                    symbols_cap,
                );
                if !symbols_from_base.is_empty() {
                    let short_base = short_ref(base);
                    let _ = writeln!(
                        out,
                        "前序已提交关键改动符号摘要 (git diff -U0 {short_base}..{short_head}):\n{symbols_from_base}"
                    );
                }
            }
            let diff_since_base = diff_since_base.trim();
            if !diff_since_base.is_empty() {
                let short_base = short_ref(base);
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
            Ok(WorkspaceRolloverSnapshot {
                environment_header,
                workspace_state: out.trim().to_owned(),
            })
        }
        schedule::WorkerWorkspace::Direct(baseline) => {
            let st = Arc::clone(st);
            let root = root.to_owned();
            let s = s.to_owned();
            let tid = tid.to_owned();
            let attempt = attempt.to_owned();
            let dir = dir.to_path_buf();
            let base = base.to_owned();
            let before_tree = baseline.before_tree.clone();
            let snapshot_id = baseline.snapshot_id;
            let baseline_paths = baseline.paths.clone();
            let clip_paths = baseline.clip_paths.clone();
            let turn_before_tree = baseline.turn_before_tree.clone();
            let previous_task = previous_task.map(str::to_owned);
            let previous_attempt = previous_attempt.map(str::to_owned);
            let cancel = cancel.clone();
            tokio::task::spawn_blocking(move || -> Result<WorkspaceRolloverSnapshot> {
                ensure!(!cancel.is_cancelled(), "任务已停止");
                let changed = {
                    let snapshot_gate = st.gate("direct-snapshot", &root);
                    let _snapshot_guard =
                        snapshot_gate.lock().expect("direct snapshot lock poisoned");
                    ensure!(!cancel.is_cancelled(), "任务已停止");
                    let repo_root = Path::new(&root);
                    let current_tree = project::snapshot_working_tree(repo_root)?;
                    let base_scope = if baseline_paths.is_none()
                        && direct::has_concurrent_direct_activity(
                            &st,
                            &root,
                            &tid,
                            &attempt,
                            snapshot_id,
                        )? {
                        clip_paths
                    } else {
                        baseline_paths
                    };
                    let scope_paths = direct::expand_direct_turn_scope(
                        repo_root,
                        base_scope,
                        turn_before_tree.as_deref(),
                        &current_tree,
                    )?;
                    project::diff_trees_name_status(
                        repo_root,
                        &before_tree,
                        &current_tree,
                        scope_paths.as_deref(),
                    )?
                };
                ensure!(!cancel.is_cancelled(), "任务已停止");

                let repo_root = Path::new(&root);
                let is_git_repo = run_git_readonly_sync(
                    repo_root,
                    &["rev-parse", "--is-inside-work-tree"],
                    &cancel,
                )
                .is_some_and(|out| out.trim() == "true");
                let (branch, head) = if is_git_repo {
                    let live_branch = run_git_readonly_sync(
                        repo_root,
                        &["rev-parse", "--abbrev-ref", "HEAD"],
                        &cancel,
                    );
                    let head = run_git_readonly_sync(repo_root, &["rev-parse", "HEAD"], &cancel)
                        .and_then(|s| short_sha_8(&s));
                    (
                        resolve_git_branch_display(
                            live_branch.as_deref(),
                            session_branch.as_deref(),
                        ),
                        head,
                    )
                } else {
                    (None, None)
                };
                let environment_header = format_worker_environment_header(
                    "direct",
                    &dir,
                    branch.as_deref(),
                    head.as_deref(),
                    &base,
                    nsh_restrictions,
                );

                let workspace_state = if !changed.is_empty() {
                    let formatted = format_tree_file_changes(&changed, status_cap);
                    let mut out = format!(
                        "主工作区相对 DirectBaseline 的已变更文件：\n{formatted}\n"
                    );
                    if is_git_repo {
                        let candidate_paths: Vec<&str> = changed
                            .iter()
                            .map(|f| f.path.as_str())
                            .filter(|p| !p.is_empty())
                            .take(DIRECT_GIT_DIFF_MAX_PATHS)
                            .collect();
                        if !candidate_paths.is_empty() {
                            let mut ls_args = Vec::with_capacity(candidate_paths.len() + 3);
                            ls_args.extend_from_slice(&["ls-files", "-z", "--"]);
                            ls_args.extend_from_slice(&candidate_paths);
                            let tracked_paths: Vec<String> =
                                run_git_readonly_bytes_sync(repo_root, &ls_args, &cancel)
                                    .map(|bytes| {
                                        bytes
                                            .split(|&b| b == 0)
                                            .filter(|chunk| !chunk.is_empty())
                                            .map(|chunk| {
                                                String::from_utf8_lossy(chunk).into_owned()
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                            if !tracked_paths.is_empty() {
                                let mut stat_args: Vec<&str> = Vec::with_capacity(tracked_paths.len() + 4);
                                stat_args.extend_from_slice(&["diff", "--stat"]);
                                if head.is_some() {
                                    stat_args.push("HEAD");
                                }
                                stat_args.push("--");
                                stat_args.extend(tracked_paths.iter().map(String::as_str));
                                if let Some(raw_stat) =
                                    run_git_readonly_sync(repo_root, &stat_args, &cancel)
                                {
                                    let trimmed = raw_stat.trim();
                                    if !trimmed.is_empty() {
                                        let (clipped, _) =
                                            crate::prompts::truncate_head_tail_counted(
                                                trimmed, diff_cap,
                                            );
                                        let _ = writeln!(
                                            out,
                                            "已跟踪改动文件差异统计 (git diff --stat):\n{clipped}"
                                        );
                                    }
                                }

                                let mut u0_args: Vec<&str> = Vec::with_capacity(tracked_paths.len() + 4);
                                u0_args.extend_from_slice(&["diff", "-U0"]);
                                if head.is_some() {
                                    u0_args.push("HEAD");
                                }
                                u0_args.push("--");
                                u0_args.extend(tracked_paths.iter().map(String::as_str));
                                if let Some(raw_u0) =
                                    run_git_readonly_sync(repo_root, &u0_args, &cancel)
                                {
                                    let symbols = compaction_facts::extract_diff_symbol_summary(
                                        &raw_u0,
                                        max_symbol_files,
                                        max_symbols_per_file,
                                        symbols_cap,
                                    );
                                    if !symbols.is_empty() {
                                        let _ = writeln!(
                                            out,
                                            "已跟踪改动符号摘要 (git diff -U0):\n{symbols}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                    ensure!(!cancel.is_cancelled(), "任务已停止");
                    out.trim().to_owned()
                } else if let Some(prev_att) = previous_attempt.as_deref()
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
                        let formatted =
                            format_timeline_files_event(&items, status_cap + diff_cap);
                        format!(
                            "主工作区本轮基线后暂无新增改动；前序轮次改动文件：\n{formatted}"
                        )
                    } else {
                        "主工作区相对 DirectBaseline 暂无新增改动。".to_owned()
                    }
                } else {
                    "主工作区相对 DirectBaseline 暂无新增改动。".to_owned()
                };

                Ok(WorkspaceRolloverSnapshot {
                    environment_header,
                    workspace_state,
                })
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

pub(super) struct DedupedErrorEntry {
    fingerprint: String,
    count: usize,
    command: Option<String>,
    exit_code: Option<i64>,
    tail: String,
    last_id: i64,
}

pub(super) struct AggregatedFileChange {
    path: String,
    kind: String,
}

pub(super) struct VerificationCommandStatus {
    command: String,
    passed: bool,
    exit_code: i64,
    detail: Option<String>,
    last_id: i64,
}

#[derive(Default)]
pub(super) struct AttemptTimelineFacts {
    deduped_errors: Vec<DedupedErrorEntry>,
    changed_files: Vec<AggregatedFileChange>,
    verification_commands: Vec<VerificationCommandStatus>,
    process_tail: Vec<(u8, String)>,
}

fn format_error_tail(raw: &str, max_chars: usize) -> String {
    let norm = normalize_single_line(raw);
    if norm.is_empty() || max_chars == 0 {
        return String::new();
    }
    if norm.chars().count() <= max_chars {
        return norm;
    }
    if max_chars <= 3 {
        return crate::prompts::take_suffix_chars(&norm, max_chars).to_owned();
    }
    let suffix = crate::prompts::take_suffix_chars(&norm, max_chars - 3).trim_start();
    format!("...{suffix}")
}

fn command_program_name(token: &str) -> String {
    let trimmed = token.trim_matches(['"', '\'', '`']);
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stripped) = lower.strip_suffix(ext) {
            return stripped.to_owned();
        }
    }
    lower
}

fn is_verification_script_name(name: &str) -> bool {
    let clean = name.trim_matches(['"', '\'']).to_ascii_lowercase();
    matches!(
        clean.as_str(),
        "test" | "check" | "lint" | "typecheck" | "type-check" | "build" | "verify" | "tsc"
            | "clippy" | "e2e"
    ) || clean.starts_with("test:")
        || clean.starts_with("check:")
        || clean.starts_with("lint:")
        || clean.starts_with("typecheck:")
        || clean.starts_with("build:")
        || clean.starts_with("verify:")
}

fn segment_is_verification_command(segment: &str) -> bool {
    let raw_tokens: Vec<&str> = segment.split_whitespace().collect();
    if raw_tokens.is_empty() {
        return false;
    }
    let mut idx = 0usize;
    while idx < raw_tokens.len() {
        let tok = raw_tokens[idx];
        let prog = command_program_name(tok);
        if (tok.contains('=') && !tok.starts_with('-'))
            || matches!(prog.as_str(), "env" | "time" | "npx" | "pnpx" | "bunx")
        {
            idx += 1;
            continue;
        }
        if prog == "timeout" {
            idx += 2;
            continue;
        }
        break;
    }
    if idx >= raw_tokens.len() {
        return false;
    }
    let prog = command_program_name(raw_tokens[idx]);
    let args = &raw_tokens[idx + 1..];
    let first_arg = args
        .iter()
        .copied()
        .find(|a| !a.starts_with('-'))
        .map(|a| a.trim_matches(['"', '\'']).to_ascii_lowercase());

    match prog.as_str() {
        "tsc" | "eslint" | "biome" | "oxlint" | "vitest" | "jest" | "mocha" | "playwright"
        | "cypress" | "pytest" | "mypy" | "pyright" | "flake8" | "tox" | "golangci-lint"
        | "ctest" | "rustc" | "stylelint" | "hadolint" | "shellcheck" => true,
        "cargo" => {
            let cargo_sub = args
                .iter()
                .copied()
                .find(|a| !a.starts_with('-') && !a.starts_with('+'))
                .map(|a| a.trim_matches(['"', '\'']).to_ascii_lowercase());
            match cargo_sub.as_deref() {
                Some("check" | "test" | "clippy" | "build" | "nextest" | "miri" | "doc") => true,
                Some("fmt") => args.contains(&"--check"),
                _ => false,
            }
        }
        "npm" | "pnpm" | "yarn" | "bun" => match first_arg.as_deref() {
            Some("test" | "t" | "check" | "lint" | "typecheck" | "type-check" | "build"
            | "verify") => true,
            Some("run") => args
                .iter()
                .skip_while(|&&a| a != "run")
                .nth(1)
                .is_some_and(|script| is_verification_script_name(script)),
            Some(other) if prog == "yarn" => is_verification_script_name(other),
            _ => false,
        },
        "deno" => matches!(
            first_arg.as_deref(),
            Some("test" | "check" | "lint" | "compile")
        ),
        "go" => matches!(first_arg.as_deref(), Some("test" | "vet" | "build")),
        "ruff" => matches!(first_arg.as_deref(), Some("check")),
        "python" | "python3" | "py" => args
            .windows(2)
            .any(|w| {
                w[0] == "-m"
                    && matches!(
                        w[1].trim_matches(['"', '\'']).to_ascii_lowercase().as_str(),
                        "pytest" | "unittest" | "mypy" | "pyright" | "ruff" | "flake8"
                    )
            }),
        "uv" => {
            first_arg.as_deref() == Some("run")
                && args
                    .iter()
                    .skip_while(|&&a| a != "run")
                    .nth(1)
                    .is_some_and(|next| {
                        matches!(
                            command_program_name(next).as_str(),
                            "pytest" | "mypy" | "pyright" | "ruff" | "flake8" | "python"
                                | "python3"
                        )
                    })
        }
        "mvn" | "mvnw" | "gradle" | "gradlew" => args.iter().any(|a| {
            matches!(
                a.trim_matches(['"', '\'']).to_ascii_lowercase().as_str(),
                "test" | "verify" | "check" | "compile" | "test-compile" | "build" | "package"
            )
        }),
        "make" | "just" => first_arg
            .as_deref()
            .is_some_and(is_verification_script_name),
        "nsh" => matches!(
            first_arg.as_deref(),
            Some("check" | "test" | "build" | "lint")
        ),
        "dotnet" => matches!(first_arg.as_deref(), Some("test" | "build")),
        _ => false,
    }
}

fn is_verification_command(command: &str) -> bool {
    let stripped = viewmodel::strip_shell_wrapper(command);
    if stripped.is_empty() {
        return false;
    }
    let mut start = 0usize;
    let bytes = stripped.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b';' if !in_single && !in_double => {
                if segment_is_verification_command(&stripped[start..i]) {
                    return true;
                }
                start = i + 1;
            }
            b'&' | b'|' if !in_single && !in_double && bytes.get(i + 1) == Some(&bytes[i]) => {
                if segment_is_verification_command(&stripped[start..i]) {
                    return true;
                }
                i += 2;
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    segment_is_verification_command(&stripped[start..])
}

fn scan_attempt_errors_and_failed_commands(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    tail_cap: usize,
) -> Result<Vec<DedupedErrorEntry>> {
    let mut raw_rows = rows(
        db,
        "SELECT id, event AS 'event:json' FROM timeline
         WHERE requirement = ?1 AND task = ?2 AND attempt = ?3
           AND json_extract(event, '$.kind') IN ('error', 'command')
         ORDER BY id DESC LIMIT ?4",
        params![s, task, attempt, WORKER_ROLLOVER_COMMANDS_SCAN_LIMIT as i64],
    )?;
    raw_rows.reverse();

    struct CoalescedCommand {
        id: i64,
        command: Option<String>,
        outcome: Option<String>,
        exit_code: Option<i64>,
        explicit_error: Option<String>,
        output: Option<String>,
        text: Option<String>,
    }

    enum CoalescedEvent {
        Error { id: i64, text: String },
        Command(CoalescedCommand),
    }

    let mut events: Vec<CoalescedEvent> = Vec::new();
    let mut cmd_index_by_op: HashMap<String, usize> = HashMap::new();

    for row in raw_rows {
        let row_id = row["id"].as_i64().unwrap_or_default();
        let ev = &row["event"];
        match ev["kind"].as_str() {
            Some("error") => {
                let text = ev["error"]
                    .as_str()
                    .or_else(|| ev["text"].as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                events.push(CoalescedEvent::Error {
                    id: row_id,
                    text: text.to_owned(),
                });
            }
            Some("command") => {
                let cmd_raw = ev["command"].as_str().unwrap_or("").trim();
                let cmd_clean = viewmodel::strip_shell_wrapper(cmd_raw);
                let command = (!cmd_clean.is_empty()).then_some(cmd_clean);
                let outcome = ev["outcome"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let exit_code = ev["exit"]
                    .as_i64()
                    .or_else(|| ev["rawExitCode"].as_i64());
                let explicit_error = ev["error"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let output = ev["output"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let text = ev["text"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let is_terminal = outcome.is_some() || exit_code.is_some();

                if let Some(op) = ev["op"].as_str().filter(|s| !s.is_empty()) {
                    if let Some(&idx) = cmd_index_by_op.get(op)
                        && let CoalescedEvent::Command(existing) = &mut events[idx]
                    {
                        existing.id = row_id;
                        if command.is_some() {
                            existing.command = command;
                        }
                        if is_terminal {
                            existing.outcome = outcome;
                            existing.exit_code = exit_code;
                            existing.explicit_error = explicit_error;
                            existing.output = output;
                            existing.text = text;
                        } else {
                            if explicit_error.is_some() {
                                existing.explicit_error = explicit_error;
                            }
                            if output.is_some() {
                                existing.output = output;
                            }
                            if text.is_some() {
                                existing.text = text;
                            }
                        }
                        continue;
                    }
                    let idx = events.len();
                    cmd_index_by_op.insert(op.to_owned(), idx);
                }
                events.push(CoalescedEvent::Command(CoalescedCommand {
                    id: row_id,
                    command,
                    outcome,
                    exit_code,
                    explicit_error,
                    output,
                    text,
                }));
            }
            _ => {}
        }
    }

    let mut by_fp: HashMap<String, usize> = HashMap::new();
    let mut deduped: Vec<DedupedErrorEntry> = Vec::new();
    for event in events {
        let (id, command, exit_code, detail) = match event {
            CoalescedEvent::Error { id, text } => (id, None, None, text),
            CoalescedEvent::Command(cmd) => {
                // Evaluate failure only on the coalesced terminal state so cancelled/declined/
                // no_match/success completions supersede intermediate progress error details.
                let is_failed = match cmd.outcome.as_deref() {
                    Some("failed") => true,
                    Some(_) => false,
                    None => match cmd.exit_code {
                        Some(0) => false,
                        Some(_) => true,
                        None => cmd.explicit_error.is_some(),
                    },
                };
                if !is_failed {
                    continue;
                }
                let detail = cmd
                    .explicit_error
                    .or(cmd.output)
                    .or(cmd.text)
                    .unwrap_or_default();
                if cmd.command.is_none() && detail.is_empty() {
                    continue;
                }
                (cmd.id, cmd.command, cmd.exit_code, detail)
            }
        };
        let fallback_text = exit_code
            .map(|c| format!("exit={c}"))
            .unwrap_or_else(|| "failed".to_owned());
        let fp_text = if detail.trim().is_empty() {
            fallback_text.as_str()
        } else {
            detail.as_str()
        };
        let fp = compaction_facts::error_fingerprint(command.as_deref(), fp_text);
        let tail = format_error_tail(&detail, tail_cap);
        if let Some(&idx) = by_fp.get(&fp) {
            deduped[idx].count += 1;
            deduped[idx].last_id = id;
            if command.is_some() {
                deduped[idx].command = command;
            }
            if exit_code.is_some() {
                deduped[idx].exit_code = exit_code;
            }
            if !tail.is_empty() {
                deduped[idx].tail = tail;
            }
        } else {
            let idx = deduped.len();
            by_fp.insert(fp.clone(), idx);
            deduped.push(DedupedErrorEntry {
                fingerprint: fp,
                count: 1,
                command,
                exit_code,
                tail,
                last_id: id,
            });
        }
    }
    deduped.sort_by(|a, b| b.last_id.cmp(&a.last_id));
    Ok(deduped)
}

fn scan_attempt_changed_files(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<Vec<AggregatedFileChange>> {
    let mut file_rows = rows(
        db,
        "SELECT event AS 'event:json' FROM timeline
         WHERE requirement = ?1 AND task = ?2 AND attempt = ?3
           AND json_extract(event, '$.kind') = 'files'
         ORDER BY id DESC LIMIT ?4",
        params![s, task, attempt, WORKER_ROLLOVER_FILES_SCAN_LIMIT as i64],
    )?;
    file_rows.reverse();

    let mut files: Vec<AggregatedFileChange> = Vec::new();
    let mut idx_by_path: HashMap<String, usize> = HashMap::new();
    for row in file_rows {
        let ev = &row["event"];
        if ev["replace"].as_bool() == Some(true) {
            files.clear();
            idx_by_path.clear();
        }
        let Some(items) = ev["files"].as_array() else {
            continue;
        };
        for f in items {
            let Some(path) = f["path"].as_str().map(str::trim).filter(|p| !p.is_empty()) else {
                continue;
            };
            let kind = f["kind"]
                .as_str()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .unwrap_or("update");
            let key = path.replace('\\', "/");
            if let Some(&idx) = idx_by_path.get(&key) {
                files[idx].kind = kind.to_owned();
            } else {
                let idx = files.len();
                idx_by_path.insert(key, idx);
                files.push(AggregatedFileChange {
                    path: path.to_owned(),
                    kind: kind.to_owned(),
                });
            }
        }
    }
    Ok(files)
}

fn scan_attempt_verification_commands(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
) -> Result<Vec<VerificationCommandStatus>> {
    let mut cmd_rows = rows(
        db,
        "SELECT id, event AS 'event:json' FROM timeline
         WHERE requirement = ?1 AND task = ?2 AND attempt = ?3
           AND json_extract(event, '$.kind') = 'command'
         ORDER BY id DESC LIMIT ?4",
        params![s, task, attempt, WORKER_ROLLOVER_COMMANDS_SCAN_LIMIT as i64],
    )?;
    cmd_rows.reverse();

    struct SettledCmd {
        id: i64,
        command: String,
        outcome: Option<String>,
        exit_code: Option<i64>,
        detail: Option<String>,
    }

    let mut settled: Vec<SettledCmd> = Vec::new();
    let mut idx_by_op: HashMap<String, usize> = HashMap::new();

    for row in cmd_rows {
        let row_id = row["id"].as_i64().unwrap_or_default();
        let ev = &row["event"];
        let raw_cmd = ev["command"].as_str().unwrap_or("").trim();
        let outcome = ev["outcome"].as_str().map(str::to_owned);
        let exit_code = ev["exit"]
            .as_i64()
            .or_else(|| ev["rawExitCode"].as_i64());
        let detail = ev["error"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                ev["output"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(str::to_owned);
        if let Some(op) = ev["op"].as_str().filter(|s| !s.is_empty()) {
            if let Some(&idx) = idx_by_op.get(op) {
                settled[idx].id = row_id;
                if !raw_cmd.is_empty() {
                    settled[idx].command = raw_cmd.to_owned();
                }
                if outcome.is_some() {
                    settled[idx].outcome = outcome;
                }
                if exit_code.is_some() {
                    settled[idx].exit_code = exit_code;
                }
                if detail.is_some() {
                    settled[idx].detail = detail;
                }
            } else {
                let idx = settled.len();
                idx_by_op.insert(op.to_owned(), idx);
                settled.push(SettledCmd {
                    id: row_id,
                    command: raw_cmd.to_owned(),
                    outcome,
                    exit_code,
                    detail,
                });
            }
        } else {
            settled.push(SettledCmd {
                id: row_id,
                command: raw_cmd.to_owned(),
                outcome,
                exit_code,
                detail,
            });
        }
    }

    let mut by_sig: HashMap<String, usize> = HashMap::new();
    let mut statuses: Vec<VerificationCommandStatus> = Vec::new();
    for item in settled {
        if item.outcome.is_none() && item.exit_code.is_none() {
            continue;
        }
        if matches!(
            item.outcome.as_deref(),
            Some("no_match" | "cancelled" | "declined")
        ) {
            continue;
        }
        let stripped = viewmodel::strip_shell_wrapper(&item.command);
        if stripped.is_empty() || !is_verification_command(&stripped) {
            continue;
        }
        let (passed, exit_code) = match item.outcome.as_deref() {
            Some("success") => (true, 0),
            Some("failed") => (false, item.exit_code.unwrap_or(1)),
            Some(_) => continue,
            None => match item.exit_code {
                Some(0) => (true, 0),
                Some(code) => (false, code),
                None => continue,
            },
        };
        let sig = normalize_single_line(&stripped);
        let detail = (!passed)
            .then(|| item.detail.as_deref().map(|d| format_error_tail(d, 64)))
            .flatten()
            .filter(|d| !d.is_empty());
        let status = VerificationCommandStatus {
            command: sig.clone(),
            passed,
            exit_code,
            detail,
            last_id: item.id,
        };
        if let Some(&idx) = by_sig.get(&sig) {
            statuses[idx] = status;
        } else {
            let idx = statuses.len();
            by_sig.insert(sig, idx);
            statuses.push(status);
        }
    }
    statuses.sort_by(|a, b| b.last_id.cmp(&a.last_id));
    Ok(statuses)
}

fn load_attempt_process_tail(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    item_cap: usize,
) -> Result<Vec<(u8, String)>> {
    let mut events = rows(
        db,
        "SELECT event AS 'event:json' FROM timeline
         WHERE requirement = ?1 AND task = ?2 AND attempt = ?3
           AND json_extract(event, '$.kind') IN ('plan','commentary','partial_answer','final_answer')
         ORDER BY id DESC LIMIT ?4",
        params![s, task, attempt, WORKER_ROLLOVER_TIMELINE_EVENTS as i64],
    )?;
    events.reverse();
    let mut bullets = Vec::new();
    for row in events {
        let ev = &row["event"];
        let Some(kind @ ("plan" | "commentary" | "partial_answer" | "final_answer")) =
            ev["kind"].as_str()
        else {
            continue;
        };
        let text = ev["text"].as_str().map(str::trim).unwrap_or("");
        if text.is_empty() {
            continue;
        }
        let (rank, label) = match kind {
            "final_answer" => (0u8, "阶段结论"),
            "plan" => (1u8, "计划"),
            _ => (2u8, "进展"),
        };
        let line = format!("{label}：{text}");
        let (clipped, _) = crate::prompts::truncate_chars_counted(&line, item_cap);
        bullets.push((rank, format!("- {clipped}")));
    }
    Ok(bullets)
}

fn scan_attempt_timeline(
    db: &Connection,
    s: &str,
    task: &str,
    attempt: &str,
    item_cap: usize,
) -> Result<AttemptTimelineFacts> {
    let tail_cap = item_cap.saturating_sub(64).max(64);
    Ok(AttemptTimelineFacts {
        deduped_errors: scan_attempt_errors_and_failed_commands(db, s, task, attempt, tail_cap)?,
        changed_files: scan_attempt_changed_files(db, s, task, attempt)?,
        verification_commands: scan_attempt_verification_commands(db, s, task, attempt)?,
        process_tail: load_attempt_process_tail(db, s, task, attempt, item_cap)?,
    })
}

fn format_deduped_error_lines(entries: &[DedupedErrorEntry], item_cap: usize) -> Vec<String> {
    let cmd_cap = (item_cap / 3).clamp(40, 80);
    entries
        .iter()
        .map(|entry| {
            let prefix = format!("[fp:{} x{}]", entry.fingerprint, entry.count);
            let line = if let Some(ref cmd) = entry.command {
                let (cmd_short, _) = crate::prompts::truncate_chars_counted(cmd, cmd_cap);
                let exit_label = entry
                    .exit_code
                    .map(|c| format!("exit={c}"))
                    .unwrap_or_else(|| "failed".to_owned());
                if entry.tail.is_empty() {
                    format!("{prefix} 命令 `{cmd_short}` ({exit_label})")
                } else {
                    format!("{prefix} 命令 `{cmd_short}` ({exit_label}): {}", entry.tail)
                }
            } else {
                format!("{prefix} 错误：{}", entry.tail)
            };
            let (clipped, _) = crate::prompts::truncate_chars_counted(&line, item_cap);
            format!("- {clipped}")
        })
        .collect()
}

fn build_worker_acceptance_anchor(
    db: &Connection,
    s: &str,
    tid: &str,
    attempt: &str,
    spec: &TaskSpec,
    repair: Option<&Value>,
    verification_commands: &[VerificationCommandStatus],
    budget_mode: crate::prompts::WorkerBudgetMode,
) -> Result<String> {
    use std::fmt::Write as _;
    let (delivery_cap, corr_cap, repair_cap, cmd_limit, cmd_cap, detail_cap, total_cap) =
        match budget_mode {
            crate::prompts::WorkerBudgetMode::Normal => (320, 80, 200, 5usize, 96, 48, 850),
            crate::prompts::WorkerBudgetMode::Compact => (150, 48, 110, 3usize, 64, 32, 400),
        };
    let mut out = String::new();
    let delivery_raw = normalize_single_line(if spec.delivery.trim().is_empty() {
        &spec.title
    } else {
        &spec.delivery
    });
    if !delivery_raw.is_empty() {
        let (clipped, _) = crate::prompts::truncate_chars_counted(&delivery_raw, delivery_cap);
        let _ = writeln!(out, "- 交付目标 (delivery)：{clipped}");
    }

    let current_inputs = lifecycle::current_attempt_task_inputs(db, s, tid, attempt)?;
    let open_corrections: Vec<String> = current_inputs
        .iter()
        .filter(|m| m["correction"].is_object() && m["correction"]["result"].is_null())
        .filter_map(|m| {
            let id = m["id"].as_i64()?;
            let text = m["instruction"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .or_else(|| m["content"].as_str().map(str::trim).filter(|t| !t.is_empty()));
            let item = match text {
                Some(t) => {
                    let norm = normalize_single_line(t);
                    let (clipped, _) = crate::prompts::truncate_chars_counted(&norm, corr_cap);
                    format!("#{id}({clipped})")
                }
                None => format!("#{id}"),
            };
            Some(item)
        })
        .collect();
    if !open_corrections.is_empty() {
        let _ = writeln!(
            out,
            "- 未闭环修正 (correctionIds)：{}",
            open_corrections.join("；")
        );
    }

    if let Some(repair_obj) = repair.filter(|v| v.is_object()) {
        let mut parts = Vec::new();
        if let Some(reason) = repair_obj["reason"]
            .as_str()
            .map(normalize_single_line)
            .filter(|t| !t.is_empty())
        {
            parts.push(reason);
        }
        if let Some(cmd) = repair_obj["failedCommand"]
            .as_str()
            .or_else(|| repair_obj["command"].as_str())
            .map(normalize_single_line)
            .filter(|t| !t.is_empty())
        {
            parts.push(format!("cmd=`{cmd}`"));
        }
        if let Some(code) = repair_obj["exitCode"].as_i64() {
            parts.push(format!("exit={code}"));
        }
        if let Some(case) = repair_obj["firstFailedCase"]
            .as_str()
            .or_else(|| {
                repair_obj["failedCases"]
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(Value::as_str)
            })
            .map(normalize_single_line)
            .filter(|t| !t.is_empty())
        {
            parts.push(format!("case={case}"));
        }
        if let Some(fp) = repair_obj["errorFingerprint"]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            parts.push(format!("fp={fp}"));
        }
        if !parts.is_empty() {
            let joined = parts.join(" | ");
            let (clipped, _) = crate::prompts::truncate_chars_counted(&joined, repair_cap);
            let _ = writeln!(out, "- 返修目标 (verificationRepair)：{clipped}");
        }
    }

    if verification_commands.is_empty() {
        out.push_str("- 本轮验证命令：[未观察到验证命令]");
    } else {
        out.push_str("- 本轮验证命令最新状态：\n");
        for cmd in verification_commands.iter().take(cmd_limit) {
            let tag = if cmd.passed {
                "[PASS exit=0]".to_owned()
            } else {
                format!("[FAIL exit={}]", cmd.exit_code)
            };
            let (cmd_short, _) = crate::prompts::truncate_chars_counted(&cmd.command, cmd_cap);
            if let Some(ref detail) = cmd.detail
                && !cmd.passed
            {
                let (d_short, _) = crate::prompts::truncate_chars_counted(detail, detail_cap);
                let _ = writeln!(out, "  - {tag} `{cmd_short}`: {d_short}");
            } else {
                let _ = writeln!(out, "  - {tag} `{cmd_short}`");
            }
        }
    }

    Ok(crate::prompts::truncate_chars_counted(out.trim(), total_cap)
        .0
        .into_owned())
}

struct WorkerProtectedObservations {
    constraints: Vec<String>,
    active_pitfalls: Vec<String>,
}

fn load_worker_rollover_protected_observations(
    db: &Connection,
    s: &str,
    tid: &str,
) -> Result<WorkerProtectedObservations> {
    let protected = capsule::load_valid_protected_observations(db, s)?;
    let active_obs = capsule::load_active_observations(db, s)?;
    let already_in_board: HashSet<i64> = board::worker_board_context(db, s, tid)
        .map(|ctx| {
            ctx.active_contracts
                .iter()
                .chain(&ctx.pinned_posts)
                .chain(&ctx.upstream_handoffs)
                .chain(&ctx.unread_mentions)
                .map(|p| p.id)
                .collect()
        })
        .unwrap_or_default();
    let superseded_post_ids: HashSet<i64> = db
        .prepare_cached(
            "SELECT p.id FROM board_posts p
             WHERE p.requirement = ?1
               AND EXISTS(
                   SELECT 1 FROM board_posts newer
                   WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
               )",
        )?
        .query_map([s], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    let mut constraints = Vec::new();
    let mut seen = HashSet::new();
    let mut ordered_protected = protected;
    ordered_protected.sort_by(|a, b| {
        capsule::observation_retention_rank(a)
            .cmp(&capsule::observation_retention_rank(b))
            .then_with(|| b.id.cmp(&a.id))
    });
    for obs in ordered_protected {
        if obs.source_type == capsule::ObservationSourceType::BoardPost
            && capsule::parse_board_post_ref_id(obs.source_ref.as_deref())
                .is_some_and(|pid| already_in_board.contains(&pid))
        {
            continue;
        }
        let clean = normalize_single_line(&obs.content);
        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
            constraints.push(clean);
        }
    }

    // Active (unabsorbed) High + Pitfall observations only; never resurrect absorbed historical pitfalls.
    let mut newest_by_source_ref: HashMap<(capsule::ObservationSourceType, String), i64> =
        HashMap::new();
    for obs in &active_obs {
        if let Some(ref source_ref) = obs.source_ref {
            newest_by_source_ref
                .entry((obs.source_type, source_ref.clone()))
                .and_modify(|max_id| *max_id = (*max_id).max(obs.id))
                .or_insert(obs.id);
        }
    }
    let mut active_high_pitfalls: Vec<capsule::SessionObservation> = active_obs
        .into_iter()
        .filter(|obs| {
            obs.superseded_by_capsule_version.is_none()
                && obs.priority == capsule::ObservationPriority::High
                && obs.kind == capsule::ObservationKind::Pitfall
        })
        .collect();
    active_high_pitfalls.sort_by(|a, b| b.id.cmp(&a.id));

    let mut active_pitfalls = Vec::new();
    for obs in active_high_pitfalls {
        if let Some(ref source_ref) = obs.source_ref
            && newest_by_source_ref.get(&(obs.source_type, source_ref.clone())) != Some(&obs.id)
        {
            continue;
        }
        if obs.source_type == capsule::ObservationSourceType::BoardPost
            && capsule::parse_board_post_ref_id(obs.source_ref.as_deref())
                .is_some_and(|pid| superseded_post_ids.contains(&pid) || already_in_board.contains(&pid))
        {
            continue;
        }
        let clean = normalize_single_line(&obs.content);
        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
            active_pitfalls.push(clean);
        }
    }

    Ok(WorkerProtectedObservations {
        constraints,
        active_pitfalls,
    })
}

fn format_priority_rollover_section(
    heading: &str,
    lines: &[String],
    budget: usize,
    omission_label: Option<&str>,
) -> String {
    if lines.is_empty() || budget == 0 {
        return String::new();
    }
    let heading_chars = heading.chars().count() + 1;
    if budget <= heading_chars + 8 {
        return String::new();
    }
    let mut out = format!("{heading}\n");
    let mut used = heading_chars;
    let mut kept = 0usize;
    let mut omitted = 0usize;
    for line in lines {
        let remaining = budget.saturating_sub(used);
        if remaining <= 4 {
            omitted += 1;
            continue;
        }
        let cost = line.chars().count() + 1;
        if cost <= remaining {
            out.push_str(line);
            out.push('\n');
            used += cost;
            kept += 1;
        } else if kept == 0 || remaining >= 48 {
            let (clipped, clipped_len) =
                crate::prompts::truncate_chars_counted(line, remaining - 1);
            if clipped_len == 0 {
                omitted += 1;
                continue;
            }
            out.push_str(&clipped);
            out.push('\n');
            used += clipped_len + 1;
            kept += 1;
        } else {
            omitted += 1;
        }
    }
    if kept == 0 {
        return String::new();
    }
    if omitted > 0
        && let Some(label) = omission_label
    {
        let note = format!("（另有 {omitted} 条{label}因预算省略）\n");
        if used + note.chars().count() <= budget {
            out.push_str(&note);
        }
    }
    out
}

fn format_prioritized_worker_handoff_summary(
    summary: &crate::prompts::WorkerHandoffSummary,
    max_chars: usize,
) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut remaining = max_chars;

    // Always tighten the headline summary to <= 220 chars so it cannot crowd out structured anchors.
    let main = normalize_single_line(&summary.summary);
    if !main.is_empty() && remaining > 24 {
        let prefix = "阶段进展：";
        let head_cap = WORKER_HANDOFF_SUMMARY_HEAD_MAX_CHARS
            .min(remaining.saturating_sub(prefix.chars().count() + 1));
        let (clipped, len) = crate::prompts::truncate_chars_counted(&main, head_cap);
        if len > 0 {
            let line = format!("{prefix}{clipped}\n");
            remaining = remaining.saturating_sub(line.chars().count());
            out.push_str(&line);
        }
    }

    // Reserve guaranteed floor budgets for the five high-signal buckets so no single verbose list
    // can starve pitfalls, acceptance status, verified facts, or remaining steps; `completed` is last.
    struct ProtectedBucket<'a> {
        heading: &'a str,
        omit_label: &'a str,
        weight: usize,
        lines: Vec<String>,
        full_cost: usize,
        floor: usize,
    }

    let clean_items = |items: &[String]| -> Vec<String> {
        items
            .iter()
            .map(|s| normalize_single_line(s))
            .filter(|s| !s.is_empty())
            .map(|s| format!("- {s}"))
            .collect()
    };

    let mut protected = [
        ProtectedBucket {
            heading: "关键结论与约束：",
            omit_label: "关键结论与约束",
            weight: 22,
            lines: clean_items(&summary.key_findings),
            full_cost: 0,
            floor: 0,
        },
        ProtectedBucket {
            heading: "已知踩坑或阻塞：",
            omit_label: "踩坑或阻塞",
            weight: 22,
            lines: clean_items(&summary.pitfalls),
            full_cost: 0,
            floor: 0,
        },
        ProtectedBucket {
            heading: "验收条件与验证状态：",
            omit_label: "验收项",
            weight: 20,
            lines: clean_items(&summary.acceptance_status),
            full_cost: 0,
            floor: 0,
        },
        ProtectedBucket {
            heading: "已验证事实：",
            omit_label: "已验证事实",
            weight: 18,
            lines: clean_items(&summary.verified_facts),
            full_cost: 0,
            floor: 0,
        },
        ProtectedBucket {
            heading: "剩余待办：",
            omit_label: "待办",
            weight: 18,
            lines: clean_items(&summary.remaining),
            full_cost: 0,
            floor: 0,
        },
    ];

    let mut total_weight = 0usize;
    for bucket in &mut protected {
        if bucket.lines.is_empty() {
            continue;
        }
        let heading_cost = bucket.heading.chars().count() + 1;
        let items_cost: usize = bucket.lines.iter().map(|l| l.chars().count() + 1).sum();
        bucket.full_cost = heading_cost + items_cost;
        total_weight += bucket.weight;
    }
    if total_weight > 0 {
        for bucket in &mut protected {
            if bucket.lines.is_empty() {
                continue;
            }
            let min_usable = bucket.heading.chars().count() + 16;
            let share = (remaining * bucket.weight) / total_weight;
            let floor = share.min(bucket.full_cost);
            bucket.floor = if floor >= min_usable { floor } else { 0 };
        }
    }

    for idx in 0..protected.len() {
        if protected[idx].lines.is_empty() || remaining == 0 {
            continue;
        }
        let reserved_for_later: usize = protected[idx + 1..].iter().map(|b| b.floor).sum();
        let avail = remaining.saturating_sub(reserved_for_later);
        let block = format_priority_rollover_section(
            protected[idx].heading,
            &protected[idx].lines,
            avail,
            Some(protected[idx].omit_label),
        );
        if !block.is_empty() {
            remaining = remaining.saturating_sub(block.chars().count());
            out.push_str(&block);
        }
    }

    let completed_lines = clean_items(&summary.completed);
    if !completed_lines.is_empty() && remaining > 0 {
        let block = format_priority_rollover_section(
            "已完成：",
            &completed_lines,
            remaining,
            Some("已完成项"),
        );
        if !block.is_empty() {
            out.push_str(&block);
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        crate::prompts::format_worker_handoff_summary(summary, max_chars)
    } else {
        crate::prompts::truncate_chars_counted(trimmed, max_chars)
            .0
            .into_owned()
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "synthesizes deterministic rollover summary from constraints/pitfalls, delivered mentions, deduped errors, files, summary, and process tail"
)]
pub(super) fn build_deterministic_worker_summary(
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
    summary_budget: usize,
    preloaded_facts: Option<&AttemptTimelineFacts>,
) -> Result<String> {
    let (
        base_constraints_cap,
        base_mentions_cap,
        base_errors_cap,
        base_files_cap,
        base_summary_cap,
        item_cap,
        base_total,
    ) = match budget_mode {
        crate::prompts::WorkerBudgetMode::Normal => (
            700,
            500,
            800,
            420,
            550,
            220,
            WORKER_ROLLOVER_NORMAL_SUMMARY_MAX_CHARS,
        ),
        crate::prompts::WorkerBudgetMode::Compact => (
            300,
            240,
            380,
            200,
            240,
            140,
            WORKER_ROLLOVER_COMPACT_SUMMARY_MAX_CHARS,
        ),
    };
    let total_cap = summary_budget.min(base_total);
    if total_cap == 0 {
        return Ok(String::new());
    }
    let scale_cap = |cap: usize| -> usize {
        if total_cap >= base_total {
            cap
        } else {
            (cap.saturating_mul(total_cap) / base_total).min(total_cap)
        }
    };
    let constraints_cap = scale_cap(base_constraints_cap);
    let mentions_cap = scale_cap(base_mentions_cap);
    let errors_cap = scale_cap(base_errors_cap);
    let files_cap = scale_cap(base_files_cap);
    let summary_cap = scale_cap(base_summary_cap);
    let mut out = String::new();
    let mut remaining = total_cap;

    // 1. Highest priority: still-valid constraints/decisions and active (unabsorbed) high pitfalls.
    let protected = load_worker_rollover_protected_observations(db, s, tid)?;
    let mut key_lines =
        Vec::with_capacity(protected.constraints.len() + protected.active_pitfalls.len());
    for text in protected.constraints {
        key_lines.push(format!("- {text}"));
    }
    for text in protected.active_pitfalls {
        key_lines.push(format!("- [活跃踩坑] {text}"));
    }
    if !key_lines.is_empty() {
        let block = format_priority_rollover_section(
            "关键约束与活跃高优踩坑（优先保留）：",
            &key_lines,
            constraints_cap.min(remaining),
            Some("关键约束与踩坑"),
        );
        if !block.is_empty() {
            remaining = remaining.saturating_sub(block.chars().count());
            out.push_str(&block);
        }
    }

    // 2. Second priority: delivered live board mentions from the interrupted round.
    if include_delivered_mentions && remaining > 32 {
        let delivered_watermark = lifecycle::board_delivery_watermark(db, s, tid)?;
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
                if post.author_task_id.as_deref() == Some(tid) || post.author_key == normalized_key
                {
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
                let block = format_priority_rollover_section(
                    "本轮此前已投递的公告板提及（新线程须继续落实）：",
                    &carried,
                    mentions_cap.min(remaining),
                    Some("公告板提及"),
                );
                if !block.is_empty() {
                    remaining = remaining.saturating_sub(block.chars().count());
                    out.push_str(&block);
                }
            }
        }
    }

    let owned_primary = if preloaded_facts.is_none() {
        match source_attempt {
            Some(att) => Some(scan_attempt_timeline(db, s, source_task, att, item_cap)?),
            None => None,
        }
    } else {
        None
    };
    let primary_facts = preloaded_facts.or(owned_primary.as_ref());
    let fallback_facts = if let Some((fb_task, fb_att)) = fallback_source
        && (Some(fb_att) != source_attempt || fb_task != source_task)
        && primary_facts.is_none_or(|f| {
            f.deduped_errors.is_empty() || f.changed_files.is_empty() || f.process_tail.is_empty()
        })
    {
        Some(scan_attempt_timeline(db, s, fb_task, fb_att, item_cap)?)
    } else {
        None
    };

    // 3. Third priority: full-attempt deduplicated error paths and failed commands.
    let error_entries = primary_facts
        .filter(|f| !f.deduped_errors.is_empty())
        .map(|f| f.deduped_errors.as_slice())
        .or_else(|| {
            fallback_facts
                .as_ref()
                .filter(|f| !f.deduped_errors.is_empty())
                .map(|f| f.deduped_errors.as_slice())
        })
        .unwrap_or(&[]);
    if remaining > 24 && !error_entries.is_empty() {
        let error_lines = format_deduped_error_lines(error_entries, item_cap);
        let block = format_priority_rollover_section(
            "本轮错误路径与失败命令（按指纹去重）：",
            &error_lines,
            errors_cap.min(remaining),
            Some("错误路径"),
        );
        if !block.is_empty() {
            remaining = remaining.saturating_sub(block.chars().count());
            out.push_str(&block);
        }
    }

    // 4. Fourth priority: full-attempt aggregated and deduplicated file changes.
    let file_entries = primary_facts
        .filter(|f| !f.changed_files.is_empty())
        .map(|f| f.changed_files.as_slice())
        .or_else(|| {
            fallback_facts
                .as_ref()
                .filter(|f| !f.changed_files.is_empty())
                .map(|f| f.changed_files.as_slice())
        })
        .unwrap_or(&[]);
    if remaining > 24 && !file_entries.is_empty() {
        let file_lines: Vec<String> = file_entries
            .iter()
            .map(|f| {
                let raw = format!("[{}] {}", f.kind, f.path);
                let (clipped, _) = crate::prompts::truncate_chars_counted(&raw, item_cap);
                format!("- {clipped}")
            })
            .collect();
        let block = format_priority_rollover_section(
            "本轮累计文件变更汇总：",
            &file_lines,
            files_cap.min(remaining),
            Some("文件变更"),
        );
        if !block.is_empty() {
            remaining = remaining.saturating_sub(block.chars().count());
            out.push_str(&block);
        }
    }

    // 5. Fifth priority: prior attempt or task summary.
    let mut latest_summary = match source_attempt {
        Some(att) => lifecycle::latest_attempt_summary(db, s, source_task, att)?,
        None => None,
    };
    if latest_summary.is_none()
        && let Some((fb_task, fb_att)) = fallback_source
    {
        latest_summary = lifecycle::latest_attempt_summary(db, s, fb_task, fb_att)?;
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
    if remaining > 24
        && let Some(summary) = latest_summary
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
    {
        let heading = "前序摘要：\n";
        let cap = summary_cap
            .min(remaining.saturating_sub(heading.chars().count() + 1));
        if cap > 0 {
            let (clipped, _) = crate::prompts::truncate_head_tail_counted(summary, cap);
            let block = format!("{heading}{clipped}\n");
            remaining = remaining.saturating_sub(block.chars().count());
            out.push_str(&block);
        }
    }

    // 6. Lowest priority: recent 12-event process tail window (final_answer > plan > commentary).
    let tail_bullets = primary_facts
        .filter(|f| !f.process_tail.is_empty())
        .map(|f| f.process_tail.as_slice())
        .or_else(|| {
            fallback_facts
                .as_ref()
                .filter(|f| !f.process_tail.is_empty())
                .map(|f| f.process_tail.as_slice())
        })
        .unwrap_or(&[]);
    if remaining > 24 && !tail_bullets.is_empty() {
        let mut indexed: Vec<(usize, u8, &str)> = tail_bullets
            .iter()
            .enumerate()
            .map(|(idx, (rank, line))| (idx, *rank, line.as_str()))
            .collect();
        indexed.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));
        let heading = "近期过程尾窗：";
        let heading_chars = heading.chars().count() + 1;
        if remaining > heading_chars + 16 {
            let mut avail = remaining - heading_chars;
            let mut chosen: Vec<(usize, &str)> = Vec::new();
            let mut omitted = 0usize;
            for (idx, _, line) in indexed {
                let cost = line.chars().count() + 1;
                if cost <= avail {
                    avail -= cost;
                    chosen.push((idx, line));
                } else {
                    omitted += 1;
                }
            }
            if !chosen.is_empty() {
                chosen.sort_unstable_by_key(|(idx, _)| *idx);
                out.push_str(heading);
                out.push('\n');
                for (_, line) in chosen {
                    out.push_str(line);
                    out.push('\n');
                }
                if omitted > 0 {
                    let note = format!("（另有 {omitted} 条过程尾窗因预算省略）\n");
                    if note.chars().count() <= avail {
                        out.push_str(&note);
                    }
                }
            }
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        Ok(crate::prompts::truncate_chars_counted(
            "暂无前序文字摘要，请结合当前工作区状态、公告板上下文与任务定义直接续作。",
            total_cap,
        )
        .0
        .into_owned())
    } else {
        Ok(crate::prompts::truncate_chars_counted(trimmed, total_cap)
            .0
            .into_owned())
    }
}

pub(super) struct RolloverRecordParams<'a> {
    pub(super) trigger: &'static str,
    pub(super) source: &'static str,
    pub(super) reason: &'static str,
    pub(super) stage_label: &'a str,
    pub(super) workspace: TaskWorkspace,
    pub(super) used: Option<u64>,
    pub(super) size: Option<u64>,
    pub(super) previous_thread: Option<&'a str>,
    pub(super) recovery_count: usize,
    pub(super) error: Option<&'a str>,
    pub(super) provider: Option<&'a str>,
    pub(super) model: Option<&'a str>,
    pub(super) tokens: Option<&'a Value>,
}

fn sum_strict_counter(acc: &mut Option<u64>, value: Option<u64>) {
    *acc = match (*acc, value) {
        (Some(sum), Some(v)) => sum.checked_add(v),
        _ => None,
    };
}

fn uniform_bool_flag(items: &[&Value], key: &str) -> Option<bool> {
    let first = items.first()?.get(key)?.as_bool()?;
    items
        .iter()
        .all(|item| item.get(key).and_then(Value::as_bool) == Some(first))
        .then_some(first)
}

fn strip_usage_envelope_keys(event: &mut Value) {
    if let Some(obj) = event.as_object_mut() {
        for key in ["kind", "provider", "model", "thread", "turnId"] {
            obj.remove(key);
        }
    }
}

fn build_hot_extract_tokens(
    provider: &str,
    raw_usages: &[Value],
    codex_context_total: process::CodexUsageCounters,
    codex_baseline: Option<process::CodexBaseline>,
) -> Option<Value> {
    if provider == "codex" {
        let baseline = codex_baseline.unwrap_or_else(|| process::CodexBaseline::inherited(None));
        let mut out = if let Some(raw_usage) = raw_usages.last() {
            raw_usage.clone()
        } else if codex_context_total.has_any() {
            json!({
                "usageSnapshot": true,
                "threadTotal": codex_context_total.to_json(),
            })
        } else {
            return None;
        };
        process::apply_codex_usage_delta(&mut out, baseline);
        strip_usage_envelope_keys(&mut out);
        return process::has_usage_counts(&out).then_some(out);
    }

    let valid: Vec<&Value> = raw_usages
        .iter()
        .filter(|usage| process::has_usage_counts(usage))
        .collect();
    if valid.is_empty() {
        return None;
    }
    if valid.len() == 1 {
        let mut out = valid[0].clone();
        strip_usage_envelope_keys(&mut out);
        if let Some(obj) = out.as_object_mut() {
            if obj.get("thought").is_none_or(Value::is_null)
                && let Some(reasoning) = obj.get("reasoning").and_then(Value::as_u64)
            {
                obj.insert("thought".into(), json!(reasoning));
            }
            obj.remove("reasoning");
        }
        if out["tokenSource"].is_null() {
            out["tokenSource"] = json!("response");
        }
        if out["total"].is_u64() && out["totalSource"].is_null() {
            out["totalSource"] = json!("reported");
        }
        return process::has_usage_counts(&out).then_some(out);
    }

    let mut input = Some(0_u64);
    let mut cached = Some(0_u64);
    let mut output = Some(0_u64);
    let mut total = Some(0_u64);
    let mut thought = Some(0_u64);
    let mut cached_write = Some(0_u64);
    for usage in &valid {
        sum_strict_counter(&mut input, usage["input"].as_u64());
        sum_strict_counter(&mut cached, usage["cached"].as_u64());
        sum_strict_counter(&mut output, usage["output"].as_u64());
        sum_strict_counter(&mut total, usage["total"].as_u64());
        let item_thought = usage["thought"]
            .as_u64()
            .or_else(|| usage["reasoning"].as_u64());
        sum_strict_counter(&mut thought, item_thought);
        sum_strict_counter(&mut cached_write, usage["cachedWrite"].as_u64());
    }
    let all_input_includes_cache = valid
        .iter()
        .all(|usage| usage["inputIncludesCache"].as_bool() == Some(true));
    let first_cache_inclusion = valid[0]["cacheInclusion"].as_str();
    let cache_inclusion = if let Some(ci) = first_cache_inclusion
        && valid
            .iter()
            .all(|usage| usage["cacheInclusion"].as_str() == Some(ci))
    {
        Some(ci)
    } else if all_input_includes_cache {
        Some("included")
    } else if valid.iter().any(|usage| usage["cacheInclusion"].is_string()) {
        Some("unknown")
    } else {
        None
    };
    let mut out = json!({
        "input": input,
        "cached": cached,
        "output": output,
        "total": total,
        "thought": thought,
        "cachedWrite": cached_write,
        "tokenSource": "response",
    });
    if all_input_includes_cache {
        out["inputIncludesCache"] = json!(true);
    }
    if let Some(ci) = cache_inclusion {
        out["cacheInclusion"] = json!(ci);
    }
    if total.is_some()
        && valid.iter().all(|usage| {
            usage["totalSource"].is_null() || usage["totalSource"].as_str() == Some("reported")
        })
    {
        out["totalSource"] = json!("reported");
    }
    if let Some(flag) = uniform_bool_flag(&valid, "thoughtInOutput") {
        out["thoughtInOutput"] = json!(flag);
    }
    if let Some(flag) = uniform_bool_flag(&valid, "cachedWriteInInput") {
        out["cachedWriteInInput"] = json!(flag);
    }
    let raw_responses: Vec<Value> = valid
        .iter()
        .filter_map(|usage| usage.get("rawUsage").filter(|v| v.is_object()).cloned())
        .collect();
    if raw_responses.len() == valid.len() {
        out["rawUsage"] = json!({"responses": raw_responses});
    }
    process::has_usage_counts(&out).then_some(out)
}

pub(super) fn clear_attempt_task_run(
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

pub(super) fn record_worker_rollover(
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
        if let Some(tokens) = params.tokens {
            if let Some(provider) = params.provider.map(str::trim).filter(|p| !p.is_empty()) {
                event["provider"] = json!(provider);
            }
            if let Some(model) = params
                .model
                .map(str::trim)
                .filter(|m| !m.is_empty() && *m != "default")
            {
                event["model"] = json!(model);
            }
            event["tokens"] = tokens.clone();
        }
        log(db, s, Some(tid), Some(attempt), &event)?;
        lifecycle::set_task_stage(db, s, tid, attempt, params.stage_label)?;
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
pub(super) async fn rebuild_fresh_prompt_bundle(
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
    budget: RequestBudget,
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
            Some(budget),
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
pub(super) fn build_worker_prompt_bundle(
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
    budget: Option<RequestBudget>,
    is_fresh: bool,
    rollover_section: &str,
    cross_task_fork_section: &str,
) -> Result<(Vec<String>, Option<String>, String, i64, Vec<String>, bool)> {
    fs::create_dir_all(round_image_dir)?;
    let (mut message, effective_skills, reloaded_has_inputs) =
        match (existing_message, existing_effective_skills) {
            (Some(msg), Some(skills)) => (msg, skills, false),
            _ => {
                let (mut message, current_inputs, all_received) = st.read(|db| {
                    let message = one(
                        db,
                        "SELECT m.id,m.content,m.attachments AS 'attachments:json'
                     FROM tasks t JOIN messages m ON m.id=t.source WHERE t.id=?",
                        [tid],
                    )?;
                    let current_inputs =
                        lifecycle::current_attempt_task_inputs(db, s, tid, attempt)?;
                    let all_received = lifecycle::received_task_inputs(db, s, tid, false)?;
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
                lifecycle::append_task_inputs(
                    st,
                    &mut message,
                    "priorTaskInputs",
                    previous_inputs,
                    round_image_dir,
                    &mut source_mentions,
                )?;
                lifecycle::append_task_inputs(
                    st,
                    &mut message,
                    "taskInputs",
                    current_inputs,
                    round_image_dir,
                    &mut source_mentions,
                )?;
                let effective_skills = lifecycle::effective_task_skills(
                    &spec.skills,
                    &source_mentions,
                    allowed_user_skills,
                );
                if let Some(repair) = repair {
                    let key = if repair["kind"] == "canvas_verify_repair" {
                        "canvasVerifyRepair"
                    } else {
                        "verificationRepair"
                    };
                    message[key] = repair.clone();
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
        if let Some(body) = files::resolve_skill_body(Some(st), &[dir, Path::new(root)], &[], name)?
        {
            skill_refs.push(crate::prompts::SkillReference::new(name.clone(), body));
        }
    }
    let handoff_section = if has_handoff_from && is_fresh {
        crate::handoff::hydration_prompt_section(st, s, root).unwrap_or_default()
    } else {
        String::new()
    };
    let (board_context, pinned_memories, active_canvases) = st.read(|db| {
        let board_context = board::worker_board_context(db, s, tid)?;
        let pinned_memories = if spec.workspace == TaskWorkspace::Canvas {
            None
        } else {
            let mut memory_query = memory::MemoryRecallQuery::default();
            memory_query.push_text(&spec.title);
            memory_query.push_text(&spec.delivery);
            for path in &spec.paths {
                memory_query.push_path(path);
            }
            if let Some(content) = message["content"].as_str() {
                memory_query.push_text(content);
            }
            if let Some(inputs) = message["taskInputs"].as_array() {
                for input in inputs {
                    if let Some(content) = input["content"].as_str() {
                        memory_query.push_text(content);
                    }
                    if let Some(instruction) = input["instruction"].as_str() {
                        memory_query.push_text(instruction);
                    }
                }
            }
            if let Some(repair_obj) = message.get("verificationRepair").filter(|v| v.is_object()) {
                for key in ["reason", "command", "failedCommand", "firstFailedCase"] {
                    if let Some(text) = repair_obj[key].as_str() {
                        memory_query.push_text(text);
                    }
                }
                if let Some(diags) = repair_obj["diagnostics"].as_array() {
                    for diag in diags {
                        if let Some(file) = diag["file"].as_str() {
                            memory_query.push_path(file);
                        }
                    }
                }
            }
            Some(memory::relevant_memories_for_worker(
                db,
                root,
                &memory_query,
                memory::DEFAULT_WORKER_PINNED_MAX_ITEMS,
                memory::DEFAULT_WORKER_PINNED_MAX_CHARS,
            )?)
        };
        let mut active_canvases = crate::repo::canvas::list_active_index_for_prompt(db, s, 16)?;
        if spec.workspace == TaskWorkspace::Canvas
            && let Some(target_slug) = spec
                .canvas_slug
                .as_deref()
                .map(str::trim)
                .filter(|slug| !slug.is_empty())
            && active_canvases.iter().any(|c| c.slug == target_slug)
        {
            active_canvases.retain(|c| c.slug == target_slug);
        }
        Ok((board_context, pinned_memories, active_canvases))
    })?;
    let task_spec_json = serde_json::to_string(spec)?;
    let (system_prompt, prompt, initial_board_post_id) = crate::prompts::worker_invocation_prompt(
        provider,
        crate::prompts::WorkerPrompt {
            mode: session_mode,
            budget_mode,
            workspace: spec.workspace,
            nsh_restrictions,
            skills: &skill_refs,
            handoff_section: &handoff_section,
            rollover_section,
            cross_task_fork_section,
            pinned_memories: pinned_memories.as_ref(),
            board_context: Some(&board_context),
            active_canvases: &active_canvases,
            source_message: &message,
            task_spec_json: &task_spec_json,
        },
        &images,
        budget,
    )?;
    Ok((
        images,
        system_prompt,
        prompt,
        initial_board_post_id,
        effective_skills,
        reloaded_has_inputs,
    ))
}

pub(super) struct ActivePromptState {
    pub(super) rebuilt_budget: RequestBudget,
    pub(super) images: Vec<String>,
    pub(super) system_prompt: Option<String>,
    pub(super) prompt: String,
    pub(super) initial_board_post_id: i64,
    pub(super) effective_skills: Vec<String>,
    pub(super) has_inputs: bool,
}

impl ActivePromptState {
    pub(super) fn tokens(&self, provider: &str) -> u64 {
        request_tokens(
            provider,
            self.system_prompt.as_deref(),
            &self.prompt,
            None,
            &self.images,
        )
    }

    pub(super) fn apply_rebuilt(
        &mut self,
        rebuilt: (Vec<String>, Option<String>, String, i64, Vec<String>, bool),
    ) {
        let (images, system_prompt, prompt, initial_board_post_id, effective_skills, reloaded) =
            rebuilt;
        self.images = images;
        self.system_prompt = system_prompt;
        self.prompt = prompt;
        self.initial_board_post_id = initial_board_post_id;
        self.effective_skills = effective_skills;
        self.has_inputs = self.has_inputs || reloaded;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "proactive rollover coordinates hot extraction, workspace state diff, rollover logging, and prompt rebuild"
)]
pub(super) async fn maybe_run_proactive_rollover(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    base: &str,
    image_dir: &Path,
    spec: &TaskSpec,
    worker: &crate::AgentConfig,
    provider: &str,
    nsh_restrictions: bool,
    has_handoff_from: bool,
    allowed_user_skills: &HashSet<String>,
    repair: Option<&Value>,
    attempt_start_board_watermark: i64,
    workspace: &schedule::WorkerWorkspace,
    active_session_plan: &mut fork::TaskSessionPlan,
    is_fresh: &mut bool,
    resuming: &mut bool,
    abandoned_codex_threads: &mut HashSet<String>,
    prompt_state: &mut ActivePromptState,
    cancel: &Cancellation,
) -> Result<()> {
    if let fork::TaskSessionPlan::Fork {
        run,
        cross_task: Some(origin),
        ..
    } = active_session_plan
    {
        let window = run_context_window_for(run, worker.model.as_deref());
        let tokens = prompt_state.tokens(provider);
        let exceeds_fork_limit = window.exceeds_cross_task_fork_limit();
        let exceeds_rebuild = window.should_rebuild(tokens);
        if !exceeds_fork_limit && !exceeds_rebuild {
            return RequestBudget::for_window(window).check(tokens);
        }
        let parent_thread = run["thread"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let fallback = fork::CrossTaskForkFallback {
            from: origin.from.clone(),
            source_kind: origin.source_kind,
            reason: "parent_context_too_large",
            worker_provider: provider.to_owned(),
            source_provider: run["provider"]
                .as_str()
                .filter(|p| !p.is_empty())
                .map(str::to_owned),
            source_task_id: origin.source_task_id.clone(),
            source_attempt: origin.source_attempt.clone(),
            detail: fork::format_parent_context_too_large_detail(
                &origin.source_label,
                window,
                (!exceeds_fork_limit).then_some(tokens),
            ),
        };
        let fallback_stage = match spec.workspace {
            TaskWorkspace::Readonly => "降级新开只读分析",
            TaskWorkspace::Direct => "降级新开主工作区执行",
            TaskWorkspace::Worktree => "降级新开会话编写",
            TaskWorkspace::Canvas => "降级新开画布构建",
        };
        let (recorded_old, orphaned_agy) = {
            let st = Arc::clone(st);
            let root = root.to_owned();
            let s = s.to_owned();
            let tid = tid.to_owned();
            let attempt = attempt.to_owned();
            tokio::task::spawn_blocking(move || -> Result<(Option<String>, Option<String>)> {
                st.write(&root, |db| {
                    let (old_thread, orphaned_agy) = clear_attempt_task_run(db, &attempt)?;
                    fork::log_cross_task_fork_fallback(db, &s, &tid, &attempt, &fallback)?;
                    lifecycle::set_task_stage(db, &s, &tid, &attempt, fallback_stage)?;
                    Ok((old_thread, orphaned_agy))
                })
            })
            .await
            .context("记录跨任务热派生体量降级事件任务异常退出")??
        };
        if let Some(agy_thread) = orphaned_agy {
            st.agent.clean_agy_conversations(&[agy_thread]);
        }
        if provider == "codex" {
            if let Some(th) = parent_thread {
                abandoned_codex_threads.insert(th);
            }
            if let Some(th) = recorded_old {
                abandoned_codex_threads.insert(th);
            }
        }
        *active_session_plan = fork::TaskSessionPlan::New;
        *is_fresh = true;
        *resuming = false;
        let rebuilt = rebuild_fresh_prompt_bundle(
            st,
            root,
            s,
            tid,
            attempt,
            dir,
            image_dir.join("fork-fallback-proactive"),
            spec,
            provider,
            nsh_restrictions,
            has_handoff_from,
            allowed_user_skills,
            repair,
            crate::prompts::WorkerBudgetMode::Normal,
            prompt_state.rebuilt_budget,
            "",
            "重建降级新会话提示词任务异常退出",
        )
        .await?;
        prompt_state.apply_rebuilt(rebuilt);
        return Ok(());
    }

    let (run, was_fork) = match active_session_plan {
        fork::TaskSessionPlan::Resume(run) => (run, false),
        fork::TaskSessionPlan::Fork { run, .. } => (run, true),
        fork::TaskSessionPlan::New => return Ok(()),
    };
    let window = run_context_window_for(run, worker.model.as_deref());
    let tokens = prompt_state.tokens(provider);
    if !window.should_rebuild(tokens) {
        return RequestBudget::for_window(window).check(tokens);
    }
    let prev_run = run.clone();
    let prev_task = prev_run["task"].as_str().map(str::to_owned);
    let prev_attempt = prev_run["attempt"].as_str().map(str::to_owned);
    let prev_thread = prev_run["thread"].as_str().map(str::to_owned);
    let already_resumed = prev_run["already_resumed"] == 1;
    let allow_hot_extract = !was_fork && !already_resumed && window.allows_hot_capsule_extract();
    let prev_usage_baseline = process::CodexUsageCounters::from_json_value(&prev_run["usage"]);
    let mut extract_raw_usages: Vec<Value> = Vec::new();
    let mut extract_codex_context_total = process::CodexUsageCounters::default();
    let mut extract_model: Option<String> =
        process::trim_explicit_model(prev_run["session_model"].as_str())
            .or_else(|| process::trim_explicit_model(worker.model.as_deref()))
            .map(str::to_owned);
    let mut extracted_summary: Option<crate::prompts::WorkerHandoffSummary> = None;
    let extraction = if allow_hot_extract {
        let prompt = crate::prompts::worker_handoff_extract_prompt(spec.workspace);
        let schema = crate::prompts::worker_handoff_schema()?;
        let tokens = request_tokens(provider, None, &prompt, Some(&schema), &[]);
        (tokens <= window.size.saturating_sub(window.used)).then_some((prompt, schema))
    } else {
        None
    };
    if let Some((extract_prompt, extract_schema)) = extraction {
        lifecycle::set_task_stage_async(st, root, s, tid, attempt, "提炼上下文交接摘要").await?;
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
                    dir,
                    system_prompt: None,
                    prompt: &extract_prompt,
                    schema: Some(&extract_schema),
                    images: &[],
                },
                extract_session,
                None,
                None,
                process::CodexPolicy::HandoffExtract,
                None,
                None,
                cancel,
                |event| {
                    let kind = event["kind"].as_str();
                    if matches!(
                        kind,
                        Some(
                            "usage"
                                | "usage_partial"
                                | "context_usage"
                                | "session_config"
                                | "usage_request"
                        )
                    ) && let Some(model) = process::trim_explicit_model(event["model"].as_str())
                    {
                        extract_model = Some(model.to_owned());
                    }
                    match kind {
                        Some("usage" | "usage_partial") => {
                            if provider == "codex" {
                                extract_raw_usages.clear();
                                extract_raw_usages.push(event);
                            } else if process::has_usage_counts(&event) {
                                extract_raw_usages.push(event);
                            }
                        }
                        Some("context_usage") => {
                            if provider == "codex"
                                && let Some(observed) =
                                    process::CodexUsageCounters::from_json_value(
                                        &event["threadTotal"],
                                    )
                            {
                                extract_codex_context_total =
                                    extract_codex_context_total.merge_baseline(observed);
                            }
                        }
                        _ => {}
                    }
                },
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

    let ws_snapshot = collect_workspace_rollover_state(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        base,
        nsh_restrictions,
        prev_task.as_deref(),
        prev_attempt.as_deref(),
        workspace,
        crate::prompts::WorkerBudgetMode::Normal,
        cancel,
    )
    .await?;
    let rollover_source = if extracted_summary.is_some() {
        "hot_extract"
    } else {
        "deterministic"
    };
    let (rollover_reason, reason_label) = if was_fork {
        (
            "fork_threshold",
            "派生原线程已达 75% 阈值，直接确定性合成交接",
        )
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
    let (acceptance_anchor, handoff_summary) = {
        let st = Arc::clone(st);
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let spec = spec.clone();
        let repair = repair.cloned();
        let source_task = prev_task.clone().unwrap_or_else(|| tid.clone());
        let prev_att = prev_attempt.clone();
        let extracted_opt = extracted_summary.clone();
        let env_header = ws_snapshot.environment_header.clone();
        let ws_state = ws_snapshot.workspace_state.clone();
        tokio::task::spawn_blocking(move || -> Result<(String, String)> {
            st.read(|db| {
                let timeline_facts = match prev_att.as_deref() {
                    Some(att) => Some(scan_attempt_timeline(db, &s, &source_task, att, 220)?),
                    None => None,
                };
                let verify_cmds = timeline_facts
                    .as_ref()
                    .map_or(&[][..], |f| f.verification_commands.as_slice());
                let acceptance_anchor = build_worker_acceptance_anchor(
                    db,
                    &s,
                    &tid,
                    &attempt,
                    &spec,
                    repair.as_ref(),
                    verify_cmds,
                    crate::prompts::WorkerBudgetMode::Normal,
                )?;
                let summary_budget = crate::prompts::worker_rollover_summary_budget(
                    reason_label,
                    &env_header,
                    &ws_state,
                    &acceptance_anchor,
                    crate::prompts::WorkerBudgetMode::Normal,
                )
                .min(WORKER_ROLLOVER_NORMAL_SUMMARY_MAX_CHARS);
                let handoff_summary = if let Some(mut extracted) = extracted_opt {
                    let protected = load_worker_rollover_protected_observations(db, &s, &tid)?;
                    let merge_dedup = |extra: Vec<String>, target: &mut Vec<String>| {
                        if extra.is_empty() {
                            return;
                        }
                        let mut merged = Vec::with_capacity(extra.len() + target.len());
                        let mut seen = HashSet::new();
                        for item in extra.into_iter().chain(std::mem::take(target)) {
                            let clean = normalize_single_line(&item);
                            if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
                                merged.push(clean);
                            }
                        }
                        *target = merged;
                    };
                    merge_dedup(protected.constraints, &mut extracted.key_findings);
                    merge_dedup(protected.active_pitfalls, &mut extracted.pitfalls);
                    format_prioritized_worker_handoff_summary(&extracted, summary_budget)
                } else {
                    build_deterministic_worker_summary(
                        db,
                        &s,
                        &tid,
                        &spec.key,
                        &source_task,
                        prev_att.as_deref(),
                        None,
                        attempt_start_board_watermark,
                        false,
                        crate::prompts::WorkerBudgetMode::Normal,
                        summary_budget,
                        timeline_facts.as_ref(),
                    )?
                };
                Ok((acceptance_anchor, handoff_summary))
            })
        })
        .await
        .context("构建交接验收锚点与摘要任务异常退出")??
    };
    let rollover_section =
        crate::prompts::format_worker_rollover_section(&crate::prompts::WorkerRolloverSection {
            reason_label,
            environment_header: &ws_snapshot.environment_header,
            workspace_state: &ws_snapshot.workspace_state,
            acceptance_anchor: &acceptance_anchor,
            handoff_summary: &handoff_summary,
            budget_mode: crate::prompts::WorkerBudgetMode::Normal,
        });
    let recorded_old = {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let prev_thread = prev_thread.clone();
        let provider = provider.to_owned();
        let ws = spec.workspace;
        tokio::task::spawn_blocking(move || {
            let has_extract_usage = !extract_raw_usages.is_empty()
                || (provider == "codex" && extract_codex_context_total.has_any());
            let extract_tokens = if !has_extract_usage {
                None
            } else {
                let baseline = if provider == "codex" {
                    let mut merged = prev_usage_baseline.unwrap_or_default();
                    if !merged.has_all()
                        && let Some(older) = prev_thread.as_deref().and_then(|thread| {
                            st.read(|db| lifecycle::load_codex_thread_baseline(db, thread, None))
                                .ok()
                                .flatten()
                        })
                    {
                        merged = merged.merge_older(older);
                    }
                    Some(process::CodexBaseline::inherited(Some(merged)))
                } else {
                    None
                };
                build_hot_extract_tokens(
                    &provider,
                    &extract_raw_usages,
                    extract_codex_context_total,
                    baseline,
                )
            };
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
                    provider: Some(provider.as_str()),
                    model: extract_model.as_deref(),
                    tokens: extract_tokens.as_ref(),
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
    *active_session_plan = fork::TaskSessionPlan::New;
    *is_fresh = true;
    *resuming = false;
    let rebuilt = rebuild_fresh_prompt_bundle(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        image_dir.join("rollover-proactive"),
        spec,
        provider,
        nsh_restrictions,
        has_handoff_from,
        allowed_user_skills,
        repair,
        crate::prompts::WorkerBudgetMode::Normal,
        prompt_state.rebuilt_budget,
        &rollover_section,
        "重建交接任务提示词任务异常退出",
    )
    .await?;
    prompt_state.apply_rebuilt(rebuilt);
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "compact recovery rebinds task control, synthesizes compact rollover summary, records rollover event, and rebuilds prompt"
)]
pub(super) async fn run_compact_recovery(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    base: &str,
    image_dir: &Path,
    spec: &TaskSpec,
    provider: &str,
    nsh_restrictions: bool,
    has_handoff_from: bool,
    allowed_user_skills: &HashSet<String>,
    repair: Option<&Value>,
    attempt_start_board_watermark: i64,
    origin_prev_task: Option<&str>,
    origin_prev_attempt: Option<&str>,
    workspace: &schedule::WorkerWorkspace,
    compact_recoveries: usize,
    local_err: &anyhow::Error,
    active_session_plan: &mut fork::TaskSessionPlan,
    is_fresh: &mut bool,
    resuming: &mut bool,
    abandoned_codex_threads: &mut HashSet<String>,
    prompt_state: &mut ActivePromptState,
    cancel: &Cancellation,
) -> Result<process::TaskControl> {
    let parent_thread = match active_session_plan {
        fork::TaskSessionPlan::Resume(run) | fork::TaskSessionPlan::Fork { run, .. } => {
            run["thread"].as_str().map(str::to_owned)
        }
        fork::TaskSessionPlan::New => None,
    };
    let mut rebound = st
        .rebind_task_control(s, tid, attempt)
        .ok_or_else(|| anyhow::anyhow!("任务已停止"))?;
    lifecycle::attach_stop_recorder(&mut rebound, st, tid, attempt, provider);
    let ws_snapshot = collect_workspace_rollover_state(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        base,
        nsh_restrictions,
        origin_prev_task,
        origin_prev_attempt,
        workspace,
        crate::prompts::WorkerBudgetMode::Compact,
        cancel,
    )
    .await?;
    let reason_label = format!(
        "上下文超限触发紧凑恢复（第 {compact_recoveries}/{MAX_WORKER_COMPACT_RECOVERIES} 次）"
    );
    let (acceptance_anchor, handoff_summary) = {
        let st = Arc::clone(st);
        let s = s.to_owned();
        let tid = tid.to_owned();
        let spec = spec.clone();
        let repair = repair.cloned();
        let attempt = attempt.to_owned();
        let fb_task = origin_prev_task.map(str::to_owned);
        let fb_attempt = origin_prev_attempt.map(str::to_owned);
        let reason_label_for_budget = reason_label.clone();
        let env_header = ws_snapshot.environment_header.clone();
        let ws_state = ws_snapshot.workspace_state.clone();
        tokio::task::spawn_blocking(move || -> Result<(String, String)> {
            st.read(|db| {
                let attempt_facts = scan_attempt_timeline(db, &s, &tid, &attempt, 140)?;
                let acceptance_anchor = build_worker_acceptance_anchor(
                    db,
                    &s,
                    &tid,
                    &attempt,
                    &spec,
                    repair.as_ref(),
                    &attempt_facts.verification_commands,
                    crate::prompts::WorkerBudgetMode::Compact,
                )?;
                let summary_budget = crate::prompts::worker_rollover_summary_budget(
                    &reason_label_for_budget,
                    &env_header,
                    &ws_state,
                    &acceptance_anchor,
                    crate::prompts::WorkerBudgetMode::Compact,
                )
                .min(WORKER_ROLLOVER_COMPACT_SUMMARY_MAX_CHARS);
                let fallback = fb_attempt
                    .as_deref()
                    .map(|att| (fb_task.as_deref().unwrap_or(&tid), att));
                let handoff_summary = build_deterministic_worker_summary(
                    db,
                    &s,
                    &tid,
                    &spec.key,
                    &tid,
                    Some(&attempt),
                    fallback,
                    attempt_start_board_watermark,
                    true,
                    crate::prompts::WorkerBudgetMode::Compact,
                    summary_budget,
                    Some(&attempt_facts),
                )?;
                Ok((acceptance_anchor, handoff_summary))
            })
        })
        .await
        .context("合成超限紧凑交接摘要任务异常退出")??
    };
    let rollover_section =
        crate::prompts::format_worker_rollover_section(&crate::prompts::WorkerRolloverSection {
            reason_label: &reason_label,
            environment_header: &ws_snapshot.environment_header,
            workspace_state: &ws_snapshot.workspace_state,
            acceptance_anchor: &acceptance_anchor,
            handoff_summary: &handoff_summary,
            budget_mode: crate::prompts::WorkerBudgetMode::Compact,
        });
    let err_text = format!("{local_err:#}");
    let recorded_old = {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let ws = spec.workspace;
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
                    recovery_count: compact_recoveries,
                    error: Some(&err_text),
                    provider: None,
                    model: None,
                    tokens: None,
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
    *active_session_plan = fork::TaskSessionPlan::New;
    *is_fresh = true;
    *resuming = false;
    let rebuilt = rebuild_fresh_prompt_bundle(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        image_dir.join(format!("compact-{compact_recoveries}")),
        spec,
        provider,
        nsh_restrictions,
        has_handoff_from,
        allowed_user_skills,
        repair,
        crate::prompts::WorkerBudgetMode::Compact,
        prompt_state.rebuilt_budget.min(RequestBudget::COMPACT),
        &rollover_section,
        "重建超限恢复提示词任务异常退出",
    )
    .await?;
    prompt_state.apply_rebuilt(rebuilt);
    Ok(rebound)
}
