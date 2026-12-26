//! SQLite persistence, quota accounting, and zero-token local interactions for `/pet/*`.

use super::{
    TOPIC,
    types::{
        DEFAULT_COOLDOWN_SEC, DEFAULT_DAILY_LIMIT, DEFAULT_HOURLY_LIMIT, LOW_QUOTA_THRESHOLD_PERCENT,
        MAX_COOLDOWN_SEC, MAX_DAILY_LIMIT, MAX_DIARY_LIMIT, MAX_GIFTS_LIMIT, MAX_HOURLY_LIMIT,
        MIN_COOLDOWN_SEC, PetConfig, PetDiaryEntry, PetFocusMode, PetGift, PetGiftKind,
        PetInteractKind, PetProfile, PetQuotaStatus, PetRepoImpression, PetStateResponse, PetTraits,
        normalize_mood,
    },
};
use crate::{
    AgentConfig, process,
    state::{State, id, now},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const MAX_QUIRKS: usize = 8;
const MAX_ACCESSORIES: usize = 12;

/// Outcome of checking whether an AI brain call is permitted under guardrails.
#[derive(Debug, Clone)]
pub(super) enum BudgetDecision {
    Allowed {
        config: PetConfig,
        profile: PetProfile,
    },
    Degraded {
        reason: &'static str,
    },
}

fn normalize_optional_token(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s != "default")
}

pub(super) fn normalize_agent_config(mut config: AgentConfig) -> Result<AgentConfig> {
    let provider = config.provider.trim().to_owned();
    let _ = process::Cli::try_from(provider.as_str())?;
    config.provider = provider;
    config.model = normalize_optional_token(config.model);
    config.effort = normalize_optional_token(config.effort);
    if let Some(model) = &config.model {
        ensure!(
            model.chars().count() <= 256 && !model.chars().any(char::is_control),
            "猫灵模型名称无效"
        );
    }
    if let Some(effort) = &config.effort {
        ensure!(
            effort.chars().count() <= 64 && !effort.chars().any(char::is_control),
            "猫灵推理强度无效"
        );
    }
    Ok(config)
}

pub(super) fn optional_non_empty_string(body: &Value, key: &str) -> Result<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => bail!("字段 {key} 无效"),
    }
}

pub(super) fn read_config_in(db: &Connection) -> Result<PetConfig> {
    let row: Option<(i64, String, i64, i64, Option<String>, i64, i64, i64, i64)> = db
        .query_row(
            "SELECT enabled, focus_mode, sound_enabled, auto_escape_on_tray, model_config,
                    cooldown_sec, hourly_limit, daily_limit, updated_at
             FROM pet_config WHERE id=1",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        enabled,
        focus_mode,
        sound_enabled,
        auto_escape_on_tray,
        raw_model,
        cooldown_sec,
        hourly_limit,
        daily_limit,
        updated_at,
    )) = row
    else {
        return Ok(PetConfig::default());
    };
    let model = raw_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(serde_json::from_str::<AgentConfig>)
        .transpose()
        .context("读取猫灵模型配置失败")?
        .map(normalize_agent_config)
        .transpose()?;
    Ok(PetConfig {
        enabled: enabled != 0,
        focus_mode: PetFocusMode::parse(&focus_mode).unwrap_or_default(),
        sound_enabled: sound_enabled != 0,
        auto_escape_on_tray: auto_escape_on_tray != 0,
        model,
        cooldown_sec: u32::try_from(cooldown_sec)
            .unwrap_or(DEFAULT_COOLDOWN_SEC)
            .clamp(MIN_COOLDOWN_SEC, MAX_COOLDOWN_SEC),
        hourly_limit: u32::try_from(hourly_limit)
            .unwrap_or(DEFAULT_HOURLY_LIMIT)
            .min(MAX_HOURLY_LIMIT),
        daily_limit: u32::try_from(daily_limit)
            .unwrap_or(DEFAULT_DAILY_LIMIT)
            .min(MAX_DAILY_LIMIT),
        updated_at,
    })
}

