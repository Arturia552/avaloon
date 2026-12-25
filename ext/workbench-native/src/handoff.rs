use crate::{
    project::{self, git},
    repo,
    state::{State, field, id, now, rows},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::future::BoxFuture;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_HYDRATION_POST_CHARS: usize = 2_000;
const MAX_HYDRATION_OBSERVATIONS: usize = 16;
const MAX_HYDRATION_OBSERVATION_ITEM_CHARS: usize = 240;
const MAX_HYDRATION_OBSERVATIONS_TOTAL_CHARS: usize = 2_000;

/// Matches `prompts::HANDOFF_MAX_CHARS` so worker hydration never triggers mid-capsule truncation.
const WORKER_HYDRATION_MAX_CHARS: usize = 4_000;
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

fn truncate_exact_chars(text: &str, max_chars: usize) -> String {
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

fn format_worker_observations(
    observations: &mut [repo::capsule::SessionObservation],
    max_chars: usize,
) -> String {
    const HEADING: &str = "胶囊后活跃观察：\n";
    let heading_chars = HEADING.chars().count();
    if observations.is_empty() || max_chars <= heading_chars + 1 {
        return String::new();
    }
    observations.sort_by(|a, b| {
        a.priority
            .rank()
            .cmp(&b.priority.rank())
            .then_with(|| b.id.cmp(&a.id))
    });
    let body_budget = max_chars - heading_chars;
    let mut out = String::from(HEADING);
    let mut used = 0usize;
    let mut count = 0usize;
    for obs in observations.iter().take(MAX_HYDRATION_OBSERVATIONS) {
        let prefix = format!("- [{}] ", obs.kind.as_str());
        let prefix_chars = prefix.chars().count();
        let remaining = body_budget.saturating_sub(used);
        if remaining <= prefix_chars + 1 {
            break;
        }
        let full_text =
            single_line_hydration_text(&obs.content, WORKER_HYDRATION_OBSERVATION_ITEM_CHARS);
        if full_text.is_empty() {
            continue;
        }
        let allowed_text_chars = remaining - prefix_chars - 1;
        let text = if full_text.chars().count() <= allowed_text_chars {
            full_text
        } else if count == 0 || allowed_text_chars >= 40 {
            truncate_exact_chars(&full_text, allowed_text_chars)
        } else {
            break;
        };
        let line = format!("{prefix}{text}\n");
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

    let msg_preview = format_worker_messages(
        messages,
        remaining.min(WORKER_HYDRATION_MESSAGES_MAX_CHARS),
        "胶囊后新增对话：\n",
    );
    let msg_preview_chars = msg_preview.chars().count();
    let has_obs = active_observations
        .iter()
        .any(|obs| !obs.content.trim().is_empty());

    let obs_budget = if has_obs && msg_preview_chars > 0 {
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
    let obs_section = format_worker_observations(active_observations, obs_budget);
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

fn remap_watermark(old_watermark: i64, id_map: &HashMap<i64, i64>) -> i64 {
    if old_watermark <= 0 {
        return 0;
    }
    if let Some(&exact) = id_map.get(&old_watermark) {
        return exact;
    }
    id_map
        .iter()
        .filter(|&(&old_id, _)| old_id <= old_watermark)
        .max_by_key(|&(&old_id, _)| old_id)
        .map_or(0, |(_, &new_id)| new_id)
}

fn parse_prefixed_id<'a>(raw: &'a str, prefixes: &[&'a str]) -> Option<(&'a str, i64, &'a str)> {
    for &prefix in prefixes {
        if let Some(rest) = raw.strip_prefix(prefix) {
            let digits_end = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits_end == 0 {
                continue;
            }
            let suffix = &rest[digits_end..];
            if !suffix.is_empty() && !suffix.starts_with([':', '/', '#']) {
                continue;
            }
            if let Ok(parsed) = rest[..digits_end].parse::<i64>() {
                return Some((prefix, parsed, suffix));
            }
        }
    }
    None
}

fn parse_board_post_ref_id(raw: Option<&str>) -> Option<i64> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((_, post_id, _)) = parse_prefixed_id(
        trimmed,
        &["post:", "board_post:", "board:", "post#", "board#"],
    ) {
        return Some(post_id);
    }
    trimmed.parse::<i64>().ok()
}

fn remap_observation_source_ref(
    source_type: repo::capsule::ObservationSourceType,
    raw: Option<&str>,
    message_ids: &HashMap<i64, i64>,
    board_post_ids: &HashMap<i64, i64>,
    timeline_ids: &HashMap<i64, i64>,
) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((prefix, old_id, suffix)) = parse_prefixed_id(
        trimmed,
        &["post:", "board_post:", "board:", "post#", "board#"],
    ) {
        return board_post_ids
            .get(&old_id)
            .map(|new_id| format!("{prefix}{new_id}{suffix}"));
    }
    if let Some((prefix, old_id, suffix)) =
        parse_prefixed_id(trimmed, &["message:", "msg:", "message#", "msg#"])
    {
        return message_ids
            .get(&old_id)
            .map(|new_id| format!("{prefix}{new_id}{suffix}"));
    }
    if let Some((prefix, old_id, suffix)) =
        parse_prefixed_id(trimmed, &["timeline:", "tl:", "timeline#", "tl#"])
    {
        return timeline_ids
            .get(&old_id)
            .map(|new_id| format!("{prefix}{new_id}{suffix}"));
    }
    if let Ok(old_id) = trimmed.parse::<i64>() {
        return match source_type {
            repo::capsule::ObservationSourceType::BoardPost => {
                board_post_ids.get(&old_id).map(i64::to_string)
            }
            repo::capsule::ObservationSourceType::Message => {
                message_ids.get(&old_id).map(i64::to_string)
            }
            repo::capsule::ObservationSourceType::Verification => {
                timeline_ids.get(&old_id).map(i64::to_string)
            }
            repo::capsule::ObservationSourceType::Task
            | repo::capsule::ObservationSourceType::Capsule
            | repo::capsule::ObservationSourceType::Manual => Some(trimmed.to_owned()),
        };
    }
    Some(trimmed.to_owned())
}

fn remap_inline_refs(
    text: &str,
    message_ids: &HashMap<i64, i64>,
    board_post_ids: &HashMap<i64, i64>,
    timeline_ids: &HashMap<i64, i64>,
) -> String {
    if !text.contains('[')
        || (message_ids.is_empty() && board_post_ids.is_empty() && timeline_ids.is_empty())
    {
        return text.to_owned();
    }
    let tags: [(&str, &HashMap<i64, i64>); 3] = [
        ("[board#", board_post_ids),
        ("[msg#", message_ids),
        ("[tl#", timeline_ids),
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open_idx) = rest.find('[') {
        out.push_str(&rest[..open_idx]);
        let candidate = &rest[open_idx..];
        let mut matched = false;
        for (tag, id_map) in tags {
            if let Some(after_tag) = candidate.strip_prefix(tag) {
                let digits_len = after_tag.bytes().take_while(u8::is_ascii_digit).count();
                if digits_len > 0 {
                    let after_digits = &after_tag[digits_len..];
                    if (after_digits.is_empty() || after_digits.starts_with([' ', ']']))
                        && let Ok(old_id) = after_tag[..digits_len].parse::<i64>()
                        && let Some(&new_id) = id_map.get(&old_id)
                    {
                        out.push_str(tag);
                        out.push_str(&new_id.to_string());
                        rest = after_digits;
                        matched = true;
                        break;
                    }
                }
            }
        }
        if !matched {
            out.push('[');
            rest = &candidate[1..];
        }
    }
    out.push_str(rest);
    out
}

fn remap_capsule_inline_refs(
    capsule: &mut repo::capsule::SessionCapsule,
    message_ids: &HashMap<i64, i64>,
    board_post_ids: &HashMap<i64, i64>,
    timeline_ids: &HashMap<i64, i64>,
) {
    capsule.goal = remap_inline_refs(&capsule.goal, message_ids, board_post_ids, timeline_ids);
    for bucket in [
        &mut capsule.decisions,
        &mut capsule.constraints,
        &mut capsule.progress,
        &mut capsule.pitfalls,
        &mut capsule.open_items,
    ] {
        for item in bucket.iter_mut() {
            *item = remap_inline_refs(item, message_ids, board_post_ids, timeline_ids);
        }
    }
}

/// Decoupled transport interface for peer-to-peer JSON RPCs, binary transfers, and gateway queries.
pub trait PeerTransport: Send + Sync {
    /// Invokes a JSON RPC on a paired remote PC (`peer_id`).
    ///
    /// # Errors
    /// Returns an error if the peer is unreachable, unauthorized, or the remote handler fails.
    fn peer_rpc(&self, st: &State, peer_id: &str, route: &str, body: Value) -> Result<Value>;

    /// Awaits a peer RPC. Synchronous test transports can use the default implementation.
    fn peer_rpc_async<'a>(
        &'a self,
        st: &'a State,
        peer_id: &'a str,
        route: &'a str,
        body: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move { self.peer_rpc(st, peer_id, route, body) })
    }

    /// Sends raw binary bytes alongside JSON metadata to a paired remote PC (`peer_id`).
    ///
    /// # Errors
    /// Returns an error if the upload fails or is rejected by the target peer.
    fn peer_upload(
        &self,
        st: &State,
        peer_id: &str,
        route: &str,
        mut meta: Value,
        bytes: Vec<u8>,
    ) -> Result<Value> {
        if let Some(obj) = meta.as_object_mut() {
            obj.insert("binaryBase64".into(), json!(STANDARD.encode(&bytes)));
        }
        self.peer_rpc(st, peer_id, route, meta)
    }

    fn peer_upload_async<'a>(
        &'a self,
        st: &'a State,
        peer_id: &'a str,
        route: &'a str,
        meta: Value,
        bytes: Vec<u8>,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move { self.peer_upload(st, peer_id, route, meta, bytes) })
    }

    /// Dispatches a local gateway or peer-pool control route (`/remote/*` or `/peers/*`).
    ///
    /// # Errors
    /// Returns an error if the gateway is unavailable or rejects the request.
    fn gateway_route(&self, st: &State, route: &str, body: Value) -> Result<Value> {
        default_gateway_route(self, st, route, body)
    }

    fn gateway_route_async<'a>(
        &'a self,
        st: &'a State,
        route: &'a str,
        body: Value,
    ) -> BoxFuture<'a, Result<Value>> {
        Box::pin(async move { self.gateway_route(st, route, body) })
    }

    /// Lists currently online paired owner PCs for cross-PC handoff and overview queries.
    fn online_owner_peers(&self, _st: &State) -> Vec<Value> {
        Vec::new()
    }
}

pub(crate) fn default_gateway_route<T: PeerTransport + ?Sized>(
    transport: &T,
    st: &State,
    route: &str,
    body: Value,
) -> Result<Value> {
    match route {
        r if r.starts_with("/remote/") => crate::gateway::request_route(r, body),
        "/peers/rpc" => {
            let peer_id = field(&body, "peerId")?;
            let inner_route = field(&body, "route")?;
            let inner_body = body.get("body").cloned().unwrap_or_else(|| json!({}));
            transport.peer_rpc(st, peer_id, inner_route, inner_body)
        }
        "/peers/list" | "/peers/overview" => {
            let online = transport.online_owner_peers(st);
            let peers = st.read_snapshot(|db| {
                rows(
                    db,
                    "SELECT pc_id AS pcId,name,host_public_key AS hostPublicKey,relay_url AS relayUrl,
                            direct_endpoints AS 'directEndpoints:json',role,
                            created_at AS createdAt,last_seen_at AS lastSeenAt
                     FROM remote_peers ORDER BY created_at,pc_id",
                    [],
                )
            })?;
            let enriched: Vec<Value> = peers
                .into_iter()
                .map(|mut p| {
                    let pid = p["pcId"].as_str().unwrap_or("").to_owned();
                    let live = online.iter().find(|o| o["pcId"].as_str() == Some(&pid));
                    p["online"] = json!(live.is_some());
                    p["linkMode"] = live
                        .and_then(|o| o.get("linkMode").cloned())
                        .unwrap_or_else(|| json!("offline"));
                    p
                })
                .collect();
            Ok(json!({ "peers": enriched }))
        }
        _ => bail!("远端节点连接池未就绪: {route}"),
    }
}

/// Default transport active until wired to `gateway::PeerPool` or a test transport.
#[derive(Debug, Default, Clone, Copy)]
pub struct OfflinePeerTransport;

impl PeerTransport for OfflinePeerTransport {
    fn peer_rpc(&self, _st: &State, peer_id: &str, route: &str, _body: Value) -> Result<Value> {
        bail!("远端电脑 {peer_id} 当前离线，无法调用 {route}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RepoIdentity {
    pub root: String,
    pub fingerprint: String,
    pub origin_url: String,
    pub root_commit: String,
}

/// Normalizes git HTTPS/SSH remote URLs so equivalent origins produce identical fingerprints.
pub(crate) fn normalize_git_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean_repo_path = |p: &str| -> String {
        let mut s = p.trim().trim_matches('/').replace('\\', "/");
        if let Some(stripped) = s.strip_suffix(".git") {
            s = stripped.trim_end_matches('/').to_owned();
        } else if let Some(stripped) = s.strip_suffix(".GIT") {
            s = stripped.trim_end_matches('/').to_owned();
        }
        s.to_ascii_lowercase()
    };

    if trimmed.contains("://") {
        let parsed = url::Url::parse(trimmed).ok()?;
        if !matches!(parsed.scheme(), "http" | "https" | "ssh" | "git") {
            return None;
        }
        let host = parsed.host_str()?.to_ascii_lowercase();
        let port = parsed
            .port()
            .filter(|&p| !matches!(p, 22 | 80 | 443))
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        let path = clean_repo_path(parsed.path());
        if path.is_empty() {
            return None;
        }
        return Some(format!("{host}{port}/{path}"));
    }

    // SCP-like SSH remote: [user@]host:org/repo(.git). Exclude Windows drive paths like C:\foo.
    if let Some((left, right)) = trimmed.split_once(':') {
        let host_part = left.rsplit_once('@').map_or(left, |(_, h)| h).trim();
        let looks_like_drive =
            host_part.len() == 1 && host_part.as_bytes()[0].is_ascii_alphabetic();
        if !looks_like_drive
            && !host_part.is_empty()
            && !host_part.contains(['/', '\\'])
            && !right.starts_with(['/', '\\'])
        {
            let path = clean_repo_path(right);
            if !path.is_empty() {
                return Some(format!("{}/{path}", host_part.to_ascii_lowercase()));
            }
        }
    }
    None
}

fn short_sha256(domain: &str, value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\n");
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..16])
}

