//! Deterministic read-only repository facts, diff symbol extraction, and error fingerprinting
//! shared across coordinator, native fallback, and worker compaction flows.

use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    path::Path,
    sync::LazyLock,
};

const NORMAL_STATUS_MAX_LINES: usize = 16;
const COMPACT_STATUS_MAX_LINES: usize = 8;
const NORMAL_STATUS_MAX_CHARS: usize = 750;
const COMPACT_STATUS_MAX_CHARS: usize = 350;
const NORMAL_DIFF_STAT_MAX_CHARS: usize = 800;
const COMPACT_DIFF_STAT_MAX_CHARS: usize = 360;
const NORMAL_ACCEPTANCE_MAX_ITEMS: usize = 8;
const COMPACT_ACCEPTANCE_MAX_ITEMS: usize = 5;
const NORMAL_ACCEPTANCE_ITEM_MAX_CHARS: usize = 180;
const COMPACT_ACCEPTANCE_ITEM_MAX_CHARS: usize = 110;
const NORMAL_BLOCK_MAX_CHARS: usize = 1_600;
const COMPACT_BLOCK_MAX_CHARS: usize = 800;
const MAX_DIFF_SYMBOL_CHARS: usize = 80;

/// Deterministic snapshot of platform, Git, execution-restriction, and acceptance/verification state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub(crate) struct RepoFactsSnapshot {
    pub(crate) os: String,
    pub(crate) arch: String,
    pub(crate) root: String,
    pub(crate) branch: Option<String>,
    pub(crate) head: Option<String>,
    pub(crate) base: Option<String>,
    pub(crate) candidate: Option<String>,
    pub(crate) dirty_count: Option<usize>,
    pub(crate) status_short: Option<String>,
    pub(crate) candidate_diff_stat: Option<String>,
    pub(crate) nsh_restrictions: bool,
    pub(crate) skip_module_verification: bool,
    pub(crate) skip_full_verification: bool,
    pub(crate) acceptance_items: Vec<String>,
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn read_bool_flag(row: &Value, snake: &str, camel: &str) -> bool {
    match row.get(snake).or_else(|| row.get(camel)) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|v| v != 0),
        _ => false,
    }
}

fn normalize_single_line(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate_utf8_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.char_indices().nth(max_chars).is_none() {
        return text.to_owned();
    }
    if max_chars <= 3 {
        let cut = text
            .char_indices()
            .nth(max_chars)
            .map_or(text.len(), |(idx, _)| idx);
        return text[..cut].to_owned();
    }
    let cut = text
        .char_indices()
        .nth(max_chars - 3)
        .map_or(text.len(), |(idx, _)| idx);
    format!("{}...", text[..cut].trim_end())
}

fn short_sha_8(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(8).collect())
}

fn display_ref(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 12 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        &trimmed[..8]
    } else {
        trimmed
    }
}

fn run_git_readonly_bytes(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut full_args = Vec::with_capacity(args.len() + 1);
    full_args.push("--no-optional-locks");
    full_args.extend_from_slice(args);
    crate::project::git_bytes(root, &full_args, None).ok()
}

fn run_git_readonly(root: &Path, args: &[&str]) -> Option<String> {
    let bytes = run_git_readonly_bytes(root, args)?;
    let text = String::from_utf8_lossy(&bytes);
    Some(text.trim_end_matches(['\r', '\n']).to_owned())
}