fn compute_quota_status(
    config: &PetConfig,
    last_ai_at: i64,
    hour_window_start: i64,
    hour_ai_count: i64,
    day_window_start: i64,
    day_ai_count: i64,
    now_ms: i64,
    low_quota: bool,
) -> PetQuotaStatus {
    let hourly_used = if hour_window_start > 0 && now_ms.saturating_sub(hour_window_start) < HOUR_MS {
        u32::try_from(hour_ai_count.max(0)).unwrap_or(u32::MAX)
    } else {
        0
    };
    let daily_used = if day_window_start > 0 && now_ms.saturating_sub(day_window_start) < DAY_MS {
        u32::try_from(day_ai_count.max(0)).unwrap_or(u32::MAX)
    } else {
        0
    };
    let cooldown_ms = i64::from(config.cooldown_sec) * 1_000;
    let remaining_ms = if last_ai_at > 0 {
        (last_ai_at + cooldown_ms - now_ms).max(0)
    } else {
        0
    };
    let cooldown_remaining_sec = u32::try_from((remaining_ms + 999) / 1_000).unwrap_or(0);
    let degraded = low_quota
        || config.hourly_limit == 0
        || hourly_used >= config.hourly_limit
        || config.daily_limit == 0
        || daily_used >= config.daily_limit;
    PetQuotaStatus {
        hourly_used,
        hourly_limit: config.hourly_limit,
        daily_used,
        daily_limit: config.daily_limit,
        cooldown_remaining_sec,
        degraded,
    }
}

pub(super) fn read_profile_in(
    db: &Connection,
    config: &PetConfig,
    now_ms: i64,
    low_quota: bool,
) -> Result<PetProfile> {
    let row = db
        .query_row(
            "SELECT name, mood, bond, stage, traits, quirks, accessories, active_accessory,
                    last_ai_at, hour_window_start, hour_ai_count, day_window_start, day_ai_count,
                    updated_at
             FROM pet_profile WHERE id=1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, i64>(9)?,
                    r.get::<_, i64>(10)?,
                    r.get::<_, i64>(11)?,
                    r.get::<_, i64>(12)?,
                    r.get::<_, i64>(13)?,
                ))
            },
        )
        .optional()?;
    let Some((
        name,
        mood,
        bond,
        stage,
        traits_raw,
        quirks_raw,
        accessories_raw,
        active_accessory,
        last_ai_at,
        hour_window_start,
        hour_ai_count,
        day_window_start,
        day_ai_count,
        updated_at,
    )) = row
    else {
        return Ok(PetProfile {
            name: "墨灵".to_owned(),
            mood: "curious".to_owned(),
            bond: 0,
            stage: 1,
            traits: PetTraits::default(),
            quirks: Vec::new(),
            accessories: vec!["aurora-collar".to_owned()],
            active_accessory: Some("aurora-collar".to_owned()),
            last_ai_at: 0,
            quota: compute_quota_status(config, 0, 0, 0, 0, 0, now_ms, low_quota),
            updated_at: 0,
        });
    };
    let traits = serde_json::from_str::<PetTraits>(&traits_raw)
        .unwrap_or_default()
        .normalized();
    let mood = normalize_mood(&mood).to_owned();
    let quirks: Vec<String> = serde_json::from_str(&quirks_raw).unwrap_or_default();
    let accessories: Vec<String> = serde_json::from_str(&accessories_raw)
        .unwrap_or_else(|_| vec!["aurora-collar".to_owned()]);
    let quota = compute_quota_status(
        config,
        last_ai_at,
        hour_window_start,
        hour_ai_count,
        day_window_start,
        day_ai_count,
        now_ms,
        low_quota,
    );
    Ok(PetProfile {
        name,
        mood,
        bond,
        stage,
        traits,
        quirks,
        accessories,
        active_accessory,
        last_ai_at,
        quota,
        updated_at,
    })
}

