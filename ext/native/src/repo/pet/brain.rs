//! Lightweight single-shot structured AI cortex and deterministic fallbacks for `/pet/*`.
//!
//! Reuses the sandboxed Codex/Antigravity single-turn structured JSON Schema path from
//! `process::Agent::run_composer_predict_with_events_async`, enforces independent `pet_slots`
//! cancellation and quota guardrails, records usage under `pet:*` attempts, and degrades
//! gracefully to local instinct templates whenever disabled, rate-limited, or unavailable.

use super::{
    forage,
    store::{
        self, BudgetDecision, check_and_reserve_ai_budget, optional_non_empty_string,
        persist_ai_profile_updates, persist_forage_gift, read_impression_in,
    },
    types::{
        ForageCandidate, MAX_FEED_CHARS, MAX_REPO_SUMMARY_CHARS, MAX_WHISPER_CHARS,
        MAX_WHISPER_HISTORY_ITEM_CHARS, MAX_WHISPER_HISTORY_ITEMS, PetConfig, PetFeedAiOutput,
        PetFeedKind, PetFeedResponse, PetForageAiOutput, PetForageResponse, PetGiftKind,
        PetProfile, PetQuoteRef, PetRepoImpression, PetThinkAiOutput, PetThinkResponse,
        PetThinkTrigger, PetWhisperAiOutput, PetWhisperResponse, normalize_action, normalize_mood,
    },
};
use crate::{
    AgentConfig,
    repo::capsule::SessionCapsule,
    state::{State, field, id},
};
use anyhow::{Context, Result, ensure};
use jiff::{Timestamp, tz::TimeZone};
use rusqlite::OptionalExtension;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

const PET_AI_TIMEOUT: Duration = Duration::from_secs(18);
const IMPRESSION_MILESTONES: [i64; 4] = [5, 15, 30, 60];
const FORAGE_FAMILIARITY_STEP: i64 = 2;
const MAX_SESSION_PULSE_CHARS: usize = 1_200;
const MAX_PULSE_TASKS: usize = 8;
const MAX_PULSE_BOARD_POSTS: usize = 3;

static THINK_SCHEMA: LazyLock<String> = LazyLock::new(|| {
    crate::repo::schema::<PetThinkAiOutput>().expect("pet think JSON Schema is valid")
});
static FORAGE_SCHEMA: LazyLock<String> = LazyLock::new(|| {
    crate::repo::schema::<PetForageAiOutput>().expect("pet forage JSON Schema is valid")
});
static WHISPER_SCHEMA: LazyLock<String> = LazyLock::new(|| {
    crate::repo::schema::<PetWhisperAiOutput>().expect("pet whisper JSON Schema is valid")
});
static FEED_SCHEMA: LazyLock<String> = LazyLock::new(|| {
    crate::repo::schema::<PetFeedAiOutput>().expect("pet feed JSON Schema is valid")
});

fn build_pet_system_prompt(pet_name: &str) -> String {
    let trimmed = pet_name.trim();
    let name = if trimmed.is_empty() { "墨灵" } else { trimmed };
    format!(
        "你是 Avalonz 研发工作台的共生黑猫/极光星核伴灵，名字叫{name}。你性格灵动、略带好奇与温和吐槽感，深度理解代码与多代理开发。你只能只读观察，绝不改文件或替用户派工。情绪字段必须严格取自 calm/curious/playful/focused/sleepy/proud/alert/grumpy/affectionate，动作字段必须严格取自 idle/walk/run/hop/perch/nap/stretch/bristle/celebrate/peek/orb。请严格按 JSON Schema 返回简短自然的中文 JSON，不加代码围栏或额外说明。"
    )
}

#[derive(Clone, Debug, Default)]
struct SceneContext {
    language_hint: String,
    canvas_count: u64,
    win_streak: u64,
    fail_streak: u64,
    is_late_night: bool,
    local_hour: i8,
}

fn current_local_hour() -> i8 {
    let tz = TimeZone::try_system().unwrap_or(TimeZone::UTC);
    Timestamp::now().to_zoned_datetime(tz).hour()
}

fn is_late_night_hour(hour: i8) -> bool {
    !(5..23).contains(&hour)
}

