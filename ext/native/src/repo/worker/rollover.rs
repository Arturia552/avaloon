//! Context-window rollover, deterministic handoff summary synthesis, and worker prompt rebuilding.

use super::super::*;
use super::{direct, fork, lifecycle, schedule};

pub(crate) const MAX_WORKER_COMPACT_RECOVERIES: usize = 2;

const WORKER_ROLLOVER_STATUS_MAX_CHARS: usize = 800;
const WORKER_ROLLOVER_DIFF_MAX_CHARS: usize = 1_200;
const WORKER_COMPACT_STATUS_MAX_CHARS: usize = 350;
const WORKER_COMPACT_DIFF_MAX_CHARS: usize = 550;
const WORKER_ROLLOVER_TIMELINE_EVENTS: usize = 12;

pub(super) fn run_context_window(run: &Value) -> crate::prompts::context::ContextWindow {
    let usage = &run["last_context_usage"];
    crate::prompts::context::ContextWindow {
        size: usage["size"].as_u64().unwrap_or_default(),
        used: usage["used"].as_u64().unwrap_or_default(),
    }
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
    previous_task: Option<&str>,
    previous_attempt: Option<&str>,
    workspace: &schedule::WorkerWorkspace,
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
        schedule::WorkerWorkspace::Readonly => {
            Ok("只读工作区模式（未修改仓库文件），以下结合前序调研与执行摘要续作。".to_owned())
        }
        schedule::WorkerWorkspace::Worktree { start_head, .. } => {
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
        schedule::WorkerWorkspace::Direct(baseline) => {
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
                let _snapshot_guard = snapshot_gate.lock().expect("direct snapshot lock poisoned");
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
) -> Result<Vec<(u8, String)>> {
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
        let (priority, line) = match ev["kind"].as_str() {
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
                    (2u8, format!("命令 `{cmd}` ({status})"))
                } else {
                    (0u8, format!("命令 `{cmd}` ({status}): {err}"))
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
                (1u8, format!("记录文件变更：{}", names.join(", ")))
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
                (0u8, format!("错误：{text}"))
            }
            Some(kind @ ("plan" | "commentary" | "partial_answer" | "final_answer")) => {
                let text = ev["text"].as_str().map(str::trim).unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                let (rank, label) = match kind {
                    "plan" => (2u8, "计划"),
                    "final_answer" => (1u8, "阶段结论"),
                    _ => (3u8, "进展"),
                };
                (rank, format!("{label}：{text}"))
            }
            _ => continue,
        };
        let (clipped, _) = crate::prompts::truncate_chars_counted(&line, item_cap);
        bullets.push((priority, format!("- {clipped}")));
    }
    Ok(bullets)
}