pub(super) fn read_impression_in(db: &Connection, root: &str) -> Result<Option<PetRepoImpression>> {
    db.query_row(
        "SELECT root, summary, familiarity, language_hint, forage_cursor,
                last_seen_at, last_foraged_at, updated_at
         FROM pet_repo_impressions WHERE root=?1",
        [root],
        |r| {
            Ok(PetRepoImpression {
                root: r.get(0)?,
                summary: r.get(1)?,
                familiarity: r.get(2)?,
                language_hint: r.get(3)?,
                forage_cursor: r.get(4)?,
                last_seen_at: r.get(5)?,
                last_forage_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

pub(super) fn read_gifts_in(db: &Connection, root: Option<&str>) -> Result<Vec<PetGift>> {
    let mut out = Vec::new();
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<PetGift> {
        let kind_raw: String = r.get(2)?;
        let acked: i64 = r.get(8)?;
        Ok(PetGift {
            id: r.get(0)?,
            root: r.get(1)?,
            kind: PetGiftKind::parse(&kind_raw),
            title: r.get(3)?,
            note: r.get(4)?,
            file_path: r.get(5)?,
            line: r.get(6)?,
            quote_text: r.get(7)?,
            acked: acked != 0,
            created_at: r.get(9)?,
        })
    };
    if let Some(root) = root {
        let mut stmt = db.prepare(
            "SELECT id, root, kind, title, note, file_path, line, quote_text, acked, created_at
             FROM pet_gifts WHERE root=?1
             ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?;
        for item in stmt.query_map(params![root, MAX_GIFTS_LIMIT], map_row)? {
            out.push(item?);
        }
    } else {
        let mut stmt = db.prepare(
            "SELECT id, root, kind, title, note, file_path, line, quote_text, acked, created_at
             FROM pet_gifts
             ORDER BY created_at DESC, id DESC LIMIT ?1",
        )?;
        for item in stmt.query_map([MAX_GIFTS_LIMIT], map_row)? {
            out.push(item?);
        }
    }
    Ok(out)
}

pub(super) fn read_diary_in(db: &Connection) -> Result<Vec<PetDiaryEntry>> {
    let mut stmt = db.prepare(
        "SELECT id, root, mood, entry, source, created_at
         FROM pet_diary
         ORDER BY created_at DESC, id DESC LIMIT ?1",
    )?;
    let mut out = Vec::new();
    for item in stmt.query_map([MAX_DIARY_LIMIT], |r| {
        Ok(PetDiaryEntry {
            id: r.get(0)?,
            root: r.get(1)?,
            mood: normalize_mood(&r.get::<_, String>(2)?).to_owned(),
            text: r.get(3)?,
            source: r.get(4)?,
            created_at: r.get(5)?,
        })
    })? {
        out.push(item?);
    }
    Ok(out)
}

pub(super) fn project_exists(db: &Connection, root: &str) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE root=?1)",
        [root],
        |r| r.get(0),
    )
    .map_err(Into::into)
}

pub(super) fn effective_provider_low_quota(st: &State, config: &PetConfig) -> bool {
    let provider = config
        .model
        .as_ref()
        .map(|m| m.provider.as_str())
        .unwrap_or("codex");
    crate::quota::is_provider_low_quota(st, provider, LOW_QUOTA_THRESHOLD_PERCENT)
}

pub(super) fn state_sync(st: &State, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let root = optional_non_empty_string(body, "root")?;
    let now_ms = now();
    let config = st.read_snapshot(read_config_in)?;
    let low_quota = effective_provider_low_quota(st, &config);
    let state = st.read_snapshot(|db| {
        let profile = read_profile_in(db, &config, now_ms, low_quota)?;
        let impression = match root.as_deref() {
            Some(r) => read_impression_in(db, r)?,
            None => None,
        };
        let gifts = read_gifts_in(db, root.as_deref())?;
        let diary = read_diary_in(db)?;
        Ok(PetStateResponse {
            config: config.clone(),
            profile,
            impression,
            gifts,
            diary,
        })
    })?;
    Ok(serde_json::to_value(state)?)
}

fn parse_optional_bool(body: &Value, key: &str) -> Result<Option<bool>> {
    match body.get(key) {
        None => Ok(None),
        Some(v) => Ok(Some(
            v.as_bool()
                .with_context(|| format!("字段 {key} 必须为布尔值"))?,
        )),
    }
}

fn parse_optional_u32(body: &Value, key: &str) -> Result<Option<u32>> {
    match body.get(key) {
        None => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .with_context(|| format!("字段 {key} 必须为非负整数"))?;
            Ok(Some(u32::try_from(n).unwrap_or(u32::MAX)))
        }
    }
}

pub(super) fn configure_sync(st: &State, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let next_enabled = parse_optional_bool(body, "enabled")?;
    let next_sound = parse_optional_bool(body, "soundEnabled")?;
    let next_escape = parse_optional_bool(body, "autoEscapeOnTray")?;
    let next_cooldown = parse_optional_u32(body, "cooldownSec")?;
    let next_hourly = parse_optional_u32(body, "hourlyLimit")?;
    let next_daily = parse_optional_u32(body, "dailyLimit")?;
    let next_focus = match body.get("focusMode") {
        None => None,
        Some(Value::String(raw)) => Some(PetFocusMode::parse(raw).context("专注姿态无效")?),
        Some(_) => bail!("字段 focusMode 必须为字符串"),
    };
    let next_model = match body.get("model") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => {
            let parsed: AgentConfig =
                serde_json::from_value(v.clone()).context("猫灵模型配置格式无效")?;
            Some(Some(normalize_agent_config(parsed)?))
        }
    };

    let now_ms = now();
    let saved = st.write(TOPIC, |db| {
        let mut current = read_config_in(db)?;
        if let Some(enabled) = next_enabled {
            current.enabled = enabled;
        }
        if let Some(focus) = next_focus {
            current.focus_mode = focus;
        }
        if let Some(sound) = next_sound {
            current.sound_enabled = sound;
        }
        if let Some(escape) = next_escape {
            current.auto_escape_on_tray = escape;
        }
        if let Some(model) = next_model {
            current.model = model;
        }
        if let Some(cd) = next_cooldown {
            current.cooldown_sec = cd.clamp(MIN_COOLDOWN_SEC, MAX_COOLDOWN_SEC);
        }
        if let Some(h) = next_hourly {
            current.hourly_limit = h.min(MAX_HOURLY_LIMIT);
        }
        if let Some(d) = next_daily {
            current.daily_limit = d.min(MAX_DAILY_LIMIT);
        }
        current.updated_at = now_ms;
        let raw_model = current
            .model
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        db.execute(
            "INSERT INTO pet_config(
                id, enabled, focus_mode, sound_enabled, auto_escape_on_tray, model_config,
                cooldown_sec, hourly_limit, daily_limit, updated_at
             ) VALUES(1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                enabled = excluded.enabled,
                focus_mode = excluded.focus_mode,
                sound_enabled = excluded.sound_enabled,
                auto_escape_on_tray = excluded.auto_escape_on_tray,
                model_config = excluded.model_config,
                cooldown_sec = excluded.cooldown_sec,
                hourly_limit = excluded.hourly_limit,
                daily_limit = excluded.daily_limit,
                updated_at = excluded.updated_at",
            params![
                i64::from(current.enabled),
                current.focus_mode.as_str(),
                i64::from(current.sound_enabled),
                i64::from(current.auto_escape_on_tray),
                raw_model,
                i64::from(current.cooldown_sec),
                i64::from(current.hourly_limit),
                i64::from(current.daily_limit),
                current.updated_at,
            ],
        )?;
        Ok(current)
    })?;
    if !saved.enabled {
        st.cancel_all_pets();
    }
    Ok(serde_json::to_value(saved)?)
}

fn stage_for_bond(bond: i64) -> i64 {
    match bond {
        0..=19 => 1,
        20..=59 => 2,
        60..=149 => 3,
        150..=299 => 4,
        _ => 5,
    }
}

fn unlock_accessories(accessories: &mut Vec<String>, stage: i64) {
    let unlocks = [
        (1, "aurora-collar"),
        (2, "star-pin"),
        (3, "code-glasses"),
        (4, "night-cap"),
        (5, "constellation-halo"),
    ];
    for (req_stage, item) in unlocks {
        if stage >= req_stage
            && !accessories.iter().any(|existing| existing == item)
            && accessories.len() < MAX_ACCESSORIES
        {
            accessories.push(item.to_owned());
        }
    }
}

pub(super) fn interact_sync(st: &State, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let raw_kind = body
        .get("kind")
        .and_then(Value::as_str)
        .context("缺少字段 kind")?;
    let kind = PetInteractKind::parse(raw_kind).context("无效的互动类型 kind")?;
    let root = optional_non_empty_string(body, "root")?;
    let gift_id = optional_non_empty_string(body, "giftId")?;
    let focus_mode = match body.get("focusMode") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(PetFocusMode::parse(raw).context("专注姿态无效")?),
        Some(_) => bail!("字段 focusMode 必须为字符串"),
    };
    let now_ms = now();
    let config_before = st.read_snapshot(read_config_in)?;
    let low_quota = effective_provider_low_quota(st, &config_before);

    let result = st.write(TOPIC, |db| {
        let mut config = read_config_in(db)?;
        let mut profile = read_profile_in(db, &config, now_ms, low_quota)?;

        match kind {
            PetInteractKind::Pet => {
                profile.bond = profile.bond.saturating_add(2);
                profile.mood = "affectionate".to_owned();
                profile.traits.affection = (profile.traits.affection + 0.02).min(1.0);
                profile.traits.playfulness = (profile.traits.playfulness + 0.01).min(1.0);
            }
            PetInteractKind::Poke => {
                profile.bond = profile.bond.saturating_add(1);
                profile.mood = "playful".to_owned();
                profile.traits.curiosity = (profile.traits.curiosity + 0.01).min(1.0);
                profile.traits.playfulness = (profile.traits.playfulness + 0.02).min(1.0);
            }
            PetInteractKind::Drag => {
                profile.bond = profile.bond.saturating_add(1);
                profile.mood = "alert".to_owned();
            }
            PetInteractKind::Mode => {
                let next_mode = focus_mode.context("切换模式时缺少字段 focusMode")?;
                config.focus_mode = next_mode;
                config.updated_at = now_ms;
                db.execute(
                    "UPDATE pet_config SET focus_mode=?1, updated_at=?2 WHERE id=1",
                    params![config.focus_mode.as_str(), now_ms],
                )?;
            }
            PetInteractKind::GiftAck => {
                let gid = gift_id.as_deref().context("确认礼物时缺少字段 giftId")?;
                let changed =
                    db.execute("UPDATE pet_gifts SET acked=1 WHERE id=?1 AND acked=0", [gid])?;
                if changed > 0 {
                    profile.bond = profile.bond.saturating_add(3);
                    profile.mood = "proud".to_owned();
                    profile.traits.diligence = (profile.traits.diligence + 0.02).min(1.0);
                    profile.traits.curiosity = (profile.traits.curiosity + 0.01).min(1.0);
                }
            }
        }
        profile.traits = profile.traits.normalized();

        let prev_stage = profile.stage;
        profile.stage = stage_for_bond(profile.bond);
        unlock_accessories(&mut profile.accessories, profile.stage);
        profile.updated_at = now_ms;

        db.execute(
            "UPDATE pet_profile
             SET mood=?1, bond=?2, stage=?3, traits=?4, accessories=?5, updated_at=?6
             WHERE id=1",
            params![
                profile.mood,
                profile.bond,
                profile.stage,
                serde_json::to_string(&profile.traits)?,
                serde_json::to_string(&profile.accessories)?,
                now_ms,
            ],
        )?;

        if profile.stage > prev_stage {
            insert_diary_in(
                db,
                root.as_deref(),
                "proud",
                &format!("羁绊提升到了第 {} 阶，解锁了新的极光小配饰。", profile.stage),
                "interaction",
                now_ms,
            )?;
        }

        if let Some(root_ref) = root.as_deref()
            && project_exists(db, root_ref)?
        {
            touch_impression_in(db, root_ref, None, None, 1, false, now_ms)?;
        }

        let impression = match root.as_deref() {
            Some(r) => read_impression_in(db, r)?,
            None => None,
        };
        let gifts = read_gifts_in(db, root.as_deref())?;
        let diary = read_diary_in(db)?;
        Ok(json!({
            "ok": true,
            "config": config,
            "profile": profile,
            "impression": impression,
            "gifts": gifts,
            "diary": diary,
        }))
    })?;
    Ok(result)
}