fn load_scene_context_sync(
    st: &State,
    root: Option<&str>,
    requirement: Option<&str>,
    context_obj: Option<&Value>,
) -> SceneContext {
    let local_hour = current_local_hour();
    let ctx_lang = context_obj
        .and_then(|v| v.get("languageHint"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let ctx_canvases = context_obj
        .and_then(|v| v.get("canvasCount"))
        .and_then(Value::as_u64);
    let win_streak = context_obj
        .and_then(|v| v.get("winStreak"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let fail_streak = context_obj
        .and_then(|v| v.get("failStreak"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let is_late_night = context_obj
        .and_then(|v| v.get("isLateNight"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| is_late_night_hour(local_hour));

    let (db_lang, db_canvases) = st
        .read_snapshot(|db| {
            let lang = match root {
                Some(r) => read_impression_in(db, r)?
                    .map(|imp| imp.language_hint)
                    .unwrap_or_default(),
                None => String::new(),
            };
            let canvases: i64 = if let Some(rid) = requirement {
                db.query_row(
                    "SELECT COUNT(*) FROM session_canvases WHERE requirement=?1 AND archived=0",
                    [rid],
                    |r| r.get(0),
                )
                .unwrap_or(0)
            } else if let Some(r) = root {
                db.query_row(
                    "SELECT COUNT(*) FROM session_canvases WHERE root=?1 AND archived=0",
                    [r],
                    |r| r.get(0),
                )
                .unwrap_or(0)
            } else {
                0
            };
            Ok((lang, u64::try_from(canvases.max(0)).unwrap_or(0)))
        })
        .unwrap_or_default();

    SceneContext {
        language_hint: ctx_lang.unwrap_or(db_lang),
        canvas_count: ctx_canvases.unwrap_or(db_canvases),
        win_streak,
        fail_streak,
        is_late_night,
        local_hour,
    }
}

async fn load_scene_context(
    st: &Arc<State>,
    root: Option<&str>,
    requirement: Option<&str>,
    context_obj: Option<Value>,
) -> SceneContext {
    let st = Arc::clone(st);
    let root = root.map(str::to_owned);
    let requirement = requirement.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        load_scene_context_sync(&st, root.as_deref(), requirement.as_deref(), context_obj.as_ref())
    })
    .await
    .unwrap_or_else(|_| {
        let local_hour = current_local_hour();
        SceneContext {
            is_late_night: is_late_night_hour(local_hour),
            local_hour,
            ..SceneContext::default()
        }
    })
}

fn scene_context_line(scene: &SceneContext) -> String {
    let mut parts = Vec::new();
    if !scene.language_hint.is_empty() {
        parts.push(format!("仓库主语言={}", scene.language_hint));
    }
    if scene.canvas_count > 0 {
        parts.push(format!("活跃画布={}", scene.canvas_count));
    }
    if scene.win_streak >= 2 {
        parts.push(format!("连续交付/通过连胜={}（语气可带得意与轻快鼓劲）", scene.win_streak));
    }
    if scene.fail_streak >= 2 {
        parts.push(format!("连续验证受挫={}（语气克制共情、聚焦排查）", scene.fail_streak));
    }
    if scene.is_late_night {
        parts.push(format!(
            "当前时段=深夜({:02}:xx，语气放轻柔和，可温柔提醒护眼休息)",
            scene.local_hour.clamp(0, 23)
        ));
    } else {
        parts.push(format!("当前时段={:02}:xx", scene.local_hour.clamp(0, 23)));
    }
    parts.join(", ")
}

fn strip_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some((open, rest)) = trimmed.split_once('\n') else {
        return trimmed;
    };
    if !open.trim_start().starts_with("```") {
        return trimmed;
    }
    let Some((body, close)) = rest.rsplit_once('\n') else {
        return trimmed;
    };
    if close.trim() == "```" {
        body.trim()
    } else {
        trimmed
    }
}

fn truncate_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in raw.trim().chars().enumerate() {
        if idx >= max_chars {
            break;
        }
        out.push(ch);
    }
    out
}

fn clean_opt_text(raw: Option<String>, max_chars: usize) -> Option<String> {
    raw.map(|s| truncate_text(&s, max_chars))
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
}

struct WhisperHistoryTurn {
    role: &'static str,
    text: String,
}

fn parse_whisper_history(body: &Value) -> Vec<WhisperHistoryTurn> {
    let Some(items) = body.get("history").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut parsed = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(raw_role) = obj.get("role").and_then(Value::as_str) else {
            continue;
        };
        let role = match raw_role.trim().to_ascii_lowercase().as_str() {
            "user" | "developer" => "user",
            "pet" | "assistant" => "pet",
            _ => continue,
        };
        let Some(raw_text) = obj.get("text").and_then(Value::as_str) else {
            continue;
        };
        let text = truncate_text(raw_text, MAX_WHISPER_HISTORY_ITEM_CHARS);
        if !text.is_empty() {
            parsed.push(WhisperHistoryTurn { role, text });
        }
    }
    if parsed.len() > MAX_WHISPER_HISTORY_ITEMS {
        let start = parsed.len() - MAX_WHISPER_HISTORY_ITEMS;
        parsed.drain(..start);
    }
    parsed
}

fn format_whisper_history(turns: &[WhisperHistoryTurn]) -> String {
    if turns.is_empty() {
        return String::new();
    }
    let mut out = String::from("近期耳语对话(由旧到新):\n");
    for turn in turns {
        let speaker = if turn.role == "user" {
            "开发者"
        } else {
            "猫灵"
        };
        let _ = writeln!(out, "- {speaker}: {}", turn.text.replace('\n', " "));
    }
    out
}

fn pulse_task_priority(state: &str, sleeping: bool) -> u8 {
    match state {
        "failed" | "error" => 0,
        _ if sleeping || state == "sleeping" => 1,
        "running" | "starting" => 2,
        "waiting" => 3,
        _ => 4,
    }
}

fn load_session_pulse_sync(
    st: &State,
    root: Option<&str>,
    requirement: &str,
) -> Option<String> {
    st.read_snapshot(|db| {
        let session_row: Option<(String, String, String, Option<String>)> = if let Some(r) = root {
            db.query_row(
                "SELECT goal, state, branch, error FROM sessions WHERE id=?1 AND root=?2",
                [requirement, r],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?
        } else {
            db.query_row(
                "SELECT goal, state, branch, error FROM sessions WHERE id=?1",
                [requirement],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?
        };
        let Some((goal, state, branch, session_err)) = session_row else {
            return Ok(None);
        };

        let mut pulse = String::new();
        let _ = writeln!(
            pulse,
            "目标={} | 状态={} | 分支={}",
            truncate_text(&goal.replace('\n', " "), 120),
            state.trim(),
            truncate_text(branch.trim(), 48),
        );
        if let Some(err) = session_err.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let _ = writeln!(pulse, "会话报错={}", truncate_text(&err.replace('\n', " "), 120));
        }

        struct PulseTask {
            plan_key: String,
            state: String,
            stage: String,
            error: Option<String>,
            sleeping: bool,
            sleep_reason: Option<String>,
            ordinal: i64,
        }
        let mut tasks = Vec::new();
        {
            let mut stmt = db.prepare(
                "SELECT t.plan_key, t.state, t.stage, t.error, t.ordinal,
                        bc.sleep_after_post_id, bc.sleep_reason
                 FROM tasks t
                 LEFT JOIN board_cursors bc
                   ON bc.requirement = t.requirement AND bc.task_id = t.id
                 WHERE t.requirement=?1 AND t.enabled=1
                 ORDER BY t.ordinal ASC",
            )?;
            for row in stmt.query_map([requirement], |r| {
                let sleep_after: Option<i64> = r.get(5)?;
                let state: String = r.get(1)?;
                let sleeping = sleep_after.is_some() || state == "sleeping";
                Ok(PulseTask {
                    plan_key: r.get(0)?,
                    state,
                    stage: r.get(2)?,
                    error: r.get(3)?,
                    ordinal: r.get(4)?,
                    sleeping,
                    sleep_reason: if sleeping { r.get(6)? } else { None },
                })
            })? {
                tasks.push(row?);
            }
        }

        if !tasks.is_empty() {
            let total = tasks.len();
            let running = tasks
                .iter()
                .filter(|t| matches!(t.state.as_str(), "running" | "starting") && !t.sleeping)
                .count();
            let sleeping = tasks.iter().filter(|t| t.sleeping).count();
            let failed = tasks
                .iter()
                .filter(|t| matches!(t.state.as_str(), "failed" | "error"))
                .count();
            let done = tasks
                .iter()
                .filter(|t| matches!(t.state.as_str(), "artifact_ready" | "completed" | "merged"))
                .count();
            let _ = writeln!(
                pulse,
                "任务概览: 共{total}项 (运行{running}/休眠{sleeping}/失败{failed}/完成{done})"
            );

            tasks.sort_by_key(|t| (pulse_task_priority(&t.state, t.sleeping), t.ordinal));
            for task in tasks
                .iter()
                .filter(|t| pulse_task_priority(&t.state, t.sleeping) <= 3)
                .take(MAX_PULSE_TASKS)
            {
                let mut line = format!(
                    "- {} [{}/{}]",
                    truncate_text(&task.plan_key, 32),
                    task.state.trim(),
                    truncate_text(&task.stage, 28)
                );
                if let Some(reason) = task
                    .sleep_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = write!(line, " 休眠原因={}", truncate_text(&reason.replace('\n', " "), 60));
                }
                if let Some(err) = task
                    .error
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = write!(line, " 错误={}", truncate_text(&err.replace('\n', " "), 64));
                }
                let _ = writeln!(pulse, "{line}");
            }
        }

        let mut posts = Vec::new();
        {
            let mut stmt = db.prepare(
                "SELECT bp.id, bp.kind, bp.author_key, bp.body
                 FROM board_posts bp
                 WHERE bp.requirement=?1
                   AND ((bp.pinned=1 AND bp.kind IN ('contract','decision')) OR bp.kind='blocker')
                   AND NOT EXISTS (
                       SELECT 1 FROM board_posts newer
                       WHERE newer.requirement = bp.requirement AND newer.supersedes = bp.id
                   )
                 ORDER BY CASE WHEN bp.kind='blocker' THEN 0 ELSE 1 END, bp.id DESC
                 LIMIT ?2",
            )?;
            for row in stmt.query_map(rusqlite::params![requirement, MAX_PULSE_BOARD_POSTS as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })? {
                posts.push(row?);
            }
        }
        if !posts.is_empty() {
            let _ = writeln!(pulse, "关键公告(置顶契约/未决阻塞):");
            for (post_id, kind, author, body) in posts {
                let _ = writeln!(
                    pulse,
                    "- #{post_id}[{kind}/{}]: {}",
                    truncate_text(&author, 24),
                    truncate_text(&body.replace('\n', " "), 90),
                );
            }
        }

        let capsule_raw: Option<String> = db
            .query_row(
                "SELECT capsule FROM session_capsules WHERE requirement=?1",
                [requirement],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = capsule_raw
            && let Ok(capsule) = serde_json::from_str::<SessionCapsule>(&raw)
        {
            let mut snippets = Vec::new();
            for item in capsule.pitfalls.iter().take(2) {
                let s = truncate_text(&item.replace('\n', " "), 64);
                if !s.is_empty() {
                    snippets.push(format!("卡点:{s}"));
                }
            }
            for item in capsule.open_items.iter().take(2) {
                let s = truncate_text(&item.replace('\n', " "), 64);
                if !s.is_empty() {
                    snippets.push(format!("待办:{s}"));
                }
            }
            for item in capsule.progress.iter().take(2) {
                let s = truncate_text(&item.replace('\n', " "), 64);
                if !s.is_empty() {
                    snippets.push(format!("进展:{s}"));
                }
            }
            if snippets.is_empty() {
                for item in capsule.decisions.iter().take(2) {
                    let s = truncate_text(&item.replace('\n', " "), 64);
                    if !s.is_empty() {
                        snippets.push(format!("决策:{s}"));
                    }
                }
            }
            if !snippets.is_empty() {
                let _ = writeln!(pulse, "胶囊精华: {}", snippets.join(" ; "));
            }
        }

        let trimmed = truncate_text(&pulse, MAX_SESSION_PULSE_CHARS);
        Ok((!trimmed.is_empty()).then_some(trimmed))
    })
    .ok()
    .flatten()
}

async fn load_session_pulse(
    st: &Arc<State>,
    root: Option<&str>,
    requirement: Option<&str>,
) -> Option<String> {
    let rid = requirement?.to_owned();
    let st = Arc::clone(st);
    let root = root.map(str::to_owned);
    tokio::task::spawn_blocking(move || load_session_pulse_sync(&st, root.as_deref(), &rid))
        .await
        .ok()
        .flatten()
}

fn should_refresh_repo_summary(prev: Option<&PetRepoImpression>, delta: i64) -> bool {
    let Some(imp) = prev else {
        return true;
    };
    if imp.summary.trim().is_empty() {
        return true;
    }
    let next_fam = imp.familiarity.saturating_add(delta);
    IMPRESSION_MILESTONES
        .iter()
        .any(|&threshold| imp.familiarity < threshold && next_fam >= threshold)
}

fn build_deterministic_repo_summary(
    root: &str,
    candidate: &ForageCandidate,
    prev_lang: &str,
) -> String {
    let repo_name = Path::new(root)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("当前仓库");
    let lang = if !candidate.language_hint.trim().is_empty() {
        candidate.language_hint.trim()
    } else {
        prev_lang.trim()
    };
    let focus = match (candidate.kind, candidate.file_path.as_deref()) {
        (PetGiftKind::Hotspot, Some(path)) => format!("近期高频与热点模块集中在 {path}"),
        (PetGiftKind::Todo, Some(path)) => format!("源码脉络常活跃在 {path} 等处"),
        (PetGiftKind::Contract, _) => "团队通过公告板契约持续推进协作".to_owned(),
        (PetGiftKind::Memory, _) => "仓库已沉淀稳定的架构与工程约定记忆".to_owned(),
        (PetGiftKind::Insight, _) => "会话画布与技术文档正同步演进".to_owned(),
        (PetGiftKind::Commit, _) => "近期提交迭代活跃、代码节奏紧凑".to_owned(),
        (PetGiftKind::Hotspot | PetGiftKind::Todo, None) => {
            "猫灵正持续熟悉这里的目录结构与开发节奏".to_owned()
        }
    };
    let raw = if !lang.is_empty() {
        format!("{repo_name} 以 {lang} 为主，{focus}。")
    } else {
        format!("{repo_name} 领地脉络渐明，{focus}。")
    };
    truncate_text(&raw, MAX_REPO_SUMMARY_CHARS)
}

fn resolve_effective_agent_config(
    st: &State,
    config: &PetConfig,
    root: Option<&str>,
    requirement: Option<&str>,
) -> (AgentConfig, bool) {
    if let Some(custom) = &config.model {
        return (custom.clone(), false);
    }
    let fallback = requirement
        .and_then(|rid| {
            st.read_snapshot(|db| {
                if let Some(root_str) = root {
                    db.query_row(
                        "SELECT lead_config FROM sessions WHERE id=?1 AND root=?2",
                        [rid, root_str],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(Into::into)
                } else {
                    db.query_row(
                        "SELECT lead_config FROM sessions WHERE id=?1",
                        [rid],
                        |r| r.get::<_, String>(0),
                    )
                    .map_err(Into::into)
                }
            })
            .ok()
        })
        .and_then(|raw| serde_json::from_str::<AgentConfig>(&raw).ok())
        .and_then(|cfg| store::normalize_agent_config(cfg).ok())
        .map(|cfg| AgentConfig {
            provider: cfg.provider,
            model: cfg.model,
            effort: None,
        })
        .unwrap_or_default();
    (fallback, true)
}

async fn invoke_pet_ai<T: DeserializeOwned>(
    st: &Arc<State>,
    lane: &str,
    root: Option<&str>,
    requirement: Option<&str>,
    config: &PetConfig,
    pet_name: &str,
    prompt: String,
    schema: &'static str,
) -> std::result::Result<T, &'static str> {
    let slot_guard = st.begin_pet_slot(lane);
    let cancel = slot_guard.cancellation();
    let (effective_config, resolve_lowest_effort) =
        resolve_effective_agent_config(st, config, root, requirement);
    let pet_attempt = format!("pet:{}", id());
    let system_prompt = build_pet_system_prompt(pet_name);

    let deadline = tokio::time::Instant::now() + PET_AI_TIMEOUT;
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let exec_st = Arc::clone(st);
    let exec_cancel = cancel.clone();
    let exec_root = root.map(str::to_owned);
    let exec_req = requirement.map(str::to_owned);

    tokio::spawn(async move {
        let options_dir = exec_root
            .as_deref()
            .filter(|r| Path::new(r).is_dir())
            .map(PathBuf::from)
            .unwrap_or_else(|| exec_st.dir.clone());
        let mut captured = Vec::new();
        let mut has_valid_usage = false;
        let res = exec_st
            .agent
            .run_composer_predict_with_events_async(
                &options_dir,
                effective_config,
                resolve_lowest_effort,
                Some(&system_prompt),
                &prompt,
                schema,
                PET_AI_TIMEOUT,
                &exec_cancel,
                |event| {
                    if matches!(event["kind"].as_str(), Some("usage" | "turn_status")) {
                        if event["kind"] == "usage"
                            && (event["input"].is_u64()
                                || event["cached"].is_u64()
                                || event["output"].is_u64())
                        {
                            has_valid_usage = true;
                        }
                        captured.push(event);
                    }
                },
            )
            .await;

        let should_persist = has_valid_usage
            || (!exec_cancel.is_cancelled() && res.is_ok() && !captured.is_empty());
        if should_persist && let Some(req_id) = exec_req {
            let persist_handle = tokio::task::spawn_blocking(move || {
                let _ = exec_st.write_silent(|db| {
                    for ev in &captured {
                        crate::repo::log(db, &req_id, None, Some(&pet_attempt), ev)?;
                    }
                    Ok(())
                });
            });
            if !exec_cancel.is_cancelled() {
                let _ = persist_handle.await;
            }
        }
        let _ = done_tx.send(res);
    });

    let raw_reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("cancelled"),
        _ = tokio::time::sleep_until(deadline) => {
            cancel.cancel();
            return Err("timeout");
        }
        res = done_rx => match res {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) if cancel.is_cancelled() => return Err("cancelled"),
            Ok(Err(err)) => {
                log::warn!("猫灵 AI 推理失败({lane}): {err:#}");
                return Err("ai_error");
            }
            Err(_) => return Err("ai_error"),
        },
    };

    if cancel.is_cancelled() {
        return Err("cancelled");
    }
    let parsed = serde_json::from_str::<T>(strip_code_fence(&raw_reply)).map_err(|_| "parse_error");
    drop(slot_guard);
    parsed
}

