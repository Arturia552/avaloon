use super::{git_bundle::repo_has_commit, remap::parse_board_post_ref_id};
use crate::{
    project::git,
    repo,
    state::{State, rows},
};
use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::{borrow::Cow, collections::HashSet, path::Path};

const MAX_HYDRATION_POST_CHARS: usize = 2_000;
const MAX_HYDRATION_OBSERVATIONS: usize = 16;
const MAX_HYDRATION_OBSERVATION_ITEM_CHARS: usize = 240;
const MAX_HYDRATION_OBSERVATIONS_TOTAL_CHARS: usize = 2_000;

/// Matches `prompts::HANDOFF_MAX_CHARS` so worker hydration never triggers mid-capsule truncation.
pub(super) const WORKER_HYDRATION_MAX_CHARS: usize = 4_000;
const WORKER_HYDRATION_GOAL_MAX_CHARS: usize = 200;
const WORKER_HYDRATION_DIFF_STAT_MAX_CHARS: usize = 320;
const WORKER_HYDRATION_OBSERVATIONS_MAX_CHARS: usize = 1_100;
const WORKER_HYDRATION_OBSERVATION_ITEM_CHARS: usize = 180;
const WORKER_HYDRATION_MESSAGES_MAX_CHARS: usize = 1_100;
const WORKER_HYDRATION_MESSAGE_ITEM_CHARS: usize = 320;
const CAPSULE_RECALL_HINT: &str =
    "（水印前的完整对话、公告板与验证原文可通过 context_search / context_read 无损回查。）\n";

fn truncate_hydration_body(body: &str, max_chars: usize) -> Cow<'_, str> {
    let trimmed = body.trim();
    match trimmed.char_indices().nth(max_chars) {
        Some((idx, _)) => Cow::Owned(format!("{}...", trimmed[..idx].trim_end())),
        None => Cow::Borrowed(trimmed),
    }
}

