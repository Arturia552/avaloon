//! Automatic per-turn intent routing between native direct chat and task orchestration.
//!
//! Applies zero-LLM deterministic fast-path rules first, then falls back to a lightweight
//! toolless ephemeral classification call backed by `Agent::run_composer_predict_with_events_async`.

use super::{AnalysisKind, analysis_session, validate_merge_request};
use crate::{
    AgentConfig, State,
    process::{Cancellation, UsageCapture},
    prompts::truncate_chars_counted,
    state::rows,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const ROUTER_TIMEOUT: Duration = Duration::from_secs(12);
const ROUTER_RECENT_MESSAGES_LIMIT: i64 = 3;
const ROUTER_RECENT_MESSAGE_MAX_CHARS: usize = 240;
const ROUTER_CURRENT_MESSAGE_MAX_CHARS: usize = 1_200;

const ROUTER_SCHEMA: &str = r#"{"type":"object","properties":{"route":{"type":"string","enum":["native","orchestrate"]}},"required":["route"],"additionalProperties":false}"#;

const ROUTER_SYSTEM_PROMPT: &str = "\
你是仓库会话意图路由器，负责将用户的当前消息分流到 native 或 orchestrate，仅输出符合 JSON Schema 的 JSON。\n\
- native：普通聊天、技术答疑、代码解读、方案探讨与架构分析、只读信息核查，或简单会话画布创作与局部小改（markdown/code/svg/chart/mermaid、轻量单页 html/react/vue 原型，或对现有画布的局部样式/文案/单模块小改），不要求修改仓库文件，也不要求多文件并行拆分或规划操作开发任务。\n\
- orchestrate：要求新增/修改/删除仓库代码或配置、修 Bug、重构、制定开发计划、需要先澄清歧义再改代码、派发/取消/暂停/补充/干预子任务、执行测试/审查/简化/回滚/合并交付、承接上文要求立即动手实现/修改，或复杂会话画布需求（多模块/多页面交互原型、多面板仪表盘、复杂应用，或用户显式要求多文件拆分、并行构建画布模块）。\n\
边界模糊且可能涉及改代码、复杂多模块画布或任务编排时，优先返回 orchestrate。";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RouteTarget {
    Native,
    Orchestrate,
}

#[derive(Deserialize)]
struct RouterDecision {
    route: String,
}

enum FastPathOrContext {
    Orchestrate,
    Classify(Box<RouterContext>),
}

struct RouterContext {
    lead: AgentConfig,
    prompt: String,
}

fn parse_route_reply(raw: &str) -> Result<RouteTarget> {
    let parsed: RouterDecision = serde_json::from_str(raw.trim())?;
    match parsed.route.as_str() {
        "native" => Ok(RouteTarget::Native),
        "orchestrate" => Ok(RouteTarget::Orchestrate),
        other => anyhow::bail!("未知路由结果: {other}"),
    }
}

fn mentions_orchestration_skill(st: &State, repo: &Path, text: &str) -> bool {
    let names = crate::skills::mentioned_names(text);
    names.iter().any(|name| {
        matches!(name.as_str(), "grill-me" | "review" | "simplify")
            || crate::skills::is_builtin(name)
            || crate::skills::resolve_task_summary(st, repo, name)
                .ok()
                .flatten()
                .is_some()
    })
}

fn attachment_names(raw: &str) -> Vec<String> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn load_fast_path_or_context(
    st: &State,
    root: &str,
    session_id: &str,
    token: &str,
    source: i64,
    kind: &AnalysisKind,
) -> Result<FastPathOrContext> {
    let repo_path = Path::new(root);
    st.read(|db| {
        let r = analysis_session(db, session_id, token, kind)?;
        let (content, attachments, target_task_id): (String, String, Option<String>) = db.query_row(
            "SELECT content, attachments, target_task_id
             FROM messages
             WHERE requirement = ?1 AND id = ?2",
            params![session_id, source],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;

        if target_task_id.is_some() || !r["question"].is_null() || !r["plan"].is_null() {
            return Ok(FastPathOrContext::Orchestrate);
        }

        let latest_discussion: Option<Value> = db
            .query_row(
                "SELECT discussion
                 FROM messages
                 WHERE requirement = ?1 AND id < ?2 AND target_task_id IS NULL
                   AND interrupted = 0
                   AND (role != 'user' OR discussion IS NOT NULL)
                 ORDER BY id DESC LIMIT 1",
                params![session_id, source],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok());
        if latest_discussion.as_ref().is_some_and(|d| {
            matches!(
                d["status"].as_str(),
                Some("awaitingAnswer" | "awaitingConfirmation")
            )
        }) {
            return Ok(FastPathOrContext::Orchestrate);
        }

        if mentions_orchestration_skill(st, repo_path, &content) {
            return Ok(FastPathOrContext::Orchestrate);
        }

        if r["state"] == "artifact_ready"
            && r["candidate"]
                .as_str()
                .is_some_and(|sha| !sha.trim().is_empty())
            && validate_merge_request(&content, &r, &r).is_ok()
        {
            return Ok(FastPathOrContext::Orchestrate);
        }

        let lead = crate::SessionRef::Repository(session_id).read_agents(db)?.lead;
        let (active_tasks, completed_tasks): (i64, i64) = db.query_row(
            "SELECT
                 coalesce(sum(CASE WHEN state IN ('running','waiting','sleeping') THEN 1 ELSE 0 END), 0),
                 coalesce(sum(CASE WHEN state = 'artifact_ready' THEN 1 ELSE 0 END), 0)
             FROM tasks
             WHERE requirement = ?1 AND enabled = 1",
            [session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        let recent_rows = rows(
            db,
            "SELECT role, content
             FROM (
                 SELECT id, role, content
                 FROM messages
                 WHERE requirement = ?1 AND id < ?2
                 ORDER BY id DESC LIMIT ?3
             )
             ORDER BY id ASC",
            params![session_id, source, ROUTER_RECENT_MESSAGES_LIMIT],
        )?;
        let recent_messages: Vec<Value> = recent_rows
            .into_iter()
            .filter_map(|row| {
                let text = row["content"].as_str().unwrap_or("").trim();
                if text.is_empty() {
                    return None;
                }
                let (excerpt, _) = truncate_chars_counted(text, ROUTER_RECENT_MESSAGE_MAX_CHARS);
                Some(json!({
                    "role": row["role"],
                    "content": excerpt,
                }))
            })
            .collect();

        let active_canvases = crate::repo::canvas::list_active_index_for_prompt(db, session_id, 6)?;
        let canvas_summaries: Vec<Value> = active_canvases
            .iter()
            .map(|c| {
                let mut item = json!({
                    "slug": c.slug,
                    "kind": c.kind,
                });
                if let Some(count) = c.file_count.filter(|&n| n > 1) {
                    item["fileCount"] = json!(count);
                }
                item
            })
            .collect();

        let (current_excerpt, _) =
            truncate_chars_counted(content.trim(), ROUTER_CURRENT_MESSAGE_MAX_CHARS);
        let names = attachment_names(&attachments);
        let mut current = json!({ "content": current_excerpt });
        if !names.is_empty() {
            current["attachments"] = json!(names);
        }
        let mut payload = json!({
            "session": {
                "state": r["state"],
                "hasCandidate": r["candidate"].as_str().is_some_and(|sha| !sha.trim().is_empty()),
                "activeTasks": active_tasks,
                "completedTasks": completed_tasks,
            },
            "recentMessages": recent_messages,
            "currentMessage": current,
        });
        if !canvas_summaries.is_empty() {
            payload["canvases"] = Value::Array(canvas_summaries);
        }
        Ok(FastPathOrContext::Classify(Box::new(RouterContext {
            lead,
            prompt: payload.to_string(),
        })))
    })
}

pub(super) async fn route_message(
    st: &Arc<State>,
    root: &str,
    session_id: &str,
    token: &str,
    source: i64,
    kind: &AnalysisKind,
    cancel: &Cancellation,
) -> Result<RouteTarget> {
    ensure!(!cancel.is_cancelled(), "已停止");
    if !matches!(kind, AnalysisKind::Normal) {
        return Ok(RouteTarget::Orchestrate);
    }

    let st_read = Arc::clone(st);
    let root_read = root.to_owned();
    let session_read = session_id.to_owned();
    let token_read = token.to_owned();
    let kind_read = kind.clone();
    let prepared = tokio::task::spawn_blocking(move || {
        load_fast_path_or_context(
            &st_read,
            &root_read,
            &session_read,
            &token_read,
            source,
            &kind_read,
        )
    })
    .await
    .context("读取路由上下文任务异常退出")??;

    let ctx = match prepared {
        FastPathOrContext::Orchestrate => return Ok(RouteTarget::Orchestrate),
        FastPathOrContext::Classify(ctx) => ctx,
    };

    ensure!(!cancel.is_cancelled(), "已停止");
    let router_config = AgentConfig {
        provider: ctx.lead.provider.clone(),
        model: ctx.lead.model.clone(),
        effort: None,
    };

    #[cfg(test)]
    if let Some(reply) = st.agent.try_run_router_mock(
        Path::new(root),
        &router_config,
        Some(ROUTER_SYSTEM_PROMPT),
        &ctx.prompt,
        ROUTER_SCHEMA,
        cancel,
    ) {
        if cancel.is_cancelled() {
            anyhow::bail!("已停止");
        }
        return Ok(match reply.and_then(|raw| parse_route_reply(&raw)) {
            Ok(target) => target,
            Err(err) => {
                log::warn!("意图路由器 mock 失败，兜底编排通道: {err:#}");
                RouteTarget::Orchestrate
            }
        });
    } else if st.agent.mock_native_loop.is_some()
        && st.agent.mock.is_none()
        && st.agent.mock_session.is_none()
    {
        return Ok(RouteTarget::Native);
    } else if st.agent.mock.is_some() || st.agent.mock_session.is_some() {
        return Ok(RouteTarget::Orchestrate);
    }

    let router_cancel = Cancellation::default();
    let deadline = tokio::time::Instant::now() + ROUTER_TIMEOUT;
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let exec_st = Arc::clone(st);
    let exec_root = root.to_owned();
    let exec_session = session_id.to_owned();
    let exec_token = format!("router:{token}");
    let exec_cancel = router_cancel.clone();
    let exec_prompt = ctx.prompt;

    // Keep inner router execution un-aborted on timeout/cancel so provider cleanup finishes.
    tokio::spawn(async move {
        let options_dir = if Path::new(&exec_root).is_dir() {
            PathBuf::from(&exec_root)
        } else {
            exec_st.dir.clone()
        };
        let mut capture = UsageCapture::new().with_purpose("router");
        let res = exec_st
            .agent
            .run_composer_predict_with_events_async(
                &options_dir,
                router_config,
                true,
                Some(ROUTER_SYSTEM_PROMPT),
                &exec_prompt,
                ROUTER_SCHEMA,
                ROUTER_TIMEOUT,
                &exec_cancel,
                |event| capture.push(event),
            )
            .await;
        if capture.should_persist(res.is_ok(), exec_cancel.is_cancelled()) {
            let captured = capture.into_events();
            let persist = tokio::task::spawn_blocking(move || {
                if let Err(err) = exec_st.write_silent(|db| {
                    for ev in &captured {
                        super::super::log(db, &exec_session, None, Some(&exec_token), ev)?;
                    }
                    Ok(())
                }) {
                    log::warn!("无法记录路由调用用量: {err}");
                }
            });
            if !exec_cancel.is_cancelled() {
                let _ = persist.await;
            }
        }
        let _ = done_tx.send(res);
    });

    let raw_reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            router_cancel.cancel();
            anyhow::bail!("已停止");
        }
        _ = tokio::time::sleep_until(deadline) => {
            router_cancel.cancel();
            log::warn!("意图路由器超时，兜底编排通道");
            return Ok(RouteTarget::Orchestrate);
        }
        res = done_rx => match res {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) if cancel.is_cancelled() => anyhow::bail!("已停止"),
            Ok(Err(err)) => {
                log::warn!("意图路由器调用失败，兜底编排通道: {err:#}");
                return Ok(RouteTarget::Orchestrate);
            }
            Err(_) => {
                log::warn!("意图路由器任务异常退出，兜底编排通道");
                return Ok(RouteTarget::Orchestrate);
            }
        }
    };

    match parse_route_reply(&raw_reply) {
        Ok(target) => Ok(target),
        Err(err) => {
            log::warn!("意图路由器结果解析失败，兜底编排通道: {err:#}");
            Ok(RouteTarget::Orchestrate)
        }
    }
}
