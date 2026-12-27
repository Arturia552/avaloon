//! SQLite persistence, quota accounting, and zero-token local interactions for `/pet/*`.

use super::{
    TOPIC,
    types::{
        DEFAULT_COOLDOWN_SEC, DEFAULT_DAILY_LIMIT, DEFAULT_HOURLY_LIMIT, ExportedPetDiaryEntry,
        ExportedPetGift, ExportedPetImpression, ExportedPetProfile, ExportedPetSnapshot,
        LOW_QUOTA_THRESHOLD_PERCENT, MAX_COOLDOWN_SEC, MAX_DAILY_LIMIT, MAX_DIARY_LIMIT,
        MAX_GIFTS_LIMIT, MAX_HOURLY_LIMIT, MAX_MILESTONE_KEY_CHARS, MAX_MILESTONE_TEXT_CHARS,
        MAX_PET_NAME_CHARS, MIN_COOLDOWN_SEC, PetConfig, PetDiaryEntry, PetFocusMode, PetGift,
        PetGiftKind, PetGiftTargetKind, PetInteractKind, PetProfile, PetQuotaStatus,
        PetRepoImpression, PetStateResponse, PetTraits, normalize_mood,
    },
};
use crate::{
    AgentConfig, process,
    state::{State, id, now},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
const MAX_QUIRKS: usize = 8;
const MAX_ACCESSORIES: usize = 12;
const HANDOFF_GIFTS_LIMIT: i64 = 40;
const HANDOFF_DIARY_LIMIT: i64 = 50;

fn parse_equipped_accessories(raw: Option<&str>, unlocked: &[String]) -> Vec<String> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let candidates: Vec<String> = if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<String>>(trimmed).unwrap_or_default()
    } else {
        vec![trimmed.to_owned()]
    };
    let mut out = Vec::new();
    for item in candidates {
        let id = item.trim();
        if id.is_empty() || out.iter().any(|existing| existing == id) {
            continue;
        }
        if unlocked.iter().any(|allowed| allowed == id) {
            out.push(id.to_owned());
            if out.len() >= MAX_ACCESSORIES {
                break;
            }
        }
    }
    out
}

fn serialize_equipped_accessories(equipped: &[String]) -> Result<String> {
    serde_json::to_string(equipped).context("序列化已穿戴配饰失败")
}

fn validate_pet_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    ensure!(
        (1..=MAX_PET_NAME_CHARS).contains(&len) && !trimmed.chars().any(char::is_control),
        "猫灵名字需为 1-{MAX_PET_NAME_CHARS} 个有效字符且不能包含控制字符"
    );
    Ok(trimmed.to_owned())
}

fn validate_milestone_key(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    ensure!(
        (1..=MAX_MILESTONE_KEY_CHARS).contains(&len) && !trimmed.chars().any(char::is_control),
        "里程碑幂等键 milestoneKey 需为 1-{MAX_MILESTONE_KEY_CHARS} 个有效字符且不能包含控制字符"
    );
    Ok(trimmed.to_owned())
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    raw.trim().chars().take(max_chars).collect()
}

fn milestone_diary_id(milestone_key: &str) -> String {
    let digest = Sha256::digest(milestone_key.trim().as_bytes());
    format!("milestone:{}", hex::encode(&digest[..8]))
}