pub(super) fn truncate_exact_chars(text: &str, max_chars: usize) -> String {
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

fn single_line_hydration_text(raw: &str, max_chars: usize) -> String {
    let compact = raw
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_exact_chars(&compact, max_chars)
}

fn render_worker_hydration_header(
    from_pc: &str,
    goal: &str,
    base: &str,
    candidate: Option<&str>,
) -> String {
    let from_pc_display = truncate_exact_chars(from_pc.trim(), 80);
    let goal_display = single_line_hydration_text(goal, WORKER_HYDRATION_GOAL_MAX_CHARS);
    let base_display = truncate_exact_chars(base.trim(), 64);
    let mut header = format!(
        "\n\n[跨机接力上下文（迁入自节点 `{from_pc_display}`，本机开启全新 CLI 会话）]\n会话目标：{goal_display}\n基线提交：{base_display}\n"
    );
    if let Some(cand) = candidate {
        let cand_display = truncate_exact_chars(cand.trim(), 64);
        header.push_str(&format!("当前候选提交：{cand_display}\n"));
    }
    header
}

fn format_bounded_diff_stat(raw_stat: &str, max_chars: usize) -> String {
    const HEADING: &str = "候选改动统计：\n";
    let heading_chars = HEADING.chars().count();
    let trimmed = raw_stat.trim();
    if trimmed.is_empty() || max_chars <= heading_chars + 1 {
        return String::new();
    }
    let body_budget = max_chars - heading_chars - 1;
    if trimmed.chars().count() <= body_budget {
        return format!("{HEADING}{trimmed}\n");
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let body = if lines.len() >= 2 {
        let summary = lines[lines.len() - 1];
        let summary_chars = summary.chars().count();
        // Reserve "...\n" (4 chars) plus the trailing diff summary line.
        let tail_reserved = 4 + summary_chars;
        if tail_reserved < body_budget {
            let head_budget = body_budget - tail_reserved;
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
                format!("{head}...\n{summary}")
            } else {
                truncate_exact_chars(trimmed, body_budget)
            }
        } else {
            truncate_exact_chars(trimmed, body_budget)
        }
    } else {
        truncate_exact_chars(trimmed, body_budget)
    };
    let out = format!("{HEADING}{body}\n");
    debug_assert!(out.chars().count() <= max_chars);
    out
}

fn capsule_constraint_keys(capsule: &repo::capsule::SessionCapsule) -> HashSet<String> {
    capsule
        .constraints
        .iter()
        .chain(&capsule.decisions)
        .chain(&capsule.pitfalls)
        .chain(&capsule.verified_facts)
        .chain(&capsule.acceptance_criteria)
        .map(|raw| {
            raw.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

fn format_worker_observations(
    observations: &mut [repo::capsule::SessionObservation],
    capsule_keys: &HashSet<String>,
    max_chars: usize,
) -> String {
    const HEADING: &str = "胶囊后活跃观察：\n";
    let heading_chars = HEADING.chars().count();
    if observations.is_empty() || max_chars <= heading_chars + 1 {
        return String::new();
    }
    observations.sort_by(|a, b| {
        repo::capsule::observation_retention_rank(a)
            .cmp(&repo::capsule::observation_retention_rank(b))
            .then_with(|| b.id.cmp(&a.id))
    });
    let body_budget = max_chars - heading_chars;
    let mut out = String::from(HEADING);
    let mut used = 0usize;
    let mut count = 0usize;
    let mut omitted = 0usize;
    let mut seen = capsule_keys.clone();
    for obs in observations.iter() {
        let normalized = obs
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if normalized.is_empty() || !seen.insert(normalized.to_lowercase()) {
            continue;
        }
        if count >= MAX_HYDRATION_OBSERVATIONS {
            omitted += 1;
            continue;
        }
        let prefix = format!("- [{}] ", obs.kind.as_str());
        let prefix_chars = prefix.chars().count();
        let remaining = body_budget.saturating_sub(used);
        if remaining <= prefix_chars + 1 {
            omitted += 1;
            continue;
        }
        let item_cap = if repo::capsule::is_protected_observation(obs) {
            repo::capsule::MAX_OBSERVATION_CHARS
        } else {
            WORKER_HYDRATION_OBSERVATION_ITEM_CHARS
        };
        let full_text = single_line_hydration_text(&obs.content, item_cap);
        if full_text.is_empty() {
            continue;
        }
        let allowed_text_chars = remaining - prefix_chars - 1;
        let text = if full_text.chars().count() <= allowed_text_chars {
            full_text
        } else if count == 0 || allowed_text_chars >= 40 {
            truncate_exact_chars(&full_text, allowed_text_chars)
        } else {
            omitted += 1;
            continue;
        };
        let line = format!("{prefix}{text}\n");
        let cost = line.chars().count();
        if used + cost > body_budget {
            omitted += 1;
            continue;
        }
        out.push_str(&line);
        used += cost;
        count += 1;
    }
    if count == 0 {
        return String::new();
    }
    if omitted > 0 {
        let note = format!("（另有 {omitted} 条活跃观察因预算省略）\n");
        if used + note.chars().count() <= body_budget {
            out.push_str(&note);
        }
    }
    debug_assert!(out.chars().count() <= max_chars);
    out
}

fn format_worker_message_entry(m: &Value, max_chars: usize) -> Option<String> {
    let role = m["role"].as_str().unwrap_or("user");
    let content = m["content"].as_str().unwrap_or("").trim();
    let summary = m["discussion"]["summary"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if content.is_empty() && summary.is_none() {
        return None;
    }
    let mut entry = String::new();
    if !content.is_empty() {
        let prefix = format!("- [{role}]: ");
        let prefix_chars = prefix.chars().count();
        if max_chars <= prefix_chars + 1 {
            return None;
        }
        let summary_reserve = if summary.is_some() {
            (max_chars / 3).min(120)
        } else {
            0
        };
        let content_budget = (max_chars - prefix_chars - 1).saturating_sub(summary_reserve);
        let bounded = truncate_exact_chars(content, content_budget.max(1));
        entry.push_str(&prefix);
        entry.push_str(&bounded);
        entry.push('\n');
    }
    if let Some(summary) = summary {
        let used = entry.chars().count();
        let prefix = "  已达成共识摘要：";
        let prefix_chars = prefix.chars().count();
        let remaining = max_chars.saturating_sub(used);
        if remaining > prefix_chars + 1 {
            let bounded = truncate_exact_chars(summary, remaining - prefix_chars - 1);
            entry.push_str(prefix);
            entry.push_str(&bounded);
            entry.push('\n');
        }
    }
    if entry.is_empty() || entry.chars().count() > max_chars {
        return None;
    }
    Some(entry)
}

fn format_worker_messages(messages: &[Value], max_chars: usize, heading: &str) -> String {
    let heading_chars = heading.chars().count();
    if messages.is_empty() || max_chars <= heading_chars + 1 {
        return String::new();
    }
    let body_budget = max_chars - heading_chars;
    let non_empty_count = messages
        .iter()
        .filter(|m| {
            !m["content"].as_str().unwrap_or("").trim().is_empty()
                || m["discussion"]["summary"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
        })
        .count();
    let per_item_cap = if non_empty_count <= 1 {
        body_budget
    } else {
        WORKER_HYDRATION_MESSAGE_ITEM_CHARS
    };
    let mut kept_rev = Vec::new();
    let mut used = 0usize;
    for m in messages.iter().rev() {
        let remaining = body_budget.saturating_sub(used);
        if remaining == 0 {
            break;
        }
        let item_budget = remaining.min(per_item_cap);
        if !kept_rev.is_empty() && item_budget < 48 {
            break;
        }
        if let Some(entry) = format_worker_message_entry(m, item_budget) {
            let cost = entry.chars().count();
            if used + cost <= body_budget {
                used += cost;
                kept_rev.push(entry);
            } else {
                break;
            }
        }
    }
    if kept_rev.is_empty() {
        return String::new();
    }
    kept_rev.reverse();
    let mut out = String::from(heading);
    for entry in kept_rev {
        out.push_str(&entry);
    }
    debug_assert!(out.chars().count() <= max_chars);
    out
}

fn format_bounded_list_section(heading: &str, items: &[String], max_chars: usize) -> String {
    let heading_chars = heading.chars().count();
    if items.is_empty() || max_chars <= heading_chars + 1 {
        return String::new();
    }
    let body_budget = max_chars - heading_chars;
    let mut out = String::from(heading);
    let mut used = 0usize;
    let mut count = 0usize;
    for item in items {
        let remaining = body_budget.saturating_sub(used);
        if remaining <= 2 {
            break;
        }
        let line_text = item.trim_end_matches('\n');
        let line_chars = line_text.chars().count();
        let line = if line_chars + 1 <= remaining {
            format!("{line_text}\n")
        } else if count == 0 || remaining >= 48 {
            format!("{}\n", truncate_exact_chars(line_text, remaining - 1))
        } else {
            break;
        };
        let cost = line.chars().count();
        if used + cost > body_budget {
            break;
        }
        out.push_str(&line);
        used += cost;
        count += 1;
    }
    if count == 0 {
        return String::new();
    }
    debug_assert!(out.chars().count() <= max_chars);
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "worker capsule hydration combines session header metadata, diff stat, compact capsule, active observations, and post-watermark messages under one shared budget"
)]
fn render_worker_capsule_hydration(
    from_pc: &str,
    goal: &str,
    base: &str,
    candidate: Option<&str>,
    diff_stat: Option<&str>,
    capsule: &repo::capsule::SessionCapsule,
    active_observations: &mut [repo::capsule::SessionObservation],
    messages: &[Value],
) -> String {
    let header = render_worker_hydration_header(from_pc, goal, base, candidate);
    let rendered_capsule = repo::capsule::format_capsule_for_prompt(
        capsule,
        repo::capsule::CapsuleBudgetMode::Compact,
    );
    let fixed_chars = header.chars().count()
        + rendered_capsule.chars().count()
        + 1
        + CAPSULE_RECALL_HINT.chars().count();
    let mut remaining = WORKER_HYDRATION_MAX_CHARS.saturating_sub(fixed_chars);

    let diff_section = match diff_stat {
        Some(stat) => {
            let budget = WORKER_HYDRATION_DIFF_STAT_MAX_CHARS.min(remaining);
            format_bounded_diff_stat(stat, budget)
        }
        None => String::new(),
    };
    remaining = remaining.saturating_sub(diff_section.chars().count());

    let capsule_keys = capsule_constraint_keys(capsule);
    let msg_preview = format_worker_messages(
        messages,
        remaining.min(WORKER_HYDRATION_MESSAGES_MAX_CHARS),
        "胶囊后新增对话：\n",
    );
    let msg_preview_chars = msg_preview.chars().count();
    let has_obs = active_observations
        .iter()
        .any(|obs| !obs.content.trim().is_empty());
    let has_protected_obs = active_observations.iter().any(|obs| {
        repo::capsule::is_protected_observation(obs) && {
            let norm = obs
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            !norm.is_empty() && !capsule_keys.contains(&norm)
        }
    });

    let obs_budget = if has_protected_obs {
        remaining.min(WORKER_HYDRATION_OBSERVATIONS_MAX_CHARS)
    } else if has_obs && msg_preview_chars > 0 {
        let msg_reserve =
            msg_preview_chars.min((remaining * 2 / 5).min(WORKER_HYDRATION_MESSAGES_MAX_CHARS));
        remaining
            .saturating_sub(msg_reserve)
            .min(WORKER_HYDRATION_OBSERVATIONS_MAX_CHARS)
    } else if has_obs {
        remaining.min(WORKER_HYDRATION_OBSERVATIONS_MAX_CHARS)
    } else {
        0
    };
    let obs_section = format_worker_observations(active_observations, &capsule_keys, obs_budget);
    remaining = remaining.saturating_sub(obs_section.chars().count());

    let msg_budget = remaining.min(WORKER_HYDRATION_MESSAGES_MAX_CHARS);
    let msg_section = if msg_preview_chars <= msg_budget {
        msg_preview
    } else {
        format_worker_messages(messages, msg_budget, "胶囊后新增对话：\n")
    };

    let mut out = String::with_capacity(
        header.len()
            + diff_section.len()
            + rendered_capsule.len()
            + 1
            + obs_section.len()
            + msg_section.len()
            + CAPSULE_RECALL_HINT.len(),
    );
    out.push_str(&header);
    out.push_str(&diff_section);
    out.push_str(&rendered_capsule);
    out.push('\n');
    out.push_str(&obs_section);
    out.push_str(&msg_section);
    out.push_str(CAPSULE_RECALL_HINT);
    debug_assert!(out.chars().count() <= WORKER_HYDRATION_MAX_CHARS);
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "bounded legacy worker hydration mirrors the no-capsule section inputs while strictly enforcing HANDOFF_MAX_CHARS"
)]
fn render_worker_legacy_hydration(
    from_pc: &str,
    goal: &str,
    base: &str,
    candidate: Option<&str>,
    diff_stat: Option<&str>,
    task_summaries: &[Value],
    active_contracts: &[repo::board::BoardPost],
    active_handoffs: &[repo::board::BoardPost],
    messages: &[Value],
) -> String {
    let header = render_worker_hydration_header(from_pc, goal, base, candidate);
    let mut remaining = WORKER_HYDRATION_MAX_CHARS.saturating_sub(header.chars().count());

    let diff_section = match diff_stat {
        Some(stat) => {
            let budget = WORKER_HYDRATION_DIFF_STAT_MAX_CHARS.min(remaining);
            format_bounded_diff_stat(stat, budget)
        }
        None => String::new(),
    };
    remaining = remaining.saturating_sub(diff_section.chars().count());

    let msg_preview = format_worker_messages(messages, remaining, "迁移前关键对话摘要：\n");
    let msg_reserve = msg_preview.chars().count().min((remaining / 4).min(600));
    let mut non_msg_budget = remaining.saturating_sub(msg_reserve);

    let contract_items: Vec<String> = active_contracts
        .iter()
        .map(|post| {
            let body = truncate_hydration_body(&post.body, 360);
            format!("- [#{} {}]: {body}", post.id, post.author_key)
        })
        .collect();
    let contracts_section =
        format_bounded_list_section("活跃公告板契约：\n", &contract_items, non_msg_budget.min(1_100));
    non_msg_budget = non_msg_budget.saturating_sub(contracts_section.chars().count());

    let handoff_items: Vec<String> = active_handoffs
        .iter()
        .map(|post| {
            let body = truncate_hydration_body(&post.body, 320);
            format!("- [#{} {}]: {body}", post.id, post.author_key)
        })
        .collect();
    let handoffs_section =
        format_bounded_list_section("活跃公告板交接帖：\n", &handoff_items, non_msg_budget.min(900));
    non_msg_budget = non_msg_budget.saturating_sub(handoffs_section.chars().count());

    let task_items: Vec<String> = task_summaries
        .iter()
        .map(|t| {
            let key = t["plan_key"].as_str().unwrap_or("");
            let state = t["state"].as_str().unwrap_or("");
            let summary = single_line_hydration_text(t["summary"].as_str().unwrap_or("无摘要"), 180);
            format!("- `{key}` ({state}): {summary}")
        })
        .collect();
    let tasks_section =
        format_bounded_list_section("既有子任务进展：\n", &task_items, non_msg_budget.min(600));

    let used_non_msg = contracts_section.chars().count()
        + handoffs_section.chars().count()
        + tasks_section.chars().count();
    let msg_budget = remaining.saturating_sub(used_non_msg);
    let msg_section = if msg_preview.chars().count() <= msg_budget {
        msg_preview
    } else {
        format_worker_messages(messages, msg_budget, "迁移前关键对话摘要：\n")
    };

    let mut out = String::with_capacity(
        header.len()
            + diff_section.len()
            + tasks_section.len()
            + contracts_section.len()
            + handoffs_section.len()
            + msg_section.len(),
    );
    out.push_str(&header);
    out.push_str(&diff_section);
    out.push_str(&tasks_section);
    out.push_str(&contracts_section);
    out.push_str(&handoffs_section);
    out.push_str(&msg_section);
    debug_assert!(out.chars().count() <= WORKER_HYDRATION_MAX_CHARS);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HydrationMessages {
    Include,
    Omit,
}

/// Builds structured prior conversation and candidate context for fresh local CLI worker turns after cross-PC handoff.
pub(crate) fn hydration_prompt_section(st: &State, s: &str, root: &str) -> Result<String> {
    build_hydration_prompt_section(st, s, root, HydrationMessages::Include)
}

/// Builds cross-PC handoff context for coordinator turns without duplicating prior conversation messages.
pub(crate) fn coordinator_hydration_prompt_section(
    st: &State,
    s: &str,
    root: &str,
) -> Result<String> {
    build_hydration_prompt_section(st, s, root, HydrationMessages::Omit)
}

struct HydrationContext {
    from_pc: String,
    goal: String,
    base: String,
    candidate: Option<String>,
    session_capsule: Option<repo::capsule::SessionCapsuleRecord>,
    active_observations: Vec<repo::capsule::SessionObservation>,
    messages: Vec<Value>,
    task_summaries: Vec<Value>,
    active_contracts: Vec<repo::board::BoardPost>,
    active_handoffs: Vec<repo::board::BoardPost>,
}

fn build_hydration_prompt_section(
    st: &State,
    s: &str,
    root: &str,
    include_messages: HydrationMessages,
) -> Result<String> {
    let loaded = st.read(|db| {
        let row: Option<(Option<String>, String, String, Option<String>)> = db
            .query_row(
                "SELECT handoff_from_pc,goal,base,candidate FROM sessions WHERE id=?",
                [s],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((from_pc, goal, base, candidate)) = row else {
            return Ok(None);
        };
        let from_pc = from_pc.as_deref().map(str::trim).unwrap_or("").to_owned();
        if from_pc.is_empty() {
            return Ok(None);
        }
        let candidate = candidate.filter(|c| !c.is_empty());
        let session_capsule = repo::capsule::load_capsule(db, s)?;

        if let Some(capsule_rec) = session_capsule {
            let wm = capsule_rec.watermarks;
            let msgs = if include_messages == HydrationMessages::Include {
                rows(
                    db,
                    "SELECT role,substr(content,1,1200) AS content,discussion AS 'discussion:json'
                     FROM (SELECT * FROM messages WHERE requirement=?1 AND target_task_id IS NULL AND id > ?2 ORDER BY id DESC LIMIT 10)
                     ORDER BY id",
                    params![s, wm.message_id],
                )?
            } else {
                Vec::new()
            };
            let active_board_post_ids: HashSet<i64> = db
                .prepare_cached(
                    "SELECT p.id FROM board_posts p
                     WHERE p.requirement = ?1
                       AND NOT EXISTS(
                           SELECT 1 FROM board_posts newer
                           WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
                       )
                       AND (
                           p.author_task_id IS NULL
                           OR EXISTS(
                               SELECT 1 FROM tasks t
                               WHERE t.id = p.author_task_id
                                 AND t.requirement = p.requirement
                                 AND t.enabled = 1
                           )
                       )",
                )?
                .query_map([s], |r| r.get(0))?
                .collect::<rusqlite::Result<HashSet<i64>>>()?;
            let active_observations = repo::capsule::load_active_observations(db, s)?
                .into_iter()
                .filter(|obs| {
                    if obs.source_type == repo::capsule::ObservationSourceType::BoardPost
                        && let Some(pid) = parse_board_post_ref_id(obs.source_ref.as_deref())
                    {
                        return active_board_post_ids.contains(&pid);
                    }
                    true
                })
                .collect();
            let active_contracts = if include_messages == HydrationMessages::Omit {
                repo::board::active_contracts(db, s)?
                    .into_iter()
                    .filter(|post| post.id > wm.post_id)
                    .collect()
            } else {
                Vec::new()
            };
            let active_handoffs = if include_messages == HydrationMessages::Omit {
                repo::board::read_posts(
                    db,
                    s,
                    &repo::board::BoardReadQuery {
                        after_id: Some(wm.post_id),
                        kinds: vec![repo::board::BoardPostKind::Handoff],
                        include_superseded: false,
                        limit: Some(repo::board::MAX_READ_LIMIT),
                        ..Default::default()
                    },
                )?
                .posts
                .into_iter()
                .filter(|post| active_board_post_ids.contains(&post.id))
                .collect()
            } else {
                Vec::new()
            };
            return Ok(Some(HydrationContext {
                from_pc,
                goal,
                base,
                candidate,
                session_capsule: Some(capsule_rec),
                active_observations,
                messages: msgs,
                task_summaries: Vec::new(),
                active_contracts,
                active_handoffs,
            }));
        }

        let msgs = if include_messages == HydrationMessages::Include {
            rows(
                db,
                "SELECT role,substr(content,1,1200) AS content,discussion AS 'discussion:json'
                 FROM (SELECT * FROM messages WHERE requirement=? AND target_task_id IS NULL ORDER BY id DESC LIMIT 10)
                 ORDER BY id",
                [s],
            )?
        } else {
            Vec::new()
        };
        let summaries = rows(
            db,
            "SELECT t.id,t.plan_key,t.state,t.artifact,
                    (SELECT json_extract(e.event,'$.text') FROM timeline e
                     WHERE e.requirement=t.requirement AND e.task=t.id AND json_extract(e.event,'$.kind')='summary'
                     ORDER BY e.id DESC LIMIT 1) AS summary
             FROM tasks t WHERE t.requirement=? AND t.enabled=1 ORDER BY t.ordinal,t.rowid",
            [s],
        )?;
        let enabled_task_ids: HashSet<&str> = summaries
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        let active_contracts = repo::board::active_contracts(db, s)?;
        let active_handoffs: Vec<repo::board::BoardPost> = repo::board::read_posts(
            db,
            s,
            &repo::board::BoardReadQuery {
                kinds: vec![repo::board::BoardPostKind::Handoff],
                include_superseded: false,
                limit: Some(repo::board::MAX_READ_LIMIT),
                ..Default::default()
            },
        )?
        .posts
        .into_iter()
        .filter(|post| {
            post.author_task_id
                .as_deref()
                .is_none_or(|tid| enabled_task_ids.contains(tid))
        })
        .collect();
        Ok(Some(HydrationContext {
            from_pc,
            goal,
            base,
            candidate,
            session_capsule: None,
            active_observations: Vec::new(),
            messages: msgs,
            task_summaries: summaries,
            active_contracts,
            active_handoffs,
        }))
    })?;

    let Some(HydrationContext {
        from_pc,
        goal,
        base,
        candidate,
        session_capsule,
        mut active_observations,
        messages,
        task_summaries,
        active_contracts,
        active_handoffs,
    }) = loaded
    else {
        return Ok(String::new());
    };

    let diff_stat = candidate.as_deref().and_then(|cand| {
        let repo_path = Path::new(root);
        if repo_has_commit(repo_path, &base)
            && repo_has_commit(repo_path, cand)
            && let Ok(stat) = git(repo_path, &["diff", "--stat", &base, cand, "--"])
        {
            let trimmed = stat.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        None
    });

    if let Some(capsule_rec) = session_capsule {
        if include_messages == HydrationMessages::Include {
            return Ok(render_worker_capsule_hydration(
                &from_pc,
                &goal,
                &base,
                candidate.as_deref(),
                diff_stat.as_deref(),
                &capsule_rec.capsule,
                &mut active_observations,
                &messages,
            ));
        }

        let mut out = format!(
            "\n\n[跨机接力上下文（迁入自节点 `{from_pc}`，本机开启全新 CLI 会话）]\n会话目标：{goal}\n基线提交：{base}\n"
        );
        if let Some(ref cand) = candidate {
            out.push_str(&format!("当前候选提交：{cand}\n"));
            if let Some(ref stat) = diff_stat {
                out.push_str("候选改动统计：\n");
                out.push_str(stat);
                out.push('\n');
            }
        }

        let rendered_capsule = repo::capsule::format_capsule_for_prompt(
            &capsule_rec.capsule,
            repo::capsule::CapsuleBudgetMode::Normal,
        );
        out.push_str(&rendered_capsule);
        out.push('\n');

        let mut covered_post_ids = HashSet::new();
        if !active_observations.is_empty() {
            let mut seen_obs = capsule_constraint_keys(&capsule_rec.capsule);
            active_observations.sort_by(|a, b| {
                repo::capsule::observation_retention_rank(a)
                    .cmp(&repo::capsule::observation_retention_rank(b))
                    .then_with(|| b.id.cmp(&a.id))
            });
            let mut lines = Vec::new();
            let mut total_chars = 0usize;
            let mut omitted_obs = 0usize;
            for obs in &active_observations {
                let norm = obs
                    .content
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if norm.is_empty() {
                    continue;
                }
                if !seen_obs.insert(norm.to_lowercase()) {
                    if obs.source_type == repo::capsule::ObservationSourceType::BoardPost
                        && let Some(pid) = parse_board_post_ref_id(obs.source_ref.as_deref())
                    {
                        covered_post_ids.insert(pid);
                    }
                    continue;
                }
                if lines.len() >= MAX_HYDRATION_OBSERVATIONS {
                    omitted_obs += 1;
                    continue;
                }
                let item_cap = if repo::capsule::is_protected_observation(obs) {
                    repo::capsule::MAX_OBSERVATION_CHARS
                } else {
                    MAX_HYDRATION_OBSERVATION_ITEM_CHARS
                };
                let text = single_line_hydration_text(&obs.content, item_cap);
                if text.is_empty() {
                    continue;
                }
                let line = format!("- [{}] {text}\n", obs.kind.as_str());
                let cost = line.chars().count();
                if !lines.is_empty() && total_chars + cost > MAX_HYDRATION_OBSERVATIONS_TOTAL_CHARS
                {
                    omitted_obs += 1;
                    continue;
                }
                total_chars += cost;
                lines.push(line);
                if obs.source_type == repo::capsule::ObservationSourceType::BoardPost
                    && let Some(pid) = parse_board_post_ref_id(obs.source_ref.as_deref())
                {
                    covered_post_ids.insert(pid);
                }
            }
            if !lines.is_empty() {
                out.push_str("胶囊后活跃观察：\n");
                for line in lines {
                    out.push_str(&line);
                }
                if omitted_obs > 0 {
                    out.push_str(&format!("（另有 {omitted_obs} 条活跃观察因预算省略）\n"));
                }
            }
        }

        let tail_contracts: Vec<&repo::board::BoardPost> = active_contracts
            .iter()
            .filter(|post| !covered_post_ids.contains(&post.id))
            .collect();
        if !tail_contracts.is_empty() {
            out.push_str("胶囊后新增公告板契约：\n");
            for post in tail_contracts {
                let body = truncate_hydration_body(&post.body, MAX_HYDRATION_POST_CHARS);
                out.push_str(&format!("- [#{} {}]: {body}\n", post.id, post.author_key));
            }
        }
        let tail_handoffs: Vec<&repo::board::BoardPost> = active_handoffs
            .iter()
            .filter(|post| !covered_post_ids.contains(&post.id))
            .collect();
        if !tail_handoffs.is_empty() {
            out.push_str("胶囊后新增公告板交接帖：\n");
            for post in tail_handoffs {
                let body = truncate_hydration_body(&post.body, MAX_HYDRATION_POST_CHARS);
                out.push_str(&format!("- [#{} {}]: {body}\n", post.id, post.author_key));
            }
        }
        out.push_str(CAPSULE_RECALL_HINT);
        return Ok(out);
    }

    let mut out = format!(
        "\n\n[跨机接力上下文（迁入自节点 `{from_pc}`，本机开启全新 CLI 会话）]\n会话目标：{goal}\n基线提交：{base}\n"
    );
    if let Some(ref cand) = candidate {
        out.push_str(&format!("当前候选提交：{cand}\n"));
        if let Some(ref stat) = diff_stat {
            out.push_str("候选改动统计：\n");
            out.push_str(stat);
            out.push('\n');
        }
    }

    if !task_summaries.is_empty() {
        out.push_str("既有子任务进展：\n");
        for t in &task_summaries {
            let key = t["plan_key"].as_str().unwrap_or("");
            let state = t["state"].as_str().unwrap_or("");
            let summary = t["summary"].as_str().unwrap_or("无摘要");
            out.push_str(&format!("- `{key}` ({state}): {summary}\n"));
        }
    }
    if !active_contracts.is_empty() {
        out.push_str("活跃公告板契约：\n");
        for post in &active_contracts {
            let body = truncate_hydration_body(&post.body, MAX_HYDRATION_POST_CHARS);
            out.push_str(&format!("- [#{} {}]: {body}\n", post.id, post.author_key));
        }
    }
    if !active_handoffs.is_empty() {
        out.push_str("活跃公告板交接帖：\n");
        for post in &active_handoffs {
            let body = truncate_hydration_body(&post.body, MAX_HYDRATION_POST_CHARS);
            out.push_str(&format!("- [#{} {}]: {body}\n", post.id, post.author_key));
        }
    }
    if !messages.is_empty() {
        out.push_str("迁移前关键对话摘要：\n");
        for m in &messages {
            let role = m["role"].as_str().unwrap_or("user");
            let content = m["content"].as_str().unwrap_or("").trim();
            if !content.is_empty() {
                out.push_str(&format!("- [{role}]: {content}\n"));
            }
            if let Some(summary) = m["discussion"]["summary"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                out.push_str(&format!("  已达成共识摘要：{summary}\n"));
            }
        }
    }
    if include_messages == HydrationMessages::Include && out.chars().count() > WORKER_HYDRATION_MAX_CHARS {
        return Ok(render_worker_legacy_hydration(
            &from_pc,
            &goal,
            &base,
            candidate.as_deref(),
            diff_stat.as_deref(),
            &task_summaries,
            &active_contracts,
            &active_handoffs,
            &messages,
        ));
    }
    Ok(out)
}