fn fallback_think(trigger: PetThinkTrigger, reason: &str) -> PetThinkResponse {
    let (action, mood, morph, bubble) = match trigger {
        PetThinkTrigger::TaskDone => ("celebrate", "proud", 0.72, Some("子任务顺顺利利收尾啦，星核发亮！")),
        PetThinkTrigger::VerifyFail => ("bristle", "grumpy", 0.25, Some("验证又卡了一下，我帮你在边上盯着报错。")),
        PetThinkTrigger::Watchdog => ("bristle", "alert", 0.35, Some("Watchdog 响了，快去看看有没有任务卡住！")),
        PetThinkTrigger::Delivery => ("orb", "proud", 1.0, Some("交付合并成功！极光光灵全都归核啦。")),
        PetThinkTrigger::Idle => ("nap", "sleepy", 0.1, Some("工坊好安静，我先蜷在边上打个小盹。")),
        PetThinkTrigger::Wander => ("walk", "curious", 0.15, None),
    };
    PetThinkResponse {
        action: action.to_owned(),
        mood: mood.to_owned(),
        morph,
        bubble: bubble.map(str::to_owned),
        diary_entry: None,
        quirk_hint: None,
        degraded: true,
        reason: Some(reason.to_owned()),
    }
}

fn profile_context_line(profile: &PetProfile) -> String {
    format!(
        "名字={}, 心情={}, 羁绊={}, 阶段={}, 已穿戴配饰={:?}, 怪癖={:?}",
        profile.name,
        profile.mood,
        profile.bond,
        profile.stage,
        profile.equipped_accessories,
        profile.quirks
    )
}