pub(crate) fn compute_repo_identity(root: &Path) -> Result<RepoIdentity> {
    let top = git(root, &["rev-parse", "--show-toplevel"])
        .with_context(|| format!("无法识别 Git 仓库 {}", root.display()))?;
    let repo_path = Path::new(&top);
    let raw_origin = git(
        repo_path,
        &[
            "config",
            "--local",
            "--default",
            "",
            "--get",
            "remote.origin.url",
        ],
    )
    .unwrap_or_default();
    let root_commit = git(repo_path, &["rev-list", "--max-parents=0", "HEAD"])
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    let norm_origin = normalize_git_origin(&raw_origin).unwrap_or_default();
    let fingerprint = if !norm_origin.is_empty() {
        short_sha256("avalonz-repo-origin", &norm_origin)
    } else if !root_commit.is_empty() {
        short_sha256("avalonz-repo-root", &root_commit)
    } else {
        short_sha256("avalonz-repo-local", &top.replace('\\', "/"))
    };
    Ok(RepoIdentity {
        root: top,
        fingerprint,
        origin_url: norm_origin,
        root_commit,
    })
}

pub(crate) fn ensure_repo_identity(st: &State, root: &Path) -> Result<RepoIdentity> {
    if let Some(root_str) = root.to_str()
        && let Ok(Some((fingerprint, origin_url, root_commit))) = st.read_snapshot(|db| {
            Ok(db
                .query_row(
                    "SELECT fingerprint, origin_url, root_commit FROM repo_identities WHERE root=?",
                    [root_str],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?)
        })
    {
        return Ok(RepoIdentity {
            root: root_str.to_owned(),
            fingerprint,
            origin_url,
            root_commit,
        });
    }
    refresh_repo_identity(st, root)
}

pub(crate) fn refresh_repo_identity(st: &State, root: &Path) -> Result<RepoIdentity> {
    let ident = compute_repo_identity(root)?;
    st.read(|db| {
        let tx = db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO projects(root) VALUES(?)",
            [&ident.root],
        )?;
        tx.execute(
            "INSERT INTO repo_identities(root,fingerprint,origin_url,root_commit) VALUES(?,?,?,?)
             ON CONFLICT(root) DO UPDATE SET
               fingerprint=excluded.fingerprint,
               origin_url=excluded.origin_url,
               root_commit=excluded.root_commit",
            params![
                ident.root,
                ident.fingerprint,
                ident.origin_url,
                ident.root_commit
            ],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    Ok(ident)
}

pub(crate) fn repo_has_commit(root: &Path, sha: &str) -> bool {
    !sha.trim().is_empty() && git(root, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok()
}

pub(crate) fn list_local_tips(root: &Path) -> Vec<String> {
    let raw = git(
        root,
        &[
            "for-each-ref",
            "--format=%(objectname)",
            "refs/heads",
            "refs/tags",
        ],
    )
    .unwrap_or_default();
    let mut seen = BTreeSet::new();
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        seen.insert(line.to_owned());
    }
    seen.into_iter().collect()
}

struct TempRefsGuard<'a> {
    root: &'a Path,
    refs: Vec<String>,
}

impl Drop for TempRefsGuard<'_> {
    fn drop(&mut self) {
        for r in &self.refs {
            let _ = git(self.root, &["update-ref", "-d", r]);
        }
    }
}

/// Builds a minimal incremental `git bundle` covering `wants` while excluding commits reachable from `peer_haves`.
pub(crate) fn create_incremental_bundle(
    root: &Path,
    wants: &[String],
    peer_haves: &[String],
) -> Result<Vec<u8>> {
    let mut unique_wants = Vec::new();
    let mut seen_wants = HashSet::new();
    for sha in wants.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if repo_has_commit(root, sha) && seen_wants.insert(sha.to_owned()) {
            unique_wants.push(sha.to_owned());
        }
    }
    if unique_wants.is_empty() {
        return Ok(Vec::new());
    }

    let mut common_haves = Vec::new();
    let mut seen_haves = HashSet::new();
    for sha in peer_haves
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if repo_has_commit(root, sha) && seen_haves.insert(sha.to_owned()) {
            common_haves.push(sha.to_owned());
        }
    }

    let missing_wants: Vec<String> = if common_haves.is_empty() {
        unique_wants
    } else {
        let mut all_args = Vec::with_capacity(unique_wants.len() + common_haves.len() + 4);
        all_args.extend(["rev-list", "-n", "1"]);
        all_args.extend(unique_wants.iter().map(String::as_str));
        all_args.push("--not");
        all_args.extend(common_haves.iter().map(String::as_str));
        if git(root, &all_args)?.trim().is_empty() {
            return Ok(Vec::new());
        }
        if unique_wants.len() == 1 {
            unique_wants
        } else {
            unique_wants
                .into_iter()
                .filter(|want| {
                    if common_haves.iter().any(|h| h == want) {
                        return false;
                    }
                    let mut check_args = Vec::with_capacity(common_haves.len() + 5);
                    check_args.extend(["rev-list", "-n", "1", want.as_str(), "--not"]);
                    check_args.extend(common_haves.iter().map(String::as_str));
                    git(root, &check_args)
                        .map(|out| !out.trim().is_empty())
                        .unwrap_or(true)
                })
                .collect()
        }
    };
    if missing_wants.is_empty() {
        return Ok(Vec::new());
    }

    let token = id();
    let mut guard = TempRefsGuard {
        root,
        refs: Vec::with_capacity(missing_wants.len()),
    };
    for (idx, sha) in missing_wants.iter().enumerate() {
        let ref_name = format!("refs/workbench-bundle/{token}/w{idx}");
        git(root, &["update-ref", &ref_name, sha])?;
        guard.refs.push(ref_name);
    }

    let temp = tempfile::tempdir()?;
    let bundle_path = temp.path().join("delta.bundle");
    let bundle_str = bundle_path.to_str().context("临时 bundle 路径无效")?;
    let mut args: Vec<String> = vec!["bundle".into(), "create".into(), bundle_str.into()];
    args.extend(guard.refs.iter().cloned());
    for have in &common_haves {
        args.push(format!("^{have}"));
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    git(root, &arg_refs)?;
    drop(guard);
    Ok(fs::read(&bundle_path)?)
}

/// Imports a `git bundle` into `root`, initializing `branch` at `base` when `root` has no commits yet.
pub(crate) fn unbundle_into_repo(
    root: &Path,
    bundle_bytes: &[u8],
    branch: Option<&str>,
    base: Option<&str>,
) -> Result<()> {
    if !bundle_bytes.is_empty() {
        let temp = tempfile::tempdir()?;
        let bundle_path = temp.path().join("incoming.bundle");
        fs::write(&bundle_path, bundle_bytes)?;
        let bundle_str = bundle_path.to_str().context("临时 bundle 路径无效")?;
        git(root, &["bundle", "unbundle", bundle_str])?;
    }
    let has_head = git(root, &["rev-parse", "--verify", "HEAD"]).is_ok();
    if !has_head
        && let Some(base_sha) = base.map(str::trim).filter(|s| !s.is_empty())
        && repo_has_commit(root, base_sha)
    {
        let target_branch = branch
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or("main");
        git(root, &["checkout", "-f", "-B", target_branch, base_sha])?;
    }
    Ok(())
}