pub(super) fn check_and_reserve_ai_budget(
    st: &State,
    enforce_cooldown: bool,
) -> Result<BudgetDecision> {
    let now_ms = now();
    let config = st.read_snapshot(read_config_in)?;
    if !config.enabled {
        return Ok(BudgetDecision::Degraded { reason: "disabled" });
    }
    if effective_provider_low_quota(st, &config) {
        return Ok(BudgetDecision::Degraded {
            reason: "low_quota",
        });
    }

    st.write_silent(|db| {
        let (last_ai_at, mut hour_start, mut hour_count, mut day_start, mut day_count): (
            i64,
            i64,
            i64,
            i64,
            i64,
        ) = db.query_row(
            "SELECT last_ai_at, hour_window_start, hour_ai_count, day_window_start, day_ai_count
             FROM pet_profile WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;

        if hour_start <= 0 || now_ms.saturating_sub(hour_start) >= HOUR_MS {
            hour_start = now_ms;
            hour_count = 0;
        }
        if day_start <= 0 || now_ms.saturating_sub(day_start) >= DAY_MS {
            day_start = now_ms;
            day_count = 0;
        }

        if enforce_cooldown
            && last_ai_at > 0
            && now_ms.saturating_sub(last_ai_at) < i64::from(config.cooldown_sec) * 1_000
        {
            return Ok(BudgetDecision::Degraded { reason: "cooldown" });
        }
        if config.hourly_limit == 0 || hour_count >= i64::from(config.hourly_limit) {
            return Ok(BudgetDecision::Degraded {
                reason: "hourly_limit",
            });
        }
        if config.daily_limit == 0 || day_count >= i64::from(config.daily_limit) {
            return Ok(BudgetDecision::Degraded {
                reason: "daily_limit",
            });
        }

        hour_count += 1;
        day_count += 1;
        db.execute(
            "UPDATE pet_profile
             SET last_ai_at=?1, hour_window_start=?2, hour_ai_count=?3,
                 day_window_start=?4, day_ai_count=?5, updated_at=?1
             WHERE id=1",
            params![now_ms, hour_start, hour_count, day_start, day_count],
        )?;
        let profile = read_profile_in(db, &config, now_ms, false)?;
        Ok(BudgetDecision::Allowed {
            config: config.clone(),
            profile,
        })
    })
}

pub(super) fn insert_diary_in(
    db: &Connection,
    root: Option<&str>,
    mood: &str,
    entry: &str,
    source: &str,
    now_ms: i64,
) -> Result<()> {
    let text = entry.trim();
    if text.is_empty() {
        return Ok(());
    }
    let valid_root = match root {
        Some(r) if project_exists(db, r)? => Some(r),
        _ => None,
    };
    db.execute(
        "INSERT INTO pet_diary(id, root, mood, entry, source, created_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![id(), valid_root, mood.trim(), text, source, now_ms],
    )?;
    Ok(())
}

pub(super) fn touch_impression_in(
    db: &Connection,
    root: &str,
    summary: Option<&str>,
    language_hint: Option<&str>,
    familiarity_delta: i64,
    bump_forage_cursor: bool,
    now_ms: i64,
) -> Result<()> {
    let existing = read_impression_in(db, root)?;
    let next_summary = summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| existing.as_ref().map(|i| i.summary.clone()))
        .unwrap_or_default();
    let next_lang = language_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| existing.as_ref().map(|i| i.language_hint.clone()))
        .unwrap_or_default();
    let next_fam = existing
        .as_ref()
        .map_or(0, |i| i.familiarity)
        .saturating_add(familiarity_delta);
    let next_cursor = existing
        .as_ref()
        .map_or(0, |i| i.forage_cursor)
        .saturating_add(i64::from(bump_forage_cursor));
    let last_foraged = if bump_forage_cursor {
        now_ms
    } else {
        existing.as_ref().map_or(0, |i| i.last_forage_at)
    };
    db.execute(
        "INSERT INTO pet_repo_impressions(
            root, summary, familiarity, language_hint, forage_cursor,
            last_seen_at, last_foraged_at, updated_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?6)
         ON CONFLICT(root) DO UPDATE SET
            summary = excluded.summary,
            familiarity = excluded.familiarity,
            language_hint = excluded.language_hint,
            forage_cursor = excluded.forage_cursor,
            last_seen_at = excluded.last_seen_at,
            last_foraged_at = excluded.last_foraged_at,
            updated_at = excluded.updated_at",
        params![
            root,
            next_summary,
            next_fam,
            next_lang,
            next_cursor,
            now_ms,
            last_foraged,
        ],
    )?;
    Ok(())
}