pub(super) async fn think_async(st: &Arc<State>, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let raw_trigger = body
        .get("trigger")
        .and_then(Value::as_str)
        .unwrap_or("wander");
    let trigger = PetThinkTrigger::parse(raw_trigger).context("无效的思考触发类型 trigger")?;
    let root = optional_non_empty_string(body, "root")?;
    let requirement = optional_non_empty_string(body, "requirement")?;
    let context_val = body.get("context").cloned();
    let context_summary = context_val
        .as_ref()
        .map(|v| truncate_text(&v.to_string(), 600))
        .unwrap_or_else(|| "{}".to_owned());

    let budget = {
        let st = Arc::clone(st);
        tokio::task::spawn_blocking(move || check_and_reserve_ai_budget(&st, true))
            .await
            .context("检查猫灵额度任务异常退出")??
    };
    let BudgetDecision::Allowed { config, profile } = budget else {
        let BudgetDecision::Degraded { reason } = budget else {
            unreachable!()
        };
        return Ok(serde_json::to_value(fallback_think(trigger, reason))?);
    };

    let scene = load_scene_context(st, root.as_deref(), requirement.as_deref(), context_val).await;
    let prompt = format!(
        "当前触发事件: {}\n猫灵状态: {}\n环境语境: {}\n工作台摘要: {}\n请结合主语言、连胜连败、画布与深夜语境，决定下一步动作、情绪、星核变形度(0~1)及可选简短独白或怪癖提示。",
        trigger.as_str(),
        profile_context_line(&profile),
        scene_context_line(&scene),
        context_summary
    );

    match invoke_pet_ai::<PetThinkAiOutput>(
        st,
        "think",
        root.as_deref(),
        requirement.as_deref(),
        &config,
        &profile.name,
        prompt,
        THINK_SCHEMA.as_str(),
    )
    .await
    {
        Ok(ai) => {
            let action = normalize_action(&ai.action, "walk").to_owned();
            let mood = normalize_mood(&ai.mood).to_owned();
            let morph = ai.morph.clamp(0.0, 1.0);
            let bubble = clean_opt_text(ai.bubble, 48);
            let diary_entry = clean_opt_text(ai.diary_entry, 80);
            let quirk_hint = clean_opt_text(ai.quirk_hint, 28);
            let st_save = Arc::clone(st);
            let root_save = root.clone();
            let mood_save = mood.clone();
            let diary_save = diary_entry.clone();
            let quirk_save = quirk_hint.clone();
            let _ = tokio::task::spawn_blocking(move || {
                persist_ai_profile_updates(
                    &st_save,
                    root_save.as_deref(),
                    &mood_save,
                    diary_save.as_deref(),
                    quirk_save.as_deref(),
                    1,
                )
            })
            .await;

            Ok(serde_json::to_value(PetThinkResponse {
                action,
                mood,
                morph,
                bubble,
                diary_entry,
                quirk_hint,
                degraded: false,
                reason: None,
            })?)
        }
        Err(reason) => Ok(serde_json::to_value(fallback_think(trigger, reason))?),
    }
}