fn bound_status_short(lines: &[&str], max_lines: usize, max_chars: usize) -> String {
    if lines.is_empty() || max_lines == 0 || max_chars == 0 {
        return String::new();
    }
    let total = lines.len();
    let mut out = String::new();
    let mut kept = 0usize;
    for &line in lines.iter().take(max_lines) {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let sep = if out.is_empty() { 0 } else { 1 };
        let used = out.chars().count();
        let remaining = max_chars.saturating_sub(used + sep);
        if remaining == 0 {
            break;
        }
        let clipped = if line.chars().count() <= remaining {
            line.to_owned()
        } else if kept == 0 || remaining >= 24 {
            truncate_utf8_chars(line, remaining)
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
    truncate_utf8_chars(&out, max_chars)
}

fn bound_diff_stat(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.len() >= 2 {
        let summary = lines[lines.len() - 1].trim_end();
        // Reserve "...\n" plus the trailing summary line so overall change counts remain visible.
        let tail_reserved = 4 + summary.chars().count();
        if tail_reserved < max_chars {
            let head_budget = max_chars - tail_reserved;
            let mut head = String::new();
            let mut used = 0usize;
            for &line in &lines[..lines.len() - 1] {
                let cost = line.chars().count() + 1;
                if used + cost > head_budget {
                    break;
                }
                head.push_str(line);
                head.push('\n');
                used += cost;
            }
            if !head.is_empty() {
                return format!("{head}...\n{summary}");
            }
        }
    }
    truncate_utf8_chars(trimmed, max_chars)
}

/// Returns whether a timeline `verification` event belongs to the session's current `rev`
/// and non-empty `candidate`.
#[must_use]
pub(crate) fn verification_event_matches_session(
    val: &Value,
    current_rev: Option<i64>,
    current_candidate: Option<&str>,
) -> bool {
    let Some(expected_candidate) = current_candidate.map(str::trim).filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(event_candidate) = val["candidate"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    if event_candidate != expected_candidate {
        return false;
    }
    if let Some(expected_rev) = current_rev
        && val["rev"].as_i64() != Some(expected_rev)
    {
        return false;
    }
    true
}

fn collect_acceptance_items(
    db: &Connection,
    requirement: &str,
    current_rev: Option<i64>,
    current_candidate: Option<&str>,
    compact: bool,
) -> Result<Vec<String>> {
    if requirement.trim().is_empty() {
        return Ok(Vec::new());
    }
    let max_items = if compact {
        COMPACT_ACCEPTANCE_MAX_ITEMS
    } else {
        NORMAL_ACCEPTANCE_MAX_ITEMS
    };
    let item_cap = if compact {
        COMPACT_ACCEPTANCE_ITEM_MAX_CHARS
    } else {
        NORMAL_ACCEPTANCE_ITEM_MAX_CHARS
    };

    let mut verify_stmt = db.prepare_cached(
        "SELECT id, event
         FROM timeline
         WHERE requirement = ?1
           AND json_valid(event)
           AND json_extract(event, '$.kind') = 'verification'
         ORDER BY id DESC
         LIMIT 6",
    )?;
    let verify_rows = verify_stmt
        .query_map([requirement], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut latest_verification_passed = false;
    let mut verification_items: Vec<(String, bool)> = Vec::new();
    let mut seen_verifications = HashSet::new();
    for (idx, (tl_id, raw_event)) in verify_rows.into_iter().enumerate() {
        let Ok(val) = serde_json::from_str::<Value>(&raw_event) else {
            continue;
        };
        let passed = val["passed"].as_bool().unwrap_or(false);
        let status = val["status"].as_str().unwrap_or("");
        let cmd = val["failedCommand"]
            .as_str()
            .or_else(|| val["command"].as_str())
            .map(normalize_single_line)
            .unwrap_or_default();
        if idx == 0
            && verification_event_matches_session(&val, current_rev, current_candidate)
            && status != "unverified"
            && (passed || status == "passed")
        {
            latest_verification_passed = true;
        }
        let (line, is_failed) = if status == "unverified" {
            let detail = if cmd.is_empty() {
                "未配置或跳过完整验证".to_owned()
            } else {
                cmd
            };
            (format!("[未验证] [tl#{tl_id}] {detail}"), false)
        } else if passed || status == "passed" {
            let detail = if cmd.is_empty() {
                "验证通过".to_owned()
            } else {
                format!("验证通过：{cmd}")
            };
            (format!("[已验证] [tl#{tl_id}] {detail}"), false)
        } else {
            let detail = val["firstFailedCase"]
                .as_str()
                .map(normalize_single_line)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    val["error"]
                        .as_str()
                        .map(normalize_single_line)
                        .filter(|s| !s.is_empty())
                })
                .filter(|s| !s.is_empty())
                .unwrap_or(cmd);
            let formatted = if detail.is_empty() {
                format!("[失败] [tl#{tl_id}] 验证失败")
            } else {
                format!("[失败] [tl#{tl_id}] 验证失败：{detail}")
            };
            (formatted, true)
        };
        let clean = truncate_utf8_chars(&normalize_single_line(&line), item_cap);
        if !clean.is_empty() && seen_verifications.insert(clean.to_lowercase()) {
            verification_items.push((clean, is_failed));
        }
    }

    let mut prioritized_verifications = Vec::with_capacity(verification_items.len());
    let mut verify_iter = verification_items.into_iter();
    if let Some((latest, _)) = verify_iter.next() {
        prioritized_verifications.push(latest);
        let mut other_verifications = Vec::new();
        for (entry, is_failed) in verify_iter {
            if is_failed {
                prioritized_verifications.push(entry);
            } else {
                other_verifications.push(entry);
            }
        }
        prioritized_verifications.extend(other_verifications);
    }

    let verify_cap = if compact { 2 } else { 3 };
    let verify_reserve = prioritized_verifications
        .len()
        .min(verify_cap)
        .min(max_items);
    let task_limit = max_items.saturating_sub(verify_reserve);

    let mut task_stmt = db.prepare_cached(
        "SELECT plan_key, definition, state, error
         FROM tasks
         WHERE requirement = ?1 AND enabled = 1
         ORDER BY ordinal ASC, rowid ASC",
    )?;
    let task_rows = task_stmt
        .query_map([requirement], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut items = Vec::with_capacity(max_items);
    let mut seen = HashSet::new();

    for (plan_key, definition, state, error) in task_rows {
        if items.len() >= task_limit {
            break;
        }
        let parsed = serde_json::from_str::<Value>(&definition).ok();
        let title = parsed
            .as_ref()
            .and_then(|v| v["title"].as_str())
            .map(normalize_single_line)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| plan_key.clone());
        let delivery = parsed
            .as_ref()
            .and_then(|v| v["delivery"].as_str())
            .map(normalize_single_line)
            .filter(|s| !s.is_empty());
        let label = if title == plan_key {
            plan_key
        } else {
            format!("{plan_key}({title})")
        };
        let tag = match state.as_str() {
            "failed" | "resume_failed" | "inspect" => "[失败]",
            "merged" | "applied" => "[已验证]",
            "artifact_ready" if latest_verification_passed => "[已验证]",
            _ => "[未验证]",
        };
        let line = if let Some(delivery) = delivery {
            format!("{tag} 任务 {label}：{delivery}")
        } else if tag == "[失败]"
            && let Some(err) = error
                .as_deref()
                .map(normalize_single_line)
                .filter(|s| !s.is_empty())
        {
            format!("{tag} 任务 {label}：{err}")
        } else {
            format!("{tag} 任务 {label} [{state}]")
        };
        push_unique_capped(&mut items, &mut seen, &line, task_limit, item_cap);
    }

    for entry in prioritized_verifications {
        if items.len() >= max_items {
            break;
        }
        push_unique_capped(&mut items, &mut seen, &entry, max_items, item_cap);
    }

    Ok(items)
}

fn push_unique_capped(
    items: &mut Vec<String>,
    seen: &mut HashSet<String>,
    raw: &str,
    limit: usize,
    item_cap: usize,
) {
    if items.len() >= limit {
        return;
    }
    let clean = truncate_utf8_chars(&normalize_single_line(raw), item_cap);
    if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
        items.push(clean);
    }
}

/// Collects a deterministic snapshot of environment, Git, verification-skip, and acceptance facts.
///
/// All Git queries use `--no-optional-locks`; if `root` is not a real directory or not a Git
/// repository, Git-derived fields are silently omitted without returning an error.
#[allow(dead_code)]
pub(crate) fn collect_repo_facts_snapshot(
    db: &Connection,
    root: &str,
    requirement: &str,
    session_row: &Value,
    compact: bool,
) -> Result<RepoFactsSnapshot> {
    let session_branch = non_empty_trimmed(session_row.get("branch").and_then(Value::as_str));
    let current_rev = session_row.get("rev").and_then(Value::as_i64);
    let base = non_empty_trimmed(session_row.get("base").and_then(Value::as_str));
    let candidate = non_empty_trimmed(session_row.get("candidate").and_then(Value::as_str));
    let skip_module_verification = read_bool_flag(
        session_row,
        "skip_module_verification",
        "skipModuleVerification",
    );
    let skip_full_verification = read_bool_flag(
        session_row,
        "skip_full_verification",
        "skipFullVerification",
    );

    let root_path = Path::new(root);
    let root_is_dir = root_path.is_dir();
    let is_git_repo = root_is_dir
        && run_git_readonly(root_path, &["rev-parse", "--is-inside-work-tree"])
            .is_some_and(|out| out.trim() == "true");

    let mut branch = session_branch;
    let mut head = None;
    let mut dirty_count = None;
    let mut status_short = None;
    let mut candidate_diff_stat = None;
    let nsh_restrictions;

    if is_git_repo {
        let live_branch = run_git_readonly(root_path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .and_then(|s| non_empty_trimmed(Some(&s)));
        if let Some(live) = live_branch {
            if live != "HEAD" || branch.is_none() {
                branch = Some(live);
            }
        } else if branch.is_none() {
            branch = run_git_readonly(root_path, &["symbolic-ref", "--short", "HEAD"])
                .and_then(|s| non_empty_trimmed(Some(&s)));
        }

        head = run_git_readonly(root_path, &["rev-parse", "HEAD"]).and_then(|s| short_sha_8(&s));

        if let Some(raw_status) = run_git_readonly(
            root_path,
            &["status", "--short", "--untracked-files=normal"],
        ) {
            let lines: Vec<&str> = raw_status
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            dirty_count = Some(lines.len());
            if !lines.is_empty() {
                let (max_lines, max_chars) = if compact {
                    (COMPACT_STATUS_MAX_LINES, COMPACT_STATUS_MAX_CHARS)
                } else {
                    (NORMAL_STATUS_MAX_LINES, NORMAL_STATUS_MAX_CHARS)
                };
                let bounded = bound_status_short(&lines, max_lines, max_chars);
                if !bounded.is_empty() {
                    status_short = Some(bounded);
                }
            }
        }

        if let (Some(base_ref), Some(cand_ref)) = (base.as_deref(), candidate.as_deref())
            && base_ref != cand_ref
            && let Some(raw_stat) =
                run_git_readonly(root_path, &["diff", "--stat", base_ref, cand_ref, "--"])
        {
            let stat_cap = if compact {
                COMPACT_DIFF_STAT_MAX_CHARS
            } else {
                NORMAL_DIFF_STAT_MAX_CHARS
            };
            let bounded = bound_diff_stat(&raw_stat, stat_cap);
            if !bounded.is_empty() {
                candidate_diff_stat = Some(bounded);
            }
        }

        nsh_restrictions =
            run_git_readonly_bytes(root_path, &["ls-files", "-z", "--", ":(glob)**/nsh.json"])
                .is_some_and(|bytes| !bytes.is_empty())
                || root_path.join("nsh.json").is_file();
    } else {
        nsh_restrictions = root_is_dir && root_path.join("nsh.json").is_file();
    }

    let acceptance_items =
        collect_acceptance_items(db, requirement, current_rev, candidate.as_deref(), compact)?;

    Ok(RepoFactsSnapshot {
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        root: root.to_owned(),
        branch,
        head,
        base,
        candidate,
        dirty_count,
        status_short,
        candidate_diff_stat,
        nsh_restrictions,
        skip_module_verification,
        skip_full_verification,
        acceptance_items,
    })
}

/// Serializes `snapshot` into a bounded JSON object suitable for coordinator `context["workspaceSnapshot"]`.
#[must_use]
#[allow(dead_code)]
pub(crate) fn repo_facts_to_json(snapshot: &RepoFactsSnapshot, compact: bool) -> Value {
    let mut map = Map::new();
    map.insert("os".into(), json!(snapshot.os));
    map.insert("arch".into(), json!(snapshot.arch));
    map.insert("root".into(), json!(snapshot.root));
    if let Some(ref branch) = snapshot.branch
        && !branch.trim().is_empty()
    {
        map.insert("branch".into(), json!(branch.trim()));
    }
    if let Some(ref head) = snapshot.head
        && let Some(short) = short_sha_8(head)
    {
        map.insert("head".into(), json!(short));
    }
    if let Some(ref base) = snapshot.base
        && !base.trim().is_empty()
    {
        map.insert("base".into(), json!(base.trim()));
    }
    if let Some(ref candidate) = snapshot.candidate
        && !candidate.trim().is_empty()
    {
        map.insert("candidate".into(), json!(candidate.trim()));
    }
    if let Some(dirty_count) = snapshot.dirty_count {
        map.insert("dirtyCount".into(), json!(dirty_count));
    }
    if let Some(ref status_short) = snapshot.status_short {
        let lines: Vec<&str> = status_short
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let (max_lines, max_chars) = if compact {
            (COMPACT_STATUS_MAX_LINES, COMPACT_STATUS_MAX_CHARS)
        } else {
            (NORMAL_STATUS_MAX_LINES, NORMAL_STATUS_MAX_CHARS)
        };
        let bounded = bound_status_short(&lines, max_lines, max_chars);
        if !bounded.is_empty() {
            map.insert("statusShort".into(), json!(bounded));
        }
    }
    if let Some(ref diff_stat) = snapshot.candidate_diff_stat {
        let max_chars = if compact {
            COMPACT_DIFF_STAT_MAX_CHARS
        } else {
            NORMAL_DIFF_STAT_MAX_CHARS
        };
        let bounded = bound_diff_stat(diff_stat, max_chars);
        if !bounded.is_empty() {
            map.insert("candidateDiffStat".into(), json!(bounded));
        }
    }
    map.insert("nshRestrictions".into(), json!(snapshot.nsh_restrictions));
    map.insert(
        "skipModuleVerification".into(),
        json!(snapshot.skip_module_verification),
    );
    map.insert(
        "skipFullVerification".into(),
        json!(snapshot.skip_full_verification),
    );
    if !snapshot.acceptance_items.is_empty() {
        let (max_items, item_cap) = if compact {
            (
                COMPACT_ACCEPTANCE_MAX_ITEMS,
                COMPACT_ACCEPTANCE_ITEM_MAX_CHARS,
            )
        } else {
            (
                NORMAL_ACCEPTANCE_MAX_ITEMS,
                NORMAL_ACCEPTANCE_ITEM_MAX_CHARS,
            )
        };
        let bounded: Vec<String> = snapshot
            .acceptance_items
            .iter()
            .map(|item| truncate_utf8_chars(&normalize_single_line(item), item_cap))
            .filter(|item| !item.is_empty())
            .take(max_items)
            .collect();
        if !bounded.is_empty() {
            map.insert("acceptanceItems".into(), json!(bounded));
        }
    }
    Value::Object(map)
}

/// Formats `snapshot` into a bounded text anchor block for native fallback/rebuild and worker headers.
#[must_use]
#[allow(dead_code)]
pub(crate) fn format_repo_facts_block(snapshot: &RepoFactsSnapshot, compact: bool) -> String {
    let max_block_chars = if compact {
        COMPACT_BLOCK_MAX_CHARS
    } else {
        NORMAL_BLOCK_MAX_CHARS
    };
    let mut out = String::from("工作区环境与状态锚点：");
    let _ = write!(
        out,
        "\n- 平台：{}/{} | 工作目录：{}",
        snapshot.os, snapshot.arch, snapshot.root
    );

    let mut git_parts = Vec::new();
    if let Some(ref branch) = snapshot.branch
        && !branch.trim().is_empty()
    {
        git_parts.push(format!("分支 {}", branch.trim()));
    }
    if let Some(ref head) = snapshot.head
        && let Some(short) = short_sha_8(head)
    {
        git_parts.push(format!("HEAD {short}"));
    }
    if let Some(ref base) = snapshot.base
        && !base.trim().is_empty()
    {
        git_parts.push(format!("基线 {}", display_ref(base)));
    }
    if let Some(ref candidate) = snapshot.candidate
        && !candidate.trim().is_empty()
    {
        git_parts.push(format!("候选 {}", display_ref(candidate)));
    }
    if let Some(dirty_count) = snapshot.dirty_count {
        if dirty_count == 0 {
            git_parts.push("工作区干净".to_owned());
        } else {
            git_parts.push(format!("未提交改动 {dirty_count} 项"));
        }
    }
    if !git_parts.is_empty() {
        let _ = write!(out, "\n- Git：{}", git_parts.join(" | "));
    }

    let mut flags = Vec::new();
    if snapshot.nsh_restrictions {
        flags.push("受 nsh 限制（禁止直接运行 nsh 检查/构建）");
    }
    if snapshot.skip_module_verification {
        flags.push("跳过模块验证");
    }
    if snapshot.skip_full_verification {
        flags.push("跳过全量验证");
    }
    if !flags.is_empty() {
        let _ = write!(out, "\n- 运行约束：{}", flags.join("；"));
    }

    if let Some(ref raw_status) = snapshot.status_short {
        let lines: Vec<&str> = raw_status
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        let (max_lines, max_chars) = if compact {
            (COMPACT_STATUS_MAX_LINES, COMPACT_STATUS_MAX_CHARS / 2)
        } else {
            (NORMAL_STATUS_MAX_LINES, NORMAL_STATUS_MAX_CHARS / 2)
        };
        let bounded = bound_status_short(&lines, max_lines, max_chars);
        if !bounded.is_empty() {
            let _ = write!(out, "\n- 工作区变更 (git status --short)：\n{bounded}");
        }
    }

    if let Some(ref raw_stat) = snapshot.candidate_diff_stat {
        let stat_cap = if compact {
            COMPACT_DIFF_STAT_MAX_CHARS / 2
        } else {
            NORMAL_DIFF_STAT_MAX_CHARS / 2
        };
        let bounded = bound_diff_stat(raw_stat, stat_cap);
        if !bounded.is_empty() {
            let _ = write!(out, "\n- 候选改动统计 (base..candidate)：\n{bounded}");
        }
    }

    if !snapshot.acceptance_items.is_empty() {
        let (max_items, item_cap) = if compact {
            (
                COMPACT_ACCEPTANCE_MAX_ITEMS,
                COMPACT_ACCEPTANCE_ITEM_MAX_CHARS,
            )
        } else {
            (
                NORMAL_ACCEPTANCE_MAX_ITEMS,
                NORMAL_ACCEPTANCE_ITEM_MAX_CHARS,
            )
        };
        let items: Vec<String> = snapshot
            .acceptance_items
            .iter()
            .map(|item| truncate_utf8_chars(&normalize_single_line(item), item_cap))
            .filter(|item| !item.is_empty())
            .take(max_items)
            .collect();
        if !items.is_empty() {
            out.push_str("\n- 验收与验证状态：");
            for item in items {
                let _ = write!(out, "\n  - {item}");
            }
        }
    }

    truncate_utf8_chars(&out, max_block_chars)
}

fn unquote_diff_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        inner.replace("\\\"", "\"").replace("\\\\", "\\")
    } else {
        trimmed.to_owned()
    }
}