pub(crate) fn find_target_repo(
    st: &State,
    fingerprint: &str,
    root_commit: &str,
    preferred_root: Option<&str>,
) -> Result<PathBuf> {
    if let Some(pref) = preferred_root.map(str::trim).filter(|p| !p.is_empty()) {
        let path = Path::new(pref);
        if path.is_dir()
            && let Ok(ident) = refresh_repo_identity(st, path)
        {
            st.read(|db| {
                db.execute(
                    "INSERT OR IGNORE INTO listed_projects(root) VALUES(?)",
                    [&ident.root],
                )?;
                Ok(())
            })?;
            st.auth_cache.invalidate_listed_projects();
            return Ok(PathBuf::from(ident.root));
        }
    }

    let known_roots: Vec<(String, Option<String>, Option<String>)> =
        st.read_snapshot(|db| {
            let mut stmt = db.prepare_cached(
                "SELECT r.root, ri.fingerprint, ri.root_commit
                 FROM (SELECT root FROM listed_projects UNION SELECT root FROM projects) r
                 LEFT JOIN repo_identities ri ON ri.root = r.root
                 ORDER BY r.root",
            )?;
            let list = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(list)
        })?;

    for (candidate_root, stored_fp, stored_rc) in known_roots {
        let path = Path::new(&candidate_root);
        if !path.is_dir() {
            continue;
        }
        let cached_match = (!fingerprint.is_empty() && stored_fp.as_deref() == Some(fingerprint))
            || (!root_commit.is_empty()
                && stored_rc
                    .as_deref()
                    .is_some_and(|rc| !rc.is_empty() && rc == root_commit));
        if cached_match {
            return Ok(path.to_path_buf());
        }
        let Ok(ident) = refresh_repo_identity(st, path) else {
            continue;
        };
        if (!fingerprint.is_empty() && ident.fingerprint == fingerprint)
            || (!root_commit.is_empty()
                && !ident.root_commit.is_empty()
                && ident.root_commit == root_commit)
        {
            return Ok(PathBuf::from(ident.root));
        }
    }

    bail!("目标电脑尚未添加匹配的本地 Git 仓库")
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
            active_observations.sort_by(|a, b| {
                a.priority
                    .rank()
                    .cmp(&b.priority.rank())
                    .then_with(|| b.id.cmp(&a.id))
            });
            let mut lines = Vec::new();
            let mut total_chars = 0usize;
            for obs in active_observations.iter().take(MAX_HYDRATION_OBSERVATIONS) {
                let text =
                    single_line_hydration_text(&obs.content, MAX_HYDRATION_OBSERVATION_ITEM_CHARS);
                if text.is_empty() {
                    continue;
                }
                let line = format!("- [{}] {text}\n", obs.kind.as_str());
                let cost = line.chars().count();
                if !lines.is_empty() && total_chars + cost > MAX_HYDRATION_OBSERVATIONS_TOTAL_CHARS
                {
                    break;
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

fn target_peer_id(b: &Value) -> Result<&str> {
    b.get("targetPcId")
        .and_then(Value::as_str)
        .or_else(|| b.get("peerPcId").and_then(Value::as_str))
        .or_else(|| b.get("peerId").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("缺少目标电脑标识 targetPcId")
}

pub(crate) fn decode_payload_bytes(
    meta: &Value,
    raw_binary: Option<Vec<u8>>,
    alt_key: &str,
) -> Result<Vec<u8>> {
    if let Some(bytes) = raw_binary {
        return Ok(bytes);
    }
    if let Some(b64) = meta
        .get(alt_key)
        .and_then(Value::as_str)
        .or_else(|| meta.get("binaryBase64").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
    {
        return Ok(STANDARD.decode(b64)?);
    }
    Ok(Vec::new())
}

pub(crate) fn negotiate_repo(
    st: &State,
    fingerprint: &str,
    root_commit: &str,
    preferred_root: Option<&str>,
    wants_val: &Value,
    refresh_meta: bool,
) -> Result<Value> {
    let target_dir = find_target_repo(st, fingerprint, root_commit, preferred_root)?;
    let mut haves_set: BTreeSet<String> = list_local_tips(&target_dir).into_iter().collect();
    let mut missing = Vec::new();
    for want in wants_val
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if repo_has_commit(&target_dir, want) {
            haves_set.insert(want.to_owned());
        } else {
            missing.push(want.to_owned());
        }
    }
    let target_root = target_dir.to_string_lossy().into_owned();
    if refresh_meta {
        let _ = repo::refresh_meta(st, &target_root);
    }
    Ok(json!({
        "targetRoot": target_root,
        "haves": haves_set.into_iter().collect::<Vec<_>>(),
        "missing": missing,
    }))
}

fn negotiate(st: &State, b: &Value) -> Result<Value> {
    let fingerprint = b["fingerprint"].as_str().unwrap_or("").trim();
    let root_commit = b["rootCommit"].as_str().unwrap_or("").trim();
    let preferred_root = b.get("preferredRoot").and_then(Value::as_str);
    negotiate_repo(
        st,
        fingerprint,
        root_commit,
        preferred_root,
        &b["wants"],
        true,
    )
}

fn export_session_package(
    st: &State,
    root: &str,
    requirement: &str,
) -> Result<(Value, Vec<String>, String)> {
    st.read(|db| {
        let r = repo::session(db, requirement)?;
        ensure!(r["root"] == root, "会话不属于此仓库");
        let prev_state = field(&r, "state")?.to_owned();
        ensure!(
            !matches!(
                prev_state.as_str(),
                "deleting" | "delivering" | "handing_off" | "handed_off"
            ),
            "当前会话状态 ({prev_state}) 不可迁移"
        );
        let mut wants = Vec::new();
        if let Some(base) = r["base"].as_str().filter(|s| !s.is_empty()) {
            wants.push(base.to_owned());
        }
        if let Some(cand) = r["candidate"].as_str().filter(|s| !s.is_empty()) {
            wants.push(cand.to_owned());
        }
        let mut messages = rows(
            db,
            "SELECT id,role,content,attachments,discussion,author_device,author_name,target_task_id,delivery_status,task_instruction,created_at,analysis_duration_ms,
                    analysis_steps AS 'analysis_steps:json',delivery_attempt,correction AS 'correction:json',interrupted
             FROM messages WHERE requirement=? ORDER BY id ASC",
            [requirement],
        )?;
        let mut msg_id_to_idx: HashMap<i64, usize> = HashMap::with_capacity(messages.len());
        for (msg_idx, msg) in messages.iter().enumerate() {
            let msg_id = msg["id"].as_i64().context("缺少消息 ID")?;
            msg_id_to_idx.insert(msg_id, msg_idx);
        }
        let all_files = rows(
            db,
            "SELECT mf.id,mf.message,mf.name,mf.mime,mf.content
             FROM message_files mf JOIN messages m ON m.id=mf.message
             WHERE m.requirement=? ORDER BY m.id ASC, mf.rowid ASC",
            [requirement],
        )?;
        let mut message_files = Vec::with_capacity(all_files.len());
        for f in all_files {
            if let Some(mid) = f["message"].as_i64()
                && let Some(&msg_idx) = msg_id_to_idx.get(&mid)
            {
                message_files.push(json!({
                    "id": f["id"],
                    "messageIndex": msg_idx,
                    "name": f["name"],
                    "mime": f["mime"],
                    "content": f["content"],
                }));
            }
        }
        for (msg_idx, msg) in messages.iter_mut().enumerate() {
            // Convert any local-path attachments into portable message_files entries.
            if let Some(raw_att) = msg["attachments"].as_str()
                && let Ok(mut parsed) = serde_json::from_str::<Vec<Value>>(raw_att)
            {
                let mut rewritten = false;
                for item in &mut parsed {
                    let Some(p) = item["path"].as_str().map(str::to_owned) else {
                        continue;
                    };
                    if p.starts_with("repo-file:") {
                        continue;
                    }
                    let path_obj = Path::new(&p);
                    if path_obj.is_absolute()
                        && path_obj.is_file()
                        && let Ok((encoded, mime, _)) = crate::files::content(path_obj)
                    {
                        let fid = id();
                        let name = item["name"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| "attachment".into());
                        message_files.push(json!({
                            "id": fid,
                            "messageIndex": msg_idx,
                            "name": name,
                            "mime": mime,
                            "content": encoded,
                        }));
                        item["path"] = json!(format!("repo-file:{fid}"));
                        rewritten = true;
                    }
                }
                if rewritten {
                    msg["attachments"] = json!(serde_json::to_string(&parsed)?);
                }
            }
        }
        let mut native_queued_messages = rows(
            db,
            "SELECT id,content,attachments,author_device,author_name,created_at
             FROM native_queued_messages WHERE requirement=? ORDER BY id ASC",
            [requirement],
        )?;
        let mut queue_id_to_idx: HashMap<i64, usize> =
            HashMap::with_capacity(native_queued_messages.len());
        for (queue_idx, queued) in native_queued_messages.iter().enumerate() {
            let queue_id = queued["id"].as_i64().context("缺少排队消息 ID")?;
            queue_id_to_idx.insert(queue_id, queue_idx);
        }
        let all_queued_files = rows(
            db,
            "SELECT qf.id,qf.queue_id,qf.name,qf.mime,qf.content
             FROM native_queued_files qf JOIN native_queued_messages q ON q.id=qf.queue_id
             WHERE q.requirement=? ORDER BY q.id ASC, qf.rowid ASC",
            [requirement],
        )?;
        let mut native_queued_files = Vec::with_capacity(all_queued_files.len());
        for f in all_queued_files {
            if let Some(qid) = f["queue_id"].as_i64()
                && let Some(&queue_idx) = queue_id_to_idx.get(&qid)
            {
                native_queued_files.push(json!({
                    "id": f["id"],
                    "queueIndex": queue_idx,
                    "name": f["name"],
                    "mime": f["mime"],
                    "content": f["content"],
                }));
            }
        }
        for (queue_idx, queued) in native_queued_messages.iter_mut().enumerate() {
            // Convert any local-path attachments into portable native_queued_files entries.
            if let Some(raw_att) = queued["attachments"].as_str()
                && let Ok(mut parsed) = serde_json::from_str::<Vec<Value>>(raw_att)
            {
                let mut rewritten = false;
                for item in &mut parsed {
                    let Some(p) = item["path"].as_str().map(str::to_owned) else {
                        continue;
                    };
                    if p.starts_with("repo-file:") {
                        continue;
                    }
                    let path_obj = Path::new(&p);
                    if path_obj.is_absolute()
                        && path_obj.is_file()
                        && let Ok((encoded, mime, _)) = crate::files::content(path_obj)
                    {
                        let fid = id();
                        let name = item["name"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                            .or_else(|| {
                                path_obj
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .map(str::to_owned)
                            })
                            .unwrap_or_else(|| "attachment".into());
                        let stored_mime = if !mime.is_empty() {
                            mime
                        } else {
                            item["mime"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("text/plain")
                                .to_owned()
                        };
                        native_queued_files.push(json!({
                            "id": fid,
                            "queueIndex": queue_idx,
                            "name": name,
                            "mime": stored_mime,
                            "content": encoded,
                        }));
                        item["path"] = json!(format!("repo-file:{fid}"));
                        item["mime"] = json!(stored_mime);
                        if item.get("bytes").is_none_or(Value::is_null)
                            && let Ok(bytes) =
                                crate::uploads::message_file_bytes(&stored_mime, &encoded)
                        {
                            item["bytes"] = json!(bytes);
                        }
                        rewritten = true;
                    }
                }
                if rewritten {
                    queued["attachments"] = json!(serde_json::to_string(&parsed)?);
                }
            }
        }
        let tasks = rows(
            db,
            "SELECT id,source,plan_key,definition,ordinal,state,enabled,stage,artifact,error,created_at,fresh_session
             FROM tasks WHERE requirement=? ORDER BY rowid ASC",
            [requirement],
        )?;
        for t in &tasks {
            if t["enabled"] == 1
                && let Some(art) = t["artifact"].as_str().filter(|s| !s.is_empty())
            {
                wants.push(art.to_owned());
            }
        }
        let timeline = rows(
            db,
            "SELECT id,task,attempt,at,
                    CASE WHEN task IS NULL AND event->>'$.kind' IN ('coordinator_call','turn_status')
                         THEN json_remove(event,'$.thread','$.turnId')
                         ELSE event END AS event FROM timeline
             WHERE requirement=? AND coalesce(json_extract(event,'$.kind'),'') NOT IN ('acp','thread')
             ORDER BY id ASC",
            [requirement],
        )?;
        let candidate_reviews = rows(
            db,
            "SELECT version,rev,base,candidate,status,summary,findings,error,step,started_at,finished_at,submission
             FROM candidate_reviews WHERE requirement=?",
            [requirement],
        )?;
        let board_posts = repo::board::list_all_posts(db, requirement)?;
        let board_post_files = repo::board::attachments::load_session_files(db, requirement)?;
        let repo_memories = repo::memory::list(
            db,
            root,
            &repo::memory::RepoMemoryQuery {
                statuses: vec![repo::memory::RepoMemoryStatus::Active],
                limit: Some(repo::memory::MAX_LIST_LIMIT),
                ..Default::default()
            },
        )?;
        let session_capsule = repo::capsule::load_capsule(db, requirement)?;
        let session_observations = repo::capsule::load_active_observations(db, requirement)?;

        // Map task.source old message ID to messageIndex so foreign keys remap cleanly.
        let mapped_tasks: Vec<Value> = tasks
            .into_iter()
            .map(|mut t| {
                let source_idx = t["source"]
                    .as_i64()
                    .and_then(|sid| msg_id_to_idx.get(&sid).copied());
                t["sourceIndex"] = json!(source_idx);
                t
            })
            .collect();

        let normalized_state = match prev_state.as_str() {
            "running" | "building" | "handing_off" => {
                if r["candidate"].is_string() {
                    "artifact_ready"
                } else {
                    "stopped"
                }
            }
            other => other,
        };
        let mut exported_session = r.clone();
        exported_session["state"] = json!(normalized_state);

        let pkg = json!({
            "session": exported_session,
            "messages": messages,
            "messageFiles": message_files,
            "nativeQueuedMessages": native_queued_messages,
            "nativeQueuedFiles": native_queued_files,
            "tasks": mapped_tasks,
            "timeline": timeline,
            "candidateReviews": candidate_reviews,
            "boardPosts": board_posts,
            "boardPostFiles": board_post_files,
            "repoMemories": repo_memories,
            "sessionCapsule": session_capsule,
            "sessionObservations": session_observations,
        });
        Ok((pkg, wants, prev_state))
    })
}

struct TransferRequest {
    requirement: String,
    target_pc_id: String,
    run_verify: bool,
    explicit_target_root: Option<String>,
    explicit_root: Option<String>,
}

impl TransferRequest {
    fn parse(b: &Value) -> Result<Self> {
        Ok(Self {
            requirement: field(b, "requirement")?.to_owned(),
            target_pc_id: target_peer_id(b)?.to_owned(),
            run_verify: b.get("runVerify").and_then(Value::as_bool).unwrap_or(false),
            explicit_target_root: b
                .get("targetRoot")
                .or_else(|| b.get("remoteRoot"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
            explicit_root: b
                .get("root")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
        })
    }
}

struct PreparedTransfer {
    requirement: String,
    target_pc_id: String,
    run_verify: bool,
    root: String,
    local_pc_id: String,
    local_pc_name: String,
    package: Value,
    wants: Vec<String>,
    prev_state: String,
    repo_ident: RepoIdentity,
    preferred_root: Option<String>,
}

fn prepare_transfer_session(st: &Arc<State>, req: TransferRequest) -> Result<PreparedTransfer> {
    let root = match req.explicit_root {
        Some(r) => r,
        None => st.read(|db| {
            Ok(db.query_row(
                "SELECT root FROM sessions WHERE id=?",
                [&req.requirement],
                |row| row.get::<_, String>(0),
            )?)
        })?,
    };

    let (local_pc_id, local_pc_name, _) = st.ensure_local_identity()?;
    ensure!(req.target_pc_id != local_pc_id, "目标电脑不能是当前本机");

    // Stop any running local jobs for this session before freezing single-writer ownership.
    st.cancel(&req.requirement, None);
    st.drain(&req.requirement);

    let gate = st.gate("session", &req.requirement);
    let _guard = gate.lock().expect("session lock poisoned");

    let (package, wants, prev_state) = export_session_package(st, &root, &req.requirement)?;
    let repo_ident = refresh_repo_identity(st, Path::new(&root))?;
    let override_root: Option<String> = st.read(|db| {
        Ok(db
            .query_row(
                "SELECT remote_root FROM peer_repo_overrides WHERE peer_pc_id=? AND local_root=?",
                params![req.target_pc_id, root],
                |r| r.get(0),
            )
            .optional()?)
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='handing_off',analyzing=0,analysis=NULL,analysis_started_at=NULL WHERE id=?",
            [&req.requirement],
        )?;
        Ok(())
    })?;

    // Drop session gate immediately; DB state `handing_off` enforces single-writer exclusion across network I/O.
    Ok(PreparedTransfer {
        requirement: req.requirement,
        target_pc_id: req.target_pc_id,
        run_verify: req.run_verify,
        root,
        local_pc_id,
        local_pc_name,
        package,
        wants,
        prev_state,
        repo_ident,
        preferred_root: req.explicit_target_root.or(override_root),
    })
}

fn negotiate_body(prepared: &PreparedTransfer) -> Value {
    let branch = prepared.package["session"]["branch"]
        .as_str()
        .unwrap_or("main");
    json!({
        "fingerprint": prepared.repo_ident.fingerprint,
        "originUrl": prepared.repo_ident.origin_url,
        "rootCommit": prepared.repo_ident.root_commit,
        "preferredRoot": prepared.preferred_root,
        "branch": branch,
        "wants": prepared.wants,
    })
}

fn parse_negotiate_response(neg: &Value) -> Result<(String, Vec<String>)> {
    let target_root = field(neg, "targetRoot")?.to_owned();
    let peer_haves = neg["haves"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Ok((target_root, peer_haves))
}

fn receive_session_meta(prepared: &mut PreparedTransfer, target_root: &str) -> Value {
    let package = std::mem::take(&mut prepared.package);
    json!({
        "sourcePcId": prepared.local_pc_id,
        "sourcePcName": prepared.local_pc_name,
        "targetRoot": target_root,
        "runVerify": prepared.run_verify,
        "package": package,
    })
}

fn finalize_transfer_session(
    st: &Arc<State>,
    prepared: &PreparedTransfer,
    receipt: Value,
) -> Result<Value> {
    let gate = st.gate("session", &prepared.requirement);
    let _guard = gate.lock().expect("session lock poisoned");
    let current_state = st.read(|db| {
        Ok(db
            .query_row(
                "SELECT state FROM sessions WHERE id=?",
                [&prepared.requirement],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    })?;
    ensure!(
        current_state.as_deref() == Some("handing_off"),
        "会话迁移终态提交失败：当前状态已变为 {}",
        current_state.as_deref().unwrap_or("已删除")
    );
    let target_root = receipt["targetRoot"].as_str().unwrap_or("").to_owned();
    let removed = st.write(&prepared.root, |db| {
        let changed = db.execute(
            "UPDATE sessions SET state='handed_off',handoff_to_pc=?,analyzing=0,analysis=NULL,analysis_started_at=NULL,candidate_run=NULL,dir=NULL WHERE id=? AND state='handing_off'",
            params![prepared.target_pc_id, prepared.requirement],
        )?;
        ensure!(
            changed == 1,
            "会话迁移终态提交失败：会话状态不再为 handing_off"
        );
        repo::log(
            db,
            &prepared.requirement,
            None,
            None,
            &json!({
                "kind": "handoff",
                "direction": "outbound",
                "targetPcId": prepared.target_pc_id,
                "targetRoot": target_root,
            }),
        )?;
        db.execute(
            "DELETE FROM board_cursors WHERE requirement=?",
            [&prepared.requirement],
        )?;
        db.execute(
            "DELETE FROM native_queued_messages WHERE requirement=?",
            [&prepared.requirement],
        )?;
        repo::coordinator::storage::reset_for_handoff(db, &prepared.requirement)
    })?;
    let _ = repo::cleanup_delivery(st, &prepared.root, &prepared.requirement, None);
    drop(_guard);
    repo::coordinator::cleanup(st, removed);
    st.notify("attention");
    Ok(json!({
        "ok": true,
        "requirement": prepared.requirement,
        "targetPcId": prepared.target_pc_id,
        "targetRoot": target_root,
        "state": "handed_off",
        "receipt": receipt,
    }))
}

fn rollback_transfer_session(st: &State, prepared: &PreparedTransfer) {
    let gate = st.gate("session", &prepared.requirement);
    let _guard = gate.lock().expect("session lock poisoned");
    let _ = st.write(&prepared.root, |db| {
        db.execute(
            "UPDATE sessions SET state=? WHERE id=? AND state='handing_off'",
            params![prepared.prev_state, prepared.requirement],
        )?;
        Ok(())
    });
}

pub(crate) async fn transfer_session_async(st: &Arc<State>, b: &Value) -> Result<Value> {
    let req = TransferRequest::parse(b)?;
    let st_prepare = Arc::clone(st);
    let mut prepared =
        tokio::task::spawn_blocking(move || prepare_transfer_session(&st_prepare, req))
            .await
            .context("准备会话迁移线程异常退出")??;

    let transport = st.peer_transport();
    let result: Result<Value> = async {
        let neg = transport
            .peer_rpc_async(
                st,
                &prepared.target_pc_id,
                "/handoff/negotiate",
                negotiate_body(&prepared),
            )
            .await?;
        let (target_root, peer_haves) = parse_negotiate_response(&neg)?;

        let bundle_root = PathBuf::from(&prepared.root);
        let bundle_wants = prepared.wants.clone();
        let bundle_bytes = tokio::task::spawn_blocking(move || {
            create_incremental_bundle(&bundle_root, &bundle_wants, &peer_haves)
        })
        .await
        .context("生成会话迁移增量包线程异常退出")??;

        let meta = receive_session_meta(&mut prepared, &target_root);
        let receipt = transport
            .peer_upload_async(
                st,
                &prepared.target_pc_id,
                "/handoff/receive-session",
                meta,
                bundle_bytes,
            )
            .await?;
        ensure!(receipt["ok"] == true, "目标电脑未确认接收会话");
        Ok(receipt)
    }
    .await;

    match result {
        Ok(receipt) => {
            let st_done = Arc::clone(st);
            tokio::task::spawn_blocking(move || {
                finalize_transfer_session(&st_done, &prepared, receipt)
            })
            .await
            .context("提交会话迁移终态线程异常退出")?
        }
        Err(err) => {
            let st_rollback = Arc::clone(st);
            let _ = tokio::task::spawn_blocking(move || {
                rollback_transfer_session(&st_rollback, &prepared);
            })
            .await;
            Err(err)
        }
    }
}

fn transfer_session(st: &Arc<State>, b: &Value) -> Result<Value> {
    let req = TransferRequest::parse(b)?;
    let mut prepared = prepare_transfer_session(st, req)?;

    let transport = st.peer_transport();
    let result = (|| -> Result<Value> {
        let neg = transport.peer_rpc(
            st,
            &prepared.target_pc_id,
            "/handoff/negotiate",
            negotiate_body(&prepared),
        )?;
        let (target_root, peer_haves) = parse_negotiate_response(&neg)?;
        let bundle_bytes =
            create_incremental_bundle(Path::new(&prepared.root), &prepared.wants, &peer_haves)?;
        let meta = receive_session_meta(&mut prepared, &target_root);
        let receipt = transport.peer_upload(
            st,
            &prepared.target_pc_id,
            "/handoff/receive-session",
            meta,
            bundle_bytes,
        )?;
        ensure!(receipt["ok"] == true, "目标电脑未确认接收会话");
        Ok(receipt)
    })();

    match result {
        Ok(receipt) => finalize_transfer_session(st, &prepared, receipt),
        Err(err) => {
            rollback_transfer_session(st, &prepared);
            Err(err)
        }
    }
}

fn remap_sources(record: &mut Value, ids: &HashMap<i64, i64>) -> Result<()> {
    if let Some(sources) = record
        .get_mut("sourceMessages")
        .and_then(Value::as_array_mut)
    {
        for source in sources {
            *source = json!(
                source
                    .as_i64()
                    .and_then(|id| ids.get(&id))
                    .context("缺少澄清来源消息")?
            );
        }
    }
    Ok(())
}

pub(crate) fn receive_session(
    st: &Arc<State>,
    meta: &Value,
    raw_bundle: Option<Vec<u8>>,
) -> Result<Value> {
    let source_pc_id = field(meta, "sourcePcId")?;
    let target_root = field(meta, "targetRoot")?;
    let run_verify = meta
        .get("runVerify")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let pkg = meta.get("package").context("缺少迁移会话数据包")?;
    let sess = pkg.get("session").context("缺少迁移会话记录")?;
    let requirement = field(sess, "id")?;
    let branch = sess["branch"].as_str().unwrap_or("main");
    let base = sess["base"].as_str().unwrap_or("");
    let candidate = sess["candidate"].as_str().filter(|s| !s.is_empty());

    let bundle_bytes = decode_payload_bytes(meta, raw_bundle, "bundleBase64")?;
    let root_path = Path::new(target_root);
    ensure!(root_path.is_dir(), "目标仓库路径不存在: {target_root}");

    let gate = st.gate("session", requirement);
    let _guard = gate.lock().expect("session lock poisoned");

    unbundle_into_repo(root_path, &bundle_bytes, Some(branch), Some(base))?;
    if !base.is_empty() {
        ensure!(
            repo_has_commit(root_path, base),
            "导入增量 bundle 后仍缺少基线提交 {base}"
        );
    }
    let _ = repo::cleanup_delivery(st, target_root, requirement, None);

    let mut cand_worktree: Option<(String, PathBuf)> = None;
    if let Some(cand_sha) = candidate {
        ensure!(
            repo_has_commit(root_path, cand_sha),
            "导入增量 bundle 后仍缺少候选提交 {cand_sha}"
        );
        let wid = id();
        let dir = repo::worktree_dir(st, root_path, "handoff", "candidate", &wid);
        fs::create_dir_all(dir.parent().context("缺少工作区父目录")?)?;
        let dir_str = dir.to_str().context("候选工作区路径无效")?;
        git(
            root_path,
            &["worktree", "add", "--detach", dir_str, cand_sha],
        )?;
        cand_worktree = Some((wid, dir));
    }

    let rev = sess["rev"].as_i64().unwrap_or(0);
    let goal = sess["goal"].as_str().unwrap_or("新仓库会话");
    let state = sess["state"].as_str().unwrap_or("draft");
    let plan = sess.get("plan").and_then(Value::as_str);
    let question_str = match sess.get("question") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(serde_json::to_string(other)?),
    };
    let error = sess.get("error").and_then(Value::as_str);
    let read_flag = |key: &str| {
        sess.get(key).and_then(|v| {
            v.as_i64()
                .map(|n| i64::from(n != 0))
                .or_else(|| v.as_bool().map(i64::from))
        })
    };
    let legacy_skip = read_flag("skip_verification").unwrap_or(0);
    let skip_module_verification = read_flag("skip_module_verification").unwrap_or(legacy_skip);
    let skip_full_verification = read_flag("skip_full_verification").unwrap_or(legacy_skip);
    let reviewer_enabled = sess["reviewer_enabled"].as_i64().unwrap_or(0);
    let lead_config = sess["lead_config"]
        .as_str()
        .unwrap_or(r#"{"provider":"codex","model":null,"effort":null}"#);
    let worker_config = sess["worker_config"]
        .as_str()
        .unwrap_or(r#"{"provider":"codex","model":null,"effort":null}"#);
    let reviewer_config = match sess.get("reviewer_config") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => {
            let parsed: crate::AgentConfig =
                serde_json::from_str(s).context("迁移会话中的 reviewer_config 格式无效")?;
            Some(serde_json::to_string(&parsed)?)
        }
        Some(other) => {
            let parsed: crate::AgentConfig = serde_json::from_value(other.clone())
                .context("迁移会话中的 reviewer_config 格式无效")?;
            Some(serde_json::to_string(&parsed)?)
        }
    };
    let dir_str = cand_worktree
        .as_ref()
        .and_then(|(_, d)| d.to_str().map(str::to_owned));

    let _ = ensure_repo_identity(st, root_path);
    let removed = st.write(target_root, |db| {
        db.execute(
            "INSERT OR IGNORE INTO projects(root) VALUES(?)",
            [target_root],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO listed_projects(root) VALUES(?)",
            [target_root],
        )?;
        db.execute(
            "INSERT INTO sessions(
               id,root,goal,state,rev,analyzing,analysis,plan,question,error,branch,base,candidate,dir,
               skip_module_verification,skip_full_verification,reviewer_enabled,lead_config,worker_config,reviewer_config,
               handoff_to_pc,handoff_from_pc,read_only
             ) VALUES(?,?,?,?,?,0,NULL,?,?,?,?,?,?,?,?,?,?,?,?,?,NULL,?,?)
             ON CONFLICT(id) DO UPDATE SET
               root=excluded.root,
               goal=excluded.goal,
               state=excluded.state,
               rev=excluded.rev,
               analyzing=0,
               analysis=NULL,
               analysis_started_at=NULL,
               plan=excluded.plan,
               question=excluded.question,
               error=excluded.error,
               branch=excluded.branch,
               base=excluded.base,
               candidate=excluded.candidate,
               dir=excluded.dir,
               skip_module_verification=excluded.skip_module_verification,
               skip_full_verification=excluded.skip_full_verification,
               reviewer_enabled=excluded.reviewer_enabled,
               lead_config=excluded.lead_config,
               worker_config=excluded.worker_config,
               reviewer_config=excluded.reviewer_config,
               handoff_to_pc=NULL,
               handoff_from_pc=excluded.handoff_from_pc,
               read_only=excluded.read_only",
            params![
                requirement,
                target_root,
                goal,
                state,
                rev,
                plan,
                question_str,
                error,
                branch,
                base,
                candidate,
                dir_str,
                skip_module_verification,
                skip_full_verification,
                reviewer_enabled,
                lead_config,
                worker_config,
                reviewer_config,
                source_pc_id,
                repo::session_read_only(sess),
            ],
        )?;

        db.execute(
            "DELETE FROM session_capsules WHERE requirement=?",
            [requirement],
        )?;
        db.execute(
            "DELETE FROM session_observations WHERE requirement=?",
            [requirement],
        )?;
        db.execute("DELETE FROM board_cursors WHERE requirement=?", [requirement])?;
        db.execute("DELETE FROM board_posts WHERE requirement=?", [requirement])?;
        db.execute("DELETE FROM worktrees WHERE requirement=?", [requirement])?;
        db.execute("DELETE FROM tasks WHERE requirement=?", [requirement])?;
        db.execute(
            "DELETE FROM native_queued_messages WHERE requirement=?",
            [requirement],
        )?;
        db.execute("DELETE FROM messages WHERE requirement=?", [requirement])?;
        db.execute("DELETE FROM timeline WHERE requirement=?", [requirement])?;
        db.execute(
            "DELETE FROM candidate_reviews WHERE requirement=?",
            [requirement],
        )?;

        let mut inserted_msg_ids = Vec::new();
        let mut message_ids = HashMap::new();
        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO messages(requirement,role,content,attachments,discussion,author_device,author_name,target_task_id,delivery_status,task_instruction,created_at,analysis_duration_ms,analysis_steps,delivery_attempt,correction,interrupted)
                 VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?;
            for m in pkg["messages"].as_array().into_iter().flatten() {
                let disc_str = match m.get("discussion") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    Some(other) => Some(serde_json::to_string(other)?),
                };
                let mut correction = m.get("correction").filter(|c| c.is_object()).cloned();
                if let Some(record) = &mut correction {
                    remap_sources(record, &message_ids)?;
                }
                let status = match m["delivery_status"].as_str() {
                    Some("agentReceived") if correction.as_ref().is_some_and(|c| c["result"].is_null()) => {
                        Some("queuedForNextRun")
                    }
                    status => status,
                };
                let interrupted = m
                    .get("interrupted")
                    .and_then(|v| {
                        v.as_i64()
                            .map(|n| i64::from(n != 0))
                            .or_else(|| v.as_bool().map(i64::from))
                    })
                    .unwrap_or(0);
                stmt.execute(params![
                    requirement,
                    m["role"].as_str().unwrap_or("user"),
                    m["content"].as_str().unwrap_or(""),
                    m["attachments"].as_str().unwrap_or("[]"),
                    disc_str,
                    m.get("author_device").and_then(Value::as_str),
                    m.get("author_name").and_then(Value::as_str),
                    m["target_task_id"].as_str(),
                    status,
                    m["task_instruction"].as_str(),
                    m.get("created_at").and_then(Value::as_i64),
                    m.get("analysis_duration_ms").and_then(Value::as_i64),
                    m.get("analysis_steps").filter(|steps| steps.is_array()),
                    m["delivery_attempt"].as_str(),
                    correction,
                    interrupted,
                ])?;
                let new_id = db.last_insert_rowid();
                inserted_msg_ids.push(new_id);
                if let Some(old) = m["id"].as_i64() {
                    message_ids.insert(old, new_id);
                }
            }
        }
        if let Some(raw) = question_str.as_deref()
            && let Ok(mut question) = serde_json::from_str::<Value>(raw)
            && question["sourceMessages"].is_array()
        {
            remap_sources(&mut question, &message_ids)?;
            db.execute("UPDATE sessions SET question=? WHERE id=?", params![question, requirement])?;
        }

        {
            let mut stmt = db.prepare_cached(
                "INSERT OR REPLACE INTO message_files(id,message,name,mime,content) VALUES(?,?,?,?,?)",
            )?;
            for mf in pkg["messageFiles"].as_array().into_iter().flatten() {
                if let Some(idx) = mf["messageIndex"].as_u64().map(|n| n as usize)
                    && let Some(&new_mid) = inserted_msg_ids.get(idx)
                {
                    stmt.execute(params![
                        field(mf, "id")?,
                        new_mid,
                        mf["name"].as_str().unwrap_or("file"),
                        mf["mime"].as_str().unwrap_or(""),
                        mf["content"].as_str().unwrap_or(""),
                    ])?;
                }
            }
        }

        let mut inserted_queue_ids = Vec::new();
        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO native_queued_messages(requirement,content,attachments,author_device,author_name,created_at)
                 VALUES(?,?,?,?,?,?)",
            )?;
            for q in pkg
                .get("nativeQueuedMessages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                stmt.execute(params![
                    requirement,
                    q["content"].as_str().unwrap_or(""),
                    q["attachments"].as_str().unwrap_or("[]"),
                    q.get("author_device")
                        .or_else(|| q.get("authorDevice"))
                        .and_then(Value::as_str),
                    q.get("author_name")
                        .or_else(|| q.get("authorName"))
                        .and_then(Value::as_str),
                    q.get("created_at")
                        .or_else(|| q.get("createdAt"))
                        .and_then(Value::as_i64)
                        .unwrap_or_else(now),
                ])?;
                inserted_queue_ids.push(db.last_insert_rowid());
            }
        }
        {
            let mut stmt = db.prepare_cached(
                "INSERT OR REPLACE INTO native_queued_files(id,queue_id,requirement,name,mime,content)
                 VALUES(?,?,?,?,?,?)",
            )?;
            for qf in pkg
                .get("nativeQueuedFiles")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(idx) = qf["queueIndex"].as_u64().map(|n| n as usize)
                    && let Some(&new_qid) = inserted_queue_ids.get(idx)
                {
                    stmt.execute(params![
                        field(qf, "id")?,
                        new_qid,
                        requirement,
                        qf["name"].as_str().unwrap_or("file"),
                        qf["mime"].as_str().unwrap_or(""),
                        qf["content"].as_str().unwrap_or(""),
                    ])?;
                }
            }
        }

        let mut imported_task_ids = HashSet::new();
        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO tasks(
                   id,requirement,source,plan_key,definition,ordinal,state,enabled,stage,
                   current_attempt,artifact,dir,error,created_at,fresh_session
                 ) VALUES(?,?,?,?,?,?,?,?,?,NULL,?,NULL,?,?,1)",
            )?;
            for t in pkg["tasks"].as_array().into_iter().flatten() {
                let task_id = field(t, "id")?;
                let mapped_source = t["sourceIndex"]
                    .as_u64()
                    .and_then(|idx| inserted_msg_ids.get(idx as usize).copied());
                let task_state = match t["state"].as_str().unwrap_or("stopped") {
                    "running" | "waiting" | "sleeping" => "stopped",
                    other => other,
                };
                stmt.execute(params![
                    task_id,
                    requirement,
                    mapped_source,
                    field(t, "plan_key")?,
                    field(t, "definition")?,
                    t["ordinal"].as_i64().unwrap_or(0),
                    task_state,
                    t["enabled"].as_i64().unwrap_or(1),
                    t["stage"].as_str().unwrap_or("已迁入"),
                    t.get("artifact").and_then(Value::as_str),
                    t.get("error").and_then(Value::as_str),
                    t["created_at"].as_i64().unwrap_or_else(now),
                ])?;
                imported_task_ids.insert(task_id.to_owned());
            }
        }

        let mut board_post_ids: HashMap<i64, i64> = HashMap::new();
        if let Some(raw_posts) = pkg.get("boardPosts").filter(|v| !v.is_null()) {
            let mut posts: Vec<repo::board::BoardPost> =
                serde_json::from_value(raw_posts.clone())
                    .context("迁移会话中的 boardPosts 格式无效")?;
            posts.sort_by_key(|post| post.id);
            board_post_ids.reserve(posts.len());
            let mut pending_links: Vec<(i64, Option<i64>, Option<i64>)> = Vec::new();
            {
                let mut stmt = db.prepare_cached(
                    "INSERT INTO board_posts(
                        requirement, rev, author_kind, author_task_id, author_key, author_attempt,
                        kind, body, mentions, reply_to, supersedes, pinned, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                     RETURNING id",
                )?;
                for post in posts {
                    let author_key = post.author_key.trim();
                    ensure!(!author_key.is_empty(), "迁移公告板帖子缺少 authorKey");
                    let body = post.body.trim();
                    ensure!(!body.is_empty(), "迁移公告板帖子内容不能为空");
                    let author_task_id = post
                        .author_task_id
                        .as_deref()
                        .filter(|tid| imported_task_ids.contains(*tid));
                    let mapped_reply = post
                        .reply_to
                        .and_then(|old| board_post_ids.get(&old).copied());
                    let mapped_supersedes = post
                        .supersedes
                        .and_then(|old| board_post_ids.get(&old).copied());
                    let mentions_json = serde_json::to_string(&post.mentions)?;
                    let new_id: i64 = stmt.query_row(
                        params![
                            requirement,
                            post.rev.max(0),
                            post.author_kind.as_str(),
                            author_task_id,
                            author_key,
                            post.author_attempt.as_deref(),
                            post.kind.as_str(),
                            body,
                            mentions_json,
                            mapped_reply,
                            mapped_supersedes,
                            i64::from(post.pinned),
                            post.created_at,
                        ],
                        |r| r.get(0),
                    )?;
                    board_post_ids.insert(post.id, new_id);
                    let needs_reply_fixup = post.reply_to.is_some() && mapped_reply.is_none();
                    let needs_sup_fixup =
                        post.supersedes.is_some() && mapped_supersedes.is_none();
                    if needs_reply_fixup || needs_sup_fixup {
                        pending_links.push((new_id, post.reply_to, post.supersedes));
                    }
                }
            }
            if !pending_links.is_empty() {
                let mut update_stmt = db.prepare_cached(
                    "UPDATE board_posts SET reply_to = ?1, supersedes = ?2 WHERE id = ?3",
                )?;
                for (new_id, old_reply, old_sup) in pending_links {
                    let mapped_reply = old_reply
                        .and_then(|old| board_post_ids.get(&old).copied())
                        .filter(|&mapped| mapped != new_id);
                    let mapped_sup = old_sup
                        .and_then(|old| board_post_ids.get(&old).copied())
                        .filter(|&mapped| mapped != new_id);
                    update_stmt.execute(params![mapped_reply, mapped_sup, new_id])?;
                }
            }
        }

        if let Some(raw_files) = pkg.get("boardPostFiles").filter(|v| !v.is_null()) {
            let files: Vec<repo::board::BoardPostFile> =
                serde_json::from_value(raw_files.clone())
                    .context("迁移会话中的 boardPostFiles 格式无效")?;
            let mut files_by_post: HashMap<i64, Vec<repo::board::BoardPostFile>> = HashMap::new();
            for file in files {
                if let Some(&new_post_id) = board_post_ids.get(&file.post_id) {
                    files_by_post.entry(new_post_id).or_default().push(file);
                }
            }
            let mut post_ids: Vec<i64> = files_by_post.keys().copied().collect();
            post_ids.sort_unstable();
            for new_post_id in post_ids {
                if let Some(post_files) = files_by_post.remove(&new_post_id) {
                    repo::board::attachments::import_post_files(db, new_post_id, &post_files)?;
                }
            }
        }

        if let Some(raw_memories) = pkg.get("repoMemories").filter(|v| !v.is_null()) {
            let mut memories: Vec<repo::memory::RepoMemory> =
                serde_json::from_value(raw_memories.clone())
                    .context("迁移会话中的 repoMemories 格式无效")?;
            memories.retain(|mem| mem.status == repo::memory::RepoMemoryStatus::Active);
            for mem in &mut memories {
                if mem.source_session_id.as_deref() == Some(requirement) {
                    mem.source_post_id = mem
                        .source_post_id
                        .and_then(|old_pid| board_post_ids.get(&old_pid).copied());
                } else {
                    mem.source_post_id = None;
                }
            }
            let _ = repo::memory::merge_handoff_memories(db, target_root, &memories)?;
        }

        if let Some((ref wid, ref dir)) = cand_worktree {
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES(?,?,?,?,?)",
                params![wid, requirement, dir.to_str(), base, candidate],
            )?;
        }

        let mut timeline_ids: HashMap<i64, i64> = HashMap::new();
        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO timeline(requirement,task,attempt,at,event) VALUES(?,?,?,?,?)",
            )?;
            for ev in pkg["timeline"].as_array().into_iter().flatten() {
                let event_raw = match ev.get("event") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => serde_json::to_string(other)?,
                    None => continue,
                };
                stmt.execute(params![
                    requirement,
                    ev.get("task").and_then(Value::as_str),
                    ev.get("attempt").and_then(Value::as_str),
                    ev["at"].as_i64().unwrap_or_else(now),
                    event_raw,
                ])?;
                let new_id = db.last_insert_rowid();
                if let Some(old_id) = ev.get("id").and_then(Value::as_i64) {
                    timeline_ids.insert(old_id, new_id);
                }
            }
        }

        if let Some(raw_capsule) = pkg.get("sessionCapsule").filter(|v| !v.is_null()) {
            let mut record: repo::capsule::SessionCapsuleRecord =
                serde_json::from_value(raw_capsule.clone())
                    .context("迁移会话中的 sessionCapsule 格式无效")?;
            let source_wm = record.watermarks.max_with(record.capsule.watermarks);
            let remapped_wm = repo::capsule::CapsuleWatermarks {
                message_id: remap_watermark(source_wm.message_id, &message_ids),
                post_id: remap_watermark(source_wm.post_id, &board_post_ids),
                timeline_id: remap_watermark(source_wm.timeline_id, &timeline_ids),
            };
            record.watermarks = remapped_wm;
            record.capsule.watermarks = remapped_wm;
            remap_capsule_inline_refs(
                &mut record.capsule,
                &message_ids,
                &board_post_ids,
                &timeline_ids,
            );
            let capsule_json = serde_json::to_string(&record.capsule)?;
            db.execute(
                "INSERT INTO session_capsules(
                    requirement, version, watermark_message_id, watermark_post_id,
                    watermark_timeline_id, source, capsule, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    requirement,
                    record.version.max(1),
                    remapped_wm.message_id,
                    remapped_wm.post_id,
                    remapped_wm.timeline_id,
                    record.source.as_str(),
                    capsule_json,
                    record.updated_at.max(0),
                ],
            )?;
        }

        if let Some(raw_observations) = pkg.get("sessionObservations").filter(|v| !v.is_null()) {
            let mut observations: Vec<repo::capsule::SessionObservation> =
                serde_json::from_value(raw_observations.clone())
                    .context("迁移会话中的 sessionObservations 格式无效")?;
            observations.retain(|obs| obs.superseded_by_capsule_version.is_none());
            observations.sort_by_key(|obs| obs.id);
            let mut stmt = db.prepare_cached(
                "INSERT INTO session_observations(
                    requirement, kind, priority, source_type, source_ref, content,
                    superseded_by_capsule_version, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7)",
            )?;
            let mut seen_refs: HashSet<(repo::capsule::ObservationSourceType, String)> =
                HashSet::new();
            let mut seen_unkeyed: HashSet<(
                repo::capsule::ObservationKind,
                repo::capsule::ObservationSourceType,
                String,
            )> = HashSet::new();
            for obs in observations {
                let remapped_ref = remap_observation_source_ref(
                    obs.source_type,
                    obs.source_ref.as_deref(),
                    &message_ids,
                    &board_post_ids,
                    &timeline_ids,
                );
                let remapped_content = remap_inline_refs(
                    &obs.content,
                    &message_ids,
                    &board_post_ids,
                    &timeline_ids,
                );
                let normalized = remapped_content.replace("\r\n", "\n").replace('\r', "\n");
                let trimmed = normalized.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let content = truncate_exact_chars(trimmed, repo::capsule::MAX_OBSERVATION_CHARS);
                if let Some(ref sref) = remapped_ref {
                    if !seen_refs.insert((obs.source_type, sref.clone())) {
                        continue;
                    }
                } else if !seen_unkeyed.insert((obs.kind, obs.source_type, content.clone())) {
                    continue;
                }
                stmt.execute(params![
                    requirement,
                    obs.kind.as_str(),
                    obs.priority.as_str(),
                    obs.source_type.as_str(),
                    remapped_ref.as_deref(),
                    content,
                    obs.created_at.max(0),
                ])?;
            }
        }

        {
            let mut stmt = db.prepare_cached(
                "INSERT INTO candidate_reviews(
                   version,requirement,rev,base,candidate,status,summary,findings,error,step,started_at,finished_at,submission
                 ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?;
            for cr in pkg["candidateReviews"].as_array().into_iter().flatten() {
                stmt.execute(params![
                    field(cr, "version")?,
                    requirement,
                    cr["rev"].as_i64().unwrap_or(rev),
                    cr["base"].as_str().unwrap_or(base),
                    cr["candidate"].as_str().unwrap_or(""),
                    cr["status"].as_str().unwrap_or("succeeded"),
                    cr.get("summary").and_then(Value::as_str),
                    cr["findings"].as_str().unwrap_or("[]"),
                    cr.get("error").and_then(Value::as_str),
                    cr.get("step").and_then(Value::as_str),
                    cr.get("started_at").and_then(Value::as_i64),
                    cr.get("finished_at").and_then(Value::as_i64),
                    cr.get("submission").and_then(Value::as_str),
                ])?;
            }
        }

        repo::log(
            db,
            requirement,
            None,
            None,
            &json!({
                "kind": "handoff",
                "direction": "inbound",
                "sourcePcId": source_pc_id,
            }),
        )?;
        repo::coordinator::storage::reset_for_handoff(db, requirement)
    })?;
    repo::coordinator::cleanup(st, removed);
    st.auth_cache.invalidate_listed_projects();

    let _ = repo::refresh_meta(st, target_root);
    st.notify("*");
    st.notify("attention");
    drop(_guard);

    if run_verify && candidate.is_some() {
        repo::trigger_verify(st, target_root, requirement)?;
    }

    let checksum = crate::state::json_hash(&json!({
        "requirement": requirement,
        "rev": rev,
        "candidate": candidate,
        "targetRoot": target_root,
    }))?;
    Ok(json!({
        "ok": true,
        "targetRoot": target_root,
        "requirement": requirement,
        "rev": rev,
        "candidate": candidate,
        "checksum": checksum,
    }))
}