fn resolve_gift_target(
    db: &Connection,
    file_path: Option<&str>,
    fingerprint: &str,
) -> (Option<PetGiftTargetKind>, Option<String>, Option<String>) {
    if let Some(path) = file_path.map(str::trim).filter(|s| !s.is_empty()) {
        return (Some(PetGiftTargetKind::Source), Some(path.to_owned()), None);
    }
    let fp = fingerprint.trim();
    if let Some(rest) = fp.strip_prefix("canvas:")
        && let Some((canvas_id, ver_str)) = rest.rsplit_once(":v")
    {
        let canvas_id = canvas_id.trim();
        if !canvas_id.is_empty()
            && !ver_str.is_empty()
            && ver_str.chars().all(|c| c.is_ascii_digit())
        {
            let canvas_req = db
                .query_row(
                    "SELECT requirement FROM session_canvases WHERE id=?1",
                    [canvas_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .ok()
                .flatten();
            return (
                Some(PetGiftTargetKind::Canvas),
                Some(canvas_id.to_owned()),
                canvas_req,
            );
        }
    }
    if let Some(rest) = fp.strip_prefix("contract:")
        && let Some((post_id_raw, req_raw)) = rest.split_once(':')
    {
        let post_id = post_id_raw.trim();
        let req_id = req_raw.trim();
        if post_id.parse::<i64>().is_ok() && !req_id.is_empty() {
            return (
                Some(PetGiftTargetKind::Board),
                Some(post_id.to_owned()),
                Some(req_id.to_owned()),
            );
        }
    }
    if let Some(mem_raw) = fp.strip_prefix("memory:") {
        let mem_id = mem_raw.trim();
        if !mem_id.is_empty() {
            return (
                Some(PetGiftTargetKind::Memory),
                Some(mem_id.to_owned()),
                None,
            );
        }
    }
    (None, None, None)
}

fn parse_accessories_array(body: &Value) -> Result<Vec<String>> {
    let arr = body
        .get("accessories")
        .and_then(Value::as_array)
        .context("切换配饰时缺少字段 accessories")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let raw = item.as_str().context("配饰列表中存在无效项")?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || out.iter().any(|existing| existing == trimmed) {
            continue;
        }
        out.push(trimmed.to_owned());
        if out.len() >= MAX_ACCESSORIES {
            break;
        }
    }
    Ok(out)
}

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
            equipped_accessories: vec!["aurora-collar".to_owned()],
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
    let equipped_accessories = parse_equipped_accessories(active_accessory.as_deref(), &accessories);
    let active_accessory = equipped_accessories.first().cloned();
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
        equipped_accessories,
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
    struct RawGiftRow {
        id: String,
        root: String,
        kind_raw: String,
        title: String,
        note: String,
        file_path: Option<String>,
        line: Option<i64>,
        quote_text: Option<String>,
        acked: i64,
        created_at: i64,
        fingerprint: String,
    }

    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<RawGiftRow> {
        Ok(RawGiftRow {
            id: r.get(0)?,
            root: r.get(1)?,
            kind_raw: r.get(2)?,
            title: r.get(3)?,
            note: r.get(4)?,
            file_path: r.get(5)?,
            line: r.get(6)?,
            quote_text: r.get(7)?,
            acked: r.get(8)?,
            created_at: r.get(9)?,
            fingerprint: r.get(10)?,
        })
    };

    let mut raw_rows = Vec::new();
    if let Some(root) = root {
        let mut stmt = db.prepare(
            "SELECT id, root, kind, title, note, file_path, line, quote_text, acked, created_at, fingerprint
             FROM pet_gifts WHERE root=?1
             ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?;
        for item in stmt.query_map(params![root, MAX_GIFTS_LIMIT], map_row)? {
            raw_rows.push(item?);
        }
    } else {
        let mut stmt = db.prepare(
            "SELECT id, root, kind, title, note, file_path, line, quote_text, acked, created_at, fingerprint
             FROM pet_gifts
             ORDER BY created_at DESC, id DESC LIMIT ?1",
        )?;
        for item in stmt.query_map([MAX_GIFTS_LIMIT], map_row)? {
            raw_rows.push(item?);
        }
    }

    let mut out = Vec::with_capacity(raw_rows.len());
    for row in raw_rows {
        let (target_kind, target_id, target_requirement) =
            resolve_gift_target(db, row.file_path.as_deref(), &row.fingerprint);
        out.push(PetGift {
            id: row.id,
            root: row.root,
            kind: PetGiftKind::parse(&row.kind_raw),
            title: row.title,
            note: row.note,
            file_path: row.file_path,
            line: row.line,
            quote_text: row.quote_text,
            target_kind,
            target_id,
            target_requirement,
            acked: row.acked != 0,
            created_at: row.created_at,
        });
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
    let _requirement = optional_non_empty_string(body, "requirement")?;
    let gift_id = optional_non_empty_string(body, "giftId")?;
    let diary_id = optional_non_empty_string(body, "diaryId")?;
    let next_name = match kind {
        PetInteractKind::Rename => {
            let raw = body
                .get("name")
                .and_then(Value::as_str)
                .context("改名时缺少字段 name")?;
            Some(validate_pet_name(raw)?)
        }
        _ => None,
    };
    let next_equipped = match kind {
        PetInteractKind::Equip => Some(parse_accessories_array(body)?),
        _ => None,
    };
    let milestone_payload = match kind {
        PetInteractKind::DiaryMilestone => {
            let raw_key = body
                .get("milestoneKey")
                .and_then(Value::as_str)
                .context("写入复盘里程碑时缺少字段 milestoneKey")?;
            let key = validate_milestone_key(raw_key)?;
            let raw_text = body
                .get("text")
                .and_then(Value::as_str)
                .context("写入复盘里程碑时缺少字段 text")?;
            let text = truncate_chars(raw_text, MAX_MILESTONE_TEXT_CHARS);
            ensure!(!text.is_empty(), "复盘里程碑内容 text 不能为空");
            let mood = optional_non_empty_string(body, "mood")?
                .map(|m| normalize_mood(&m))
                .unwrap_or("proud");
            Some((key, text, mood))
        }
        _ => None,
    };
    let focus_mode = match body.get("focusMode") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(PetFocusMode::parse(raw).context("专注姿态无效")?),
        Some(_) => bail!("字段 focusMode 必须为字符串"),
    };
    let now_ms = now();
    let config_before = st.read_snapshot(read_config_in)?;
    let low_quota = effective_provider_low_quota(st, &config_before);

    let (result, should_notify) = st.write_silent(|db| {
        let mut config = read_config_in(db)?;
        let mut profile = read_profile_in(db, &config, now_ms, low_quota)?;
        let mut profile_dirty = false;
        let mut touch_repo_familiarity = false;
        let mut mutated = true;
        let mut milestone_created: Option<bool> = None;

        match kind {
            PetInteractKind::Pet => {
                profile.bond = profile.bond.saturating_add(2);
                profile.mood = "affectionate".to_owned();
                profile.traits.affection = (profile.traits.affection + 0.02).min(1.0);
                profile.traits.playfulness = (profile.traits.playfulness + 0.01).min(1.0);
                profile_dirty = true;
                touch_repo_familiarity = true;
            }
            PetInteractKind::Poke => {
                profile.bond = profile.bond.saturating_add(1);
                profile.mood = "playful".to_owned();
                profile.traits.curiosity = (profile.traits.curiosity + 0.01).min(1.0);
                profile.traits.playfulness = (profile.traits.playfulness + 0.02).min(1.0);
                profile_dirty = true;
                touch_repo_familiarity = true;
            }
            PetInteractKind::Drag => {
                profile.bond = profile.bond.saturating_add(1);
                profile.mood = "alert".to_owned();
                profile_dirty = true;
                touch_repo_familiarity = true;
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
                    profile_dirty = true;
                    touch_repo_familiarity = true;
                }
            }
            PetInteractKind::Rename => {
                let name = next_name.expect("validated rename payload");
                profile.name = name;
                profile_dirty = true;
            }
            PetInteractKind::Equip => {
                let requested = next_equipped.expect("validated equip payload");
                for item in &requested {
                    ensure!(
                        profile.accessories.iter().any(|unlocked| unlocked == item),
                        "配饰 {item} 尚未解锁"
                    );
                }
                profile.equipped_accessories = requested;
                profile.active_accessory = profile.equipped_accessories.first().cloned();
                profile_dirty = true;
            }
            PetInteractKind::GiftDelete => {
                let gid = gift_id.as_deref().context("删除纸条时缺少字段 giftId")?;
                db.execute("DELETE FROM pet_gifts WHERE id=?1", [gid])?;
            }
            PetInteractKind::GiftsClearAcked => {
                if let Some(r) = root.as_deref() {
                    db.execute("DELETE FROM pet_gifts WHERE root=?1 AND acked=1", [r])?;
                } else {
                    db.execute("DELETE FROM pet_gifts WHERE acked=1", [])?;
                }
            }
            PetInteractKind::DiaryDelete => {
                let did = diary_id.as_deref().context("删除手账时缺少字段 diaryId")?;
                db.execute("DELETE FROM pet_diary WHERE id=?1", [did])?;
            }
            PetInteractKind::DiaryMilestone => {
                let (key, text, mood) = milestone_payload.expect("validated milestone payload");
                let deterministic_id = milestone_diary_id(&key);
                let valid_root = match root.as_deref() {
                    Some(r) if project_exists(db, r)? => Some(r),
                    _ => None,
                };
                let inserted = db.execute(
                    "INSERT OR IGNORE INTO pet_diary(id, root, mood, entry, source, created_at)
                     VALUES(?1, ?2, ?3, ?4, 'system', ?5)",
                    params![deterministic_id, valid_root, mood, text, now_ms],
                )?;
                if inserted > 0 {
                    profile.bond = profile.bond.saturating_add(2);
                    profile.mood = mood.to_owned();
                    profile.traits.diligence = (profile.traits.diligence + 0.01).min(1.0);
                    profile_dirty = true;
                    touch_repo_familiarity = true;
                    milestone_created = Some(true);
                } else {
                    mutated = false;
                    milestone_created = Some(false);
                }
            }
        }

        if profile_dirty {
            profile.traits = profile.traits.normalized();
            let prev_stage = profile.stage;
            profile.stage = stage_for_bond(profile.bond);
            unlock_accessories(&mut profile.accessories, profile.stage);
            profile
                .equipped_accessories
                .retain(|item| profile.accessories.iter().any(|allowed| allowed == item));
            profile.active_accessory = profile.equipped_accessories.first().cloned();
            profile.updated_at = now_ms;

            db.execute(
                "UPDATE pet_profile
                 SET name=?1, mood=?2, bond=?3, stage=?4, traits=?5, accessories=?6,
                     active_accessory=?7, updated_at=?8
                 WHERE id=1",
                params![
                    profile.name,
                    profile.mood,
                    profile.bond,
                    profile.stage,
                    serde_json::to_string(&profile.traits)?,
                    serde_json::to_string(&profile.accessories)?,
                    serialize_equipped_accessories(&profile.equipped_accessories)?,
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
        }

        if touch_repo_familiarity
            && let Some(root_ref) = root.as_deref()
            && project_exists(db, root_ref)?
        {
            touch_impression_in(db, root_ref, None, None, 1, false, now_ms)?;
        }

        if mutated {
            db.prepare_cached("UPDATE sequence SET n=n+1")?
                .execute([])?;
        }

        let impression = match root.as_deref() {
            Some(r) => read_impression_in(db, r)?,
            None => None,
        };
        let gifts = read_gifts_in(db, root.as_deref())?;
        let diary = read_diary_in(db)?;
        let mut payload = json!({
            "ok": true,
            "config": config,
            "profile": profile,
            "impression": impression,
            "gifts": gifts,
            "diary": diary,
        });
        if let Some(created) = milestone_created {
            payload["created"] = json!(created);
        }
        Ok((payload, mutated))
    })?;
    if should_notify {
        st.notify(TOPIC);
    }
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
    repo_summary: Option<&str>,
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
            repo_summary,
            (!language_hint.is_empty()).then_some(language_hint),
            2,
            true,
            now_ms,
        )?;
        if let Some(entry) = diary_entry {
            insert_diary_in(db, Some(root), "curious", entry, "ai", now_ms)?;
        }
        let (target_kind, target_id, target_requirement) =
            resolve_gift_target(db, file_path, fingerprint);
        Ok(PetGift {
            id: gift_id.clone(),
            root: root.to_owned(),
            kind,
            title: title.to_owned(),
            note: note.to_owned(),
            file_path: file_path.map(str::to_owned),
            line,
            quote_text: quote_text.map(str::to_owned),
            target_kind,
            target_id,
            target_requirement,
            acked: false,
            created_at: now_ms,
        })
    })
}