fn strip_git_prefix(path: &str) -> &str {
    path.strip_prefix("b/")
        .or_else(|| path.strip_prefix("a/"))
        .unwrap_or(path)
}

fn parse_diff_git_header(line: &str) -> Option<String> {
    let rest = line.strip_prefix("diff --git ")?.trim();
    if rest.is_empty() {
        return None;
    }
    let raw_b = if let Some(idx) = rest.rfind(" \"b/") {
        &rest[idx + 1..]
    } else if let Some(idx) = rest.rfind(" b/") {
        &rest[idx + 1..]
    } else {
        rest.split_whitespace().last()?
    };
    let unquoted = unquote_diff_path(raw_b);
    let cleaned = strip_git_prefix(&unquoted).trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

fn parse_plus_file_header(line: &str) -> Option<String> {
    let rest = line.strip_prefix("+++ ")?.trim();
    if rest.is_empty() || rest == "/dev/null" {
        return None;
    }
    let unquoted = unquote_diff_path(rest);
    let cleaned = strip_git_prefix(&unquoted).trim();
    (!cleaned.is_empty() && cleaned != "/dev/null").then(|| cleaned.to_owned())
}

fn parse_hunk_symbol(line: &str) -> Option<String> {
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let symbol_raw = rest[end + 3..].trim();
    if symbol_raw.is_empty() {
        return None;
    }
    let compact = normalize_single_line(symbol_raw);
    (!compact.is_empty()).then(|| truncate_utf8_chars(&compact, MAX_DIFF_SYMBOL_CHARS))
}

struct FileDiffSymbols {
    path: String,
    symbols: Vec<String>,
    seen: HashSet<String>,
    extra_symbols: usize,
}

impl FileDiffSymbols {
    fn new(path: String) -> Self {
        Self {
            path,
            symbols: Vec::new(),
            seen: HashSet::new(),
            extra_symbols: 0,
        }
    }

    fn push_symbol(&mut self, symbol: String, max_symbols: usize) {
        let key = symbol.to_lowercase();
        if !self.seen.insert(key) {
            return;
        }
        if self.symbols.len() < max_symbols {
            self.symbols.push(symbol);
        } else {
            self.extra_symbols += 1;
        }
    }
}

/// Parses `git diff -U0` output deterministically and aggregates modified hunk header symbols by file.
#[must_use]
#[allow(dead_code)]
pub(crate) fn extract_diff_symbol_summary(
    diff_u0: &str,
    max_files: usize,
    max_symbols_per_file: usize,
    max_chars: usize,
) -> String {
    if diff_u0.trim().is_empty() || max_files == 0 || max_chars == 0 {
        return String::new();
    }

    let mut files: Vec<FileDiffSymbols> = Vec::new();
    let mut index_by_path: HashMap<String, usize> = HashMap::new();
    let mut current_idx: Option<usize> = None;
    let mut in_hunk = false;

    for raw_line in diff_u0.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with("diff --git ") {
            in_hunk = false;
            if let Some(path) = parse_diff_git_header(line) {
                let idx = if let Some(&existing) = index_by_path.get(&path) {
                    existing
                } else {
                    let idx = files.len();
                    index_by_path.insert(path.clone(), idx);
                    files.push(FileDiffSymbols::new(path));
                    idx
                };
                current_idx = Some(idx);
            } else {
                current_idx = None;
            }
            continue;
        }
        if !in_hunk
            && let Some(path) = parse_plus_file_header(line)
            && let Some(idx) = current_idx
            && files[idx].path != path
            && !index_by_path.contains_key(&path)
        {
            index_by_path.remove(&files[idx].path);
            files[idx].path = path.clone();
            index_by_path.insert(path, idx);
            continue;
        }
        if line.starts_with("@@ ") {
            in_hunk = true;
            if let Some(symbol) = parse_hunk_symbol(line)
                && let Some(idx) = current_idx
            {
                files[idx].push_symbol(symbol, max_symbols_per_file);
            }
        }
    }

    if files.is_empty() {
        return String::new();
    }

    let total_files = files.len();
    let mut out = String::new();
    let mut kept_files = 0usize;
    for entry in files.iter().take(max_files) {
        let mut line = format!("- {}", entry.path);
        if !entry.symbols.is_empty() {
            line.push_str(": ");
            line.push_str(&entry.symbols.join(", "));
            if entry.extra_symbols > 0 {
                let _ = write!(line, " (+{})", entry.extra_symbols);
            }
        }
        let sep = if out.is_empty() { 0 } else { 1 };
        let used = out.chars().count();
        let remaining = max_chars.saturating_sub(used + sep);
        if remaining == 0 {
            break;
        }
        let bounded_line = if line.chars().count() <= remaining {
            line
        } else if kept_files == 0 || remaining >= 24 {
            truncate_utf8_chars(&line, remaining)
        } else {
            break;
        };
        if sep > 0 {
            out.push('\n');
        }
        out.push_str(&bounded_line);
        kept_files += 1;
    }

    let omitted_files = total_files.saturating_sub(kept_files);
    if omitted_files > 0 {
        let suffix = format!("\n... (+{omitted_files} files)");
        if out.chars().count() + suffix.chars().count() <= max_chars {
            out.push_str(&suffix);
        }
    }

    truncate_utf8_chars(&out, max_chars)
}

fn strip_ansi_and_normalize_ws(raw: &str) -> String {
    static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\^_])")
            .expect("valid ansi regex")
    });
    let stripped = if raw.contains('\x1b') {
        ANSI.replace_all(raw, "")
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    let mut out = String::with_capacity(stripped.len());
    for token in stripped.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
    }
    out
}

/// Computes a 12-character SHA-256 fingerprint after ANSI stripping and whitespace normalization.
#[must_use]
#[allow(dead_code)]
pub(crate) fn error_fingerprint(command: Option<&str>, text: &str) -> String {
    let norm_cmd = command
        .map(strip_ansi_and_normalize_ws)
        .filter(|s| !s.is_empty());
    let norm_text = strip_ansi_and_normalize_ws(text);
    let mut hasher = Sha256::new();
    if let Some(cmd) = norm_cmd {
        hasher.update(cmd.as_bytes());
        hasher.update([0u8]);
    }
    hasher.update(norm_text.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..6])
}