pub(super) async fn forage_async(st: &Arc<State>, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let root = field(body, "root")?.trim().to_owned();
    ensure!(!root.is_empty(), "缺少字段 root");
    let manual = body["manual"] == true;
    let requirement = optional_non_empty_string(body, "requirement")?;

    let (candidate_opt, prev_impression) = {
        let st = Arc::clone(st);
        let root_scan = root.clone();
        tokio::task::spawn_blocking(move || {
            st.read_snapshot(|db| {
                let prev = read_impression_in(db, &root_scan)?;
                let cursor = prev.as_ref().map_or(0, |i| i.forage_cursor);
                let candidate = forage::scan_repository(db, &root_scan, cursor)?;
                Ok((candidate, prev))
            })
        })
        .await
        .context("只读扫描仓库任务异常退出")??
    };

    let Some(candidate) = candidate_opt else {
        return Ok(serde_json::to_value(PetForageResponse {
            gift: None,
            degraded: true,
            reason: Some("nothing_found".to_owned()),
        })?);
    };

    let refresh_summary =
        should_refresh_repo_summary(prev_impression.as_ref(), FORAGE_FAMILIARITY_STEP);
    let prev_lang = prev_impression
        .as_ref()
        .map(|i| i.language_hint.as_str())
        .unwrap_or("");
    let prev_summary = prev_impression
        .as_ref()
        .map(|i| i.summary.trim())
        .unwrap_or("");

    let budget = {
        let st = Arc::clone(st);
        tokio::task::spawn_blocking(move || check_and_reserve_ai_budget(&st, !manual))
            .await
            .context("检查猫灵探险额度任务异常退出")??
    };

    let (title, note, diary_entry, repo_summary, degraded, reason) = match budget {
        BudgetDecision::Allowed { config, profile } => {
            let mut scene = load_scene_context(st, Some(&root), requirement.as_deref(), None).await;
            if scene.language_hint.is_empty() && !candidate.language_hint.is_empty() {
                scene.language_hint = candidate.language_hint.clone();
            }
            let summary_hint = if refresh_summary {
                if prev_summary.is_empty() {
                    "请顺手在 repoSummary 字段用 24-60 字凝练一句该仓库的领地画像（体现主语言、架构或活跃热点）。".to_owned()
                } else {
                    format!(
                        "旧领地印象: {}\n熟悉度跨阶，请顺手在 repoSummary 字段用 24-60 字迭代凝练一句更新后的领地画像。",
                        truncate_text(prev_summary, MAX_REPO_SUMMARY_CHARS)
                    )
                }
            } else {
                "本次无需更新领地画像，repoSummary 请填 null。".to_owned()
            };
            let prompt = format!(
                "猫灵状态: {}\n环境语境: {}\n刚在仓库里只读发现了如下线索:\n{}\n{}\n请用你的性格和当前仓库语境把它包装成一张简短有趣的发现纸条。",
                profile_context_line(&profile),
                scene_context_line(&scene),
                candidate.raw_context,
                summary_hint
            );
            match invoke_pet_ai::<PetForageAiOutput>(
                st,
                "forage",
                Some(&root),
                requirement.as_deref(),
                &config,
                &profile.name,
                prompt,
                FORAGE_SCHEMA.as_str(),
            )
            .await
            {
                Ok(ai) => {
                    let t = truncate_text(&ai.title, 32);
                    let n = truncate_text(&ai.note, 96);
                    let next_summary = if refresh_summary {
                        clean_opt_text(ai.repo_summary, MAX_REPO_SUMMARY_CHARS).or_else(|| {
                            Some(build_deterministic_repo_summary(&root, &candidate, prev_lang))
                        })
                    } else {
                        None
                    };
                    (
                        if t.is_empty() {
                            candidate.fallback_title.clone()
                        } else {
                            t
                        },
                        if n.is_empty() {
                            candidate.fallback_note.clone()
                        } else {
                            n
                        },
                        clean_opt_text(ai.diary_entry, 80),
                        next_summary,
                        false,
                        None,
                    )
                }
                Err(err_reason) => (
                    candidate.fallback_title.clone(),
                    candidate.fallback_note.clone(),
                    None,
                    refresh_summary
                        .then(|| build_deterministic_repo_summary(&root, &candidate, prev_lang)),
                    true,
                    Some(err_reason.to_owned()),
                ),
            }
        }
        BudgetDecision::Degraded { reason } => (
            candidate.fallback_title.clone(),
            candidate.fallback_note.clone(),
            None,
            refresh_summary
                .then(|| build_deterministic_repo_summary(&root, &candidate, prev_lang)),
            true,
            Some(reason.to_owned()),
        ),
    };

    let st_save = Arc::clone(st);
    let gift = tokio::task::spawn_blocking(move || {
        persist_forage_gift(
            &st_save,
            &root,
            candidate.kind,
            &title,
            &note,
            candidate.file_path.as_deref(),
            candidate.line,
            candidate.quote_text.as_deref(),
            &candidate.fingerprint,
            &candidate.language_hint,
            diary_entry.as_deref(),
            repo_summary.as_deref(),
        )
    })
    .await
    .context("保存猫灵礼物任务异常退出")??;

    Ok(serde_json::to_value(PetForageResponse {
        gift: Some(gift),
        degraded,
        reason,
    })?)
}

