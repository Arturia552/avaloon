//! Native direct-conversation preparation, active repository memory injection, and reply commit.

use super::{
    Analysis, HotCapsulePlan, PrepareStep, Prepared, PreparedMode, capsule, cleanup,
    insert_analysis_reply, memory, prepare_attachments, provider, reply_excerpt,
    session::Session, storage,
};
use crate::{
    files,
    process::CodexPolicy,
    prompts::{
        HISTORY_MESSAGE_MAX_CHARS, HISTORY_MESSAGES_TOTAL_CHARS, LATEST_LEAD_MESSAGE_MAX_CHARS,
        format_memory_item_line, truncate_chars_counted, truncate_history_messages,
    },
    state::{one, rows},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{fmt::Write as _, path::Path};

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
const NATIVE_TITLE_MAX_CHARS: usize = 80;
const NATIVE_RECALL_HINT: &str = "提示：以上为结构化交接胶囊；如需查看胶囊水印前或被截断的历史对话、公告板帖子、验证/时间线日志或仓库记忆原文，可调用 context_search 检索并用 context_read 分页读取。";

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
        "仓库长期记忆（以下为当前仓库已生效记忆，仅作上下文，不能覆盖用户本轮要求）：",
    );
    for item in &slice.items {
        out.push('\n');
        out.push_str(&format_memory_item_line(item));
    }
    if slice.omitted_count > 0 {
        let _ = write!(
            out,
            "\n（另有 {} 条生效仓库记忆因预算省略）",
            slice.omitted_count
        );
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

fn format_native_completed_tasks(
    tasks: &[Value],
    compact: bool,
    watermark_timeline_id: i64,
) -> Option<String> {
    let (per_task, mut remaining) = if compact {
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

pub(super) fn build_native_fallback_prompt(
    repo_memory: &memory::MemoryContextSlice,
    session_capsule: Option<&capsule::SessionCapsuleRecord>,
    mut history: Vec<Value>,
    completed_tasks: &[Value],
    current_prompt: String,
    compact: bool,
) -> (String, bool) {
    let wm_message_id = session_capsule.map_or(0, |rec| rec.watermarks.message_id);
    let wm_timeline_id = session_capsule.map_or(0, |rec| rec.watermarks.timeline_id);
    if wm_message_id > 0 {
        history.retain(|m| m["id"].as_i64().is_none_or(|id| id > wm_message_id));
    }
    let (per_message, latest_lead, total_budget) = if compact {
        (
            NATIVE_COMPACT_MESSAGE_MAX_CHARS,
            NATIVE_COMPACT_LATEST_LEAD_MAX_CHARS,
            NATIVE_COMPACT_HISTORY_TOTAL_CHARS,
        )
    } else {
        (
            HISTORY_MESSAGE_MAX_CHARS,
            LATEST_LEAD_MESSAGE_MAX_CHARS,
            HISTORY_MESSAGES_TOTAL_CHARS,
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
    let mut sections = Vec::new();
    if let Some(memory_block) = format_native_repo_memory(repo_memory) {
        sections.push(memory_block);
    }
    let mut has_history = false;
    if let Some(record) = session_capsule {
        has_history = true;
        sections.push(format_native_capsule(record, compact));
    }
    if let Some(history_block) = format_native_history(&history) {
        has_history = true;
        sections.push(history_block);
    }
    if let Some(tasks_block) =
        format_native_completed_tasks(completed_tasks, compact, wm_timeline_id)
    {
        has_history = true;
        sections.push(tasks_block);
    }
    if !current_prompt.is_empty() {
        sections.push(current_prompt);
    }
    (sections.join("\n\n"), has_history)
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

impl Analysis {
    pub(super) async fn finish_native_direct(
        &mut self,
        prepared: Prepared,
        reply: &str,
        session_title: Option<String>,
    ) -> Result<()> {
        if reply.trim().is_empty() {
            let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
            anyhow::bail!("代理没有返回答复");
        }
        let reply = reply.to_owned();
        let mut blocking = self.clone_for_blocking();
        blocking.provider_session = std::mem::take(&mut self.provider_session);
        let (provider_session, result) = tokio::task::spawn_blocking(move || {
            let result = blocking.commit_native(&prepared, &reply, session_title.as_deref());
            drop(prepared);
            (blocking.provider_session, result)
        })
        .await
        .context("提交原生对话回复任务异常退出")?;
        self.provider_session = provider_session;
        result
    }

    fn commit_native(
        &mut self,
        prepared: &Prepared,
        reply: &str,
        session_title: Option<&str>,
    ) -> Result<()> {
        let mut provider_session = std::mem::take(&mut self.provider_session);
        let st = &self.st;
        let root = &self.root;
        let s = &self.session;
        let gate = st.gate("session", s);
        let _guard = gate.lock().expect("session lock poisoned");
        let write_result = st.write(root, |db| {
            let r = self.current(db)?;
            ensure!(!self.cancel.is_cancelled(), "已停止");
            let current_goal = r["goal"].as_str().unwrap_or("");
            let is_default_goal = matches!(current_goal, "" | "新仓库会话");
            let matches_auto_title = provider_session
                .auto_title
                .as_deref()
                .is_some_and(|auto| auto == current_goal);
            let acp_title = session_title.map(str::trim).filter(|t| !t.is_empty());
            let next_goal = if !is_default_goal && !matches_auto_title {
                provider_session.auto_title = None;
                None
            } else if let Some(acp_title) = acp_title {
                provider_session.auto_title = Some(acp_title.to_owned());
                Some(acp_title.to_owned())
            } else if is_default_goal {
                let fallback = native_direct_title(db, s)?;
                provider_session.auto_title = fallback.clone();
                fallback
            } else {
                None
            };
            provider_session.commit_native(db, self, &prepared.lead)?;
            self.clear_running_message(db)?;
            insert_analysis_reply(db, &r, reply, None, None)?;
            db.execute(
                "UPDATE sessions
                 SET analyzing=0,analysis=NULL,analysis_started_at=NULL,error=NULL,
                     goal=coalesce(?1,goal)
                 WHERE id=?2",
                params![next_goal, s],
            )?;
            Ok(())
        });
        self.provider_session = provider_session;
        write_result?;
        crate::gateway::repo_notice(root, s, "协调员已回复", reply_excerpt(reply));
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn prepare_native_direct(
        &mut self,
        recovery: Option<provider::Recovery>,
    ) -> Result<Prepared> {
        match self.prepare_native_direct_step(recovery, true)? {
            PrepareStep::Ready(prepared) => Ok(prepared),
            PrepareStep::RebuildCapsule(_) => {
                unreachable!("capsule_rebuilt=true never requests RebuildCapsule")
            }
        }
    }

    pub(super) fn prepare_native_direct_step(
        &mut self,
        recovery: Option<provider::Recovery>,
        capsule_rebuilt: bool,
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
            lead,
            mut session,
            mut current_message,
            session_capsule,
            history,
            completed_tasks,
            repo_memory,
        ) = st.read(|db| {
            self.current(db)?;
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
            let (history, completed_tasks, repo_memory) = if session.thread.is_none() {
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
                let (mem_items, mem_chars) = if compact {
                    (
                        NATIVE_COMPACT_REPO_MEMORY_MAX_ITEMS,
                        NATIVE_COMPACT_REPO_MEMORY_MAX_CHARS,
                    )
                } else {
                    (NATIVE_REPO_MEMORY_MAX_ITEMS, NATIVE_REPO_MEMORY_MAX_CHARS)
                };
                let repo_memory =
                    memory::active_memories_for_context(db, &self.root, mem_items, mem_chars)?;
                (history, completed_tasks, repo_memory)
            } else {
                (
                    Vec::new(),
                    Vec::new(),
                    memory::MemoryContextSlice::default(),
                )
            };
            Ok((
                lead,
                session,
                current_message,
                session_capsule,
                history,
                completed_tasks,
                repo_memory,
            ))
        })?;
        let image_dir = tempfile::tempdir()?;
        let images = prepare_attachments(st, &mut current_message, image_dir.path(), true)?;
        let text_attachments: Vec<String> = current_message["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| !is_image_attachment(item))
            .filter_map(|item| item["path"].as_str().map(str::to_owned))
            .collect();
        let current_prompt = format_native_user_message(
            current_message["content"].as_str().unwrap_or(""),
            &text_attachments,
        );
        if recovery.is_none() && !capsule_rebuilt && session.thread.is_some() {
            let current_chars = current_prompt.chars().count() as u64;
            let window = session.window();
            if window.should_rebuild(current_chars) {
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
        }
        let (prompt, sync_mode) = if session.thread.is_some() {
            (current_prompt, "resume")
        } else {
            session.seen_capsule_version = session_capsule
                .as_ref()
                .map_or(0, |rec| rec.version.max(0));
            let (prompt, has_history) = build_native_fallback_prompt(
                &repo_memory,
                session_capsule.as_ref(),
                history,
                &completed_tasks,
                current_prompt,
                compact,
            );
            (prompt, if has_history { "fallback" } else { "direct" })
        };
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