fn reclaim_session(st: &Arc<State>, b: &Value, remote: bool) -> Result<Value> {
    let requirement = field(b, "requirement")?;
    let run_verify = b.get("runVerify").and_then(Value::as_bool).unwrap_or(false);
    let (local_root, remote_pc_id) = st.read(|db| {
        let r = repo::session(db, requirement)?;
        if let Some(given_root) = b
            .get("root")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            ensure!(r["root"] == given_root, "会话不属于此仓库");
        }
        ensure!(
            r["state"] == "handed_off",
            "该会话当前未被迁移到其他电脑，无需迁回"
        );
        let remote_pc = r["handoff_to_pc"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("缺少会话当前所在的目标电脑记录")?
            .to_owned();
        Ok((field(&r, "root")?.to_owned(), remote_pc))
    })?;

    let (local_pc_id, _, _) = st.ensure_local_identity()?;
    let transport = st.peer_transport();
    let trigger = transport.peer_rpc(
        st,
        &remote_pc_id,
        "/handoff/remote-trigger",
        json!({
            "requirement": requirement,
            "targetPcId": local_pc_id,
            "targetRoot": local_root,
            "runVerify": run_verify,
        }),
    )?;
    ensure!(trigger["ok"] == true, "从远端电脑迁回会话失败");
    let snap = repo::snapshot_response(st, &local_root, &json!({}), remote)?;
    Ok(json!({
        "ok": true,
        "requirement": requirement,
        "reclaimedFromPcId": remote_pc_id,
        "root": local_root,
        "snapshot": snap,
    }))
}