pub(super) async fn whisper_async(st: &Arc<State>, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let raw_text = field(body, "text")?.trim();
    ensure!(!raw_text.is_empty(), "耳语内容不能为空");
    let text = truncate_text(raw_text, MAX_WHISPER_CHARS);
    let root = optional_non_empty_string(body, "root")?;
    let requirement = optional_non_empty_string(body, "requirement")?;
    let history = parse_whisper_history(body);

    let budget = {
        let st = Arc::clone(st);
        tokio::task::spawn_blocking(move || check_and_reserve_ai_budget(&st, false))
            .await
            .context("检查耳语额度任务异常退出")??
    };
    let BudgetDecision::Allowed { config, profile } = budget else {
        let BudgetDecision::Degraded { reason } = budget else {
            unreachable!()
        };
        return Ok(serde_json::to_value(PetWhisperResponse {
            reply: "喵呜，我现在处于省电本能模式，先乖乖在旁边陪你写代码。".to_owned(),
            mood: "calm".to_owned(),
            action: "idle".to_owned(),
            draft_suggestion: None,
            quote_ref: None,
            degraded: true,
            reason: Some(reason.to_owned()),
        })?);
    };

    let scene = load_scene_context(
        st,
        root.as_deref(),
        requirement.as_deref(),
        body.get("context").cloned(),
    )
    .await;
    let session_pulse = load_session_pulse(st, root.as_deref(), requirement.as_deref()).await;
    let history_block = format_whisper_history(&history);
    let mut prompt = format!(
        "猫灵状态: {}\n环境语境: {}\n",
        profile_context_line(&profile),
        scene_context_line(&scene),
    );
    if let Some(pulse) = session_pulse {
        let _ = writeln!(prompt, "当前会话只读脉搏:\n{pulse}");
    }
    if !history_block.is_empty() {
        prompt.push_str(&history_block);
    }
    let _ = write!(
        prompt,
        "开发者本轮轻声说: {text}\n请结合主语言、会话只读脉搏、画布、上文对话与时段语境，用 1-2 句温暖又机灵的中文准确回应（只读观察，绝不代发指令或修改代码）；若对方想向主协调员提需求，可在 draftSuggestion 给一句草稿供人工确认，否则填 null。"
    );

    match invoke_pet_ai::<PetWhisperAiOutput>(
        st,
        "whisper",
        root.as_deref(),
        requirement.as_deref(),
        &config,
        &profile.name,
        prompt,
        WHISPER_SCHEMA.as_str(),
    )
    .await
    {
        Ok(ai) => {
            let reply = truncate_text(&ai.reply, 120);
            let mood = normalize_mood(&ai.mood).to_owned();
            let action = normalize_action(&ai.action, "stretch").to_owned();
            let draft_suggestion = clean_opt_text(ai.draft_suggestion, 160);
            let st_save = Arc::clone(st);
            let root_save = root.clone();
            let mood_save = mood.clone();
            let _ = tokio::task::spawn_blocking(move || {
                persist_ai_profile_updates(&st_save, root_save.as_deref(), &mood_save, None, None, 2)
            })
            .await;

            Ok(serde_json::to_value(PetWhisperResponse {
                reply: if reply.is_empty() {
                    "收到啦，耳朵竖起来了。".to_owned()
                } else {
                    reply
                },
                mood,
                action,
                draft_suggestion,
                quote_ref: None,
                degraded: false,
                reason: None,
            })?)
        }
        Err(reason) => Ok(serde_json::to_value(PetWhisperResponse {
            reply: "刚才走了个神，耳尖抖了抖，你可以再叫我一次。".to_owned(),
            mood: "curious".to_owned(),
            action: "idle".to_owned(),
            draft_suggestion: None,
            quote_ref: None,
            degraded: true,
            reason: Some(reason.to_owned()),
        })?),
    }
}