pub(super) fn persist_ai_profile_updates(
    st: &State,
    root: Option<&str>,
    mood: &str,
    diary_entry: Option<&str>,
    quirk_hint: Option<&str>,
    bond_delta: i64,
) -> Result<()> {
    let now_ms = now();
    st.write(TOPIC, |db| {
        let config = read_config_in(db)?;
        let mut profile = read_profile_in(db, &config, now_ms, false)?;
        if !mood.trim().is_empty() {
            profile.mood = normalize_mood(mood).to_owned();
        }
        profile.bond = profile.bond.saturating_add(bond_delta);
        profile.stage = stage_for_bond(profile.bond);
        profile.traits.diligence = (profile.traits.diligence + 0.005).min(1.0);
        profile.traits = profile.traits.normalized();
        unlock_accessories(&mut profile.accessories, profile.stage);
        if let Some(hint) = quirk_hint.map(str::trim).filter(|s| !s.is_empty())
            && !profile.quirks.iter().any(|q| q == hint)
        {
            if profile.quirks.len() >= MAX_QUIRKS {
                profile.quirks.remove(0);
            }
            profile.quirks.push(hint.to_owned());
        }
        db.execute(
            "UPDATE pet_profile
             SET mood=?1, bond=?2, stage=?3, traits=?4, quirks=?5, accessories=?6, updated_at=?7
             WHERE id=1",
            params![
                profile.mood,
                profile.bond,
                profile.stage,
                serde_json::to_string(&profile.traits)?,
                serde_json::to_string(&profile.quirks)?,
                serde_json::to_string(&profile.accessories)?,
                now_ms,
            ],
        )?;
        if let Some(entry) = diary_entry {
            insert_diary_in(db, root, &profile.mood, entry, "ai", now_ms)?;
        }
        if let Some(root_ref) = root
            && project_exists(db, root_ref)?
        {
            touch_impression_in(db, root_ref, None, None, 1, false, now_ms)?;
        }
        Ok(())
    })
}