fn send_patch(st: &Arc<State>, b: &Value) -> Result<Value> {
    let root = field(b, "root")?;
    let target_pc_id = target_peer_id(b)?;
    let preview_only = b
        .get("previewOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let explicit_target_root = b
        .get("targetRoot")
        .or_else(|| b.get("remoteRoot"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);

    let (base, sha) = match (
        b.get("base")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty()),
        b.get("candidate")
            .and_then(Value::as_str)
            .or_else(|| b.get("sha").and_then(Value::as_str))
            .filter(|s| !s.is_empty()),
    ) {
        (Some(base), Some(sha)) => (base.to_owned(), sha.to_owned()),
        _ => {
            let requirement = field(b, "requirement")?;
            st.read(|db| {
                let r = repo::session(db, requirement)?;
                ensure!(r["root"] == root, "会话不属于此仓库");
                Ok((
                    field(&r, "base")?.to_owned(),
                    r["candidate"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .context("当前会话没有可投递的候选补丁")?
                        .to_owned(),
                ))
            })?
        }
    };

    let (patch_bytes, files) = project::export_binary_patch(Path::new(root), &base, &sha)?;
    ensure!(!patch_bytes.is_empty(), "所选提交范围没有可投递的代码改动");

    let transport = st.peer_transport();
    let target_root = match explicit_target_root {
        Some(tr) => tr,
        None => {
            let override_root: Option<String> = st.read(|db| {
                Ok(db
                    .query_row(
                        "SELECT remote_root FROM peer_repo_overrides WHERE peer_pc_id=? AND local_root=?",
                        params![target_pc_id, root],
                        |r| r.get(0),
                    )
                    .optional()?)
            })?;
            if let Some(oroot) = override_root {
                oroot
            } else {
                let ident = refresh_repo_identity(st, Path::new(root))?;
                let neg = transport.peer_rpc(
                    st,
                    target_pc_id,
                    "/handoff/negotiate",
                    json!({
                        "fingerprint": ident.fingerprint,
                        "originUrl": ident.origin_url,
                        "rootCommit": ident.root_commit,
                        "wants": [],
                        "allowManagedInit": false,
                    }),
                )?;
                field(&neg, "targetRoot")?.to_owned()
            }
        }
    };

    let (local_pc_id, local_pc_name, _) = st.ensure_local_identity()?;
    let meta = json!({
        "sourcePcId": local_pc_id,
        "sourcePcName": local_pc_name,
        "targetRoot": target_root,
        "base": base,
        "candidate": sha,
        "files": files,
        "previewOnly": preview_only,
    });
    transport.peer_upload(
        st,
        target_pc_id,
        "/handoff/receive-patch",
        meta,
        patch_bytes,
    )
}

pub(crate) fn receive_patch(
    st: &Arc<State>,
    meta: &Value,
    raw_patch: Option<Vec<u8>>,
) -> Result<Value> {
    let target_root = field(meta, "targetRoot")?;
    let preview_only = meta
        .get("previewOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let patch_bytes = decode_payload_bytes(meta, raw_patch, "patchBase64")?;
    let files: Vec<String> = meta["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let root_path = Path::new(target_root);
    ensure!(root_path.is_dir(), "目标仓库路径不存在: {target_root}");
    if preview_only {
        return Ok(json!({
            "ok": true,
            "preview": true,
            "targetRoot": target_root,
            "files": files,
        }));
    }
    let applied = project::apply_patch(root_path, &patch_bytes, Some(&files))?;
    let _ = repo::refresh_meta(st, target_root);
    st.notify(target_root);
    Ok(json!({
        "ok": true,
        "targetRoot": target_root,
        "appliedFiles": applied,
    }))
}

fn map_repo(st: &State, b: &Value) -> Result<Value> {
    let peer_pc_id = target_peer_id(b)?;
    let local_root = field(b, "localRoot")?;
    let remote_root = b
        .get("remoteRoot")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    st.write("*", |db| {
        if remote_root.is_empty() {
            db.execute(
                "DELETE FROM peer_repo_overrides WHERE peer_pc_id=? AND local_root=?",
                params![peer_pc_id, local_root],
            )?;
        } else {
            db.execute(
                "INSERT OR IGNORE INTO projects(root) VALUES(?)",
                [local_root],
            )?;
            db.execute(
                "INSERT INTO peer_repo_overrides(peer_pc_id,local_root,remote_root) VALUES(?,?,?)
                 ON CONFLICT(peer_pc_id,local_root) DO UPDATE SET remote_root=excluded.remote_root",
                params![peer_pc_id, local_root, remote_root],
            )?;
        }
        Ok(())
    })?;
    Ok(json!({
        "ok": true,
        "peerPcId": peer_pc_id,
        "localRoot": local_root,
        "remoteRoot": if remote_root.is_empty() { Value::Null } else { json!(remote_root) },
    }))
}

pub(crate) fn handle_route(
    st: &Arc<State>,
    route: &str,
    b: &Value,
    device: Option<&str>,
) -> Result<Value> {
    match route {
        "/handoff/map-repo" => map_repo(st, b),
        "/handoff/negotiate" => negotiate(st, b),
        "/handoff/transfer" | "/handoff/remote-trigger" => transfer_session(st, b),
        "/handoff/receive-session" => receive_session(st, b, None),
        "/handoff/reclaim" => reclaim_session(st, b, device.is_some()),
        "/handoff/send-patch" => send_patch(st, b),
        "/handoff/receive-patch" => receive_patch(st, b, None),
        _ => bail!("未知跨机接力操作 {route}"),
    }
}

pub(crate) fn handle_binary_upload(
    st: &Arc<State>,
    route: &str,
    meta: &Value,
    bytes: Vec<u8>,
) -> Result<Value> {
    match route {
        "/handoff/receive-session" => receive_session(st, meta, Some(bytes)),
        "/handoff/receive-patch" => receive_patch(st, meta, Some(bytes)),
        _ => bail!("不支持的跨机二进制路由 {route}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_and_receive_session_preserve_message_timing_fields_and_nulls() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        for dir in [&repo_a, &repo_b] {
            fs::create_dir(dir)?;
            git(dir, &["init", "-b", "main"])?;
            git(dir, &["config", "user.name", "Test"])?;
            git(dir, &["config", "user.email", "test@example.com"])?;
        }
        fs::write(repo_a.join("a.txt"), "base\n")?;
        git(&repo_a, &["add", "."])?;
        git(&repo_a, &["commit", "-m", "base"])?;
        let base = git(&repo_a, &["rev-parse", "HEAD"])?;
        let root_a = git(&repo_a, &["rev-parse", "--show-toplevel"])?;
        let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;
        let bundle = create_incremental_bundle(&repo_a, std::slice::from_ref(&base), &[])?;

        let st_a = State::open(&tmp.path().join("state-a"))?;
        let st_b = State::open(&tmp.path().join("state-b"))?;
        st_a.write(&root_a, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root_a])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,branch,base,read_only) VALUES('s-timing',?,'计时迁移','draft','main',?,1)",
                params![&root_a, &base],
            )?;
            db.execute(
                "INSERT INTO messages(id,requirement,role,content,created_at,analysis_duration_ms)
                 VALUES(11,'s-timing','user','旧消息',NULL,NULL)",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content,created_at,analysis_duration_ms)
                 VALUES('s-timing','user','新消息',1700000001000,NULL)",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content,created_at,analysis_duration_ms)
                 VALUES('s-timing','lead','协调员回复',1700000002500,1500)",
                [],
            )?;
            repo::log(db, "s-timing", None, Some("analysis"), &json!({
                "kind":"coordinator_call","thread":"outbound-thread","turnId":"local-turn","input":12
            }))?;
            db.execute(
                "UPDATE sessions SET question=? WHERE id='s-timing'",
                [json!({"sourceMessages":[11],"prompt":"哪个任务？","options":["甲","乙"],"mode":"single"})],
            )?;
            db.execute(
                "UPDATE messages SET target_task_id='t',delivery_status='agentReceived',
                 delivery_attempt='second',task_instruction='保留列名',correction=? WHERE id=12",
                [json!({"retryCount":1,"missedAttempts":["first"],"sourceMessages":[11]})],
            )?;
            Ok(())
        })?;
        st_b.write(&root_b, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root_b])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,branch,base) VALUES('s-timing',?,'旧会话','handed_off','main',?)",
                params![root_b, base],
            )?;
            db.execute_batch(
                "INSERT INTO coordinator_threads VALUES('s-timing','codex',NULL,'old-thread',2,1,'{}',1);
                 INSERT INTO coordinator_usage VALUES('s-timing','codex','old-thread','{}');",
            )?;
            Ok(())
        })?;

        let (pkg, _, _) = export_session_package(&st_a, &root_a, "s-timing")?;
        assert!(!pkg.to_string().contains("outbound-thread"));
        assert!(!pkg.to_string().contains("local-turn"));
        let exported = pkg["messages"].as_array().unwrap();
        assert_eq!(exported.len(), 3);
        assert!(exported[0]["created_at"].is_null());
        assert!(exported[0]["analysis_duration_ms"].is_null());
        assert_eq!(exported[1]["created_at"], 1_700_000_001_000_i64);
        assert!(exported[1]["analysis_duration_ms"].is_null());
        assert_eq!(exported[2]["created_at"], 1_700_000_002_500_i64);
        assert_eq!(exported[2]["analysis_duration_ms"], 1500);

        receive_session(
            &st_b,
            &json!({
                "sourcePcId": "pc-a",
                "targetRoot": root_b,
                "package": pkg,
            }),
            Some(bundle),
        )?;

        st_b.read(|db| {
            assert!(repo::session_read_only(&repo::session(db, "s-timing")?));
            assert!(repo::coordinator::storage::load(db, "s-timing")?.is_none());
            assert!(repo::coordinator::storage::load_usage(db, "s-timing", "codex", "old-thread")?.is_none());
            let calls = repo::coordinator::usage::calls(db, "s-timing", "analysis")?;
            assert_eq!(calls[0]["input"], 12);
            let session = repo::session(db, "s-timing")?;
            assert_eq!(session["question"]["sourceMessages"], json!([1]));
            let corrections = repo::corrections::for_task(db, "s-timing", "t")?;
            assert_eq!(corrections[0]["id"], 2);
            assert_eq!(corrections[0]["instruction"], "保留列名");
            assert_eq!(corrections[0]["deliveryStatus"], "queuedForNextRun");
            assert_eq!(corrections[0]["deliveryAttempt"], "second");
            assert_eq!(corrections[0]["correction"]["missedAttempts"], json!(["first"]));
            assert_eq!(corrections[0]["correction"]["sourceMessages"], json!([1]));
            let imported = rows(
                db,
                "SELECT content,created_at,analysis_duration_ms FROM messages WHERE requirement='s-timing' ORDER BY id ASC",
                [],
            )?;
            assert_eq!(
                imported,
                vec![
                    json!({"content": "旧消息", "created_at": null, "analysis_duration_ms": null}),
                    json!({"content": "新消息", "created_at": 1_700_000_001_000_i64, "analysis_duration_ms": null}),
                    json!({"content": "协调员回复", "created_at": 1_700_000_002_500_i64, "analysis_duration_ms": 1500}),
                ]
            );
            Ok(())
        })
    }

    #[test]
    fn handoff_exports_and_restores_board_post_files_and_merges_active_repo_memories() -> Result<()>
    {
        use image::{ImageFormat, Rgb, RgbImage};
        use std::io::Cursor;

        let tmp = tempfile::tempdir()?;
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        for dir in [&repo_a, &repo_b] {
            fs::create_dir(dir)?;
            git(dir, &["init", "-b", "main"])?;
            git(dir, &["config", "user.name", "Test"])?;
            git(dir, &["config", "user.email", "test@example.com"])?;
        }
        fs::write(repo_a.join("a.txt"), "base\n")?;
        git(&repo_a, &["add", "."])?;
        git(&repo_a, &["commit", "-m", "base"])?;
        let base = git(&repo_a, &["rev-parse", "HEAD"])?;
        let root_a = git(&repo_a, &["rev-parse", "--show-toplevel"])?;
        let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;
        let bundle = create_incremental_bundle(&repo_a, std::slice::from_ref(&base), &[])?;

        let st_a = State::open(&tmp.path().join("state-a"))?;
        let st_b = State::open(&tmp.path().join("state-b"))?;

        let mut png_buf = Cursor::new(Vec::new());
        RgbImage::from_pixel(5, 4, Rgb([90, 180, 70])).write_to(&mut png_buf, ImageFormat::Png)?;
        let png_bytes = png_buf.into_inner();
        let png_att = repo::board::attachments::validate_attachment_bytes(
            "wireframe.png",
            "",
            png_bytes.clone(),
        )?;
        let txt_att = repo::board::attachments::validate_attachment_bytes(
            "api.md",
            "",
            b"GET /memory/list".to_vec(),
        )?;

        let limits = repo::board::BoardCircuitLimits::default();
        let (old_img_path, active_mem_id, newer_local_id, lww_id) = st_a.write(&root_a, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root_a])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
                 VALUES('s-handoff',?,'带附件与记忆迁移','draft',1,'main',?),
                       ('s-other-a',?,'另一会话','draft',1,'main',?)",
                params![&root_a, &base, &root_a, &base],
            )?;
            let post = repo::board::create_post_with_attachments(
                db,
                &repo::board::BoardPostInput {
                    requirement: "s-handoff".into(),
                    rev: Some(1),
                    author_kind: repo::board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: repo::board::BoardPostKind::Contract,
                    body: "前端契约附设计图".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &[png_att, txt_att],
                &limits,
            )?;
            let other_post = repo::board::create_post(
                db,
                &repo::board::BoardPostInput {
                    requirement: "s-other-a".into(),
                    rev: Some(1),
                    author_kind: repo::board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: repo::board::BoardPostKind::Notice,
                    body: "其他会话帖".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;

            // Promoted active memory linked to s-handoff post -> source_post_id should remap cleanly.
            let promoted = repo::memory::promote_board_post(
                db,
                &root_a,
                "s-handoff",
                post.id,
                &repo::memory::PromoteBoardPostInput {
                    tags: vec!["ui".into()],
                    ..Default::default()
                },
            )?;
            // Active memory promoted from another session -> source_post_id must not dangle/collide on PC B.
            let from_other = repo::memory::promote_board_post(
                db,
                &root_a,
                "s-other-a",
                other_post.id,
                &repo::memory::PromoteBoardPostInput::default(),
            )?;
            // Active memory that will be older than PC B's local version.
            let stale_on_a = repo::memory::create(
                db,
                &root_a,
                &repo::memory::CreateRepoMemoryInput {
                    kind: repo::memory::RepoMemoryKind::Convention,
                    title: "本地更新优先".into(),
                    body: "PC A 旧版本".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(repo::memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            db.execute(
                "UPDATE repo_memories SET created_at = 100, updated_at = 100 WHERE id = ?1",
                [&stale_on_a.id],
            )?;
            // Active memory that will be newer than PC B's local version (LWW updates PC B).
            let newer_on_a = repo::memory::create(
                db,
                &root_a,
                &repo::memory::CreateRepoMemoryInput {
                    kind: repo::memory::RepoMemoryKind::Architecture,
                    title: "远端更新覆盖".into(),
                    body: "PC A 新版本".into(),
                    tags: vec!["sync".into()],
                    pinned: true,
                    status: Some(repo::memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            db.execute(
                "UPDATE repo_memories SET created_at = 100, updated_at = 500 WHERE id = ?1",
                [&newer_on_a.id],
            )?;
            // Non-active memories (proposed & archived) must NOT be exported.
            let _proposed = repo::memory::propose_memory(
                db,
                &root_a,
                &repo::memory::ProposeRepoMemoryInput {
                    kind: repo::memory::RepoMemoryKind::Pitfall,
                    title: "未审批提议".into(),
                    body: "不应随迁移同步".into(),
                    tags: vec![],
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: repo::board::BoardAuthorKind::Worker,
                    author_key: "worker-1".into(),
                },
            )?;
            let _archived = repo::memory::create(
                db,
                &root_a,
                &repo::memory::CreateRepoMemoryInput {
                    kind: repo::memory::RepoMemoryKind::Workflow,
                    title: "已归档记忆".into(),
                    body: "不应随迁移同步".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(repo::memory::RepoMemoryStatus::Archived),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            let _ = from_other;
            Ok((
                post.attachments[0].path.clone(),
                promoted.id,
                stale_on_a.id,
                newer_on_a.id,
            ))
        })?;

        // Seed PC B with shifting board_posts + two conflicting memory IDs (one newer, one older).
        st_b.write(&root_b, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root_b])?;
            db.execute("INSERT INTO listed_projects VALUES(?)", [&root_b])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
                 VALUES('s-noise-b',?,'占位','running',1,'main',?),
                       ('s-other-a',?,'同名他会话','running',1,'main',?)",
                params![&root_b, &base, &root_b, &base],
            )?;
            db.execute(
                "INSERT INTO board_posts(id,requirement,rev,author_kind,author_key,kind,body,mentions,pinned,created_at)
                 VALUES(80,'s-noise-b',1,'coordinator','coordinator','notice','noise','[]',0,10)",
                [],
            )?;
            db.execute(
                "INSERT INTO repo_memories(id,root,kind,status,title,body,tags,pinned,author_kind,author_key,created_at,updated_at)
                 VALUES(?1,?2,'convention','active','本地更新优先','PC B 新版本','[]',0,'user','user',100,900),
                       (?3,?2,'architecture','active','远端更新覆盖','PC B 旧版本','[]',0,'user','user',100,200)",
                params![&newer_local_id, &root_b, &lww_id],
            )?;
            Ok(())
        })?;

        let (pkg, _, _) = export_session_package(&st_a, &root_a, "s-handoff")?;
        assert_eq!(pkg["boardPostFiles"].as_array().unwrap().len(), 2);
        let exported_memories = pkg["repoMemories"].as_array().unwrap();
        assert_eq!(exported_memories.len(), 4);
        assert!(
            exported_memories
                .iter()
                .all(|m| m["status"] == "active")
        );

        receive_session(
            &st_b,
            &json!({
                "sourcePcId": "pc-a",
                "targetRoot": root_b,
                "package": pkg.clone(),
            }),
            Some(bundle.clone()),
        )?;

        let new_img_path = st_b.read(|db| {
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);

            let posts = repo::board::list_all_posts(db, "s-handoff")?;
            assert_eq!(posts.len(), 1);
            assert!(posts[0].id > 80);
            assert_eq!(posts[0].attachments.len(), 2);
            assert_ne!(posts[0].attachments[0].path, old_img_path);
            assert_eq!(posts[0].attachments[0].name, "wireframe.png");
            assert_eq!(posts[0].attachments[0].mime, "image/png");
            assert_eq!(posts[0].attachments[1].name, "api.md");

            let files = repo::board::attachments::load_session_files(db, "s-handoff")?;
            assert_eq!(files.len(), 2);
            assert_eq!(files[0].post_id, posts[0].id);
            assert_eq!(files[0].decode_bytes()?, png_bytes);
            assert_eq!(files[1].content, "GET /memory/list");

            // Check merged memories: 4 active total, LWW preserved PC B's newer edit & updated PC B's older edit.
            let mems = repo::memory::list(db, &root_b, &repo::memory::RepoMemoryQuery::default())?;
            assert_eq!(mems.len(), 4);

            let promoted_b = repo::memory::get(db, &root_b, &active_mem_id)?.expect("promoted");
            assert_eq!(promoted_b.source_session_id.as_deref(), Some("s-handoff"));
            assert_eq!(promoted_b.source_post_id, Some(posts[0].id));

            let kept_local = repo::memory::get(db, &root_b, &newer_local_id)?.expect("local newer");
            assert_eq!(kept_local.body, "PC B 新版本");

            let updated_remote = repo::memory::get(db, &root_b, &lww_id)?.expect("remote newer");
            assert_eq!(updated_remote.body, "PC A 新版本");
            assert!(updated_remote.pinned);

            let from_other_b = mems
                .iter()
                .find(|m| m.body == "其他会话帖")
                .expect("from_other");
            assert_eq!(from_other_b.source_post_id, None);

            Ok(posts[0].attachments[0].path.clone())
        })?;

        // Target PC can immediately preview restored board-file:<new_id> attachment.
        let preview = crate::files::attachment(
            &st_b,
            "/attachments/preview",
            &json!({"path": new_img_path}),
        )?;
        assert_eq!(preview["mime"], "image/png");

        // Re-importing the exact same package is idempotent (no duplicate memories or orphaned board files).
        receive_session(
            &st_b,
            &json!({
                "sourcePcId": "pc-a",
                "targetRoot": root_b,
                "package": pkg,
            }),
            Some(bundle),
        )?;
        st_b.read(|db| {
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
            let mems = repo::memory::list(db, &root_b, &repo::memory::RepoMemoryQuery::default())?;
            assert_eq!(mems.len(), 4);
            let posts = repo::board::list_all_posts(db, "s-handoff")?;
            assert_eq!(posts.len(), 1);
            assert!(posts[0].id > 80);
            assert_eq!(posts[0].attachments.len(), 2);
            assert_ne!(posts[0].attachments[0].path, new_img_path);
            let files = repo::board::attachments::load_session_files(db, "s-handoff")?;
            assert_eq!(files.len(), 2);
            assert_eq!(files[0].post_id, posts[0].id);
            Ok(())
        })
    }

    #[test]
    fn watermark_and_source_ref_remapping_handles_exact_floor_missing_and_inline_refs() {
        let msg_map = HashMap::from([(10, 101), (15, 102)]);
        let post_map = HashMap::from([(2, 207), (5, 209)]);
        let tl_map = HashMap::from([(1, 50), (3, 51), (5, 52)]);

        // Watermark remapping: zero/negative, exact, filtered floor, overshoot, undershoot, empty map.
        assert_eq!(remap_watermark(0, &tl_map), 0);
        assert_eq!(remap_watermark(-5, &tl_map), 0);
        assert_eq!(remap_watermark(3, &tl_map), 51);
        assert_eq!(remap_watermark(4, &tl_map), 51);
        assert_eq!(remap_watermark(99, &tl_map), 52);
        assert_eq!(remap_watermark(1, &HashMap::from([(2, 50)])), 0);
        assert_eq!(remap_watermark(10, &HashMap::new()), 0);

        // source_ref remapping across all ObservationSourceType variants.
        use repo::capsule::ObservationSourceType;
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::BoardPost,
                Some("post:2"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            Some("post:207".into())
        );
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::BoardPost,
                Some("board_post:5"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            Some("board_post:209".into())
        );
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::BoardPost,
                Some("2"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            Some("207".into())
        );
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::BoardPost,
                Some("post:999"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            None
        );
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::Message,
                Some("msg:15"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            Some("msg:102".into())
        );
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::Message,
                Some("message:999"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            None
        );
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::Verification,
                Some("timeline:3"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            Some("timeline:51".into())
        );
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::Verification,
                Some("verify:build:s1:rev1:failed:deadbeef1234"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            Some("verify:build:s1:rev1:failed:deadbeef1234".into())
        );
        assert_eq!(
            remap_observation_source_ref(
                ObservationSourceType::Task,
                Some("task:t-api:att-1:summary"),
                &msg_map,
                &post_map,
                &tl_map,
            ),
            Some("task:t-api:att-1:summary".into())
        );

        // Inline reference remapping rewrites exact mapped tokens without corrupting unmapped or prefix-similar IDs.
        let text = "约束 [board#2 coordinator] 参考 [msg#10] 和 [tl#3]，保留 [board#20 other] 与 [unknown#2]";
        assert_eq!(
            remap_inline_refs(text, &msg_map, &post_map, &tl_map),
            "约束 [board#207 coordinator] 参考 [msg#101] 和 [tl#51]，保留 [board#20 other] 与 [unknown#2]"
        );
    }

    #[test]
    fn handoff_exports_and_restores_capsule_observations_with_remapping_and_legacy_compat()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        for dir in [&repo_a, &repo_b] {
            fs::create_dir(dir)?;
            git(dir, &["init", "-b", "main"])?;
            git(dir, &["config", "user.name", "Test"])?;
            git(dir, &["config", "user.email", "test@example.com"])?;
        }
        fs::write(repo_a.join("a.txt"), "base\n")?;
        git(&repo_a, &["add", "."])?;
        git(&repo_a, &["commit", "-m", "base"])?;
        let base = git(&repo_a, &["rev-parse", "HEAD"])?;
        let root_a = git(&repo_a, &["rev-parse", "--show-toplevel"])?;
        let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;
        let bundle = create_incremental_bundle(&repo_a, std::slice::from_ref(&base), &[])?;

        let st_a = State::open(&tmp.path().join("state-a"))?;
        let st_b = State::open(&tmp.path().join("state-b"))?;
        let rid = "s-capsule-handoff";

        // Seed noise rows on PC B so all target IDs shift away from source IDs, plus stale capsule/observations.
        st_b.write(&root_b, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root_b])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
                 VALUES('s-noise',?2,'占位','running',1,'main',?3),
                       (?1,?2,'旧遗留','handed_off',1,'main',?3)",
                params![rid, &root_b, &base],
            )?;
            for i in 1..=5 {
                db.execute(
                    "INSERT INTO messages(id,requirement,role,content) VALUES(?1,'s-noise','user','noise')",
                    [200 + i],
                )?;
                db.execute(
                    "INSERT INTO board_posts(id,requirement,rev,author_kind,author_key,kind,body,mentions,pinned,created_at)
                     VALUES(?1,'s-noise',1,'coordinator','coordinator','notice','noise','[]',0,10)",
                    [300 + i],
                )?;
                db.execute(
                    "INSERT INTO timeline(id,requirement,at,event) VALUES(?1,'s-noise',10,'{\"kind\":\"stage\",\"text\":\"noise\"}')",
                    [400 + i],
                )?;
            }
            repo::capsule::save_capsule(
                db,
                rid,
                repo::capsule::CapsuleSource::Deterministic,
                &repo::capsule::SessionCapsule {
                    goal: "待清理的旧胶囊".into(),
                    ..Default::default()
                },
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::Fact,
                    priority: repo::capsule::ObservationPriority::Low,
                    source_type: repo::capsule::ObservationSourceType::Manual,
                    source_ref: Some("stale:old".into()),
                    content: "待清理的旧观察".into(),
                },
            )?;
            Ok(())
        })?;

        let limits = repo::board::BoardCircuitLimits::default();
        let (old_m1, old_m2, old_p1, old_p2, old_tl_verify) = st_a.write(&root_a, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root_a])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
                 VALUES(?1,?2,'跨机胶囊迁移测试','running',2,'main',?3)",
                params![rid, &root_a, &base],
            )?;
            db.execute(
                "INSERT INTO messages(id,requirement,role,content) VALUES(11,?1,'user','首条需求'), (12,?1,'user','补充要求')",
                [rid],
            )?;
            let p1 = repo::board::create_post(
                db,
                &repo::board::BoardPostInput {
                    requirement: rid.into(),
                    rev: Some(1),
                    author_kind: repo::board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: repo::board::BoardPostKind::Contract,
                    body: "契约：导出包向后兼容".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &limits,
            )?;
            repo::log(
                db,
                rid,
                None,
                Some("build:1"),
                &json!({"kind":"verification","passed":true,"command":"cargo check --tests"}),
            )?;
            let tl_verify = db.last_insert_rowid();
            // Filtered event (thread) is omitted from export; watermark on it must floor-remap to tl_verify.
            repo::log(
                db,
                rid,
                None,
                None,
                &json!({"kind":"thread","thread":"local-only-thread"}),
            )?;
            let tl_thread = db.last_insert_rowid();
            repo::log(
                db,
                rid,
                None,
                Some("build:2"),
                &json!({"kind":"summary","text":"胶囊之后的新进展"}),
            )?;

            // Save v1 then v2 so version == 2 is verified on target PC.
            let cap_v1 = repo::capsule::SessionCapsule {
                goal: "初版目标".into(),
                ..Default::default()
            };
            repo::capsule::save_capsule(
                db,
                rid,
                repo::capsule::CapsuleSource::Deterministic,
                &cap_v1,
            )?;
            let cap_v2 = repo::capsule::SessionCapsule {
                goal: "跨机胶囊迁移测试".into(),
                decisions: vec!["采用水印 floor 映射".into()],
                constraints: vec![format!("[board#{} coordinator] 契约：导出包向后兼容", p1.id)],
                progress: vec![format!("[tl#{tl_verify}] 验证通过：cargo check --tests")],
                pitfalls: vec![],
                open_items: vec!["[msg#11] 核对首条需求".into()],
                watermarks: repo::capsule::CapsuleWatermarks {
                    message_id: 11,
                    post_id: p1.id,
                    timeline_id: tl_thread,
                },
            };
            let saved = repo::capsule::save_capsule(
                db,
                rid,
                repo::capsule::CapsuleSource::PrefixedHandoff,
                &cap_v2,
            )?;
            assert_eq!(saved.version, 2);
            repo::capsule::supersede_active_observations(db, rid, None, saved.version)?;

            // Active observations recorded AFTER v2 capsule:
            let p2 = repo::board::create_post(
                db,
                &repo::board::BoardPostInput {
                    requirement: rid.into(),
                    rev: Some(2),
                    author_kind: repo::board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: repo::board::BoardPostKind::Decision,
                    body: "裁决：优先渲染胶囊".into(),
                    mentions: Vec::new(),
                    reply_to: Some(p1.id),
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::OpenItem,
                    priority: repo::capsule::ObservationPriority::Normal,
                    source_type: repo::capsule::ObservationSourceType::Message,
                    source_ref: Some("msg:12".into()),
                    content: "[msg#12] 用户补充要求".into(),
                },
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::Progress,
                    priority: repo::capsule::ObservationPriority::Normal,
                    source_type: repo::capsule::ObservationSourceType::Verification,
                    source_ref: Some(format!("timeline:{tl_verify}")),
                    content: format!("[tl#{tl_verify}] 复查验证记录"),
                },
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::Progress,
                    priority: repo::capsule::ObservationPriority::Normal,
                    source_type: repo::capsule::ObservationSourceType::Task,
                    source_ref: Some("task:t-api:att-1:summary".into()),
                    content: "任务 api 已交付".into(),
                },
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::Fact,
                    priority: repo::capsule::ObservationPriority::Low,
                    source_type: repo::capsule::ObservationSourceType::BoardPost,
                    source_ref: Some("post:99999".into()),
                    content: "指向已删除帖子的观察".into(),
                },
            )?;
            Ok((11_i64, 12_i64, p1.id, p2.id, tl_verify))
        })?;

        let (pkg, _, _) = export_session_package(&st_a, &root_a, rid)?;
        assert_eq!(pkg["sessionCapsule"]["version"], 2);
        assert_eq!(pkg["sessionCapsule"]["source"], "prefixed_handoff");
        // Only active observations (5) are exported; superseded p1 observation is excluded.
        let exported_obs = pkg["sessionObservations"]
            .as_array()
            .context("missing sessionObservations")?;
        assert_eq!(exported_obs.len(), 5);

        receive_session(
            &st_b,
            &json!({
                "sourcePcId": "pc-a",
                "targetRoot": root_b,
                "package": pkg.clone(),
            }),
            Some(bundle.clone()),
        )?;

        st_b.read(|db| {
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);

            let msgs: Vec<i64> = db
                .prepare("SELECT id FROM messages WHERE requirement=?1 ORDER BY id ASC")?
                .query_map([rid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(msgs.len(), 2);
            let (new_m1, new_m2) = (msgs[0], msgs[1]);
            assert_ne!(new_m1, old_m1);
            assert_ne!(new_m2, old_m2);

            let posts = repo::board::list_all_posts(db, rid)?;
            assert_eq!(posts.len(), 2);
            let (new_p1, new_p2) = (posts[0].id, posts[1].id);
            assert_ne!(new_p1, old_p1);
            assert_ne!(new_p2, old_p2);

            let tls: Vec<i64> = db
                .prepare("SELECT id FROM timeline WHERE requirement=?1 AND json_extract(event,'$.kind')!='handoff' ORDER BY id ASC")?
                .query_map([rid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(tls.len(), 2);
            let new_tl_verify = tls[0];
            assert_ne!(new_tl_verify, old_tl_verify);

            let cap = repo::capsule::load_capsule(db, rid)?.context("missing imported capsule")?;
            assert_eq!(cap.version, 2);
            assert_eq!(cap.source, repo::capsule::CapsuleSource::PrefixedHandoff);
            assert_eq!(cap.watermarks.message_id, new_m1);
            assert_eq!(cap.watermarks.post_id, new_p1);
            assert_eq!(cap.watermarks.timeline_id, new_tl_verify);
            assert_eq!(cap.capsule.watermarks, cap.watermarks);
            assert!(
                cap.capsule
                    .constraints
                    .iter()
                    .any(|c| c.contains(&format!("[board#{new_p1} coordinator]")))
            );
            assert!(
                cap.capsule
                    .progress
                    .iter()
                    .any(|p| p.contains(&format!("[tl#{new_tl_verify}]")))
            );
            assert!(
                cap.capsule
                    .open_items
                    .iter()
                    .any(|o| o.contains(&format!("[msg#{new_m1}]")))
            );

            let obs = repo::capsule::load_active_observations(db, rid)?;
            assert_eq!(obs.len(), 5);
            assert!(obs.iter().any(|o| {
                o.source_ref.as_deref() == Some(format!("post:{new_p2}").as_str())
                    && o.content.contains(&format!("[board#{new_p2} coordinator]"))
            }));
            assert!(obs.iter().any(|o| {
                o.source_ref.as_deref() == Some(format!("msg:{new_m2}").as_str())
                    && o.content.contains(&format!("[msg#{new_m2}]"))
            }));
            assert!(obs.iter().any(|o| {
                o.source_ref.as_deref() == Some(format!("timeline:{new_tl_verify}").as_str())
                    && o.content.contains(&format!("[tl#{new_tl_verify}]"))
            }));
            assert!(obs.iter().any(|o| {
                o.source_ref.as_deref() == Some("task:t-api:att-1:summary")
            }));
            assert!(obs.iter().any(|o| {
                o.content == "指向已删除帖子的观察" && o.source_ref.is_none()
            }));
            Ok(())
        })?;

        // Re-importing the same package is idempotent.
        receive_session(
            &st_b,
            &json!({
                "sourcePcId": "pc-a",
                "targetRoot": root_b,
                "package": pkg.clone(),
            }),
            Some(bundle.clone()),
        )?;
        st_b.read(|db| {
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
            assert_eq!(repo::capsule::load_capsule(db, rid)?.unwrap().version, 2);
            assert_eq!(repo::capsule::load_active_observations(db, rid)?.len(), 5);
            Ok(())
        })?;

        // Legacy package (no sessionCapsule, no sessionObservations, no timeline.id) imports cleanly and clears stale rows.
        let mut legacy_pkg = pkg;
        let obj = legacy_pkg.as_object_mut().unwrap();
        obj.remove("sessionCapsule");
        obj.remove("sessionObservations");
        if let Some(items) = obj.get_mut("timeline").and_then(Value::as_array_mut) {
            for item in items {
                if let Some(ev_obj) = item.as_object_mut() {
                    ev_obj.remove("id");
                }
            }
        }
        receive_session(
            &st_b,
            &json!({
                "sourcePcId": "pc-a",
                "targetRoot": root_b,
                "package": legacy_pkg,
            }),
            Some(bundle),
        )?;
        st_b.read(|db| {
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
            assert!(repo::capsule::load_capsule(db, rid)?.is_none());
            assert!(repo::capsule::load_active_observations(db, rid)?.is_empty());
            assert_eq!(repo::board::list_all_posts(db, rid)?.len(), 2);
            Ok(())
        })
    }

    #[test]
    fn worker_capsule_hydration_includes_active_observations_filters_stale_board_refs_and_stays_within_4000_chars()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir)?;
        git(&repo_dir, &["init", "-b", "main"])?;
        git(&repo_dir, &["config", "user.name", "Test"])?;
        git(&repo_dir, &["config", "user.email", "test@example.com"])?;
        fs::write(repo_dir.join("base.txt"), "base\n")?;
        git(&repo_dir, &["add", "."])?;
        git(&repo_dir, &["commit", "-m", "base"])?;
        let base = git(&repo_dir, &["rev-parse", "HEAD"])?;

        // Produce a long multi-file candidate diff stat (> 800 chars).
        for idx in 0..24 {
            fs::write(
                repo_dir.join(format!("module_component_service_impl_{idx:02}.rs")),
                format!("pub fn f_{idx}() -> usize {{ {idx} }}\n"),
            )?;
        }
        git(&repo_dir, &["add", "."])?;
        git(&repo_dir, &["commit", "-m", "candidate"])?;
        let cand = git(&repo_dir, &["rev-parse", "HEAD"])?;
        let root = git(&repo_dir, &["rev-parse", "--show-toplevel"])?;

        let st = State::open(&tmp.path().join("state"))?;
        let rid = "s-worker-budget";
        let limits = repo::board::BoardCircuitLimits::default();

        let (active_dec_id, superseded_post_id, disabled_post_id) = st.write(&root, |db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate,handoff_from_pc)
                 VALUES(?1,?2,'Worker 跨机胶囊水合预算验证','running',2,'main',?3,?4,'pc-source')",
                params![rid, &root, &base, &cand],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled,current_attempt)
                 VALUES('t-active',?1,'api','{\"title\":\"后端接口\"}',0,'artifact_ready',1,'att-1'),
                       ('t-disabled',?1,'old','{\"title\":\"已禁用任务\"}',1,'stopped',0,'att-old')",
                [rid],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','水印前旧对话，不得出现在水合尾部')",
                [rid],
            )?;
            let pre_wm_msg_id = db.last_insert_rowid();

            // Build a bloated capsule (> 5000 raw chars -> Normal ~5000, Compact <= 2400).
            let capsule = repo::capsule::SessionCapsule {
                goal: "Worker 跨机胶囊水合预算验证".into(),
                decisions: (0..12)
                    .map(|i| format!("已确认决策 #{i}：保持契约字段一致 {}", "决定细节".repeat(25)))
                    .collect(),
                constraints: std::iter::once("CRITICAL_CONSTRAINT_MUST_SURVIVE".to_owned())
                    .chain((1..12).map(|i| format!("硬性约束 #{i}：{}", "约束说明".repeat(25))))
                    .collect(),
                progress: (0..12)
                    .map(|i| format!("阶段进展 #{i}：{}", "进展描述".repeat(25)))
                    .collect(),
                pitfalls: std::iter::once("CRITICAL_PITFALL_MUST_SURVIVE".to_owned())
                    .chain((1..10).map(|i| format!("已知踩坑 #{i}：{}", "踩坑细节".repeat(25))))
                    .collect(),
                open_items: std::iter::once("CRITICAL_OPEN_ITEM_MUST_SURVIVE".to_owned())
                    .chain((1..10).map(|i| format!("待办事项 #{i}：{}", "待办详情".repeat(25))))
                    .collect(),
                watermarks: repo::capsule::CapsuleWatermarks {
                    message_id: pre_wm_msg_id,
                    post_id: 0,
                    timeline_id: 0,
                },
            };
            let saved = repo::capsule::save_capsule(
                db,
                rid,
                repo::capsule::CapsuleSource::PrefixedHandoff,
                &capsule,
            )?;

            // Post-capsule active observations: verification failure, sibling task error & completion,
            // active board decision, plus a superseded board post and a disabled task board post.
            let old_contract = repo::board::create_post(
                db,
                &repo::board::BoardPostInput {
                    requirement: rid.into(),
                    rev: Some(2),
                    author_kind: repo::board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: repo::board::BoardPostKind::Contract,
                    body: "SUPERSEDED_CONTRACT_MUST_BE_FILTERED".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &limits,
            )?;
            let active_decision = repo::board::create_post(
                db,
                &repo::board::BoardPostInput {
                    requirement: rid.into(),
                    rev: Some(2),
                    author_kind: repo::board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: repo::board::BoardPostKind::Decision,
                    body: "ACTIVE_DECISION_OBS_VISIBLE".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: Some(old_contract.id),
                    pinned: false,
                },
                &limits,
            )?;
            // Re-insert an active observation pointing at the superseded post to prove hydration filters it out.
            db.execute(
                "INSERT INTO session_observations(requirement,kind,priority,source_type,source_ref,content,created_at)
                 VALUES(?1,'constraint','high','board_post',?2,'SUPERSEDED_CONTRACT_MUST_BE_FILTERED',?3)",
                params![rid, format!("post:{}", old_contract.id), now()],
            )?;
            // Disabled task handoff post observation must also be filtered out by hydration.
            let disabled_post_id: i64 = db.query_row(
                "INSERT INTO board_posts(requirement,rev,author_kind,author_task_id,author_key,author_attempt,kind,body,mentions,pinned,created_at)
                 VALUES(?1,2,'worker','t-disabled','old','att-old','handoff','DISABLED_TASK_POST_MUST_BE_FILTERED','[]',0,?2)
                 RETURNING id",
                params![rid, now()],
                |r| r.get(0),
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::Progress,
                    priority: repo::capsule::ObservationPriority::High,
                    source_type: repo::capsule::ObservationSourceType::BoardPost,
                    source_ref: Some(format!("post:{disabled_post_id}")),
                    content: "DISABLED_TASK_POST_MUST_BE_FILTERED".into(),
                },
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::Pitfall,
                    priority: repo::capsule::ObservationPriority::High,
                    source_type: repo::capsule::ObservationSourceType::Verification,
                    source_ref: Some("verify:build:rev2:failed:deadbeef".into()),
                    content: "VERIFY_FAIL_OBS_VISIBLE".into(),
                },
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::Pitfall,
                    priority: repo::capsule::ObservationPriority::High,
                    source_type: repo::capsule::ObservationSourceType::Task,
                    source_ref: Some("task:t-active:att-0:error".into()),
                    content: "SIBLING_TASK_ERROR_OBS_VISIBLE".into(),
                },
            )?;
            repo::capsule::record_observation(
                db,
                rid,
                &repo::capsule::RecordObservationInput {
                    kind: repo::capsule::ObservationKind::Progress,
                    priority: repo::capsule::ObservationPriority::Normal,
                    source_type: repo::capsule::ObservationSourceType::Task,
                    source_ref: Some("task:t-active:att-1:summary".into()),
                    content: "SIBLING_TASK_DONE_OBS_VISIBLE".into(),
                },
            )?;
            assert_eq!(saved.version, 1);

            // Post-watermark messages: older verbose ones followed by the newest critical tail instruction.
            for idx in 0..4 {
                db.execute(
                    "INSERT INTO messages(requirement,role,content) VALUES(?1,'user',?2)",
                    params![
                        rid,
                        format!("较早的胶囊后消息 #{idx}：{}", "历史讨论内容".repeat(70))
                    ],
                )?;
            }
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','LATEST_POST_WATERMARK_INSTRUCTION')",
                [rid],
            )?;
            Ok((active_decision.id, old_contract.id, disabled_post_id))
        })?;
        let _ = (superseded_post_id, disabled_post_id);

        let worker_hydration = hydration_prompt_section(&st, rid, &root)?;
        let char_len = worker_hydration.chars().count();
        assert!(
            char_len <= WORKER_HYDRATION_MAX_CHARS,
            "worker hydration exceeded 4000 chars: {char_len}"
        );
        // Verify worker_sections' head-tail truncation is a no-op (no mid-capsule chopping).
        let (passed_through, _) =
            crate::prompts::truncate_head_tail_counted(worker_hydration.trim(), WORKER_HYDRATION_MAX_CHARS);
        assert!(
            matches!(passed_through, Cow::Borrowed(_)),
            "worker hydration must fit HANDOFF_MAX_CHARS without head-tail truncation"
        );
        assert!(!worker_hydration.contains("...[已截断]..."));

        // Compact capsule retains critical constraints, pitfalls, and open_items intact.
        assert!(worker_hydration.contains("CRITICAL_CONSTRAINT_MUST_SURVIVE"));
        assert!(worker_hydration.contains("CRITICAL_PITFALL_MUST_SURVIVE"));
        assert!(worker_hydration.contains("CRITICAL_OPEN_ITEM_MUST_SURVIVE"));

        // Active post-capsule observations are included while stale board_post references are excluded.
        assert!(worker_hydration.contains("胶囊后活跃观察："));
        assert!(worker_hydration.contains("VERIFY_FAIL_OBS_VISIBLE"));
        assert!(worker_hydration.contains("SIBLING_TASK_ERROR_OBS_VISIBLE"));
        assert!(worker_hydration.contains("SIBLING_TASK_DONE_OBS_VISIBLE"));
        assert!(worker_hydration.contains(&format!(
            "[board#{active_dec_id} coordinator] ACTIVE_DECISION_OBS_VISIBLE"
        )));
        assert!(!worker_hydration.contains("SUPERSEDED_CONTRACT_MUST_BE_FILTERED"));
        assert!(!worker_hydration.contains("DISABLED_TASK_POST_MUST_BE_FILTERED"));

        // Post-watermark tail message and recall hint survive intact; pre-watermark message is absent.
        assert!(worker_hydration.contains("胶囊后新增对话："));
        assert!(worker_hydration.contains("LATEST_POST_WATERMARK_INSTRUCTION"));
        assert!(!worker_hydration.contains("水印前旧对话，不得出现在水合尾部"));
        assert!(worker_hydration.contains("context_search / context_read"));

        // Coordinator hydration keeps Normal capsule budget and omits post-watermark messages.
        let coord_hydration = coordinator_hydration_prompt_section(&st, rid, &root)?;
        assert!(coord_hydration.chars().count() > WORKER_HYDRATION_MAX_CHARS);
        assert!(!coord_hydration.contains("胶囊后新增对话："));
        assert!(coord_hydration.contains("CRITICAL_CONSTRAINT_MUST_SURVIVE"));

        Ok(())
    }

    #[test]
    fn worker_legacy_hydration_without_capsule_also_stays_within_4000_chars() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir)?;
        git(&repo_dir, &["init", "-b", "main"])?;
        git(&repo_dir, &["config", "user.name", "Test"])?;
        git(&repo_dir, &["config", "user.email", "test@example.com"])?;
        fs::write(repo_dir.join("base.txt"), "base\n")?;
        git(&repo_dir, &["add", "."])?;
        git(&repo_dir, &["commit", "-m", "base"])?;
        let base = git(&repo_dir, &["rev-parse", "HEAD"])?;
        let root = git(&repo_dir, &["rev-parse", "--show-toplevel"])?;

        let st = State::open(&tmp.path().join("state"))?;
        let rid = "s-worker-legacy-budget";
        let limits = repo::board::BoardCircuitLimits::default();

        st.write(&root, |db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,handoff_from_pc)
                 VALUES(?1,?2,'无胶囊超长遗留水合测试','running',1,'main',?3,'pc-legacy')",
                params![rid, &root, &base],
            )?;
            for i in 0..4 {
                repo::board::create_post(
                    db,
                    &repo::board::BoardPostInput {
                        requirement: rid.into(),
                        rev: Some(1),
                        author_kind: repo::board::BoardAuthorKind::Coordinator,
                        author_task_id: None,
                        author_key: "coordinator".into(),
                        author_attempt: None,
                        kind: repo::board::BoardPostKind::Contract,
                        body: format!("LEGACY_CONTRACT_{i} {}", "契约细则".repeat(260)),
                        mentions: vec![],
                        reply_to: None,
                        supersedes: None,
                        pinned: true,
                    },
                    &limits,
                )?;
            }
            for i in 0..4 {
                db.execute(
                    "INSERT INTO messages(requirement,role,content) VALUES(?1,'user',?2)",
                    params![rid, format!("旧消息 #{i} {}", "正文".repeat(300))],
                )?;
            }
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','LEGACY_LATEST_TAIL_MESSAGE')",
                [rid],
            )?;
            Ok(())
        })?;

        let worker_hydration = hydration_prompt_section(&st, rid, &root)?;
        assert!(worker_hydration.chars().count() <= WORKER_HYDRATION_MAX_CHARS);
        assert!(worker_hydration.contains("LEGACY_CONTRACT_0"));
        assert!(worker_hydration.contains("LEGACY_LATEST_TAIL_MESSAGE"));
        Ok(())
    }
}
