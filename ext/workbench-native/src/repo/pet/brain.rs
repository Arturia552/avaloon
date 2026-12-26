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
        MAX_FEED_CHARS, MAX_WHISPER_CHARS, PetConfig, PetFeedAiOutput, PetFeedKind,
        PetFeedResponse, PetForageAiOutput, PetForageResponse, PetProfile, PetQuoteRef,
        PetThinkAiOutput, PetThinkResponse, PetThinkTrigger, PetWhisperAiOutput,
        PetWhisperResponse, normalize_action, normalize_mood,
    },
};
use crate::{
    AgentConfig,
    state::{State, field, id},
};
use anyhow::{Context, Result, ensure};
use jiff::{Timestamp, tz::TimeZone};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Duration,
};

const PET_AI_TIMEOUT: Duration = Duration::from_secs(18);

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

    let candidate_opt = {
        let st = Arc::clone(st);
        let root_scan = root.clone();
        tokio::task::spawn_blocking(move || {
            st.read_snapshot(|db| {
                let cursor = read_impression_in(db, &root_scan)?.map_or(0, |i| i.forage_cursor);
                forage::scan_repository(db, &root_scan, cursor)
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

    let budget = {
        let st = Arc::clone(st);
        tokio::task::spawn_blocking(move || check_and_reserve_ai_budget(&st, !manual))
            .await
            .context("检查猫灵探险额度任务异常退出")??
    };

    let (title, note, diary_entry, degraded, reason) = match budget {
        BudgetDecision::Allowed { config, profile } => {
            let mut scene = load_scene_context(st, Some(&root), requirement.as_deref(), None).await;
            if scene.language_hint.is_empty() && !candidate.language_hint.is_empty() {
                scene.language_hint = candidate.language_hint.clone();
            }
            let prompt = format!(
                "猫灵状态: {}\n环境语境: {}\n刚在仓库里只读发现了如下线索:\n{}\n请用你的性格和当前仓库语境把它包装成一张简短有趣的发现纸条。",
                profile_context_line(&profile),
                scene_context_line(&scene),
                candidate.raw_context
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
                        false,
                        None,
                    )
                }
                Err(err_reason) => (
                    candidate.fallback_title.clone(),
                    candidate.fallback_note.clone(),
                    None,
                    true,
                    Some(err_reason.to_owned()),
                ),
            }
        }
        BudgetDecision::Degraded { reason } => (
            candidate.fallback_title.clone(),
            candidate.fallback_note.clone(),
            None,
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
    let prompt = format!(
        "猫灵状态: {}\n环境语境: {}\n开发者对你轻声说: {}\n请结合主语言、画布与时段语境，用 1-2 句温暖又机灵的中文回应；若对方想向主协调员提需求，可在 draftSuggestion 给一句草稿供人工确认，否则填 null。",
        profile_context_line(&profile),
        scene_context_line(&scene),
        text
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