fn load_worker_rollover_constraints(
    db: &Connection,
    s: &str,
    tid: &str,
) -> Result<Vec<String>> {
    let protected = capsule::load_valid_protected_observations(db, s)?;
    if protected.is_empty() {
        return Ok(Vec::new());
    }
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
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut ordered = protected;
    ordered.sort_by(|a, b| {
        capsule::observation_retention_rank(a)
            .cmp(&capsule::observation_retention_rank(b))
            .then_with(|| b.id.cmp(&a.id))
    });
    for obs in ordered {
        if obs.source_type == capsule::ObservationSourceType::BoardPost
            && capsule::parse_board_post_ref_id(obs.source_ref.as_deref())
                .is_some_and(|pid| already_in_board.contains(&pid))
        {
            continue;
        }
        let clean: String = obs.content.split_whitespace().collect::<Vec<_>>().join(" ");
        if clean.is_empty() || !seen.insert(clean.to_lowercase()) {
            continue;
        }
        items.push(clean);
    }
    Ok(items)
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
    let raw = crate::prompts::format_worker_handoff_summary(summary, usize::MAX);
    if raw.chars().count() <= max_chars {
        return raw;
    }
    // Preserve key findings, pitfalls, and remaining steps ahead of completed-work details.
    let mut out = String::new();
    let mut remaining = max_chars;
    let main = summary.summary.trim();
    if !main.is_empty() && remaining > 24 {
        let prefix = "阶段进展：";
        let cap = (remaining.min(360)).saturating_sub(prefix.chars().count() + 1);
        let (clipped, len) = crate::prompts::truncate_chars_counted(main, cap);
        if len > 0 {
            let line = format!("{prefix}{clipped}\n");
            remaining = remaining.saturating_sub(line.chars().count());
            out.push_str(&line);
        }
    }
    let sections: [(&str, &[String], Option<&str>); 4] = [
        ("关键结论与约束：", &summary.key_findings, Some("关键结论与约束")),
        ("已知踩坑或阻塞：", &summary.pitfalls, Some("踩坑或阻塞")),
        ("剩余待办：", &summary.remaining, Some("待办")),
        ("已完成：", &summary.completed, Some("已完成项")),
    ];
    for (heading, items, omit_label) in sections {
        let cleaned: Vec<String> = items
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| format!("- {s}"))
            .collect();
        if cleaned.is_empty() || remaining == 0 {
            continue;
        }
        let block = format_priority_rollover_section(heading, &cleaned, remaining, omit_label);
        if !block.is_empty() {
            remaining = remaining.saturating_sub(block.chars().count());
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
    reason = "synthesizes deterministic rollover summary from key constraints, delivered mentions, task timeline summaries, and activity events"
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
) -> Result<String> {
    let (constraints_cap, summary_cap, item_cap, total_cap) = match budget_mode {
        crate::prompts::WorkerBudgetMode::Normal => (900, 1_200, 220, 2_500),
        crate::prompts::WorkerBudgetMode::Compact => (450, 550, 140, 1_100),
    };
    let mut out = String::new();
    let mut remaining = total_cap;

    // 1. Highest priority: still-valid non-board-duplicated high-priority session constraints/decisions.
    let key_constraints: Vec<String> = load_worker_rollover_constraints(db, s, tid)?
        .into_iter()
        .map(|text| format!("- {text}"))
        .collect();
    if !key_constraints.is_empty() {
        let block = format_priority_rollover_section(
            "关键约束与裁决（优先保留）：",
            &key_constraints,
            constraints_cap.min(remaining),
            Some("关键约束"),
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
                    remaining,
                    Some("公告板提及"),
                );
                if !block.is_empty() {
                    remaining = remaining.saturating_sub(block.chars().count());
                    out.push_str(&block);
                }
            }
        }
    }

    // 3. Third priority: prior attempt or task summary.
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

    // 4. Lowest priority: recent activity bullets (errors/files/final answers ahead of routine commentary).
    if remaining > 24 {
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
            let mut indexed: Vec<(usize, u8, String)> = bullets
                .into_iter()
                .enumerate()
                .map(|(idx, (rank, line))| (idx, rank, line))
                .collect();
            indexed.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));
            let heading = "近期执行轨迹：";
            let heading_chars = heading.chars().count() + 1;
            if remaining > heading_chars + 16 {
                let mut avail = remaining - heading_chars;
                let mut chosen: Vec<(usize, String)> = Vec::new();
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
                        out.push_str(&line);
                        out.push('\n');
                    }
                    if omitted > 0 {
                        let note = format!("（另有 {omitted} 条过程轨迹因预算省略）\n");
                        if note.chars().count() <= avail {
                            out.push_str(&note);
                        }
                    }
                }
            }
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        Ok("暂无前序文字摘要，请结合当前工作区状态、公告板上下文与任务定义直接续作。".to_owned())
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
    let (mut board_context, pinned_memories, active_canvases) = st.read(|db| {
        let board_context = board::worker_board_context(db, s, tid)?;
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
        let pinned_memories = memory::relevant_memories_for_worker(
            db,
            root,
            &memory_query,
            memory::DEFAULT_WORKER_PINNED_MAX_ITEMS,
            memory::DEFAULT_WORKER_PINNED_MAX_CHARS,
        )?;
        let active_canvases = crate::repo::canvas::list_active_index_for_prompt(db, s, 16)?;
        Ok((board_context, pinned_memories, active_canvases))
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
            active_canvases: &active_canvases,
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

pub(super) struct ActivePromptState {
    pub(super) images: Vec<String>,
    pub(super) system_prompt: Option<String>,
    pub(super) prompt: String,
    pub(super) initial_board_post_id: i64,
    pub(super) effective_skills: Vec<String>,
    pub(super) has_inputs: bool,
}

impl ActivePromptState {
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
        let window = run_context_window(run);
        let current_chars = prompt_state.prompt.chars().count() as u64;
        let exceeds_fork_limit = window.exceeds_cross_task_fork_limit();
        let exceeds_rebuild = window.should_rebuild(current_chars);
        if !exceeds_fork_limit && !exceeds_rebuild {
            return Ok(());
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
                (!exceeds_fork_limit).then_some(current_chars),
            ),
        };
        let fallback_stage = match spec.workspace {
            TaskWorkspace::Readonly => "降级新开只读分析",
            TaskWorkspace::Direct => "降级新开主工作区执行",
            TaskWorkspace::Worktree => "降级新开会话编写",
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
            "",
            "重建降级新会话提示词任务异常退出",
        )
        .await?;
        prompt_state.apply_rebuilt(rebuilt);
        return Ok(());
    }

    let proactive_rollover = match active_session_plan {
        fork::TaskSessionPlan::Resume(run) => {
            let window = run_context_window(run);
            let current_chars = prompt_state.prompt.chars().count() as u64;
            window
                .should_rebuild(current_chars)
                .then(|| (window, run.clone(), false))
        }
        fork::TaskSessionPlan::Fork {
            run,
            cross_task: None,
            ..
        } => {
            let window = run_context_window(run);
            let current_chars = prompt_state.prompt.chars().count() as u64;
            window
                .should_rebuild(current_chars)
                .then(|| (window, run.clone(), true))
        }
        fork::TaskSessionPlan::Fork {
            cross_task: Some(_),
            ..
        }
        | fork::TaskSessionPlan::New => None,
    };
    let Some((window, prev_run, was_fork)) = proactive_rollover else {
        return Ok(());
    };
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
    if allow_hot_extract {
        lifecycle::set_task_stage_async(st, root, s, tid, attempt, "提炼上下文交接摘要").await?;
        let extract_prompt = crate::prompts::worker_handoff_extract_prompt(spec.workspace);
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
                    dir,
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

    let workspace_state = collect_workspace_rollover_state(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        base,
        prev_task.as_deref(),
        prev_attempt.as_deref(),
        workspace,
        crate::prompts::WorkerBudgetMode::Normal,
        cancel,
    )
    .await?;
    let handoff_summary = if let Some(mut extracted) = extracted_summary.clone() {
        let extra_constraints = {
            let st = Arc::clone(st);
            let s = s.to_owned();
            let tid = tid.to_owned();
            tokio::task::spawn_blocking(move || {
                st.read(|db| load_worker_rollover_constraints(db, &s, &tid))
            })
            .await
            .context("读取交接关键约束任务异常退出")??
        };
        if !extra_constraints.is_empty() {
            let mut merged = Vec::with_capacity(extra_constraints.len() + extracted.key_findings.len());
            let mut seen = HashSet::new();
            for item in extra_constraints
                .into_iter()
                .chain(extracted.key_findings.into_iter())
            {
                let clean: String = item.split_whitespace().collect::<Vec<_>>().join(" ");
                if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
                    merged.push(clean);
                }
            }
            extracted.key_findings = merged;
        }
        format_prioritized_worker_handoff_summary(&extracted, 2_500)
    } else {
        let st = Arc::clone(st);
        let s = s.to_owned();
        let tid = tid.to_owned();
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
    let rollover_section =
        crate::prompts::format_worker_rollover_section(&crate::prompts::WorkerRolloverSection {
            reason_label,
            workspace_state: &workspace_state,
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
    let workspace_state = collect_workspace_rollover_state(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        base,
        origin_prev_task,
        origin_prev_attempt,
        workspace,
        crate::prompts::WorkerBudgetMode::Compact,
        cancel,
    )
    .await?;
    let handoff_summary = {
        let st = Arc::clone(st);
        let s = s.to_owned();
        let tid = tid.to_owned();
        let task_key = spec.key.clone();
        let attempt = attempt.to_owned();
        let fb_task = origin_prev_task.map(str::to_owned);
        let fb_attempt = origin_prev_attempt.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            st.read(|db| {
                let fallback = fb_attempt
                    .as_deref()
                    .map(|att| (fb_task.as_deref().unwrap_or(&tid), att));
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
        crate::prompts::format_worker_rollover_section(&crate::prompts::WorkerRolloverSection {
            reason_label: &reason_label,
            workspace_state: &workspace_state,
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
        &rollover_section,
        "重建超限恢复提示词任务异常退出",
    )
    .await?;
    prompt_state.apply_rebuilt(rebuilt);
    Ok(rebound)
}