fn normalize_diary_source(raw: &str) -> &'static str {
    match raw.trim() {
        "ai" => "ai",
        "interaction" => "interaction",
        _ => "system",
    }
}

fn merge_string_union(base: &[String], incoming: &[String], limit: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(base.len().saturating_add(incoming.len()).min(limit));
    let mut seen = HashSet::new();
    for item in base.iter().chain(incoming.iter()) {
        let trimmed = item.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_owned()) {
            continue;
        }
        out.push(trimmed.to_owned());
        if out.len() >= limit {
            break;
        }
    }
    out
}

fn merge_traits(
    local: &PetTraits,
    local_active: bool,
    incoming: &PetTraits,
    incoming_active: bool,
) -> PetTraits {
    match (local_active, incoming_active) {
        (false, true) => incoming.clone().normalized(),
        (true, false) => local.clone().normalized(),
        _ => PetTraits {
            curiosity: (local.curiosity + incoming.curiosity) * 0.5,
            playfulness: (local.playfulness + incoming.playfulness) * 0.5,
            diligence: (local.diligence + incoming.diligence) * 0.5,
            affection: (local.affection + incoming.affection) * 0.5,
        }
        .normalized(),
    }
}

/// Exports the companion pet profile, repo impression, gifts, and diary for cross-PC handoff.
pub(super) fn export_pet_snapshot_in(db: &Connection, root: &str) -> Result<ExportedPetSnapshot> {
    let config = read_config_in(db)?;
    let profile = read_profile_in(db, &config, now(), false)?;
    let exported_profile = ExportedPetProfile {
        name: profile.name,
        mood: profile.mood,
        bond: profile.bond,
        stage: profile.stage,
        traits: profile.traits,
        quirks: profile.quirks,
        accessories: profile.accessories,
        active_accessory: profile.active_accessory,
        equipped_accessories: profile.equipped_accessories,
        updated_at: profile.updated_at,
    };

    let impression = read_impression_in(db, root)?.map(|imp| ExportedPetImpression {
        summary: imp.summary,
        familiarity: imp.familiarity,
        language_hint: imp.language_hint,
        forage_cursor: imp.forage_cursor,
        last_seen_at: imp.last_seen_at,
        last_forage_at: imp.last_forage_at,
        updated_at: imp.updated_at,
    });

    let mut gifts = Vec::new();
    {
        let mut stmt = db.prepare(
            "SELECT id, kind, title, note, file_path, line, quote_text, fingerprint, acked, created_at
             FROM pet_gifts WHERE root=?1
             ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?;
        for row in stmt.query_map(params![root, HANDOFF_GIFTS_LIMIT], |r| {
            let acked: i64 = r.get(8)?;
            Ok(ExportedPetGift {
                id: r.get(0)?,
                kind: r.get(1)?,
                title: r.get(2)?,
                note: r.get(3)?,
                file_path: r.get(4)?,
                line: r.get(5)?,
                quote_text: r.get(6)?,
                fingerprint: r.get(7)?,
                acked: acked != 0,
                created_at: r.get(9)?,
            })
        })? {
            gifts.push(row?);
        }
    }

    let mut diary = Vec::new();
    {
        let mut stmt = db.prepare(
            "SELECT id, root, mood, entry, source, created_at
             FROM pet_diary
             WHERE root IS NULL OR root=?1
             ORDER BY created_at DESC, id DESC LIMIT ?2",
        )?;
        for row in stmt.query_map(params![root, HANDOFF_DIARY_LIMIT], |r| {
            let entry_root: Option<String> = r.get(1)?;
            Ok(ExportedPetDiaryEntry {
                id: r.get(0)?,
                repo_scoped: entry_root.as_deref() == Some(root),
                mood: normalize_mood(&r.get::<_, String>(2)?).to_owned(),
                text: r.get(3)?,
                source: r.get(4)?,
                created_at: r.get(5)?,
            })
        })? {
            diary.push(row?);
        }
    }

    Ok(ExportedPetSnapshot {
        profile: Some(exported_profile),
        impression,
        gifts,
        diary,
    })
}

/// Deterministically and losslessly merges an inbound cross-PC `petSnapshot` into local SQLite.
pub(super) fn merge_pet_snapshot_in(
    db: &Connection,
    target_root: &str,
    snapshot: &ExportedPetSnapshot,
) -> Result<()> {
    if let Some(inc) = &snapshot.profile {
        let config = read_config_in(db)?;
        let local = read_profile_in(db, &config, now(), false)?;
        let inc_bond = inc.bond.max(0);
        let merged_bond = local.bond.max(inc_bond);
        let merged_stage = local
            .stage
            .max(inc.stage.max(1))
            .max(stage_for_bond(merged_bond));

        let incoming_newer = inc.updated_at > local.updated_at;
        let mut merged_accessories =
            merge_string_union(&local.accessories, &inc.accessories, MAX_ACCESSORIES);
        unlock_accessories(&mut merged_accessories, merged_stage);
        let merged_quirks = if incoming_newer {
            merge_string_union(&inc.quirks, &local.quirks, MAX_QUIRKS)
        } else {
            merge_string_union(&local.quirks, &inc.quirks, MAX_QUIRKS)
        };

        let local_active = local.updated_at > 0 || local.bond > 0;
        let inc_active = inc.updated_at > 0 || inc_bond > 0;
        let merged_traits = merge_traits(&local.traits, local_active, &inc.traits, inc_active);

        let inc_equipped = if !inc.equipped_accessories.is_empty() {
            let mut out = Vec::new();
            for item in &inc.equipped_accessories {
                let id = item.trim();
                if !id.is_empty()
                    && merged_accessories.iter().any(|allowed| allowed == id)
                    && !out.iter().any(|existing| existing == id)
                {
                    out.push(id.to_owned());
                    if out.len() >= MAX_ACCESSORIES {
                        break;
                    }
                }
            }
            out
        } else {
            parse_equipped_accessories(inc.active_accessory.as_deref(), &merged_accessories)
        };

        let merged_name = if incoming_newer {
            validate_pet_name(&inc.name).unwrap_or(local.name)
        } else {
            local.name
        };
        let merged_mood = if incoming_newer && !inc.mood.trim().is_empty() {
            normalize_mood(&inc.mood).to_owned()
        } else {
            local.mood
        };
        let mut merged_equipped = if incoming_newer {
            inc_equipped
        } else {
            local.equipped_accessories
        };
        merged_equipped.retain(|item| merged_accessories.iter().any(|allowed| allowed == item));
        let merged_updated_at = local.updated_at.max(inc.updated_at.max(0));

        db.execute(
            "INSERT INTO pet_profile(
                id, name, mood, bond, stage, traits, quirks, accessories, active_accessory, updated_at
             ) VALUES(1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                mood = excluded.mood,
                bond = excluded.bond,
                stage = excluded.stage,
                traits = excluded.traits,
                quirks = excluded.quirks,
                accessories = excluded.accessories,
                active_accessory = excluded.active_accessory,
                updated_at = excluded.updated_at",
            params![
                merged_name,
                merged_mood,
                merged_bond,
                merged_stage,
                serde_json::to_string(&merged_traits)?,
                serde_json::to_string(&merged_quirks)?,
                serde_json::to_string(&merged_accessories)?,
                serialize_equipped_accessories(&merged_equipped)?,
                merged_updated_at,
            ],
        )?;
    }

    if let Some(inc) = &snapshot.impression
        && project_exists(db, target_root)?
    {
        let local = read_impression_in(db, target_root)?;
        let incoming_newer = local
            .as_ref()
            .is_none_or(|cur| inc.updated_at > cur.updated_at);
        let pick_text = |local_val: Option<&str>, inc_val: &str| -> String {
            let local_trimmed = local_val.map(str::trim).unwrap_or("");
            let inc_trimmed = inc_val.trim();
            if incoming_newer && !inc_trimmed.is_empty() {
                inc_trimmed.to_owned()
            } else if !local_trimmed.is_empty() {
                local_trimmed.to_owned()
            } else {
                inc_trimmed.to_owned()
            }
        };
        let merged_summary = pick_text(local.as_ref().map(|i| i.summary.as_str()), &inc.summary);
        let merged_lang = pick_text(
            local.as_ref().map(|i| i.language_hint.as_str()),
            &inc.language_hint,
        );
        let merged_fam = local
            .as_ref()
            .map_or(0, |i| i.familiarity)
            .max(inc.familiarity.max(0));
        let merged_cursor = local
            .as_ref()
            .map_or(0, |i| i.forage_cursor)
            .max(inc.forage_cursor.max(0));
        let merged_seen = local
            .as_ref()
            .map_or(0, |i| i.last_seen_at)
            .max(inc.last_seen_at.max(0));
        let merged_foraged = local
            .as_ref()
            .map_or(0, |i| i.last_forage_at)
            .max(inc.last_forage_at.max(0));
        let merged_updated = local
            .as_ref()
            .map_or(0, |i| i.updated_at)
            .max(inc.updated_at.max(0));

        db.execute(
            "INSERT INTO pet_repo_impressions(
                root, summary, familiarity, language_hint, forage_cursor,
                last_seen_at, last_foraged_at, updated_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(root) DO UPDATE SET
                summary = excluded.summary,
                familiarity = excluded.familiarity,
                language_hint = excluded.language_hint,
                forage_cursor = excluded.forage_cursor,
                last_seen_at = excluded.last_seen_at,
                last_foraged_at = excluded.last_foraged_at,
                updated_at = excluded.updated_at",
            params![
                target_root,
                merged_summary,
                merged_fam,
                merged_lang,
                merged_cursor,
                merged_seen,
                merged_foraged,
                merged_updated,
            ],
        )?;
    }

    if !snapshot.gifts.is_empty() && project_exists(db, target_root)? {
        let mut existing_by_fp: HashMap<String, (String, bool)> = HashMap::new();
        let mut existing_by_id: HashMap<String, bool> = HashMap::new();
        {
            let mut stmt =
                db.prepare("SELECT id, fingerprint, acked FROM pet_gifts WHERE root=?1")?;
            for row in stmt.query_map([target_root], |r| {
                let acked: i64 = r.get(2)?;
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    acked != 0,
                ))
            })? {
                let (gid, fp, acked) = row?;
                if !fp.is_empty() {
                    existing_by_fp.insert(fp, (gid.clone(), acked));
                }
                existing_by_id.insert(gid, acked);
            }
        }

        let mut insert_stmt = db.prepare_cached(
            "INSERT INTO pet_gifts(
                id, root, kind, title, note, file_path, line, quote_text,
                fingerprint, acked, created_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        let mut ack_stmt =
            db.prepare_cached("UPDATE pet_gifts SET acked=1 WHERE id=?1 AND acked=0")?;

        for gift in &snapshot.gifts {
            let title = gift.title.trim();
            let note = gift.note.trim();
            if title.is_empty() || note.is_empty() {
                continue;
            }
            let fp = gift.fingerprint.trim();
            if !fp.is_empty()
                && let Some((existing_id, existing_acked)) = existing_by_fp.get_mut(fp)
            {
                if gift.acked && !*existing_acked {
                    ack_stmt.execute([existing_id.as_str()])?;
                    *existing_acked = true;
                }
                continue;
            }
            let incoming_id = gift.id.trim();
            if !incoming_id.is_empty()
                && let Some(existing_acked) = existing_by_id.get_mut(incoming_id)
            {
                if gift.acked && !*existing_acked {
                    ack_stmt.execute([incoming_id])?;
                    *existing_acked = true;
                }
                continue;
            }

            let mut target_id = if incoming_id.is_empty() {
                id()
            } else {
                incoming_id.to_owned()
            };
            let id_taken: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pet_gifts WHERE id=?1)",
                [target_id.as_str()],
                |r| r.get(0),
            )?;
            if id_taken {
                target_id = id();
            }

            let kind = PetGiftKind::parse(&gift.kind);
            let line = gift.line.filter(|&l| l >= 1);
            let file_path = gift
                .file_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let quote_text = gift
                .quote_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            insert_stmt.execute(params![
                target_id,
                target_root,
                kind.as_str(),
                title,
                note,
                file_path,
                line,
                quote_text,
                fp,
                i64::from(gift.acked),
                gift.created_at.max(0),
            ])?;
            if !fp.is_empty() {
                existing_by_fp.insert(fp.to_owned(), (target_id.clone(), gift.acked));
            }
            existing_by_id.insert(target_id, gift.acked);
        }
    }

    if !snapshot.diary.is_empty() {
        let target_exists = project_exists(db, target_root)?;
        let mut insert_stmt = db.prepare_cached(
            "INSERT OR IGNORE INTO pet_diary(id, root, mood, entry, source, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for entry in &snapshot.diary {
            let entry_id = entry.id.trim();
            let text = entry.text.trim();
            if entry_id.is_empty() || text.is_empty() {
                continue;
            }
            let entry_root = (entry.repo_scoped && target_exists).then_some(target_root);
            insert_stmt.execute(params![
                entry_id,
                entry_root,
                normalize_mood(&entry.mood),
                text,
                normalize_diary_source(&entry.source),
                entry.created_at.max(0),
            ])?;
        }
    }

    Ok(())
}