pub(super) fn persist_forage_gift(
    st: &State,
    root: &str,
    kind: PetGiftKind,
    title: &str,
    note: &str,
    file_path: Option<&str>,
    line: Option<i64>,
    quote_text: Option<&str>,
    fingerprint: &str,
    language_hint: &str,
    diary_entry: Option<&str>,
) -> Result<PetGift> {
    let now_ms = now();
    let gift_id = id();
    st.write(TOPIC, |db| {
        ensure!(project_exists(db, root)?, "仓库尚未注册，无法保存猫灵礼物");
        db.execute(
            "INSERT INTO pet_gifts(
                id, root, kind, title, note, file_path, line, quote_text,
                fingerprint, acked, created_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10)",
            params![
                gift_id,
                root,
                kind.as_str(),
                title,
                note,
                file_path,
                line,
                quote_text,
                fingerprint,
                now_ms,
            ],
        )?;
        touch_impression_in(
            db,
            root,
            None,
            (!language_hint.is_empty()).then_some(language_hint),
            2,
            true,
            now_ms,
        )?;
        if let Some(entry) = diary_entry {
            insert_diary_in(db, Some(root), "curious", entry, "ai", now_ms)?;
        }
        Ok(PetGift {
            id: gift_id.clone(),
            root: root.to_owned(),
            kind,
            title: title.to_owned(),
            note: note.to_owned(),
            file_path: file_path.map(str::to_owned),
            line,
            quote_text: quote_text.map(str::to_owned),
            acked: false,
            created_at: now_ms,
        })
    })
}
