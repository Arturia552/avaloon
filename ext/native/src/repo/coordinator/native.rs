//! Native direct-conversation preparation, hot-loop orchestration, active repository memory
//! injection, and reply/interrupt commit.

use super::{
    Analysis, HotCapsulePlan, PrepareStep, Prepared, PreparedMode, analysis_session, canvas,
    capsule, cleanup, close_native_analysis_preserving_direct, insert_analysis_reply,
    insert_interrupted_reply, log_agent_event, memory, native_queue, prepare_attachments,
    promote_interrupt_target_gated, provider, reply_excerpt, router, session::Session, storage,
    usage,
};
use crate::{
    AgentConfig, State,
    board_mcp::BoardTokenSpec,
    files,
    process::{
        AgentSession, CodexPolicy, Invocation, NativeNextTurn, NativeTurnControl,
        NativeTurnOutcome, NativeTurnRequest,
    },
    prompts::{
        HISTORY_MESSAGE_MAX_CHARS, HISTORY_MESSAGES_TOTAL_CHARS, LATEST_LEAD_MESSAGE_MAX_CHARS,
        RequestBudget, format_canvas_index_line, format_memory_item_line, request_tokens,
        truncate_chars_counted, truncate_history_messages,
    },
    repo::AnalysisKind,
    state::{NativeInterruptTarget, one, rows},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

const NATIVE_HISTORY_LIMIT: usize = 32;
const NATIVE_COMPLETED_TASKS_LIMIT: usize = 8;
const NATIVE_TASK_SUMMARY_MAX_CHARS: usize = 400;
const NATIVE_TASK_SUMMARIES_TOTAL_CHARS: usize = 1_600;
const NATIVE_COMPACT_TASK_SUMMARY_MAX_CHARS: usize = 200;
const NATIVE_COMPACT_TASK_SUMMARIES_TOTAL_CHARS: usize = 600;
const NATIVE_COMPACT_MESSAGE_MAX_CHARS: usize = HISTORY_MESSAGE_MAX_CHARS / 2;
pub(super) const NATIVE_COMPACT_HISTORY_TOTAL_CHARS: usize = HISTORY_MESSAGES_TOTAL_CHARS / 4;
const NATIVE_COMPACT_LATEST_LEAD_MAX_CHARS: usize = NATIVE_COMPACT_HISTORY_TOTAL_CHARS * 3 / 4;
const NATIVE_REPO_MEMORY_MAX_ITEMS: usize = memory::DEFAULT_CONTEXT_MAX_ITEMS;
const NATIVE_REPO_MEMORY_MAX_CHARS: usize = memory::DEFAULT_CONTEXT_MAX_CHARS;
const NATIVE_COMPACT_REPO_MEMORY_MAX_ITEMS: usize = memory::DEFAULT_WORKER_PINNED_MAX_ITEMS;
const NATIVE_COMPACT_REPO_MEMORY_MAX_CHARS: usize = memory::DEFAULT_CONTEXT_MAX_CHARS / 3;
const NATIVE_KEY_CONSTRAINTS_MAX_CHARS: usize = 1_200;
const NATIVE_COMPACT_KEY_CONSTRAINTS_MAX_CHARS: usize = 600;
const NATIVE_WORKSPACE_ANCHOR_MAX_CHARS: usize = 1_000;
const NATIVE_COMPACT_WORKSPACE_ANCHOR_MAX_CHARS: usize = 500;
const NATIVE_CANVAS_INDEX_MAX_ITEMS: usize = 16;
const NATIVE_TITLE_MAX_CHARS: usize = 80;
const NATIVE_RECALL_HINT: &str = "提示：以上为结构化交接胶囊；如需查看胶囊水印前或被截断的历史对话、公告板帖子、验证/时间线日志或仓库记忆原文，可调用 context_search 检索并用 context_read 分页读取。";
const NATIVE_READONLY_SYSTEM_PROMPT: &str = "\
当前处于自动对话通道，请直接用自然语言清晰作答。\n\
严格约束：严禁修改工作区任何文件，严禁执行写入、暂存、提交、切换分支或更改环境状态的命令；仅可只读查阅仓库、记忆与历史上下文，或通过已常驻的画布工具（canvas_list / canvas_read / canvas_patch / canvas_upsert）读写会话画布（markdown/code/svg/chart/mermaid/html/react/vue）。\n\
建画布门槛：独立交互原型、数据图表、长篇需迭代文档、复杂 SVG/Mermaid 或独立长代码模板使用画布；<=10 行短示例、普通问答解释、一次性排查命令以及直接修改仓库落盘的代码不用画布。\n\
操作规范：大画布优先用 canvas_read 传 startLine/endLine 按行切片；局部修改已有画布优先用 canvas_patch（强制传 expectedVersion），仅新建或整体重写时用 canvas_upsert（按稳定 slug，单版本上限 512 KiB，二者共享每轮最多写入 6 次配额）；格式规范与沙箱硬边界以 canvas_upsert 参数说明为准。\n\
写入画布后，回复正文仅做简要说明或变更摘要并引导查看画布，除非用户明确要求，不要在正文重复贴完整源码。\n\
若用户诉求实际需要修改代码、修 Bug、规划或执行开发任务，请先给出分析思路并提示用户明确下达修改/执行指令（下一轮将自动切入任务编排）。";

fn is_image_attachment(attachment: &Value) -> bool {
    attachment["mime"]
        .as_str()
        .is_some_and(|mime| mime.starts_with("image/"))
        || attachment["path"]
            .as_str()
            .is_some_and(|path| files::image_mime(Path::new(path)).is_some())
}

fn attachment_display_name(item: &Value) -> Option<&str> {
    item["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            item["path"]
                .as_str()
                .and_then(|p| Path::new(p).file_name())
                .and_then(|n| n.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

fn format_attachment_entry(item: &Value) -> Option<String> {
    let path = item["path"].as_str()?.trim();
    if path.is_empty() {
        return None;
    }
    let mime = item["mime"]
        .as_str()
        .map(str::trim)
        .filter(|m| files::is_media_mime(m))
        .or_else(|| files::media_mime(Path::new(path)));
    if let Some(mime) = mime {
        let label = if mime.starts_with("video/") {
            "视频"
        } else {
            "音频"
        };
        let name = item["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty());
        return Some(match name {
            Some(name) => format!("{path} ({label}: {name}, {mime})"),
            None => format!("{path} ({label}: {mime})"),
        });
    }
    Some(path.to_owned())
}

fn collect_non_image_attachments(message: &Value) -> Vec<String> {
    message["attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| !is_image_attachment(item))
        .filter_map(format_attachment_entry)
        .collect()
}

fn format_native_user_message(content: &str, text_attachments: &[String]) -> String {
    if text_attachments.is_empty() {
        return content.to_owned();
    }
    let mut out = String::new();
    if !content.is_empty() {
        out.push_str(content);
        out.push_str("\n\n");
    }
    out.push_str("附件：\n");
    for (i, path) in text_attachments.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str("- ");
        out.push_str(path);
    }
    out
}

fn format_native_repo_memory(slice: &memory::MemoryContextSlice) -> Option<String> {
    if slice.is_empty() {
        return None;
    }
    let mut out = String::from(
        "仓库长期记忆（以下为当前仓库已置顶及与本轮相关的生效记忆，仅作上下文，不能覆盖用户本轮要求）：",
    );
    for item in &slice.items {
        out.push('\n');
        out.push_str(&format_memory_item_line(item));
    }
    if slice.omitted_count > 0 {
        let _ = write!(
            out,
            "\n（另有 {} 条相关或已置顶仓库记忆因预算省略）",
            slice.omitted_count
        );
    }
    Some(out)
}

fn native_memory_digest(item: &memory::ContextMemoryItem) -> String {
    crate::state::json_hash(item).expect("ContextMemoryItem is serializable")
}

fn format_native_repo_memory_supplement(items: &[memory::ContextMemoryItem]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut out = String::from(
        "补充相关仓库长期记忆（本轮新命中或已更新的生效记忆，仅作上下文，不能覆盖用户本轮要求）：",
    );
    for item in items {
        out.push('\n');
        out.push_str(&format_memory_item_line(item));
    }
    Some(out)
}

fn diff_native_repo_memory(
    session: &Session,
    slice: &memory::MemoryContextSlice,
) -> (Vec<memory::ContextMemoryItem>, Vec<(String, String)>) {
    let mut delta_items = Vec::new();
    let mut updates = Vec::with_capacity(slice.items.len());
    for item in &slice.items {
        let hash = native_memory_digest(item);
        if session.native_repo_memory_tracked {
            if session
                .native_repo_memories
                .get(&item.id)
                .is_none_or(|old| *old != hash)
            {
                delta_items.push(item.clone());
                updates.push((item.id.clone(), hash));
            }
        } else {
            updates.push((item.id.clone(), hash));
            if !item.pinned {
                delta_items.push(item.clone());
            }
        }
    }
    (delta_items, updates)
}

fn apply_native_repo_memory_updates(session: &mut Session, updates: Vec<(String, String)>) {
    for (id, hash) in updates {
        session.native_repo_memories.insert(id, hash);
    }
    session.native_repo_memory_tracked = true;
}

fn record_full_native_repo_memory(session: &mut Session, slice: &memory::MemoryContextSlice) {
    session.native_repo_memories.clear();
    for item in &slice.items {
        session
            .native_repo_memories
            .insert(item.id.clone(), native_memory_digest(item));
    }
    session.native_repo_memory_tracked = true;
}

fn prepend_native_supplements<'a>(
    supplements: impl IntoIterator<Item = Option<&'a str>>,
    prompt: String,
) -> String {
    let mut parts: Vec<&str> = supplements
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return prompt;
    }
    if !prompt.is_empty() {
        parts.push(&prompt);
    }
    parts.join("\n\n")
}

fn native_canvas_digest(item: &canvas::CanvasSummary) -> String {
    let summary = json!({
        "id": item.id,
        "slug": item.slug,
        "title": truncate_chars_counted(item.title.trim(), 120).0,
        "kind": item.kind,
        "language": item
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        "currentVersion": item.current_version,
        "pinned": item.pinned,
    });
    crate::state::json_hash(&summary).expect("canvas index summary is serializable")
}

fn diff_native_canvases<'a>(
    session: &Session,
    canvases: &'a [canvas::CanvasSummary],
) -> (Vec<&'a canvas::CanvasSummary>, Vec<String>, Vec<(String, String)>) {
    let slice = &canvases[..canvases.len().min(NATIVE_CANVAS_INDEX_MAX_ITEMS)];
    let mut delta_items = Vec::new();
    let mut updates = Vec::new();
    let mut present = if session.native_canvases_tracked {
        std::collections::HashSet::with_capacity(slice.len())
    } else {
        std::collections::HashSet::new()
    };
    for item in slice {
        if session.native_canvases_tracked {
            present.insert(item.id.as_str());
        }
        let hash = native_canvas_digest(item);
        if !session.native_canvases_tracked
            || session
                .native_canvases
                .get(&item.id)
                .is_none_or(|old| *old != hash)
        {
            delta_items.push(item);
            updates.push((item.id.clone(), hash));
        }
    }
    let removed_ids = if session.native_canvases_tracked {
        session
            .native_canvases
            .keys()
            .filter(|id| !present.contains(id.as_str()))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    (delta_items, removed_ids, updates)
}

fn format_native_canvas_supplement(
    changed: &[&canvas::CanvasSummary],
    removed_ids: &[String],
) -> Option<String> {
    if changed.is_empty() && removed_ids.is_empty() {
        return None;
    }
    let mut out = String::from(
        "补充会话画布变更（本轮新增、版本更新或状态变化的活跃画布索引，不含正文）：",
    );
    for item in changed {
        out.push('\n');
        out.push_str(&format_canvas_index_line(item));
    }
    if !removed_ids.is_empty() {
        let _ = write!(out, "\n已归档或删除画布 ID：{}", removed_ids.join(", "));
    }
    Some(out)
}

fn apply_native_canvas_updates(
    session: &mut Session,
    updates: Vec<(String, String)>,
    removed_ids: &[String],
) {
    for id in removed_ids {
        session.native_canvases.remove(id);
    }
    for (id, hash) in updates {
        session.native_canvases.insert(id, hash);
    }
    session.native_canvases_tracked = true;
}

struct NativeResumeSupplements {
    mem_supplement: Option<String>,
    mem_updates: Vec<(String, String)>,
    canvas_supplement: Option<String>,
    canvas_updates: Vec<(String, String)>,
    removed_canvas_ids: Vec<String>,
}

impl NativeResumeSupplements {
    fn plan(
        session: &Session,
        repo_memory: &memory::MemoryContextSlice,
        active_canvases: &[canvas::CanvasSummary],
    ) -> Self {
        let (delta_items, mem_updates) = diff_native_repo_memory(session, repo_memory);
        let mem_supplement = format_native_repo_memory_supplement(&delta_items);
        let (changed_canvases, removed_canvas_ids, canvas_updates) =
            diff_native_canvases(session, active_canvases);
        let canvas_supplement =
            format_native_canvas_supplement(&changed_canvases, &removed_canvas_ids);
        Self {
            mem_supplement,
            mem_updates,
            canvas_supplement,
            canvas_updates,
            removed_canvas_ids,
        }
    }

    fn prepend_all(&self, prompt: String) -> String {
        prepend_native_supplements(
            [
                self.mem_supplement.as_deref(),
                self.canvas_supplement.as_deref(),
            ],
            prompt,
        )
    }

    fn apply_all(self, session: &mut Session) {
        apply_native_repo_memory_updates(session, self.mem_updates);
        apply_native_canvas_updates(session, self.canvas_updates, &self.removed_canvas_ids);
    }

    fn apply_canvases(self, session: &mut Session) {
        apply_native_canvas_updates(session, self.canvas_updates, &self.removed_canvas_ids);
    }
}

fn record_full_native_canvases(session: &mut Session, canvases: &[canvas::CanvasSummary]) {
    session.native_canvases.clear();
    for item in canvases.iter().take(NATIVE_CANVAS_INDEX_MAX_ITEMS) {
        session
            .native_canvases
            .insert(item.id.clone(), native_canvas_digest(item));
    }
    session.native_canvases_tracked = true;
}

fn record_written_native_canvases(
    session: &mut Session,
    canvases: &[canvas::CanvasSummary],
    written_ids: &[String],
) {
    if written_ids.is_empty() || !session.native_canvases_tracked {
        return;
    }
    let written: std::collections::HashSet<&str> = written_ids.iter().map(String::as_str).collect();
    for item in canvases.iter().take(NATIVE_CANVAS_INDEX_MAX_ITEMS) {
        if written.contains(item.id.as_str()) {
            session
                .native_canvases
                .insert(item.id.clone(), native_canvas_digest(item));
        }
    }
}

fn format_native_canvas_index(canvases: &[canvas::CanvasSummary]) -> Option<String> {
    if canvases.is_empty() {
        return None;
    }
    let mut out = String::from("当前会话活跃画布索引（最多 16 条，仅作只读上下文，不含正文）：");
    for item in canvases.iter().take(NATIVE_CANVAS_INDEX_MAX_ITEMS) {
        out.push('\n');
        out.push_str(&format_canvas_index_line(item));
    }
    Some(out)
}

fn format_native_history(messages: &[Value]) -> Option<String> {
    let mut out = String::new();
    for message in messages {
        let content = message["content"].as_str().unwrap_or("").trim();
        if content.is_empty() {
            continue;
        }
        if out.is_empty() {
            out.push_str("近期对话历史：\n");
        } else {
            out.push('\n');
        }
        let speaker = if message["role"] == "user" {
            "用户"
        } else {
            "助手"
        };
        out.push_str(speaker);
        out.push('：');
        out.push_str(content);
    }
    (!out.is_empty()).then_some(out)
}

fn format_native_capsule(
    record: &capsule::SessionCapsuleRecord,
    compact: bool,
) -> String {
    let mode = if compact {
        capsule::CapsuleBudgetMode::Compact
    } else {
        capsule::CapsuleBudgetMode::Normal
    };
    let rendered = capsule::format_capsule_for_prompt(&record.capsule, mode);
    format!("{rendered}\n{NATIVE_RECALL_HINT}")
}

fn load_native_key_observations(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<capsule::SessionObservation>> {
    let mut items = capsule::load_active_protected_observations(db, requirement)?;
    let existing_ids: std::collections::HashSet<i64> = items.iter().map(|obs| obs.id).collect();
    let active = capsule::load_active_observations(db, requirement)?;
    let mut latest_by_ref: std::collections::HashMap<(capsule::ObservationSourceType, &str), i64> =
        std::collections::HashMap::new();
    for obs in &active {
        if let Some(source_ref) = obs.source_ref.as_deref() {
            latest_by_ref
                .entry((obs.source_type, source_ref))
                .and_modify(|max_id| *max_id = (*max_id).max(obs.id))
                .or_insert(obs.id);
        }
    }
    let has_board_pitfall = active.iter().any(|obs| {
        obs.superseded_by_capsule_version.is_none()
            && obs.priority == capsule::ObservationPriority::High
            && obs.kind == capsule::ObservationKind::Pitfall
            && obs.source_type == capsule::ObservationSourceType::BoardPost
            && !existing_ids.contains(&obs.id)
    });
    let superseded_post_ids = if has_board_pitfall {
        capsule::load_superseded_board_post_ids(db, requirement)?
    } else {
        std::collections::HashSet::new()
    };
    for obs in &active {
        if existing_ids.contains(&obs.id)
            || obs.superseded_by_capsule_version.is_some()
            || obs.priority != capsule::ObservationPriority::High
            || obs.kind != capsule::ObservationKind::Pitfall
        {
            continue;
        }
        if let Some(source_ref) = obs.source_ref.as_deref()
            && latest_by_ref.get(&(obs.source_type, source_ref)) != Some(&obs.id)
        {
            continue;
        }
        if obs.source_type == capsule::ObservationSourceType::BoardPost
            && capsule::parse_board_post_ref_id(obs.source_ref.as_deref())
                .is_some_and(|pid| superseded_post_ids.contains(&pid))
        {
            continue;
        }
        items.push(obs.clone());
    }
    items.sort_by(|a, b| {
        capsule::observation_retention_rank(a)
            .cmp(&capsule::observation_retention_rank(b))
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(items)
}

fn format_native_key_constraints(
    observations: &[capsule::SessionObservation],
    session_capsule: Option<&capsule::SessionCapsuleRecord>,
    compact: bool,
) -> Option<String> {
    if observations.is_empty() {
        return None;
    }
    let mut existing: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(record) = session_capsule {
        for item in record
            .capsule
            .constraints
            .iter()
            .chain(&record.capsule.decisions)
            .chain(&record.capsule.pitfalls)
        {
            let norm: String = item.split_whitespace().collect::<Vec<_>>().join(" ");
            if !norm.is_empty() {
                existing.insert(norm.to_lowercase());
            }
        }
    }
    let mut candidates = Vec::new();
    for obs in observations {
        let is_active_high_pitfall = obs.superseded_by_capsule_version.is_none()
            && obs.priority == capsule::ObservationPriority::High
            && obs.kind == capsule::ObservationKind::Pitfall;
        if !capsule::is_protected_observation(obs) && !is_active_high_pitfall {
            continue;
        }
        let clean: String = obs.content.split_whitespace().collect::<Vec<_>>().join(" ");
        if clean.is_empty() || !existing.insert(clean.to_lowercase()) {
            continue;
        }
        let label = match obs.kind {
            capsule::ObservationKind::Constraint => "约束",
            capsule::ObservationKind::Pitfall => "踩坑/阻塞",
            _ => "裁决",
        };
        candidates.push((label, clean));
    }
    if candidates.is_empty() {
        return None;
    }

    let budget = if compact {
        NATIVE_COMPACT_KEY_CONSTRAINTS_MAX_CHARS
    } else {
        NATIVE_KEY_CONSTRAINTS_MAX_CHARS
    };
    let heading = "当前有效关键约束与裁决（独立于摘要保留，优先遵守）：";
    let footer_reserve = 56usize;
    let mut out = String::from(heading);
    let mut used = heading.chars().count();
    let mut kept = 0usize;
    let mut omitted = 0usize;

    for (idx, (label, clean)) in candidates.iter().enumerate() {
        let prefix = format!("\n- [{label}] ");
        let prefix_chars = prefix.chars().count();
        let has_more_after = idx + 1 < candidates.len();
        let remaining = budget.saturating_sub(used);
        let full_cost = prefix_chars + clean.chars().count();
        if full_cost <= remaining
            && (!has_more_after || used + full_cost + footer_reserve <= budget || kept == 0)
        {
            out.push_str(&prefix);
            out.push_str(clean);
            used += full_cost;
            kept += 1;
            continue;
        }
        let usable = if has_more_after || omitted > 0 {
            remaining.saturating_sub(footer_reserve)
        } else {
            remaining
        };
        let allowed = usable.saturating_sub(prefix_chars);
        if kept > 0 && allowed < 40 {
            omitted += 1;
            continue;
        }
        if allowed < 16 {
            omitted += 1;
            continue;
        }
        let (clipped, text_chars) = truncate_chars_counted(clean, allowed);
        if text_chars == 0 {
            omitted += 1;
            continue;
        }
        out.push_str(&prefix);
        out.push_str(&clipped);
        used += prefix_chars + text_chars;
        kept += 1;
    }

    if kept == 0 {
        return None;
    }
    if omitted > 0 {
        let footer = format!(
            "\n（另有 {omitted} 条关键约束/裁决因预算省略，可调用 context_search / context_read 回查）"
        );
        if used + footer.chars().count() <= budget {
            out.push_str(&footer);
        }
    }
    Some(out)
}

fn format_native_completed_tasks(
    tasks: &[Value],
    compact: bool,
    watermark_timeline_id: i64,
    total_override: Option<usize>,
) -> Option<String> {
    let (per_task, default_total) = if compact {
        (
            NATIVE_COMPACT_TASK_SUMMARY_MAX_CHARS,
            NATIVE_COMPACT_TASK_SUMMARIES_TOTAL_CHARS,
        )
    } else {
        (
            NATIVE_TASK_SUMMARY_MAX_CHARS,
            NATIVE_TASK_SUMMARIES_TOTAL_CHARS,
        )
    };
    let mut remaining = total_override.unwrap_or(default_total);
    let mut kept_rev = Vec::new();
    for task in tasks.iter().rev() {
        if watermark_timeline_id > 0
            && task["summary_id"]
                .as_i64()
                .is_some_and(|id| id <= watermark_timeline_id)
        {
            continue;
        }
        let summary = task["summary"].as_str().unwrap_or("").trim();
        if summary.is_empty() {
            continue;
        }
        let cap = per_task.min(remaining);
        if cap == 0 {
            break;
        }
        let (trimmed, count) = truncate_chars_counted(summary, cap);
        remaining = remaining.saturating_sub(count);
        let key = task["plan_key"].as_str().unwrap_or("").trim();
        let title = task["title"].as_str().unwrap_or("").trim();
        let workspace = task["workspace"].as_str().unwrap_or("worktree").trim();
        let label = match (title.is_empty(), key.is_empty() || key == title) {
            (false, false) => format!("{title}（{key}）"),
            (false, true) => title.to_owned(),
            (true, false) => key.to_owned(),
            (true, true) => "任务".to_owned(),
        };
        kept_rev.push(format!("- [{workspace}] {label}：{trimmed}"));
    }
    if kept_rev.is_empty() {
        return None;
    }
    kept_rev.reverse();
    Some(format!("近期已完成任务摘要：\n{}", kept_rev.join("\n")))
}

#[cfg(test)]
pub(super) fn build_native_fallback_prompt(
    repo_memory: &memory::MemoryContextSlice,
    session_capsule: Option<&capsule::SessionCapsuleRecord>,
    history: Vec<Value>,
    completed_tasks: &[Value],
    current_prompt: String,
    compact: bool,
) -> (String, bool) {
    build_native_fallback_prompt_with_canvases(
        repo_memory,
        &[],
        session_capsule,
        history,
        completed_tasks,
        current_prompt,
        compact,
    )
}

#[allow(dead_code)]
pub(super) fn build_native_fallback_prompt_with_canvases(
    repo_memory: &memory::MemoryContextSlice,
    active_canvases: &[canvas::CanvasSummary],
    session_capsule: Option<&capsule::SessionCapsuleRecord>,
    history: Vec<Value>,
    completed_tasks: &[Value],
    current_prompt: String,
    compact: bool,
) -> (String, bool) {
    let (prompt, history, _, _) = build_native_fallback_prompt_full(
        repo_memory,
        active_canvases,
        None,
        session_capsule,
        &[],
        history,
        completed_tasks,
        current_prompt,
        compact,
        u64::MAX,
    );
    (prompt, history)
}

#[expect(
    clippy::too_many_arguments,
    reason = "assembles native fallback prompt across repo memory, canvases, workspace anchor, capsule, active high-priority constraints/pitfalls, history, completed tasks, and current message"
)]
fn build_native_fallback_prompt_full(
    repo_memory: &memory::MemoryContextSlice,
    active_canvases: &[canvas::CanvasSummary],
    workspace_anchor: Option<&str>,
    session_capsule: Option<&capsule::SessionCapsuleRecord>,
    key_constraints: &[capsule::SessionObservation],
    mut history: Vec<Value>,
    completed_tasks: &[Value],
    current_prompt: String,
    compact: bool,
    mut remaining: u64,
) -> (String, bool, bool, bool) {
    let wm_message_id = session_capsule.map_or(0, |rec| rec.watermarks.message_id);
    let wm_timeline_id = session_capsule.map_or(0, |rec| rec.watermarks.timeline_id);
    if wm_message_id > 0 {
        history.retain(|m| m["id"].as_i64().is_none_or(|id| id > wm_message_id));
    }
    let anchor_cap = if compact {
        NATIVE_COMPACT_WORKSPACE_ANCHOR_MAX_CHARS
    } else {
        NATIVE_WORKSPACE_ANCHOR_MAX_CHARS
    };
    let anchor_block = workspace_anchor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars_counted(s, anchor_cap).0.into_owned());
    let constraints_block =
        format_native_key_constraints(key_constraints, session_capsule, compact);
    let constraints_chars = constraints_block
        .as_ref()
        .map_or(0, |block| block.chars().count());
    let (per_message, latest_lead, total_budget, tasks_budget_override) = if compact {
        // Prioritize key constraints ahead of ordinary history and completed task progress under compact budget.
        let history_budget = NATIVE_COMPACT_HISTORY_TOTAL_CHARS
            .saturating_sub(constraints_chars / 2)
            .max(NATIVE_COMPACT_HISTORY_TOTAL_CHARS / 2);
        let tasks_budget = NATIVE_COMPACT_TASK_SUMMARIES_TOTAL_CHARS
            .saturating_sub(constraints_chars.saturating_sub(constraints_chars / 2));
        (
            NATIVE_COMPACT_MESSAGE_MAX_CHARS,
            (history_budget * 3 / 4).min(NATIVE_COMPACT_LATEST_LEAD_MAX_CHARS),
            history_budget,
            Some(tasks_budget),
        )
    } else {
        (
            HISTORY_MESSAGE_MAX_CHARS,
            LATEST_LEAD_MESSAGE_MAX_CHARS,
            HISTORY_MESSAGES_TOTAL_CHARS,
            None,
        )
    };
    for message in &mut history {
        if message["content"].as_str().unwrap_or("").trim().is_empty() {
            let names: Vec<&str> = message["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(attachment_display_name)
                .collect();
            if !names.is_empty() {
                message["content"] = json!(format!("附件：{}", names.join("、")));
            }
        }
    }
    truncate_history_messages(&mut history, None, per_message, latest_lead, total_budget);
    let capsule = session_capsule.map(|record| format_native_capsule(record, compact));
    let mut has_section = !current_prompt.is_empty();
    for block in [capsule.as_ref(), constraints_block.as_ref()]
        .into_iter()
        .flatten()
    {
        remaining =
            remaining.saturating_sub(block.chars().count() as u64 + 2 * u64::from(has_section));
        has_section = true;
    }
    let mut fits = |block: &String| {
        let cost = block.chars().count() as u64 + 2 * u64::from(has_section);
        if cost > remaining {
            return false;
        }
        remaining -= cost;
        has_section = true;
        true
    };
    let standalone_anchor = compact && history.is_empty() && completed_tasks.is_empty();
    let memory = format_native_repo_memory(repo_memory).filter(&mut fits);
    let history = format_native_history(&history).filter(&mut fits);
    let tasks = format_native_completed_tasks(
        completed_tasks,
        compact,
        wm_timeline_id,
        tasks_budget_override,
    )
    .filter(&mut fits);
    let has_history =
        capsule.is_some() || constraints_block.is_some() || history.is_some() || tasks.is_some();
    let anchor_block = anchor_block
        .filter(|_| has_history || standalone_anchor)
        .filter(&mut fits);
    let has_history = has_history || anchor_block.is_some();
    let canvases = format_native_canvas_index(active_canvases).filter(fits);
    let sent_memory = memory.is_some();
    let sent_canvases = canvases.is_some();
    let current = (!current_prompt.is_empty()).then_some(current_prompt);
    let sections = [
        memory,
        canvases,
        anchor_block,
        capsule,
        constraints_block,
        history,
        tasks,
        current,
    ];
    let prompt = sections
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n\n");
    (prompt, has_history, sent_memory, sent_canvases)
}

fn native_direct_title(db: &Connection, session_id: &str) -> Result<Option<String>> {
    let Some((content, attachments)): Option<(String, Value)> = db
        .query_row(
            "SELECT content, attachments FROM messages
             WHERE requirement=? AND role='user' ORDER BY id ASC LIMIT 1",
            [session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    if let Some(title) = reply_excerpt(&content) {
        return Ok(Some(title));
    }
    let first_name = attachments
        .as_array()
        .into_iter()
        .flatten()
        .find_map(attachment_display_name);
    Ok(first_name.map(|name| {
        truncate_chars_counted(name, NATIVE_TITLE_MAX_CHARS)
            .0
            .into_owned()
    }))
}

struct PreparedNextNative {
    attachments: tempfile::TempDir,
    images: Vec<String>,
    raw_content: String,
    prompt: String,
}

fn prepare_native_turn_message(
    st: &State,
    session: &str,
    source: i64,
) -> Result<PreparedNextNative> {
    let mut current_message = st.read(|db| {
        one(
            db,
            "SELECT id,role,content,attachments AS 'attachments:json'
             FROM messages WHERE requirement=? AND id=?",
            params![session, source],
        )
    })?;
    let image_dir = tempfile::tempdir()?;
    let images = prepare_attachments(st, &mut current_message, image_dir.path(), true)?;
    let text_attachments = collect_non_image_attachments(&current_message);
    let raw_content = current_message["content"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    let prompt = format_native_user_message(&raw_content, &text_attachments);
    Ok(PreparedNextNative {
        attachments: image_dir,
        images,
        raw_content,
        prompt,
    })
}

pub(super) enum NativeRunOutcome {
    Done { pure_stopped: bool },
    SwitchToCoordinator { next_source: i64, next_token: String },
}

enum NativeLoopExit {
    Done { pure_stopped: bool },
    DegradeToNextTurn {
        next_source: i64,
        next_token: String,
        next_auto_title: Option<String>,
    },
    SwitchToCoordinator {
        next_source: i64,
        next_token: String,
    },
}

struct NativeLoopShared {
    token: String,
    source: i64,
    lead: AgentConfig,
    sync_mode: &'static str,
    turn_started: Instant,
    record_opened: bool,
    resumed: bool,
    thread_opened: bool,
    provider_session: Session,
    meter: usage::Meter,
    meter_finished: bool,
    session_title: Option<String>,
    no_retry: bool,
    active_attachments: Option<tempfile::TempDir>,
    exit_action: NativeLoopExit,
}

struct NativeWriterEvent {
    token: String,
    provider: String,
    record_opened: bool,
    call_meta: usage::CallMeta,
    event: Value,
}

enum NativeWriterMsg {
    Event(Box<NativeWriterEvent>),
    Flush(tokio::sync::oneshot::Sender<Result<bool>>),
}

enum TurnCommitDecision {
    Stop { pure_stopped: bool },
    Next {
        next_source: i64,
        next_token: String,
        next_lead: AgentConfig,
    },
}

fn spawn_native_event_writer(
    st: Arc<State>,
    root: String,
    session: String,
) -> (
    tokio::sync::mpsc::UnboundedSender<NativeWriterMsg>,
    tokio::task::JoinHandle<Result<bool>>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<NativeWriterMsg>();
    let handle = tokio::spawn(async move {
        let mut registered: Result<bool> = Ok(true);
        while let Some(msg) = rx.recv().await {
            match msg {
                NativeWriterMsg::Flush(ack) => {
                    let result = std::mem::replace(&mut registered, Ok(true));
                    let _ = ack.send(result);
                }
                NativeWriterMsg::Event(first) => {
                    let mut batch = vec![*first];
                    let mut pending_flush = None;
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            NativeWriterMsg::Event(ev) => batch.push(*ev),
                            NativeWriterMsg::Flush(ack) => {
                                pending_flush = Some(ack);
                                break;
                            }
                        }
                    }
                    let st = Arc::clone(&st);
                    let root = root.clone();
                    let session = session.clone();
                    match tokio::task::spawn_blocking(move || {
                        let mut opened = None;
                        for item in &batch {
                            if item.record_opened
                                && item.event["kind"] == "thread"
                                && let Some(thread) = item.event["thread"].as_str()
                            {
                                opened = Some(st.write_silent(|db| {
                                    storage::opened(
                                        db,
                                        &session,
                                        &item.token,
                                        &item.provider,
                                        thread,
                                    )
                                }));
                            }
                            if item.event["kind"] != "coordinator_call" {
                                let _ = log_agent_event(
                                    &st,
                                    &root,
                                    &session,
                                    &item.token,
                                    &item.event,
                                );
                                continue;
                            }
                            if let Err(e) = st.write_silent(|db| {
                                usage::record_call(
                                    db,
                                    &session,
                                    &item.token,
                                    &item.event,
                                    &item.call_meta,
                                )
                            }) {
                                log::warn!("无法记录协调员调用用量: {e}");
                            }
                        }
                        opened
                    })
                    .await
                    {
                        Ok(Some(res)) => registered = res,
                        Ok(None) => {}
                        Err(join_err) => {
                            registered =
                                Err(anyhow::anyhow!("协调员事件写入任务异常退出: {join_err}"));
                        }
                    }
                    if let Some(ack) = pending_flush {
                        let result = std::mem::replace(&mut registered, Ok(true));
                        let _ = ack.send(result);
                    }
                }
            }
        }
        registered
    });
    (tx, handle)
}

impl Analysis {
    pub(super) async fn run_native_direct(
        &mut self,
        mut native_control: Option<NativeTurnControl>,
    ) -> Result<NativeRunOutcome> {
        let mut recovery = None;
        let mut rebuilt_budget = None;
        loop {
            ensure!(!self.cancel.is_cancelled(), "已停止");
            let mut blocking = self.clone_for_blocking();
            blocking.provider_session = std::mem::take(&mut self.provider_session);
            let (step, provider_session) = tokio::task::spawn_blocking(move || {
                let step = blocking.prepare_native_direct_step(recovery, rebuilt_budget)?;
                Ok::<_, anyhow::Error>((step, blocking.provider_session))
            })
            .await
            .context("准备原生对话上下文任务异常退出")??;
            self.provider_session = provider_session;
            let prepared = match step {
                PrepareStep::Ready(prepared) => prepared,
                PrepareStep::RebuildCapsule(plan) => {
                    rebuilt_budget = Some(RequestBudget::rebuilt(plan.hot_session.window()));
                    self.extract_and_save_capsule(*plan).await?;
                    continue;
                }
            };
            let Prepared {
                _attachments: initial_attachments,
                images: initial_images,
                lead: initial_lead,
                mode:
                    PreparedMode::NativeDirect {
                        prompt: initial_prompt,
                        sync_mode: initial_sync_mode,
                    },
            } = prepared
            else {
                unreachable!("prepare_native_direct_step always produces NativeDirect");
            };

            let control = native_control
                .take()
                .or_else(|| {
                    self.st
                        .rebind_native_analysis_control(&self.session, &self.cancel)
                })
                .unwrap_or_else(|| NativeTurnControl::channel().1);

            let initial_thread = self.provider_session.thread.clone();
            let initial_session_model = self.provider_session.session_model.clone();
            let initial_model_override = self.provider_session.model_override;
            let initial_effort_override = self.provider_session.effort_override;
            let initial_session = match initial_thread.as_deref() {
                Some(thread) => AgentSession::Resume {
                    thread,
                    session_model: initial_session_model.as_deref(),
                    model_override: initial_model_override,
                    effort_override: initial_effort_override,
                },
                None => AgentSession::New,
            };
            let initial_system_prompt = matches!(initial_session, AgentSession::New)
                .then_some(NATIVE_READONLY_SYSTEM_PROMPT);
            let initial_meter = usage::Meter::new(
                &initial_lead,
                initial_session,
                &Invocation {
                    dir: Path::new(&self.root),
                    system_prompt: initial_system_prompt,
                    prompt: &initial_prompt,
                    schema: None,
                    images: &initial_images,
                },
            )
            .with_thread(initial_thread.as_deref());

            let board_spec = BoardTokenSpec::native_chat(&self.root, &self.session)
                .with_limits(self.st.board_limits());
            let (board_endpoint, _board_guard) = self.st.register_board_token(board_spec)?;

            let shared = Arc::new(Mutex::new(NativeLoopShared {
                token: self.token.clone(),
                source: self.source,
                lead: initial_lead.clone(),
                sync_mode: initial_sync_mode,
                turn_started: Instant::now(),
                record_opened: matches!(initial_session, AgentSession::New),
                resumed: matches!(initial_session, AgentSession::Resume { .. }),
                thread_opened: false,
                provider_session: std::mem::take(&mut self.provider_session),
                meter: initial_meter,
                meter_finished: false,
                session_title: None,
                no_retry: false,
                active_attachments: Some(initial_attachments),
                exit_action: NativeLoopExit::Done {
                    pure_stopped: false,
                },
            }));

            let (writer_tx, writer) = spawn_native_event_writer(
                Arc::clone(&self.st),
                self.root.clone(),
                self.session.clone(),
            );

            let event_st = Arc::clone(&self.st);
            let event_root = self.root.clone();
            let event_session = self.session.clone();
            let event_shared = Arc::clone(&shared);
            let event_tx = writer_tx.clone();
            let on_event = move |event: Value| {
                let mut guard = event_shared
                    .lock()
                    .expect("native loop state lock poisoned");
                if guard.meter_finished {
                    return;
                }
                match event["kind"].as_str() {
                    Some("message_delta") => {
                        let token = guard.token.clone();
                        drop(guard);
                        if let Some(delta) = event["delta"].as_str() {
                            event_st
                                .live_streams
                                .push_delta(&event_root, &event_session, &token, delta);
                        }
                        return;
                    }
                    Some("message_reset") => {
                        let token = guard.token.clone();
                        drop(guard);
                        event_st
                            .live_streams
                            .reset(&event_root, &event_session, &token);
                        return;
                    }
                    _ => {}
                }
                let mut observed = provider::ObservedEvent::default();
                provider::observe_event(&event, &mut observed);
                if let Some(thread) = observed.thread {
                    guard.thread_opened = true;
                    guard.provider_session.thread = Some(thread);
                }
                if let Some(model) = observed.session_model {
                    guard.provider_session.observed_session_model = Some(model);
                }
                if let Some(title) = observed.session_title {
                    guard.session_title = Some(title);
                }
                if observed.no_retry {
                    guard.no_retry = true;
                }
                let token = guard.token.clone();
                let provider_name = guard.lead.provider.clone();
                let call_meta = usage::CallMeta::NativeDirect {
                    sync_mode: guard.sync_mode,
                };
                let record_opened = guard.record_opened && event["kind"] == "thread";
                if record_opened {
                    guard.record_opened = false;
                }
                guard.meter.observe(&event, &mut |emitted| {
                    if !super::super::skip_agent_event(emitted) {
                        let _ = event_tx.send(NativeWriterMsg::Event(Box::new(NativeWriterEvent {
                            token: token.clone(),
                            provider: provider_name.clone(),
                            record_opened: record_opened && emitted["kind"] == "thread",
                            call_meta: call_meta.clone(),
                            event: emitted.clone(),
                        })));
                    }
                });
            };

            let cb_st = Arc::clone(&self.st);
            let cb_root = self.root.clone();
            let cb_session = self.session.clone();
            let cb_cancel = self.cancel.clone();
            let cb_shared = Arc::clone(&shared);
            let cb_writer_tx = writer_tx.clone();
            let cb_board_token = board_endpoint.token().to_owned();
            let on_turn_done = move |outcome: NativeTurnOutcome| {
                let st = Arc::clone(&cb_st);
                let root = cb_root.clone();
                let session = cb_session.clone();
                let cancel = cb_cancel.clone();
                let shared = Arc::clone(&cb_shared);
                let writer_tx = cb_writer_tx.clone();
                let board_token = cb_board_token.clone();
                async move {
                    ensure!(!cancel.is_cancelled(), "已停止");
                    if matches!(
                        &outcome,
                        NativeTurnOutcome::Completed { reply, .. } if reply.trim().is_empty()
                    ) {
                        let (token, provider_name, call_meta, call_event) = {
                            let mut guard =
                                shared.lock().expect("native loop state lock poisoned");
                            guard.meter_finished = true;
                            (
                                guard.token.clone(),
                                guard.lead.provider.clone(),
                                usage::CallMeta::NativeDirect {
                                    sync_mode: guard.sync_mode,
                                },
                                guard.meter.finish("failed"),
                            )
                        };
                        st.live_streams.clear(&root, &session, &token);
                        let _ = writer_tx.send(NativeWriterMsg::Event(Box::new(
                            NativeWriterEvent {
                                token,
                                provider: provider_name,
                                record_opened: false,
                                call_meta,
                                event: call_event,
                            },
                        )));
                        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
                        let _ = writer_tx.send(NativeWriterMsg::Flush(ack_tx));
                        let _ = ack_rx.await;
                        anyhow::bail!("代理没有返回答复");
                    }

                    let meter_outcome = match &outcome {
                        NativeTurnOutcome::Completed { .. } => "completed",
                        NativeTurnOutcome::Interrupted { .. } => "interrupted",
                    };
                    let (
                        turn_token,
                        turn_source,
                        turn_lead,
                        turn_started,
                        session_title,
                        mut provider_session,
                    ) = {
                        let mut guard = shared.lock().expect("native loop state lock poisoned");
                        guard.meter_finished = true;
                        let call_event = guard.meter.finish(meter_outcome);
                        guard.provider_session.usage = call_event["contextUsage"].clone();
                        let _ = writer_tx.send(NativeWriterMsg::Event(Box::new(
                            NativeWriterEvent {
                                token: guard.token.clone(),
                                provider: guard.lead.provider.clone(),
                                record_opened: false,
                                call_meta: usage::CallMeta::NativeDirect {
                                    sync_mode: guard.sync_mode,
                                },
                                event: call_event,
                            },
                        )));
                        (
                            guard.token.clone(),
                            guard.source,
                            guard.lead.clone(),
                            guard.turn_started,
                            guard.session_title.take(),
                            std::mem::take(&mut guard.provider_session),
                        )
                    };

                    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
                    let _ = writer_tx.send(NativeWriterMsg::Flush(ack_tx));
                    let registered = ack_rx
                        .await
                        .unwrap_or_else(|e| {
                            Err(anyhow::anyhow!("协调员事件写入任务异常退出: {e}"))
                        })?;
                    if !registered {
                        st.live_streams.clear(&root, &session, &turn_token);
                        if let Some(thread) = provider_session.thread.take() {
                            cleanup(&st, Some((turn_lead.provider.clone(), thread)));
                        }
                        anyhow::bail!("分析已被替换");
                    }

                    let (confirmed, transmitted) = match &outcome {
                        NativeTurnOutcome::Completed { .. } => (true, true),
                        NativeTurnOutcome::Interrupted {
                            confirmed,
                            transmitted,
                            ..
                        } => (*confirmed, *transmitted),
                    };
                    let can_keep_thread = confirmed && transmitted;
                    let turn_duration_ms = turn_started.elapsed().as_millis();
                    let st_commit = Arc::clone(&st);
                    let root_commit = root.clone();
                    let session_commit = session.clone();
                    let cancel_commit = cancel.clone();
                    let board_token_commit = board_token.clone();
                    let turn_lead_provider = turn_lead.provider.clone();
                    let (decision, mut provider_session) =
                        tokio::task::spawn_blocking(move || -> Result<(TurnCommitDecision, Session)> {
                            let gate = st_commit.gate("session", &session_commit);
                            let _guard = gate.lock().expect("session lock poisoned");
                            let (decision, removed_thread, reply_message_id) =
                                st_commit.write(&root_commit, |db| {
                                let r = analysis_session(
                                    db,
                                    &session_commit,
                                    &turn_token,
                                    &AnalysisKind::Normal,
                                )?;
                                ensure!(!cancel_commit.is_cancelled(), "已停止");
                                let pending_target = st_commit
                                    .consume_native_interrupt_target(&session_commit, &cancel_commit);
                                let was_pure_stop =
                                    matches!(pending_target, Some(NativeInterruptTarget::PureStop));
                                if let Err(e) = usage::record_analysis(
                                    db,
                                    &session_commit,
                                    &turn_token,
                                    turn_source,
                                    turn_duration_ms,
                                    meter_outcome,
                                ) {
                                    log::warn!("无法记录原生对话分析用量: {e}");
                                }
                                let current_goal = r["goal"].as_str().unwrap_or("");
                                let is_default_goal = matches!(current_goal, "" | "新仓库会话");
                                let matches_auto_title = provider_session
                                    .auto_title
                                    .as_deref()
                                    .is_some_and(|auto| auto == current_goal);
                                let acp_title = session_title
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|t| !t.is_empty());
                                let next_goal = if !is_default_goal && !matches_auto_title {
                                    provider_session.auto_title = None;
                                    None
                                } else if let Some(acp_title) = acp_title {
                                    provider_session.auto_title = Some(acp_title.to_owned());
                                    Some(acp_title.to_owned())
                                } else if is_default_goal {
                                    let fallback = native_direct_title(db, &session_commit)?;
                                    provider_session.auto_title = fallback.clone();
                                    fallback
                                } else {
                                    None
                                };

                                let reply_message_id = match &outcome {
                                    NativeTurnOutcome::Completed { reply, .. } => {
                                        Some(insert_analysis_reply(db, &r, reply, None, None)?)
                                    }
                                    NativeTurnOutcome::Interrupted { partial_reply, .. } => {
                                        insert_interrupted_reply(db, &r, partial_reply)?
                                    }
                                };
                                let written_canvas_ids = st_commit
                                    .board_mcp
                                    .take_canvas_writes_for_token(&board_token_commit);
                                if let Some(msg_id) = reply_message_id {
                                    canvas::bind_canvases_source_message(
                                        db,
                                        &session_commit,
                                        &written_canvas_ids,
                                        msg_id,
                                    )?;
                                }
                                db.execute(
                                    "UPDATE messages SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence)
                                     WHERE id=? AND analysis_state='running'",
                                    [turn_source],
                                )?;

                                let next_source = match (&outcome, pending_target) {
                                    (_, Some(target)) => promote_interrupt_target_gated(
                                        db,
                                        &r,
                                        &session_commit,
                                        target,
                                    )?,
                                    (NativeTurnOutcome::Completed { .. }, None)
                                        if !super::super::task_analysis_paused(&r)
                                            && !super::super::session_closed_for_tasks(&r) =>
                                    {
                                        native_queue::pop_head_to_message(
                                            db,
                                            &session_commit,
                                            native_queue::PromotedAnalysisState::Running,
                                        )?
                                        .map(|p| p.message_id)
                                    }
                                    (_, None) => None,
                                };

                                let next_lead = next_source
                                    .map(|_| {
                                        crate::SessionRef::Repository(&session_commit)
                                            .read_agents(db)
                                            .map(|a| a.lead)
                                    })
                                    .transpose()?;
                                let provider_switched = next_lead
                                    .as_ref()
                                    .is_some_and(|lead| lead.provider != turn_lead.provider);

                                let removed_thread = if !can_keep_thread || provider_switched {
                                    let removed =
                                        storage::delete(db, &session_commit, Some(&turn_token))?;
                                    let fallback = provider_session
                                        .thread
                                        .take()
                                        .map(|thread| (turn_lead.provider.clone(), thread));
                                    removed.or(fallback)
                                } else {
                                    if provider_session.native_canvases_tracked
                                        && !written_canvas_ids.is_empty()
                                    {
                                        let latest_canvases = canvas::list_active_index_for_prompt(
                                            db,
                                            &session_commit,
                                            NATIVE_CANVAS_INDEX_MAX_ITEMS,
                                        )?;
                                        record_written_native_canvases(
                                            &mut provider_session,
                                            &latest_canvases,
                                            &written_canvas_ids,
                                        );
                                    }
                                    provider_session.commit_native_turn(
                                        db,
                                        &session_commit,
                                        &turn_token,
                                        turn_source,
                                        &turn_lead,
                                    )?;
                                    None
                                };

                                if let (Some(next_source), Some(next_lead)) = (next_source, next_lead) {
                                    let next_token = crate::state::id();
                                    db.execute(
                                        "UPDATE sessions
                                         SET analyzing=1,analysis=?1,analysis_started_at=?2,error=NULL,
                                             goal=coalesce(?3,goal)
                                         WHERE id=?4",
                                        params![
                                            next_token,
                                            crate::state::now(),
                                            next_goal,
                                            session_commit
                                        ],
                                    )?;
                                    st_commit.set_native_analysis_token(
                                        &session_commit,
                                        &cancel_commit,
                                        &next_token,
                                    );
                                    Ok((
                                        TurnCommitDecision::Next {
                                            next_source,
                                            next_token,
                                            next_lead,
                                        },
                                        removed_thread,
                                        reply_message_id,
                                    ))
                                } else {
                                    db.execute(
                                        "UPDATE sessions
                                         SET analyzing=0,analysis=NULL,analysis_started_at=NULL,error=NULL,
                                             goal=coalesce(?1,goal)
                                         WHERE id=?2",
                                        params![next_goal, session_commit],
                                    )?;
                                    close_native_analysis_preserving_direct(
                                        &st_commit,
                                        db,
                                        &session_commit,
                                        &cancel_commit,
                                    )?;
                                    Ok((
                                        TurnCommitDecision::Stop {
                                            pure_stopped: was_pure_stop,
                                        },
                                        removed_thread,
                                        reply_message_id,
                                    ))
                                }
                            })?;

                            if let Some(msg_id) = reply_message_id {
                                st_commit.live_streams.done(
                                    &root_commit,
                                    &session_commit,
                                    &turn_token,
                                    Some(msg_id),
                                );
                            } else {
                                st_commit.live_streams.clear(
                                    &root_commit,
                                    &session_commit,
                                    &turn_token,
                                );
                            }
                            cleanup(&st_commit, removed_thread);
                            if let NativeTurnOutcome::Completed { reply, .. } = &outcome {
                                crate::gateway::repo_notice(
                                    &root_commit,
                                    &session_commit,
                                    "协调员已回复",
                                    reply_excerpt(reply),
                                );
                            }
                            Ok((decision, provider_session))
                        })
                        .await
                        .context("提交原生对话轮次任务异常退出")??;

                    match decision {
                        TurnCommitDecision::Stop { pure_stopped } => {
                            let mut guard = shared.lock().expect("native loop state lock poisoned");
                            guard.provider_session = provider_session;
                            guard.exit_action = NativeLoopExit::Done { pure_stopped };
                            Ok(NativeNextTurn::Stop)
                        }
                        TurnCommitDecision::Next {
                            mut next_source,
                            mut next_token,
                            mut next_lead,
                        } => {
                            let mut can_keep_thread = can_keep_thread;
                            loop {
                                {
                                    let mut guard =
                                        shared.lock().expect("native loop state lock poisoned");
                                    guard.source = next_source;
                                    guard.token = next_token.clone();
                                    guard.lead = next_lead.clone();
                                    guard.turn_started = Instant::now();
                                    guard.session_title = None;
                                    guard.no_retry = false;
                                }
                                let next_route = router::route_message(
                                    &st,
                                    &root,
                                    &session,
                                    &next_token,
                                    next_source,
                                    &AnalysisKind::Normal,
                                    &cancel,
                                )
                                .await?;

                                enum NativeRouteCheck {
                                    Continue(NativeTurnRequest),
                                    Degrade,
                                    SwitchToCoordinator,
                                    Stop { pure_stopped: bool },
                                    Reroute {
                                        next_source: i64,
                                        next_token: String,
                                        next_lead: AgentConfig,
                                    },
                                }
                                let st_prep = Arc::clone(&st);
                                let root_prep = root.clone();
                                let session_prep = session.clone();
                                let token_prep = next_token.clone();
                                let lead_prep = next_lead.clone();
                                let cancel_prep = cancel.clone();
                                let shared_prep = Arc::clone(&shared);
                                let board_token_prep = board_token.clone();
                                let turn_lead_provider_prep = turn_lead_provider.clone();
                                let (route_step, next_session) = tokio::task::spawn_blocking(
                                    move || -> Result<(NativeRouteCheck, Session)> {
                                        let gate = st_prep.gate("session", &session_prep);
                                        let _guard = gate.lock().expect("session lock poisoned");
                                        if let Some(target) = st_prep
                                            .consume_native_interrupt_target(
                                                &session_prep,
                                                &cancel_prep,
                                            )
                                        {
                                            let is_pure_stop = matches!(
                                                target,
                                                NativeInterruptTarget::PureStop
                                            );
                                            let (step, removed_thread) =
                                                st_prep.write(&root_prep, |db| {
                                                    let r = analysis_session(
                                                        db,
                                                        &session_prep,
                                                        &token_prep,
                                                        &AnalysisKind::Normal,
                                                    )?;
                                                    ensure!(!cancel_prep.is_cancelled(), "已停止");
                                                    insert_interrupted_reply(db, &r, "")?;
                                                    db.execute(
                                                        "UPDATE messages
                                                         SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence)
                                                         WHERE id=?1 AND analysis_state='running'",
                                                        [next_source],
                                                    )?;
                                                    let removed = storage::delete(
                                                        db,
                                                        &session_prep,
                                                        Some(&token_prep),
                                                    )?;
                                                    let fallback = provider_session
                                                        .thread
                                                        .take()
                                                        .map(|thread| {
                                                            (
                                                                turn_lead_provider_prep.clone(),
                                                                thread,
                                                            )
                                                        });
                                                    let removed_thread = removed.or(fallback);

                                                    let promoted_next =
                                                        promote_interrupt_target_gated(
                                                            db,
                                                            &r,
                                                            &session_prep,
                                                            target,
                                                        )?;

                                                    if let Some(s3_source) = promoted_next {
                                                        let s3_lead = crate::SessionRef::Repository(
                                                            &session_prep,
                                                        )
                                                        .read_agents(db)?
                                                        .lead;
                                                        let s3_token = crate::state::id();
                                                        db.execute(
                                                            "UPDATE sessions
                                                             SET analyzing=1,analysis=?1,analysis_started_at=?2,error=NULL
                                                             WHERE id=?3",
                                                            params![
                                                                s3_token,
                                                                crate::state::now(),
                                                                session_prep
                                                            ],
                                                        )?;
                                                        st_prep.set_native_analysis_token(
                                                            &session_prep,
                                                            &cancel_prep,
                                                            &s3_token,
                                                        );
                                                        Ok((
                                                            NativeRouteCheck::Reroute {
                                                                next_source: s3_source,
                                                                next_token: s3_token,
                                                                next_lead: s3_lead,
                                                            },
                                                            removed_thread,
                                                        ))
                                                    } else {
                                                        db.execute(
                                                            "UPDATE sessions
                                                             SET analyzing=0,analysis=NULL,analysis_started_at=NULL
                                                             WHERE id=?1 AND analyzing=1 AND analysis=?2",
                                                            params![session_prep, token_prep],
                                                        )?;
                                                        close_native_analysis_preserving_direct(
                                                            &st_prep,
                                                            db,
                                                            &session_prep,
                                                            &cancel_prep,
                                                        )?;
                                                        Ok((
                                                            NativeRouteCheck::Stop {
                                                                pure_stopped: is_pure_stop,
                                                            },
                                                            removed_thread,
                                                        ))
                                                    }
                                                })?;
                                            st_prep.live_streams.clear(
                                                &root_prep,
                                                &session_prep,
                                                &token_prep,
                                            );
                                            cleanup(&st_prep, removed_thread);
                                            return Ok((step, provider_session));
                                        }

                                        if next_route == router::RouteTarget::Orchestrate {
                                            // Keep native_analysis handle alive for orchestration.rs to rebind.
                                            return Ok((
                                                NativeRouteCheck::SwitchToCoordinator,
                                                provider_session,
                                            ));
                                        }

                                        if !can_keep_thread
                                            || lead_prep.provider != turn_lead_provider_prep
                                        {
                                            return Ok((
                                                NativeRouteCheck::Degrade,
                                                provider_session,
                                            ));
                                        }

                                        let next_prepared = prepare_native_turn_message(
                                            &st_prep,
                                            &session_prep,
                                            next_source,
                                        )?;
                                        let (next_prompt, next_supplements) =
                                            if provider_session.thread.is_some() {
                                                let (recalled, active_canvases) =
                                                    st_prep.read(|db| {
                                                        let mut recall_query =
                                                            memory::MemoryRecallQuery::default();
                                                        recall_query
                                                            .push_text(&next_prepared.raw_content);
                                                        let recalled =
                                                            memory::relevant_memories_for_context(
                                                                db,
                                                                &root_prep,
                                                                &recall_query,
                                                                NATIVE_REPO_MEMORY_MAX_ITEMS,
                                                                NATIVE_REPO_MEMORY_MAX_CHARS,
                                                            )?;
                                                        let active_canvases =
                                                            canvas::list_active_index_for_prompt(
                                                                db,
                                                                &session_prep,
                                                                NATIVE_CANVAS_INDEX_MAX_ITEMS,
                                                            )?;
                                                        Ok((recalled, active_canvases))
                                                    })?;
                                                let plan = NativeResumeSupplements::plan(
                                                    &provider_session,
                                                    &recalled,
                                                    &active_canvases,
                                                );
                                                let prompt = plan.prepend_all(next_prepared.prompt);
                                                (prompt, Some(plan))
                                            } else {
                                                (next_prepared.prompt, None)
                                            };
                                        let window = provider_session.window_for(&lead_prep);
                                        let tokens = request_tokens(
                                            &lead_prep.provider,
                                            None,
                                            &next_prompt,
                                            None,
                                            &next_prepared.images,
                                        );
                                        if window.should_rebuild(tokens)
                                            || tokens > RequestBudget::for_window(window).0
                                        {
                                            return Ok((
                                                NativeRouteCheck::Degrade,
                                                provider_session,
                                            ));
                                        }
                                        if let Some(plan) = next_supplements {
                                            plan.apply_all(&mut provider_session);
                                        }
                                        if provider_session.thread.is_some() {
                                            st_prep.write_silent(|db| {
                                                ensure!(!cancel_prep.is_cancelled(), "已停止");
                                                ensure!(
                                                    storage::invalidate(
                                                        db,
                                                        &session_prep,
                                                        &token_prep
                                                    )?,
                                                    "分析已被替换"
                                                );
                                                Ok(())
                                            })?;
                                        }
                                        let next_meter = usage::Meter::new(
                                            &lead_prep,
                                            provider_session.mode(),
                                            &Invocation {
                                                dir: Path::new(&root_prep),
                                                system_prompt: None,
                                                prompt: &next_prompt,
                                                schema: None,
                                                images: &next_prepared.images,
                                            },
                                        )
                                        .with_thread(provider_session.thread.as_deref());
                                        {
                                            let mut guard = shared_prep
                                                .lock()
                                                .expect("native loop state lock poisoned");
                                            guard.sync_mode = "resume";
                                            guard.resumed = true;
                                            guard.meter = next_meter;
                                            guard.meter_finished = false;
                                            guard.provider_session = provider_session;
                                            guard.active_attachments =
                                                Some(next_prepared.attachments);
                                            guard.exit_action = NativeLoopExit::Done {
                                                pure_stopped: false,
                                            };
                                        }
                                        st_prep
                                            .board_mcp
                                            .reset_canvas_writes_for_token(&board_token_prep);
                                        Ok((
                                            NativeRouteCheck::Continue(NativeTurnRequest {
                                                config: lead_prep,
                                                prompt: next_prompt,
                                                system_prompt: None,
                                                schema: None,
                                                images: next_prepared.images,
                                            }),
                                            Session::default(),
                                        ))
                                    },
                                )
                                .await
                                .context("准备下一轮原生对话任务异常退出")??;

                                match route_step {
                                    NativeRouteCheck::Continue(request) => {
                                        return Ok(NativeNextTurn::Continue(request));
                                    }
                                    NativeRouteCheck::Degrade => {
                                        let mut guard = shared
                                            .lock()
                                            .expect("native loop state lock poisoned");
                                        let next_auto_title = next_session.auto_title.clone();
                                        guard.provider_session = next_session;
                                        guard.exit_action = NativeLoopExit::DegradeToNextTurn {
                                            next_source,
                                            next_token,
                                            next_auto_title,
                                        };
                                        return Ok(NativeNextTurn::Stop);
                                    }
                                    NativeRouteCheck::SwitchToCoordinator => {
                                        let mut guard = shared
                                            .lock()
                                            .expect("native loop state lock poisoned");
                                        guard.provider_session = next_session;
                                        guard.exit_action = NativeLoopExit::SwitchToCoordinator {
                                            next_source,
                                            next_token,
                                        };
                                        return Ok(NativeNextTurn::Stop);
                                    }
                                    NativeRouteCheck::Stop { pure_stopped } => {
                                        let mut guard = shared
                                            .lock()
                                            .expect("native loop state lock poisoned");
                                        guard.provider_session = next_session;
                                        guard.exit_action = NativeLoopExit::Done { pure_stopped };
                                        return Ok(NativeNextTurn::Stop);
                                    }
                                    NativeRouteCheck::Reroute {
                                        next_source: s3_source,
                                        next_token: s3_token,
                                        next_lead: s3_lead,
                                    } => {
                                        provider_session = next_session;
                                        next_source = s3_source;
                                        next_token = s3_token;
                                        next_lead = s3_lead;
                                        can_keep_thread = false;
                                    }
                                }
                            }
                        }
                    }
                }
            };

            let loop_result = provider::invoke_native_loop(
                &self.st.agent,
                Path::new(&self.root),
                NativeTurnRequest {
                    config: initial_lead,
                    prompt: initial_prompt,
                    system_prompt: initial_system_prompt.map(str::to_owned),
                    schema: None,
                    images: initial_images,
                },
                initial_session,
                Some(&board_endpoint),
                control,
                &self.cancel,
                on_event,
                on_turn_done,
            )
            .await;

            drop(_board_guard);
            if loop_result.is_err() {
                let pending_call = {
                    let mut guard = shared.lock().expect("native loop state lock poisoned");
                    if guard.meter_finished {
                        None
                    } else {
                        guard.meter_finished = true;
                        let outcome_str = usage::outcome(&loop_result, &self.cancel);
                        Some((
                            guard.token.clone(),
                            guard.lead.provider.clone(),
                            usage::CallMeta::NativeDirect {
                                sync_mode: guard.sync_mode,
                            },
                            guard.meter.finish(outcome_str),
                        ))
                    }
                };
                if let Some((token, provider_name, call_meta, call_event)) = pending_call {
                    let _ = writer_tx.send(NativeWriterMsg::Event(Box::new(NativeWriterEvent {
                        token,
                        provider: provider_name,
                        record_opened: false,
                        call_meta,
                        event: call_event,
                    })));
                }
            }
            drop(writer_tx);
            let registered = writer
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("协调员事件写入任务异常退出: {e}")));

            let (
                final_token,
                final_source,
                final_lead_provider,
                final_turn_started,
                final_resumed,
                final_thread_opened,
                final_no_retry,
                final_session,
                final_attachments,
                exit_action,
            ) = {
                let mut guard = shared.lock().expect("native loop state lock poisoned");
                (
                    guard.token.clone(),
                    guard.source,
                    guard.lead.provider.clone(),
                    guard.turn_started,
                    guard.resumed,
                    guard.thread_opened,
                    guard.no_retry,
                    std::mem::take(&mut guard.provider_session),
                    guard.active_attachments.take(),
                    std::mem::replace(
                        &mut guard.exit_action,
                        NativeLoopExit::Done {
                            pure_stopped: false,
                        },
                    ),
                )
            };
            let _ = tokio::task::spawn_blocking(move || drop(final_attachments)).await;
            self.token = final_token;
            self.source = final_source;
            self.provider_session = final_session;

            match loop_result {
                Ok(()) => {
                    if final_thread_opened && !registered? {
                        if let Some(thread) = self.provider_session.thread.take() {
                            cleanup(&self.st, Some((final_lead_provider, thread)));
                        }
                        anyhow::bail!("分析已被替换");
                    }
                    ensure!(!self.cancel.is_cancelled(), "已停止");
                    match exit_action {
                        NativeLoopExit::Done { pure_stopped } => {
                            return Ok(NativeRunOutcome::Done { pure_stopped });
                        }
                        NativeLoopExit::SwitchToCoordinator {
                            next_source,
                            next_token,
                        } => {
                            return Ok(NativeRunOutcome::SwitchToCoordinator {
                                next_source,
                                next_token,
                            });
                        }
                        NativeLoopExit::DegradeToNextTurn {
                            next_source,
                            next_token,
                            next_auto_title,
                        } => {
                            self.source = next_source;
                            self.token = next_token;
                            self.provider_session = Session {
                                auto_title: next_auto_title,
                                ..Session::default()
                            };
                            recovery = None;
                            rebuilt_budget = None;
                            continue;
                        }
                    }
                }
                Err(error) => {
                    if final_thread_opened && !registered? {
                        if let Some(thread) = self.provider_session.thread.take() {
                            cleanup(&self.st, Some((final_lead_provider, thread)));
                        }
                        anyhow::bail!("分析已被替换");
                    }
                    if recovery.is_none()
                        && !self.cancel.is_cancelled()
                        && !final_no_retry
                        && let Some(next_recovery) =
                            provider::recovery(&error, final_resumed, final_thread_opened)
                    {
                        recovery = Some(next_recovery);
                        rebuilt_budget.get_or_insert_with(|| {
                            RequestBudget::rebuilt(self.provider_session.window())
                        });
                        let previous_thread = self.provider_session.thread.take();
                        let auto_title = self.provider_session.auto_title.take();
                        self.provider_session = Session {
                            auto_title,
                            ..Session::default()
                        };
                        if next_recovery == provider::Recovery::Compact {
                            self.synthesize_compact_capsule(true, previous_thread)
                                .await?;
                        }
                        self.st
                            .live_streams
                            .reset(&self.root, &self.session, &self.token);
                        continue;
                    }
                    self.st
                        .live_streams
                        .clear(&self.root, &self.session, &self.token);
                    let st_record = Arc::clone(&self.st);
                    let session_record = self.session.clone();
                    let token_record = self.token.clone();
                    let source_record = self.source;
                    let duration_ms = final_turn_started.elapsed().as_millis();
                    let outcome_str = if self.cancel.is_cancelled() {
                        "cancelled"
                    } else {
                        "failed"
                    };
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Err(e) = st_record.write_silent(|db| {
                            usage::record_analysis(
                                db,
                                &session_record,
                                &token_record,
                                source_record,
                                duration_ms,
                                outcome_str,
                            )
                        }) {
                            log::warn!("无法记录原生对话失败用量: {e}");
                        }
                    })
                    .await;
                    return Err(error);
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn prepare_native_direct(
        &mut self,
        recovery: Option<provider::Recovery>,
    ) -> Result<Prepared> {
        match self.prepare_native_direct_step(recovery, None)? {
            PrepareStep::Ready(prepared) => Ok(prepared),
            PrepareStep::RebuildCapsule(_) => {
                unreachable!("test preparation requires a ready request")
            }
        }
    }

    pub(super) fn prepare_native_direct_step(
        &mut self,
        recovery: Option<provider::Recovery>,
        rebuilt_budget: Option<RequestBudget>,
    ) -> Result<PrepareStep> {
        let st = &self.st;
        let s = &self.session;
        let source = self.source;
        let compact = recovery == Some(provider::Recovery::Compact);
        let sql_cap = (if compact {
            NATIVE_COMPACT_MESSAGE_MAX_CHARS
        } else {
            HISTORY_MESSAGE_MAX_CHARS
        } + 1) as i64;
        let inherited_auto_title = self.provider_session.auto_title.take();
        let (
            session_row,
            lead,
            mut session,
            mut current_message,
            session_capsule,
            history,
            completed_tasks,
            repo_memory,
            active_canvases,
        ) = st.read(|db| {
            let session_row = self.current(db)?;
            let lead = crate::SessionRef::Repository(s).read_agents(db)?.lead;
            let session = if recovery.is_some() {
                let auto_title = match inherited_auto_title {
                    Some(title) => Some(title),
                    None => Session::load_native_auto_title(db, s)?,
                };
                Session {
                    auto_title,
                    ..Session::default()
                }
            } else {
                let mut loaded = Session::load_native(db, s, source, &lead)?;
                if loaded.auto_title.is_none() {
                    loaded.auto_title = inherited_auto_title;
                }
                loaded
            };
            let current_message = one(
                db,
                "SELECT id,role,content,attachments AS 'attachments:json'
                 FROM messages WHERE requirement=? AND id=?",
                params![s, source],
            )?;
            let session_capsule = capsule::load_capsule(db, s)?;
            let wm_msg_id = session_capsule
                .as_ref()
                .map_or(0, |rec| rec.watermarks.message_id);
            let wm_tl_id = session_capsule
                .as_ref()
                .map_or(0, |rec| rec.watermarks.timeline_id);
            let (history, completed_tasks) = if session.thread.is_none() {
                let latest_lead_id: Option<i64> = db
                    .query_row(
                        "SELECT id FROM messages
                         WHERE requirement=?1 AND id<?2 AND id>?3 AND role!='user'
                         ORDER BY id DESC LIMIT 1",
                        params![s, source, wm_msg_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let history = rows(
                    db,
                    "SELECT id,role,content,attachments AS 'attachments:json'
                     FROM (SELECT id,role,CASE WHEN id=?1 THEN content ELSE substr(content,1,?2) END AS content,attachments
                           FROM messages WHERE requirement=?3 AND id<?4 AND id>?5
                           ORDER BY id DESC LIMIT ?6)
                     ORDER BY id ASC",
                    params![
                        latest_lead_id,
                        sql_cap,
                        s,
                        source,
                        wm_msg_id,
                        NATIVE_HISTORY_LIMIT as i64
                    ],
                )?;
                let completed_tasks = rows(
                    db,
                    "WITH latest_summary AS (
                         SELECT task, id, json_extract(event,'$.text') AS summary,
                                ROW_NUMBER() OVER (PARTITION BY task ORDER BY id DESC) AS rn
                         FROM timeline
                         WHERE requirement=?1 AND task IS NOT NULL AND json_extract(event,'$.kind')='summary'
                     )
                     SELECT plan_key, title, workspace, summary, summary_id
                     FROM (
                         SELECT t.plan_key,
                                t.definition->>'$.title' AS title,
                                coalesce(t.definition->>'$.workspace','worktree') AS workspace,
                                ls.summary AS summary,
                                coalesce(ls.id, 0) AS summary_id,
                                t.ordinal,
                                t.rowid AS task_rowid
                         FROM tasks t
                         JOIN latest_summary ls ON ls.task=t.id AND ls.rn=1
                         WHERE t.requirement=?1
                           AND t.enabled=1
                           AND t.state='artifact_ready'
                           AND ls.summary IS NOT NULL
                           AND trim(ls.summary, char(9, 10, 13, 32)) != ''
                           AND (?3 = 0 OR ls.id > ?3)
                         ORDER BY summary_id DESC, t.ordinal DESC, t.rowid DESC
                         LIMIT ?2
                     )
                     ORDER BY summary_id ASC, ordinal ASC, task_rowid ASC",
                    params![s, NATIVE_COMPLETED_TASKS_LIMIT as i64, wm_tl_id],
                )?;
                (history, completed_tasks)
            } else {
                (Vec::new(), Vec::new())
            };
            let (mem_items, mem_chars) = if session.thread.is_none() && compact {
                (
                    NATIVE_COMPACT_REPO_MEMORY_MAX_ITEMS,
                    NATIVE_COMPACT_REPO_MEMORY_MAX_CHARS,
                )
            } else {
                (NATIVE_REPO_MEMORY_MAX_ITEMS, NATIVE_REPO_MEMORY_MAX_CHARS)
            };
            let mut recall_query = memory::MemoryRecallQuery::default();
            if let Some(content) = current_message["content"].as_str() {
                recall_query.push_text(content);
            }
            let repo_memory = memory::relevant_memories_for_context(
                db,
                &self.root,
                &recall_query,
                mem_items,
                mem_chars,
            )?;
            let active_canvases =
                canvas::list_active_index_for_prompt(db, s, NATIVE_CANVAS_INDEX_MAX_ITEMS)?;
            Ok((
                session_row,
                lead,
                session,
                current_message,
                session_capsule,
                history,
                completed_tasks,
                repo_memory,
                active_canvases,
            ))
        })?;
        let image_dir = tempfile::tempdir()?;
        let images = prepare_attachments(st, &mut current_message, image_dir.path(), true)?;
        let text_attachments = collect_non_image_attachments(&current_message);
        let current_prompt = format_native_user_message(
            current_message["content"].as_str().unwrap_or(""),
            &text_attachments,
        );
        let window = session.window();
        let budget = RequestBudget::for_turn(window, rebuilt_budget, compact);
        let system = session
            .thread
            .is_none()
            .then_some(NATIVE_READONLY_SYSTEM_PROMPT);
        let estimate = |prompt: &str| request_tokens(&lead.provider, system, prompt, None, &images);
        let (prompt, sync_mode) = if session.thread.is_some() {
            let plan = NativeResumeSupplements::plan(&session, &repo_memory, &active_canvases);
            let resumed = plan.prepend_all(current_prompt.clone());
            let tokens = estimate(&resumed);
            if window.should_rebuild(tokens) {
                let allow_llm_extract = session.allows_hot_capsule_extract(crate::state::now());
                if allow_llm_extract {
                    let gate = st.gate("session", s);
                    let _guard = gate.lock().expect("session lock poisoned");
                    st.write_silent(|db| {
                        self.current(db)?;
                        ensure!(!self.cancel.is_cancelled(), "已停止");
                        ensure!(storage::invalidate(db, s, &self.token)?, "分析已被替换");
                        Ok(())
                    })?;
                }
                let prev_wm = session_capsule
                    .as_ref()
                    .map(|rec| rec.watermarks)
                    .unwrap_or_default();
                let hot_message_id = prev_wm.message_id.max(session.last_message_id);
                let seen_capsule_version = session.seen_capsule_version;
                return Ok(PrepareStep::RebuildCapsule(Box::new(HotCapsulePlan {
                    lead,
                    policy: CodexPolicy::NativeDirect,
                    native: true,
                    hot_session: session,
                    allow_llm_extract,
                    hot_watermarks: capsule::CapsuleWatermarks {
                        message_id: hot_message_id,
                        post_id: prev_wm.post_id,
                        timeline_id: prev_wm.timeline_id,
                    },
                    seen_capsule_version,
                    seen_observation_ids: Vec::new(),
                })));
            }
            if tokens <= budget.0 {
                plan.apply_all(&mut session);
                (resumed, "resume")
            } else if plan.mem_supplement.is_some() && plan.canvas_supplement.is_some() {
                let with_canvases = prepend_native_supplements(
                    [plan.canvas_supplement.as_deref()],
                    current_prompt.clone(),
                );
                if estimate(&with_canvases) <= budget.0 {
                    plan.apply_canvases(&mut session);
                    (with_canvases, "resume")
                } else {
                    (current_prompt, "resume")
                }
            } else {
                (current_prompt, "resume")
            }
        } else {
            session.seen_capsule_version = session_capsule
                .as_ref()
                .map_or(0, |rec| rec.version.max(0));
            let key_constraints = st.read(|db| load_native_key_observations(db, s))?;
            let should_inject_workspace_anchor = session_capsule.is_some()
                || !history.is_empty()
                || !completed_tasks.is_empty()
                || compact;
            let compact = compact || rebuilt_budget.is_some();
            let workspace_anchor = if should_inject_workspace_anchor {
                let snapshot = st.read_snapshot(|db| {
                    super::super::compaction_facts::collect_repo_facts_snapshot(
                        db,
                        &self.root,
                        s,
                        &session_row,
                        compact,
                    )
                })?;
                Some(super::super::compaction_facts::format_repo_facts_block(
                    &snapshot,
                    compact,
                ))
            } else {
                None
            };
            let remaining = budget.0.saturating_sub(estimate(&current_prompt));
            let (prompt, has_history, sent_memory, sent_canvases) =
                build_native_fallback_prompt_full(
                    &repo_memory,
                    &active_canvases,
                    workspace_anchor.as_deref(),
                    session_capsule.as_ref(),
                    &key_constraints,
                    history,
                    &completed_tasks,
                    current_prompt,
                    compact,
                    remaining,
                );
            if sent_memory {
                record_full_native_repo_memory(&mut session, &repo_memory);
            } else {
                session.native_repo_memory_tracked = true;
            }
            record_full_native_canvases(
                &mut session,
                if sent_canvases { &active_canvases } else { &[] },
            );
            (prompt, if has_history { "fallback" } else { "direct" })
        };
        budget.check(estimate(&prompt))?;
        let gate = st.gate("session", s);
        let _guard = gate.lock().expect("session lock poisoned");
        let removed = st.write_silent(|db| {
            self.current(db)?;
            ensure!(!self.cancel.is_cancelled(), "已停止");
            if session.thread.is_some() {
                ensure!(storage::invalidate(db, s, &self.token)?, "分析已被替换");
                Ok(None)
            } else {
                storage::delete(db, s, Some(&self.token))
            }
        })?;
        cleanup(st, removed);
        self.provider_session = session;
        Ok(PrepareStep::Ready(Prepared {
            _attachments: image_dir,
            images,
            lead,
            mode: PreparedMode::NativeDirect { prompt, sync_mode },
        }))
    }
}