pub(super) async fn feed_async(st: &Arc<State>, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let raw_kind = body
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("text");
    let kind = PetFeedKind::parse(raw_kind).context("无效的投喂类型 kind")?;
    let raw_content = field(body, "content")?.trim();
    ensure!(!raw_content.is_empty(), "投喂内容不能为空");
    let content = truncate_text(raw_content, MAX_FEED_CHARS);
    let root = optional_non_empty_string(body, "root")?;
    let requirement = optional_non_empty_string(body, "requirement")?;
    let file_path = optional_non_empty_string(body, "filePath")?;
    let line_start = body.get("lineStart").and_then(Value::as_i64).filter(|n| *n >= 1);
    let line_end = body.get("lineEnd").and_then(Value::as_i64).filter(|n| *n >= 1);

    let quote_ref = file_path.as_ref().map(|path| PetQuoteRef {
        path: path.clone(),
        line_start,
        line_end,
        text: Some(truncate_text(&content, 200)),
        label: None,
    });
    let fallback_error_draft = (kind == PetFeedKind::Error).then(|| {
        format!(
            "请帮我排查以下报错：{}",
            truncate_text(&content, 120).replace('\n', " ")
        )
    });

    let budget = {
        let st = Arc::clone(st);
        tokio::task::spawn_blocking(move || check_and_reserve_ai_budget(&st, false))
            .await
            .context("检查投喂额度任务异常退出")??
    };
    let BudgetDecision::Allowed { config, profile } = budget else {
        let BudgetDecision::Degraded { reason } = budget else {
            unreachable!()
        };
        let (reaction, mood, bubble) = fallback_feed_reaction(kind);
        return Ok(serde_json::to_value(PetFeedResponse {
            reaction: reaction.to_owned(),
            mood: mood.to_owned(),
            bubble: bubble.to_owned(),
            draft_suggestion: fallback_error_draft,
            quote_ref,
            degraded: true,
            reason: Some(reason.to_owned()),
        })?);
    };

    let scene = load_scene_context(st, root.as_deref(), requirement.as_deref(), None).await;
    let prompt = format!(
        "猫灵状态: {}\n环境语境: {}\n开发者投喂了一份 [{}] 片段（文件={:?}, 行={:?}..{:?}）:\n{}\n请给出权威动作反应、权威情绪、1-2 句极短创意吐槽或排查灵感；如适合转交给协调员跟进，在 draftSuggestion 提供一句待确认草稿，否则填 null。",
        profile_context_line(&profile),
        scene_context_line(&scene),
        kind.as_str(),
        file_path,
        line_start,
        line_end,
        content
    );

    match invoke_pet_ai::<PetFeedAiOutput>(
        st,
        "feed",
        root.as_deref(),
        requirement.as_deref(),
        &config,
        &profile.name,
        prompt,
        FEED_SCHEMA.as_str(),
    )
    .await
    {
        Ok(ai) => {
            let reaction = normalize_action(&ai.reaction, "hop").to_owned();
            let mood = normalize_mood(&ai.mood).to_owned();
            let bubble = truncate_text(&ai.bubble, 110);
            let draft_suggestion = clean_opt_text(ai.draft_suggestion, 160);
            let st_save = Arc::clone(st);
            let root_save = root.clone();
            let mood_save = mood.clone();
            let _ = tokio::task::spawn_blocking(move || {
                persist_ai_profile_updates(&st_save, root_save.as_deref(), &mood_save, None, None, 3)
            })
            .await;

            Ok(serde_json::to_value(PetFeedResponse {
                reaction,
                mood,
                bubble: if bubble.is_empty() {
                    "嚼嚼嚼，这块代码挺有意思！".to_owned()
                } else {
                    bubble
                },
                draft_suggestion,
                quote_ref,
                degraded: false,
                reason: None,
            })?)
        }
        Err(reason) => {
            let (reaction, mood, bubble) = fallback_feed_reaction(kind);
            Ok(serde_json::to_value(PetFeedResponse {
                reaction: reaction.to_owned(),
                mood: mood.to_owned(),
                bubble: bubble.to_owned(),
                draft_suggestion: fallback_error_draft,
                quote_ref,
                degraded: true,
                reason: Some(reason.to_owned()),
            })?)
        }
    }
}

fn fallback_feed_reaction(kind: PetFeedKind) -> (&'static str, &'static str, &'static str) {
    match kind {
        PetFeedKind::Error => (
            "bristle",
            "alert",
            "哎呀，这份报错辣得我炸毛吐火星！点一下可回填草稿到对话排查。",
        ),
        PetFeedKind::Diff => ("hop", "curious", "嚼嚼这份 Diff，变动轮廓已经记进小脑瓜啦。"),
        PetFeedKind::Code => ("celebrate", "affectionate", "咔嚓一口代码小饼干，风味很工整！"),
        PetFeedKind::File => ("orb", "affectionate", "整份文件吞下去暖乎乎的，星核亮了一圈。"),
        PetFeedKind::Text => ("stretch", "calm", "小口啃完这段文字，随时可以接着聊。"),
    }
}

pub(super) fn cancel_sync(st: &State, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let lane = optional_non_empty_string(body, "lane")?;
    let cancelled = match lane.as_deref() {
        Some(lane_key) => st.cancel_pet_slot(lane_key),
        None => st.cancel_all_pets(),
    };
    Ok(json!({ "cancelled": cancelled }))
}
