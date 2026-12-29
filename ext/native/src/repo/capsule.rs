//! Session handoff capsule storage, incremental observation log with deduplication,
//! deterministic Reflector compression, and budget-convergent prompt synthesis.

use crate::state::now;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fmt::{self, Write as _},
    str::FromStr,
    sync::{LazyLock, Mutex},
};

/// Hard UTF-8 character limit for a normal formatted session capsule.
pub const NORMAL_CAPSULE_MAX_CHARS: usize = 5_000;
/// Hard UTF-8 character limit for a compact/recovery formatted session capsule.
pub const COMPACT_CAPSULE_MAX_CHARS: usize = 2_400;
/// Maximum UTF-8 characters stored for a single observation entry.
pub const MAX_OBSERVATION_CHARS: usize = 600;
/// Soft count threshold of active observations triggering deterministic Reflector compression.
pub const REFLECTOR_SOFT_MAX_OBSERVATIONS: usize = 48;
/// Soft character-sum threshold of active observations triggering Reflector compression.
pub const REFLECTOR_SOFT_MAX_CHARS: usize = 12_000;
const REFLECTOR_NOOP_BACKOFF_MAX_ENTRIES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReflectorNoopBackoff {
    capsule_version: i64,
    max_active_obs_id: i64,
    touched_seq: u64,
}

#[derive(Default)]
struct ReflectorNoopBackoffCache {
    seq: u64,
    entries: HashMap<(String, String), ReflectorNoopBackoff>,
}

impl ReflectorNoopBackoffCache {
    fn get(&mut self, key: &(String, String)) -> Option<ReflectorNoopBackoff> {
        let entry = self.entries.get_mut(key)?;
        self.seq = self.seq.wrapping_add(1);
        entry.touched_seq = self.seq;
        Some(*entry)
    }

    fn insert(&mut self, key: (String, String), capsule_version: i64, max_active_obs_id: i64) {
        self.seq = self.seq.wrapping_add(1);
        let touched_seq = self.seq;
        if !self.entries.contains_key(&key)
            && self.entries.len() >= REFLECTOR_NOOP_BACKOFF_MAX_ENTRIES
            && let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.touched_seq)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest_key);
        }
        self.entries.insert(
            key,
            ReflectorNoopBackoff {
                capsule_version,
                max_active_obs_id,
                touched_seq,
            },
        );
    }

    fn remove(&mut self, key: &(String, String)) {
        self.entries.remove(key);
    }
}

static REFLECTOR_NOOP_BACKOFF: LazyLock<Mutex<ReflectorNoopBackoffCache>> =
    LazyLock::new(|| Mutex::new(ReflectorNoopBackoffCache::default()));

fn reflector_backoff_key(db: &Connection, requirement: &str) -> (String, String) {
    let db_key = db
        .path()
        .filter(|path| !path.is_empty())
        .map_or_else(
            || format!("mem:{:p}", std::ptr::from_ref(db)),
            str::to_owned,
        );
    (db_key, requirement.to_owned())
}

fn get_reflector_noop_backoff(db: &Connection, requirement: &str) -> Option<ReflectorNoopBackoff> {
    let key = reflector_backoff_key(db, requirement);
    REFLECTOR_NOOP_BACKOFF
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
}

fn set_reflector_noop_backoff(
    db: &Connection,
    requirement: &str,
    capsule_version: i64,
    max_active_obs_id: i64,
) {
    let key = reflector_backoff_key(db, requirement);
    REFLECTOR_NOOP_BACKOFF
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, capsule_version, max_active_obs_id);
}

fn clear_reflector_noop_backoff(db: &Connection, requirement: &str) {
    let key = reflector_backoff_key(db, requirement);
    REFLECTOR_NOOP_BACKOFF
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&key);
}

const OBSERVATION_COLUMNS: &str = "id, requirement, kind, priority, source_type, source_ref, \
    content, superseded_by_capsule_version, created_at";

/// Error returned when parsing a capsule or observation enum string fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseCapsuleEnumError {
    kind: &'static str,
    value: String,
}

impl fmt::Display for ParseCapsuleEnumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {}", self.kind, self.value)
    }
}

impl std::error::Error for ParseCapsuleEnumError {}

/// Provenance mode indicating how a [`SessionCapsule`] was generated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleSource {
    /// Synthesized locally from DB state without an LLM call.
    Deterministic,
    /// Extracted by a structured LLM handoff turn before thread rebuild.
    PrefixedHandoff,
    /// Compressed deterministically from active session observations by the Reflector.
    Reflector,
}

impl CapsuleSource {
    /// All supported [`CapsuleSource`] variants in schema order.
    pub const ALL: &'static [Self] = &[Self::Deterministic, Self::PrefixedHandoff, Self::Reflector];

    /// Canonical SQLite / JSON string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deterministic => "deterministic",
            Self::PrefixedHandoff => "prefixed_handoff",
            Self::Reflector => "reflector",
        }
    }
}

impl fmt::Display for CapsuleSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CapsuleSource {
    type Err = ParseCapsuleEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "deterministic" => Ok(Self::Deterministic),
            "prefixed_handoff" => Ok(Self::PrefixedHandoff),
            "reflector" => Ok(Self::Reflector),
            _ => Err(ParseCapsuleEnumError {
                kind: "CapsuleSource",
                value: s.to_owned(),
            }),
        }
    }
}

/// Semantic category of an incremental session observation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ObservationKind {
    Decision,
    Constraint,
    Fact,
    Pitfall,
    Progress,
    OpenItem,
}

impl ObservationKind {
    /// All supported [`ObservationKind`] variants in schema order.
    pub const ALL: &'static [Self] = &[
        Self::Decision,
        Self::Constraint,
        Self::Fact,
        Self::Pitfall,
        Self::Progress,
        Self::OpenItem,
    ];

    /// Canonical SQLite / JSON string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Constraint => "constraint",
            Self::Fact => "fact",
            Self::Pitfall => "pitfall",
            Self::Progress => "progress",
            Self::OpenItem => "open_item",
        }
    }
}

impl fmt::Display for ObservationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ObservationKind {
    type Err = ParseCapsuleEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "decision" => Ok(Self::Decision),
            "constraint" => Ok(Self::Constraint),
            "fact" => Ok(Self::Fact),
            "pitfall" => Ok(Self::Pitfall),
            "progress" => Ok(Self::Progress),
            "open_item" => Ok(Self::OpenItem),
            _ => Err(ParseCapsuleEnumError {
                kind: "ObservationKind",
                value: s.to_owned(),
            }),
        }
    }
}

/// Retention priority of a session observation during compression and pruning.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ObservationPriority {
    High,
    #[default]
    Normal,
    Low,
}

impl ObservationPriority {
    /// All supported [`ObservationPriority`] variants from highest to lowest.
    pub const ALL: &'static [Self] = &[Self::High, Self::Normal, Self::Low];

    /// Canonical SQLite / JSON string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }

    /// Numeric sort rank where smaller values have higher retention priority.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Normal => 1,
            Self::Low => 2,
        }
    }
}

impl fmt::Display for ObservationPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ObservationPriority {
    type Err = ParseCapsuleEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "high" => Ok(Self::High),
            "normal" => Ok(Self::Normal),
            "low" => Ok(Self::Low),
            _ => Err(ParseCapsuleEnumError {
                kind: "ObservationPriority",
                value: s.to_owned(),
            }),
        }
    }
}

/// Source subsystem that produced an observation entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ObservationSourceType {
    Message,
    BoardPost,
    Task,
    Verification,
    Capsule,
    Manual,
}

impl ObservationSourceType {
    /// All supported [`ObservationSourceType`] variants in schema order.
    pub const ALL: &'static [Self] = &[
        Self::Message,
        Self::BoardPost,
        Self::Task,
        Self::Verification,
        Self::Capsule,
        Self::Manual,
    ];

    /// Canonical SQLite / JSON string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::BoardPost => "board_post",
            Self::Task => "task",
            Self::Verification => "verification",
            Self::Capsule => "capsule",
            Self::Manual => "manual",
        }
    }
}

impl fmt::Display for ObservationSourceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ObservationSourceType {
    type Err = ParseCapsuleEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "message" => Ok(Self::Message),
            "board_post" => Ok(Self::BoardPost),
            "task" => Ok(Self::Task),
            "verification" => Ok(Self::Verification),
            "capsule" => Ok(Self::Capsule),
            "manual" => Ok(Self::Manual),
            _ => Err(ParseCapsuleEnumError {
                kind: "ObservationSourceType",
                value: s.to_owned(),
            }),
        }
    }
}

/// Hard character budget profile used when synthesizing or formatting a [`SessionCapsule`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleBudgetMode {
    /// Standard handoff budget ([`NORMAL_CAPSULE_MAX_CHARS`] = 5000 UTF-8 chars).
    #[default]
    Normal,
    /// Tight recovery/compact budget ([`COMPACT_CAPSULE_MAX_CHARS`] = 2400 UTF-8 chars).
    Compact,
}

impl CapsuleBudgetMode {
    /// Returns the hard UTF-8 character upper bound for this budget mode.
    #[must_use]
    pub const fn max_chars(self) -> usize {
        match self {
            Self::Normal => NORMAL_CAPSULE_MAX_CHARS,
            Self::Compact => COMPACT_CAPSULE_MAX_CHARS,
        }
    }
}

/// Monotonic source ID watermarks covered by a [`SessionCapsule`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CapsuleWatermarks {
    /// Highest `messages.id` already distilled into the capsule.
    pub message_id: i64,
    /// Highest `board_posts.id` already distilled into the capsule.
    pub post_id: i64,
    /// Highest `timeline.id` already distilled into the capsule.
    pub timeline_id: i64,
}

impl CapsuleWatermarks {
    /// Clamps negative watermark values to zero.
    #[must_use]
    pub const fn clamped(self) -> Self {
        Self {
            message_id: if self.message_id < 0 { 0 } else { self.message_id },
            post_id: if self.post_id < 0 { 0 } else { self.post_id },
            timeline_id: if self.timeline_id < 0 { 0 } else { self.timeline_id },
        }
    }

    /// Returns the component-wise maximum of two watermark triples.
    #[must_use]
    pub fn max_with(self, other: Self) -> Self {
        let a = self.clamped();
        let b = other.clamped();
        Self {
            message_id: a.message_id.max(b.message_id),
            post_id: a.post_id.max(b.post_id),
            timeline_id: a.timeline_id.max(b.timeline_id),
        }
    }
}

/// Structured session handoff capsule distilled before thread rebuild or cross-PC migration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SessionCapsule {
    /// Concise statement of the active session goal.
    pub goal: String,
    /// Confirmed product, architectural, or workflow decisions currently in effect.
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Hard constraints, contracts, and invariants that must be preserved.
    #[serde(default)]
    pub constraints: Vec<String>,
    /// Verified objective facts and passed verification evidence.
    #[serde(default)]
    pub verified_facts: Vec<String>,
    /// Active acceptance criteria and verification status (`[已验证]` / `[失败]` / `[未验证]`).
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    /// Completed milestones and delivered task progress.
    #[serde(default)]
    pub progress: Vec<String>,
    /// Known pitfalls, failed attempts, active blockers, or verification failures.
    #[serde(default)]
    pub pitfalls: Vec<String>,
    /// Remaining work, unresolved questions, or pending follow-ups.
    #[serde(default)]
    pub open_items: Vec<String>,
    /// Monotonic source record watermarks covered by this capsule.
    #[serde(default)]
    pub watermarks: CapsuleWatermarks,
}

/// Persisted row from `session_capsules`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionCapsuleRecord {
    pub requirement: String,
    pub version: i64,
    pub watermarks: CapsuleWatermarks,
    pub source: CapsuleSource,
    pub capsule: SessionCapsule,
    pub updated_at: i64,
}

/// Persisted row from `session_observations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionObservation {
    pub id: i64,
    pub requirement: String,
    pub kind: ObservationKind,
    pub priority: ObservationPriority,
    pub source_type: ObservationSourceType,
    pub source_ref: Option<String>,
    pub content: String,
    pub superseded_by_capsule_version: Option<i64>,
    pub created_at: i64,
}

/// Input payload for appending or deduplicating an observation via [`record_observation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordObservationInput {
    pub kind: ObservationKind,
    #[serde(default)]
    pub priority: ObservationPriority,
    pub source_type: ObservationSourceType,
    pub source_ref: Option<String>,
    pub content: String,
}

/// Returns the strict JSON Schema string for structured [`SessionCapsule`] extraction turns.
///
/// # Errors
/// Returns an error if schema generation or JSON serialization fails.
pub fn session_capsule_schema() -> Result<String> {
    crate::repo::schema::<SessionCapsule>()
}

fn from_sql_err<E: std::error::Error + Send + Sync + 'static>(
    idx: usize,
    ty: rusqlite::types::Type,
    err: E,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(idx, ty, Box::new(err))
}

fn ensure_session_exists(db: &Connection, requirement: &str) -> Result<()> {
    ensure!(!requirement.trim().is_empty(), "会话 ID 不能为空");
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
        [requirement],
        |r| r.get(0),
    )?;
    ensure!(exists, "会话不存在");
    Ok(())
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

fn normalize_observation_content(raw: &str) -> Result<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    ensure!(!trimmed.is_empty(), "观察记录内容不能为空");
    Ok(truncate_utf8_chars(trimmed, MAX_OBSERVATION_CHARS))
}

fn row_to_observation(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionObservation> {
    let kind_raw: String = row.get(2)?;
    let kind = ObservationKind::from_str(&kind_raw)
        .map_err(|err| from_sql_err(2, rusqlite::types::Type::Text, err))?;
    let priority_raw: String = row.get(3)?;
    let priority = ObservationPriority::from_str(&priority_raw)
        .map_err(|err| from_sql_err(3, rusqlite::types::Type::Text, err))?;
    let source_type_raw: String = row.get(4)?;
    let source_type = ObservationSourceType::from_str(&source_type_raw)
        .map_err(|err| from_sql_err(4, rusqlite::types::Type::Text, err))?;
    Ok(SessionObservation {
        id: row.get(0)?,
        requirement: row.get(1)?,
        kind,
        priority,
        source_type,
        source_ref: row.get(5)?,
        content: row.get(6)?,
        superseded_by_capsule_version: row.get(7)?,
        created_at: row.get(8)?,
    })
}

/// Computes the current maximum message, board post, and timeline IDs for `requirement`.
///
/// # Errors
/// Returns an error if the session does not exist or SQLite queries fail.
pub fn current_watermarks(db: &Connection, requirement: &str) -> Result<CapsuleWatermarks> {
    ensure_session_exists(db, requirement)?;
    let message_id: i64 = db.query_row(
        "SELECT COALESCE(MAX(id), 0) FROM messages WHERE requirement = ?1",
        [requirement],
        |r| r.get(0),
    )?;
    let post_id: i64 = db.query_row(
        "SELECT COALESCE(MAX(id), 0) FROM board_posts WHERE requirement = ?1",
        [requirement],
        |r| r.get(0),
    )?;
    let timeline_id: i64 = db.query_row(
        "SELECT COALESCE(MAX(id), 0) FROM timeline WHERE requirement = ?1",
        [requirement],
        |r| r.get(0),
    )?;
    Ok(CapsuleWatermarks {
        message_id,
        post_id,
        timeline_id,
    }
    .clamped())
}

/// Returns whether `obs` is a high-priority constraint or key decision that must be preserved
/// independently of model summaries across compaction rounds.
#[must_use]
pub fn is_protected_observation(obs: &SessionObservation) -> bool {
    obs.priority == ObservationPriority::High
        && matches!(
            obs.kind,
            ObservationKind::Constraint | ObservationKind::Decision
        )
}

/// Active (unabsorbed) high-priority pitfalls receive protection in the current compaction round
/// without being reloaded from absorbed history on future revisions.
fn is_active_protected_observation(obs: &SessionObservation) -> bool {
    is_protected_observation(obs)
        || (obs.superseded_by_capsule_version.is_none()
            && obs.priority == ObservationPriority::High
            && obs.kind == ObservationKind::Pitfall)
}

/// Numeric retention rank for ordering observations under tight prompt or compaction budgets
/// (smaller values are retained first).
#[must_use]
pub fn observation_retention_rank(obs: &SessionObservation) -> u8 {
    match (obs.priority, obs.kind) {
        (ObservationPriority::High, ObservationKind::Constraint) => 0,
        (ObservationPriority::High, ObservationKind::Decision) => 1,
        (ObservationPriority::High, ObservationKind::Pitfall) => 2,
        (ObservationPriority::High, _)
        | (ObservationPriority::Normal, ObservationKind::Constraint) => 3,
        (ObservationPriority::Normal, ObservationKind::Decision | ObservationKind::Pitfall) => 4,
        (ObservationPriority::Normal, ObservationKind::Fact | ObservationKind::OpenItem) => 5,
        (ObservationPriority::Normal, ObservationKind::Progress)
        | (ObservationPriority::Low, _) => 6,
    }
}

pub(crate) fn parse_board_post_ref_id(raw: Option<&str>) -> Option<i64> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    for prefix in ["post:", "board_post:", "board:", "post#", "board#"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let digits_end = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits_end == 0 {
                continue;
            }
            let suffix = &rest[digits_end..];
            if !suffix.is_empty() && !suffix.starts_with([':', '/', '#']) {
                continue;
            }
            if let Ok(parsed) = rest[..digits_end].parse::<i64>() {
                return Some(parsed);
            }
        }
    }
    trimmed.parse::<i64>().ok()
}

fn leading_board_post_id(line: &str) -> Option<i64> {
    let trimmed = line.trim_start();
    for prefix in ["[board#", "board#", "post:", "post#"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let digits_end = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits_end == 0 {
                continue;
            }
            let suffix = &rest[digits_end..];
            if suffix.is_empty()
                || suffix.starts_with(|c: char| c.is_whitespace() || matches!(c, ']' | ':' | '/'))
            {
                if let Ok(parsed) = rest[..digits_end].parse::<i64>() {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

fn insert_body_variants(target: &mut HashSet<String>, raw: &str) {
    let normalized = normalize_single_line(raw);
    if normalized.is_empty() {
        return;
    }
    target.insert(normalized.to_lowercase());
    for cap in [220usize, MAX_OBSERVATION_CHARS] {
        let truncated = truncate_utf8_chars(&normalized, cap);
        if !truncated.is_empty() {
            target.insert(truncated.to_lowercase());
        }
    }
}

struct SupersededRefs {
    post_ids: HashSet<i64>,
    stale_texts: HashSet<String>,
}

impl SupersededRefs {
    fn load(db: &Connection, requirement: &str) -> Result<Self> {
        let mut post_ids = HashSet::new();
        let mut raw_stale_texts = HashSet::new();

        let mut post_stmt = db.prepare_cached(
            "SELECT p.id, p.body
             FROM board_posts p
             WHERE p.requirement = ?1
               AND EXISTS(
                   SELECT 1 FROM board_posts newer
                   WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
               )",
        )?;
        let superseded_posts = post_stmt
            .query_map([requirement], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (pid, body) in superseded_posts {
            post_ids.insert(pid);
            insert_body_variants(&mut raw_stale_texts, &body);
        }

        let mut obs_stmt = db.prepare_cached(
            "SELECT o.content
             FROM session_observations o
             WHERE o.requirement = ?1
               AND o.source_ref IS NOT NULL
               AND EXISTS(
                   SELECT 1 FROM session_observations newer
                   WHERE newer.requirement = o.requirement
                     AND newer.source_type = o.source_type
                     AND newer.source_ref = o.source_ref
                     AND newer.id > o.id
               )",
        )?;
        let replaced_obs = obs_stmt
            .query_map([requirement], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for content in replaced_obs {
            insert_body_variants(&mut raw_stale_texts, &content);
        }

        if raw_stale_texts.is_empty() {
            return Ok(Self {
                post_ids,
                stale_texts: HashSet::new(),
            });
        }

        // Preserve any text that is still present in a non-superseded board post or latest
        // source-ref observation so identical replacement wording is never pruned.
        let mut live_texts = HashSet::new();
        let mut active_post_stmt = db.prepare_cached(
            "SELECT p.body
             FROM board_posts p
             WHERE p.requirement = ?1
               AND NOT EXISTS(
                   SELECT 1 FROM board_posts newer
                   WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
               )",
        )?;
        for body in active_post_stmt
            .query_map([requirement], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
        {
            insert_body_variants(&mut live_texts, &body);
        }

        let mut latest_obs_stmt = db.prepare_cached(
            "SELECT o.content
             FROM session_observations o
             WHERE o.requirement = ?1
               AND (
                   o.source_ref IS NULL
                   OR o.id = (
                       SELECT MAX(o2.id)
                       FROM session_observations o2
                       WHERE o2.requirement = o.requirement
                         AND o2.source_type = o.source_type
                         AND o2.source_ref = o.source_ref
                   )
               )",
        )?;
        for content in latest_obs_stmt
            .query_map([requirement], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
        {
            insert_body_variants(&mut live_texts, &content);
        }

        raw_stale_texts.retain(|text| !live_texts.contains(text));
        Ok(Self {
            post_ids,
            stale_texts: raw_stale_texts,
        })
    }

    fn is_empty(&self) -> bool {
        self.post_ids.is_empty() && self.stale_texts.is_empty()
    }

    fn is_observation_superseded(&self, obs: &SessionObservation) -> bool {
        obs.source_type == ObservationSourceType::BoardPost
            && parse_board_post_ref_id(obs.source_ref.as_deref())
                .is_some_and(|pid| self.post_ids.contains(&pid))
    }

    fn is_capsule_line_superseded(&self, line: &str) -> bool {
        if self.is_empty() {
            return false;
        }
        if let Some(pid) = leading_board_post_id(line) {
            return self.post_ids.contains(&pid);
        }
        if self.stale_texts.is_empty() {
            return false;
        }
        let key = normalize_single_line(line).to_lowercase();
        !key.is_empty() && self.stale_texts.contains(&key)
    }

    fn prune_capsule(&self, capsule: &mut SessionCapsule) -> bool {
        if self.is_empty() {
            return false;
        }
        let mut changed = false;
        for bucket in [
            &mut capsule.decisions,
            &mut capsule.constraints,
            &mut capsule.verified_facts,
            &mut capsule.acceptance_criteria,
            &mut capsule.progress,
            &mut capsule.pitfalls,
            &mut capsule.open_items,
        ] {
            let before = bucket.len();
            bucket.retain(|item| !self.is_capsule_line_superseded(item));
            if bucket.len() != before {
                changed = true;
            }
        }
        changed
    }
}

/// Returns all `board_posts.id` values in `requirement` that have been explicitly superseded by
/// a newer post (`newer.supersedes = p.id`).
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub(crate) fn load_superseded_board_post_ids(
    db: &Connection,
    requirement: &str,
) -> Result<HashSet<i64>> {
    let mut stmt = db.prepare_cached(
        "SELECT p.id
         FROM board_posts p
         WHERE p.requirement = ?1
           AND EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )",
    )?;
    let ids = stmt
        .query_map([requirement], |r| r.get(0))?
        .collect::<rusqlite::Result<HashSet<i64>>>()?;
    Ok(ids)
}

pub(crate) fn load_capsule_raw(
    db: &Connection,
    requirement: &str,
) -> Result<Option<SessionCapsuleRecord>> {
    if requirement.trim().is_empty() {
        return Ok(None);
    }
    let row = db
        .prepare_cached(
            "SELECT requirement, version, watermark_message_id, watermark_post_id,
                    watermark_timeline_id, source, capsule, updated_at
             FROM session_capsules
             WHERE requirement = ?1",
        )?
        .query_row([requirement], |r| {
            let source_raw: String = r.get(5)?;
            let source = CapsuleSource::from_str(&source_raw)
                .map_err(|err| from_sql_err(5, rusqlite::types::Type::Text, err))?;
            let capsule_raw: String = r.get(6)?;
            let mut capsule: SessionCapsule = serde_json::from_str(&capsule_raw)
                .map_err(|err| from_sql_err(6, rusqlite::types::Type::Text, err))?;
            let watermarks = CapsuleWatermarks {
                message_id: r.get(2)?,
                post_id: r.get(3)?,
                timeline_id: r.get(4)?,
            }
            .clamped();
            capsule.watermarks = watermarks;
            Ok(SessionCapsuleRecord {
                requirement: r.get(0)?,
                version: r.get(1)?,
                watermarks,
                source,
                capsule,
                updated_at: r.get(7)?,
            })
        })
        .optional()?;
    Ok(row)
}

/// Loads the persisted [`SessionCapsuleRecord`] for `requirement`, excluding any items whose
/// source board post or observation reference has been explicitly superseded.
///
/// # Errors
/// Returns an error if the SQLite query or JSON deserialization fails.
pub fn load_capsule(db: &Connection, requirement: &str) -> Result<Option<SessionCapsuleRecord>> {
    let Some(mut rec) = load_capsule_raw(db, requirement)? else {
        return Ok(None);
    };
    let superseded = SupersededRefs::load(db, requirement)?;
    superseded.prune_capsule(&mut rec.capsule);
    Ok(Some(rec))
}

/// Prunes explicitly superseded board-post or observation-ref items from the persisted
/// `session_capsules` row in place without advancing `version` or altering watermarks.
///
/// # Errors
/// Returns an error if SQLite queries or updates fail.
pub(crate) fn prune_superseded_from_persisted_capsule(
    db: &Connection,
    requirement: &str,
) -> Result<bool> {
    let Some(mut rec) = load_capsule_raw(db, requirement)? else {
        return Ok(false);
    };
    let superseded = SupersededRefs::load(db, requirement)?;
    if !superseded.prune_capsule(&mut rec.capsule) {
        return Ok(false);
    }
    let capsule_json = serde_json::to_string(&rec.capsule)?;
    db.execute(
        "UPDATE session_capsules
         SET capsule = ?1, updated_at = ?2
         WHERE requirement = ?3",
        params![capsule_json, now(), requirement],
    )?;
    clear_reflector_noop_backoff(db, requirement);
    Ok(true)
}

/// Loads all still-valid high-priority `Constraint` and `Decision` observations for `requirement`
/// (both active and previously absorbed), ordered newest-first, excluding explicitly superseded
/// board posts and replaced `(source_type, source_ref)` entries.
///
/// # Errors
/// Returns an error if SQLite queries fail.
pub(crate) fn load_valid_protected_observations(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<SessionObservation>> {
    let superseded = SupersededRefs::load(db, requirement)?;
    load_valid_protected_observations_with_refs(db, requirement, &superseded)
}

fn load_valid_protected_observations_with_refs(
    db: &Connection,
    requirement: &str,
    superseded: &SupersededRefs,
) -> Result<Vec<SessionObservation>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {OBSERVATION_COLUMNS}
         FROM session_observations o
         WHERE o.requirement = ?1
           AND o.priority = 'high'
           AND o.kind IN ('constraint', 'decision')
           AND (
               o.source_ref IS NULL
               OR o.id = (
                   SELECT MAX(o2.id)
                   FROM session_observations o2
                   WHERE o2.requirement = o.requirement
                     AND o2.source_type = o.source_type
                     AND o2.source_ref = o.source_ref
               )
           )
         ORDER BY o.id DESC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_observation)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|obs| !superseded.is_observation_superseded(obs))
        .collect())
}

/// Loads active (unabsorbed) still-valid high-priority `Constraint` and `Decision` observations
/// for `requirement`, ordered by retention priority and newest first.
///
/// # Errors
/// Returns an error if SQLite queries fail.
pub(crate) fn load_active_protected_observations(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<SessionObservation>> {
    let mut items: Vec<SessionObservation> = load_valid_protected_observations(db, requirement)?
        .into_iter()
        .filter(|obs| obs.superseded_by_capsule_version.is_none())
        .collect();
    items.sort_by(|a, b| {
        observation_retention_rank(a)
            .cmp(&observation_retention_rank(b))
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(items)
}

/// Persists `capsule` for `requirement`, incrementing `version` monotonically (`1` for first save).
///
/// # Errors
/// Returns an error if the session does not exist or SQLite serialization/writes fail.
pub fn save_capsule(
    db: &Connection,
    requirement: &str,
    source: CapsuleSource,
    capsule: &SessionCapsule,
) -> Result<SessionCapsuleRecord> {
    ensure_session_exists(db, requirement)?;
    let existing_version: Option<i64> = db
        .query_row(
            "SELECT version FROM session_capsules WHERE requirement = ?1",
            [requirement],
            |r| r.get(0),
        )
        .optional()?;
    let version = existing_version.map_or(1, |v| v.saturating_add(1).max(1));
    let watermarks = capsule.watermarks.clamped();
    let mut stored = capsule.clone();
    stored.watermarks = watermarks;
    sanitize_capsule_in_place(&mut stored);

    let capsule_json = serde_json::to_string(&stored)?;
    let updated_at = now();
    db.execute(
        "INSERT INTO session_capsules(
            requirement, version, watermark_message_id, watermark_post_id,
            watermark_timeline_id, source, capsule, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(requirement) DO UPDATE SET
            version = excluded.version,
            watermark_message_id = excluded.watermark_message_id,
            watermark_post_id = excluded.watermark_post_id,
            watermark_timeline_id = excluded.watermark_timeline_id,
            source = excluded.source,
            capsule = excluded.capsule,
            updated_at = excluded.updated_at",
        params![
            requirement,
            version,
            watermarks.message_id,
            watermarks.post_id,
            watermarks.timeline_id,
            source.as_str(),
            capsule_json,
            updated_at,
        ],
    )?;

    clear_reflector_noop_backoff(db, requirement);

    Ok(SessionCapsuleRecord {
        requirement: requirement.to_owned(),
        version,
        watermarks,
        source,
        capsule: stored,
        updated_at,
    })
}

/// Deletes the persisted capsule row for `requirement`, returning `true` if a row was removed.
///
/// # Errors
/// Returns an error if the SQLite delete fails.
pub fn delete_capsule(db: &Connection, requirement: &str) -> Result<bool> {
    let changed = db.execute(
        "DELETE FROM session_capsules WHERE requirement = ?1",
        [requirement],
    )?;
    clear_reflector_noop_backoff(db, requirement);
    Ok(changed == 1)
}

/// Loads all active (non-superseded) observations for `requirement` ordered oldest to newest.
///
/// # Errors
/// Returns an error if the SQLite query or row deserialization fails.
pub fn load_active_observations(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<SessionObservation>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {OBSERVATION_COLUMNS}
         FROM session_observations
         WHERE requirement = ?1 AND superseded_by_capsule_version IS NULL
         ORDER BY id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_observation)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Loads all observations (both active and superseded) for `requirement` ordered oldest to newest.
///
/// # Errors
/// Returns an error if the SQLite query or row deserialization fails.
pub fn load_all_observations(db: &Connection, requirement: &str) -> Result<Vec<SessionObservation>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {OBSERVATION_COLUMNS}
         FROM session_observations
         WHERE requirement = ?1
         ORDER BY id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_observation)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Marks active observations for `requirement` (optionally bounded by `id <= max_observation_id`)
/// as superseded by `capsule_version`, returning the number of updated rows.
///
/// # Errors
/// Returns an error if `capsule_version <= 0` or the SQLite update fails.
pub fn supersede_active_observations(
    db: &Connection,
    requirement: &str,
    max_observation_id: Option<i64>,
    capsule_version: i64,
) -> Result<usize> {
    ensure!(capsule_version > 0, "胶囊版本号必须大于 0");
    let changed = match max_observation_id {
        Some(max_id) => db.execute(
            "UPDATE session_observations
             SET superseded_by_capsule_version = ?1
             WHERE requirement = ?2
               AND superseded_by_capsule_version IS NULL
               AND id <= ?3",
            params![capsule_version, requirement, max_id],
        )?,
        None => db.execute(
            "UPDATE session_observations
             SET superseded_by_capsule_version = ?1
             WHERE requirement = ?2
               AND superseded_by_capsule_version IS NULL",
            params![capsule_version, requirement],
        )?,
    };
    Ok(changed)
}

/// Marks the specified active observation IDs for `requirement` as superseded by
/// `capsule_version`, returning the number of updated rows.
///
/// Only touches the exact `ids` provided so lower-ID observations skipped by prompt budgets
/// remain active. Returns `Ok(0)` immediately when `ids` is empty.
///
/// # Errors
/// Returns an error if `capsule_version <= 0` or the SQLite update fails.
pub fn supersede_observations_by_ids(
    db: &Connection,
    requirement: &str,
    ids: &[i64],
    capsule_version: i64,
) -> Result<usize> {
    ensure!(capsule_version > 0, "胶囊版本号必须大于 0");
    if ids.is_empty() {
        return Ok(0);
    }

    let mut unique = Vec::with_capacity(ids.len());
    let mut seen = HashSet::with_capacity(ids.len());
    for &id in ids {
        if seen.insert(id) {
            unique.push(id);
        }
    }

    const CHUNK_SIZE: usize = 500;
    let mut changed = 0usize;
    for chunk in unique.chunks(CHUNK_SIZE) {
        let mut sql = String::from(
            "UPDATE session_observations
             SET superseded_by_capsule_version = ?
             WHERE requirement = ?
               AND superseded_by_capsule_version IS NULL
               AND id IN (",
        );
        let mut values = Vec::with_capacity(chunk.len() + 2);
        values.push(SqlValue::Integer(capsule_version));
        values.push(SqlValue::Text(requirement.to_owned()));
        for (idx, &obs_id) in chunk.iter().enumerate() {
            if idx > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(SqlValue::Integer(obs_id));
        }
        sql.push(')');
        changed += db.execute(&sql, params_from_iter(values))?;
    }
    Ok(changed)
}

/// Merges newer persisted capsule items and watermarks from `latest` into `extracted`,
/// then re-converges `extracted` under [`CapsuleBudgetMode::Normal`].
///
/// Interleaves each bucket starting from `latest.capsule` so recently reflected observations
/// (already marked superseded in SQLite) cannot be dropped when `extracted` approaches budget
/// limits, while also retaining `extracted`'s primary distilled entries.
pub fn merge_capsule_preserving_newer(
    extracted: &mut SessionCapsule,
    latest: &SessionCapsuleRecord,
) {
    if normalize_single_line(&extracted.goal).is_empty() {
        extracted.goal = latest.capsule.goal.clone();
    }
    extracted.watermarks = extracted
        .watermarks
        .max_with(latest.watermarks)
        .max_with(latest.capsule.watermarks);

    merge_bucket_preserving_newer(&mut extracted.decisions, &latest.capsule.decisions);
    merge_bucket_preserving_newer(&mut extracted.constraints, &latest.capsule.constraints);
    merge_bucket_preserving_newer(&mut extracted.verified_facts, &latest.capsule.verified_facts);
    merge_bucket_preserving_newer(
        &mut extracted.acceptance_criteria,
        &latest.capsule.acceptance_criteria,
    );
    merge_bucket_preserving_newer(&mut extracted.progress, &latest.capsule.progress);
    merge_bucket_preserving_newer(&mut extracted.pitfalls, &latest.capsule.pitfalls);
    merge_bucket_preserving_newer(&mut extracted.open_items, &latest.capsule.open_items);

    converge_capsule_in_place(extracted, CapsuleBudgetMode::Normal);
}

fn merge_bucket_preserving_newer(extracted: &mut Vec<String>, latest: &[String]) {
    let old_extracted = std::mem::take(extracted);
    let mut latest_it = latest.iter();
    let mut extracted_it = old_extracted.into_iter();
    let capacity = latest.len() + extracted_it.len();
    let mut seen = HashSet::with_capacity(capacity);
    let mut out = Vec::with_capacity(capacity);
    let mut latest_done = false;
    let mut extracted_done = false;

    while !latest_done || !extracted_done {
        if !latest_done {
            loop {
                match latest_it.next() {
                    Some(raw) => {
                        let clean = normalize_single_line(raw);
                        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
                            out.push(clean);
                            break;
                        }
                    }
                    None => {
                        latest_done = true;
                        break;
                    }
                }
            }
        }
        if !extracted_done {
            loop {
                match extracted_it.next() {
                    Some(raw) => {
                        let clean = normalize_single_line(&raw);
                        if !clean.is_empty() && seen.insert(clean.to_lowercase()) {
                            out.push(clean);
                            break;
                        }
                    }
                    None => {
                        extracted_done = true;
                        break;
                    }
                }
            }
        }
    }
    *extracted = out;
}

fn upsert_observation_row(
    db: &Connection,
    requirement: &str,
    input: &RecordObservationInput,
    content: String,
    source_ref: Option<String>,
) -> Result<(SessionObservation, bool)> {
    if let Some(ref sref) = source_ref {
        let existing = db
            .prepare_cached(&format!(
                "SELECT {OBSERVATION_COLUMNS}
                 FROM session_observations
                 WHERE requirement = ?1 AND source_type = ?2 AND source_ref = ?3
                 ORDER BY id DESC
                 LIMIT 1"
            ))?
            .query_row(
                params![requirement, input.source_type.as_str(), sref],
                row_to_observation,
            )
            .optional()?;
        if let Some(mut row) = existing {
            if row.superseded_by_capsule_version.is_none() {
                if row.kind != input.kind || row.priority != input.priority || row.content != content
                {
                    db.execute(
                        "UPDATE session_observations
                         SET kind = ?1, priority = ?2, content = ?3
                         WHERE id = ?4",
                        params![
                            input.kind.as_str(),
                            input.priority.as_str(),
                            &content,
                            row.id
                        ],
                    )?;
                    row.kind = input.kind;
                    row.priority = input.priority;
                    row.content = content;
                    return Ok((row, true));
                }
                return Ok((row, false));
            }
            if row.kind == input.kind && row.priority == input.priority && row.content == content {
                return Ok((row, false));
            }
        }
    } else {
        let existing = db
            .prepare_cached(&format!(
                "SELECT {OBSERVATION_COLUMNS}
                 FROM session_observations
                 WHERE requirement = ?1
                   AND superseded_by_capsule_version IS NULL
                   AND kind = ?2
                   AND source_type = ?3
                   AND source_ref IS NULL
                   AND content = ?4
                 ORDER BY id DESC
                 LIMIT 1"
            ))?
            .query_row(
                params![
                    requirement,
                    input.kind.as_str(),
                    input.source_type.as_str(),
                    &content
                ],
                row_to_observation,
            )
            .optional()?;
        if let Some(mut row) = existing {
            if input.priority.rank() < row.priority.rank() {
                db.execute(
                    "UPDATE session_observations SET priority = ?1 WHERE id = ?2",
                    params![input.priority.as_str(), row.id],
                )?;
                row.priority = input.priority;
            }
            return Ok((row, false));
        }
    }

    let created_at = now();
    db.execute(
        "INSERT INTO session_observations(
            requirement, kind, priority, source_type, source_ref, content, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            requirement,
            input.kind.as_str(),
            input.priority.as_str(),
            input.source_type.as_str(),
            source_ref.as_deref(),
            &content,
            created_at,
        ],
    )?;
    let id = db.last_insert_rowid();
    Ok((
        SessionObservation {
            id,
            requirement: requirement.to_owned(),
            kind: input.kind,
            priority: input.priority,
            source_type: input.source_type,
            source_ref,
            content,
            superseded_by_capsule_version: None,
            created_at,
        },
        true,
    ))
}

/// Appends an incremental session observation with idempotent deduplication on
/// `(requirement, source_type, source_ref)` and automatic deterministic Reflector compression
/// whenever unreflected active observations exceed soft count or character thresholds.
///
/// # Errors
/// Returns an error if the session does not exist, content is empty, or SQLite writes fail.
pub fn record_observation(
    db: &Connection,
    requirement: &str,
    input: &RecordObservationInput,
) -> Result<SessionObservation> {
    ensure_session_exists(db, requirement)?;
    let content = normalize_observation_content(&input.content)?;
    let source_ref = input
        .source_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (mut obs, mutated) = upsert_observation_row(db, requirement, input, content, source_ref)?;
    if mutated {
        let (capsule_version, max_superseded_id): (i64, i64) = db.query_row(
            "SELECT
                COALESCE((SELECT version FROM session_capsules WHERE requirement = ?1), 0),
                COALESCE((SELECT MAX(id) FROM session_observations
                          WHERE requirement = ?1 AND superseded_by_capsule_version IS NOT NULL), 0)",
            [requirement],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut baseline_id = max_superseded_id;
        if let Some(backoff) = get_reflector_noop_backoff(db, requirement) {
            if backoff.capsule_version == capsule_version && backoff.max_active_obs_id <= obs.id {
                baseline_id = baseline_id.max(backoff.max_active_obs_id);
            } else {
                clear_reflector_noop_backoff(db, requirement);
            }
        }
        // Measure active observations recorded after the effective baseline so remaining
        // budget-skipped observations and no-op reflections do not thrash on every write.
        let (active_count, active_chars, max_active_obs_id): (i64, i64, i64) = db.query_row(
            "SELECT count(*), COALESCE(SUM(length(content)), 0), COALESCE(MAX(id), 0)
             FROM session_observations
             WHERE requirement = ?1
               AND superseded_by_capsule_version IS NULL
               AND id > ?2",
            params![requirement, baseline_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let exceeds_soft_limit = usize::try_from(active_count).unwrap_or(0)
            > REFLECTOR_SOFT_MAX_OBSERVATIONS
            || usize::try_from(active_chars).unwrap_or(0) > REFLECTOR_SOFT_MAX_CHARS;
        if exceeds_soft_limit {
            match reflect_observations_detailed(db, requirement)? {
                Some((reflected, absorbed_ids)) => {
                    clear_reflector_noop_backoff(db, requirement);
                    if absorbed_ids.contains(&obs.id) {
                        obs.superseded_by_capsule_version = Some(reflected.version);
                    }
                }
                None => {
                    set_reflector_noop_backoff(
                        db,
                        requirement,
                        capsule_version,
                        max_active_obs_id.max(obs.id),
                    );
                }
            }
        }
    }
    Ok(obs)
}

/// Deterministically compresses active observations for `requirement` into
/// `session_capsules` (`source = 'reflector'`) and marks only confirmed-retained observations
/// as superseded via [`supersede_observations_by_ids`].
///
/// Returns `Ok(None)` when no active observations exist or when compression yields no new
/// absorbed observations and no change to the persisted capsule.
///
/// # Errors
/// Returns an error if the session does not exist or SQLite queries/writes fail.
pub fn reflect_observations(
    db: &Connection,
    requirement: &str,
) -> Result<Option<SessionCapsuleRecord>> {
    Ok(reflect_observations_detailed(db, requirement)?.map(|(rec, _)| rec))
}

fn reflect_observations_detailed(
    db: &Connection,
    requirement: &str,
) -> Result<Option<(SessionCapsuleRecord, Vec<i64>)>> {
    ensure_session_exists(db, requirement)?;
    let active = load_active_observations(db, requirement)?;
    if active.is_empty() {
        return Ok(None);
    }

    let superseded = SupersededRefs::load(db, requirement)?;
    let raw_existing = load_capsule_raw(db, requirement)?;
    let session_goal: String = db.query_row(
        "SELECT goal FROM sessions WHERE id = ?1",
        [requirement],
        |r| r.get(0),
    )?;
    // Preserve existing watermarks unchanged (all zero when no prior capsule exists) because
    // Reflector only compresses observations and never reads raw messages/posts/timeline.
    let watermarks = raw_existing
        .as_ref()
        .map_or_else(CapsuleWatermarks::default, |prev| prev.watermarks.clamped());

    let mut tracked = TrackedCapsule::new(
        resolve_goal(&session_goal, raw_existing.as_ref()),
        watermarks,
    );

    let mut added_obs_ids = HashSet::new();
    let valid_protected = load_valid_protected_observations_with_refs(db, requirement, &superseded)?;
    for obs in &valid_protected {
        let track_id = obs.superseded_by_capsule_version.is_none().then_some(obs.id);
        if track_id.is_some() {
            added_obs_ids.insert(obs.id);
        }
        tracked.push_observation(obs, true, track_id);
    }

    let mut superseded_active_ids = Vec::new();
    let mut ordered_active: Vec<&SessionObservation> = active.iter().collect();
    ordered_active.sort_by(|a, b| {
        observation_retention_rank(a)
            .cmp(&observation_retention_rank(b))
            .then_with(|| b.id.cmp(&a.id))
    });
    for obs in ordered_active {
        if added_obs_ids.contains(&obs.id) {
            continue;
        }
        if superseded.is_observation_superseded(obs) {
            superseded_active_ids.push(obs.id);
            continue;
        }
        tracked.push_observation(obs, is_active_protected_observation(obs), Some(obs.id));
    }

    if let Some(ref prev) = raw_existing {
        tracked.push_existing_capsule(&prev.capsule, &superseded);
    }

    let (converged, mut absorbed_ids, _, _) = tracked.converge(CapsuleBudgetMode::Normal, 0);
    absorbed_ids.extend(superseded_active_ids);
    dedup_i64_preserve_order(&mut absorbed_ids);

    if absorbed_ids.is_empty()
        && raw_existing
            .as_ref()
            .is_some_and(|prev| prev.capsule == converged)
    {
        return Ok(None);
    }

    let saved = save_capsule(db, requirement, CapsuleSource::Reflector, &converged)?;
    if !absorbed_ids.is_empty() {
        supersede_observations_by_ids(db, requirement, &absorbed_ids, saved.version)?;
    }
    Ok(Some((saved, absorbed_ids)))
}

fn resolve_goal(session_goal: &str, existing: Option<&SessionCapsuleRecord>) -> String {
    let trimmed = normalize_single_line(session_goal);
    if !trimmed.is_empty() {
        return trimmed;
    }
    existing
        .map(|rec| normalize_single_line(&rec.capsule.goal))
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| "未命名会话".to_owned())
}

fn dedup_i64_preserve_order(ids: &mut Vec<i64>) {
    let mut seen = HashSet::with_capacity(ids.len());
    ids.retain(|id| seen.insert(*id));
}

#[derive(Debug, Clone)]
struct TrackedItem {
    text: String,
    protected: bool,
    priority_rank: u8,
    obs_ids: Vec<(i64, bool)>,
    truncated: bool,
    from_model: bool,
}

impl TrackedItem {
    fn plain(text: String, protected: bool, priority_rank: u8) -> Self {
        Self {
            text,
            protected,
            priority_rank,
            obs_ids: Vec::new(),
            truncated: false,
            from_model: false,
        }
    }

    fn from_model(text: String, priority_rank: u8) -> Self {
        Self {
            text,
            protected: false,
            priority_rank,
            obs_ids: Vec::new(),
            truncated: false,
            from_model: true,
        }
    }

    fn from_obs(
        text: String,
        protected: bool,
        priority_rank: u8,
        obs_id: Option<i64>,
        obs_is_protected: bool,
    ) -> Self {
        let obs_ids = obs_id
            .map(|id| vec![(id, obs_is_protected)])
            .unwrap_or_default();
        Self {
            text,
            protected,
            priority_rank,
            obs_ids,
            truncated: false,
            from_model: false,
        }
    }

    fn cap_text(&mut self, max_chars: usize) {
        let clipped = truncate_utf8_chars(&self.text, max_chars);
        if clipped != self.text {
            self.text = clipped;
            self.truncated = true;
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct ConvergenceStats {
    omitted_total: usize,
    omitted_key: usize,
}

#[derive(Debug, Clone)]
struct TrackedCapsule {
    goal: String,
    decisions: Vec<TrackedItem>,
    constraints: Vec<TrackedItem>,
    verified_facts: Vec<TrackedItem>,
    acceptance_criteria: Vec<TrackedItem>,
    progress: Vec<TrackedItem>,
    pitfalls: Vec<TrackedItem>,
    open_items: Vec<TrackedItem>,
    watermarks: CapsuleWatermarks,
}

impl TrackedCapsule {
    fn new(goal: String, watermarks: CapsuleWatermarks) -> Self {
        Self {
            goal,
            decisions: Vec::new(),
            constraints: Vec::new(),
            verified_facts: Vec::new(),
            acceptance_criteria: Vec::new(),
            progress: Vec::new(),
            pitfalls: Vec::new(),
            open_items: Vec::new(),
            watermarks: watermarks.clamped(),
        }
    }

    fn from_capsule_for_prompt(capsule: &SessionCapsule) -> Self {
        let mut tracked = Self::new(capsule.goal.clone(), capsule.watermarks);
        for item in &capsule.constraints {
            tracked
                .constraints
                .push(TrackedItem::plain(item.clone(), true, 0));
        }
        for item in &capsule.decisions {
            tracked
                .decisions
                .push(TrackedItem::plain(item.clone(), true, 1));
        }
        for item in &capsule.pitfalls {
            tracked
                .pitfalls
                .push(TrackedItem::plain(item.clone(), true, 2));
        }
        for item in &capsule.acceptance_criteria {
            tracked
                .acceptance_criteria
                .push(TrackedItem::plain(item.clone(), false, 3));
        }
        for item in &capsule.verified_facts {
            tracked
                .verified_facts
                .push(TrackedItem::plain(item.clone(), false, 3));
        }
        for item in &capsule.open_items {
            tracked
                .open_items
                .push(TrackedItem::plain(item.clone(), false, 4));
        }
        for item in &capsule.progress {
            tracked
                .progress
                .push(TrackedItem::plain(item.clone(), false, 5));
        }
        tracked
    }

    fn push_observation(
        &mut self,
        obs: &SessionObservation,
        protected: bool,
        track_obs_id: Option<i64>,
    ) {
        let text = normalize_single_line(&obs.content);
        if text.is_empty() {
            return;
        }
        let rank = observation_retention_rank(obs);
        let entry = TrackedItem::from_obs(
            text,
            protected,
            rank,
            track_obs_id,
            protected || is_protected_observation(obs),
        );
        match obs.kind {
            ObservationKind::Decision => self.decisions.push(entry),
            ObservationKind::Constraint => self.constraints.push(entry),
            ObservationKind::Fact => self.verified_facts.push(entry),
            ObservationKind::Pitfall => self.pitfalls.push(entry),
            ObservationKind::Progress => self.progress.push(entry),
            ObservationKind::OpenItem => self.open_items.push(entry),
        }
    }

    fn push_existing_capsule(&mut self, prev: &SessionCapsule, superseded: &SupersededRefs) {
        for item in &prev.decisions {
            if !superseded.is_capsule_line_superseded(item) {
                self.decisions
                    .push(TrackedItem::plain(item.clone(), false, 4));
            }
        }
        for item in &prev.constraints {
            if !superseded.is_capsule_line_superseded(item) {
                self.constraints
                    .push(TrackedItem::plain(item.clone(), false, 3));
            }
        }
        for item in &prev.verified_facts {
            if !superseded.is_capsule_line_superseded(item) {
                self.verified_facts
                    .push(TrackedItem::plain(item.clone(), false, 5));
            }
        }
        for item in &prev.acceptance_criteria {
            if !superseded.is_capsule_line_superseded(item) {
                self.acceptance_criteria
                    .push(TrackedItem::plain(item.clone(), false, 5));
            }
        }
        for item in &prev.progress {
            if !superseded.is_capsule_line_superseded(item) {
                self.progress
                    .push(TrackedItem::plain(item.clone(), false, 6));
            }
        }
        for item in &prev.pitfalls {
            if !superseded.is_capsule_line_superseded(item) {
                self.pitfalls
                    .push(TrackedItem::plain(item.clone(), false, 4));
            }
        }
        for item in &prev.open_items {
            if !superseded.is_capsule_line_superseded(item) {
                self.open_items
                    .push(TrackedItem::plain(item.clone(), false, 5));
            }
        }
    }

    fn sanitize_and_dedup(&mut self) {
        self.goal = normalize_single_line(&self.goal);
        self.watermarks = self.watermarks.clamped();
        for bucket in [
            &mut self.decisions,
            &mut self.constraints,
            &mut self.verified_facts,
            &mut self.acceptance_criteria,
            &mut self.progress,
            &mut self.pitfalls,
            &mut self.open_items,
        ] {
            dedup_tracked_bucket(bucket);
        }
    }

    fn to_session_capsule(&self) -> SessionCapsule {
        SessionCapsule {
            goal: self.goal.clone(),
            decisions: self.decisions.iter().map(|i| i.text.clone()).collect(),
            constraints: self.constraints.iter().map(|i| i.text.clone()).collect(),
            verified_facts: self.verified_facts.iter().map(|i| i.text.clone()).collect(),
            acceptance_criteria: self
                .acceptance_criteria
                .iter()
                .map(|i| i.text.clone())
                .collect(),
            progress: self.progress.iter().map(|i| i.text.clone()).collect(),
            pitfalls: self.pitfalls.iter().map(|i| i.text.clone()).collect(),
            open_items: self.open_items.iter().map(|i| i.text.clone()).collect(),
            watermarks: self.watermarks.clamped(),
        }
    }

    fn rendered_chars(&self) -> usize {
        render_capsule_raw(&self.to_session_capsule()).chars().count()
    }

    fn cap_non_protected_bucket(
        bucket: &mut Vec<TrackedItem>,
        max_non_protected: usize,
        max_item_chars: usize,
        is_key_bucket: bool,
        stats: &mut ConvergenceStats,
    ) {
        let mut non_protected_kept = 0usize;
        let mut out = Vec::with_capacity(bucket.len());
        for mut item in bucket.drain(..) {
            if item.protected {
                out.push(item);
                continue;
            }
            if non_protected_kept >= max_non_protected {
                stats.omitted_total += 1;
                if is_key_bucket {
                    stats.omitted_key += 1;
                }
                continue;
            }
            item.cap_text(max_item_chars);
            non_protected_kept += 1;
            out.push(item);
        }
        *bucket = out;
        dedup_tracked_bucket(bucket);
    }

    fn cap_all_bucket(bucket: &mut Vec<TrackedItem>, max_item_chars: usize) {
        for item in bucket.iter_mut() {
            item.cap_text(max_item_chars);
        }
        dedup_tracked_bucket(bucket);
    }

    fn pop_from_bucket(
        bucket: &mut Vec<TrackedItem>,
        min_keep: usize,
        is_key: bool,
        non_protected_only: bool,
        stats: &mut ConvergenceStats,
    ) -> bool {
        if bucket.len() <= min_keep {
            return false;
        }
        let pos = if non_protected_only {
            bucket.iter().rposition(|item| !item.protected)
        } else {
            Some(bucket.len() - 1)
        };
        let Some(pos) = pos else {
            return false;
        };
        bucket.remove(pos);
        stats.omitted_total += 1;
        if is_key {
            stats.omitted_key += 1;
        }
        true
    }

    fn pop_tier3_non_protected(&mut self, min_keep: usize, stats: &mut ConvergenceStats) -> bool {
        Self::pop_from_bucket(&mut self.verified_facts, min_keep, false, true, stats)
            || Self::pop_from_bucket(&mut self.acceptance_criteria, min_keep, true, true, stats)
    }

    fn pop_tier4_balanced(
        &mut self,
        min_keep: usize,
        non_protected_only: bool,
        stats: &mut ConvergenceStats,
    ) -> bool {
        let p_avail = if self.pitfalls.len() > min_keep {
            if non_protected_only {
                self.pitfalls.iter().filter(|i| !i.protected).count()
            } else {
                self.pitfalls.len()
            }
        } else {
            0
        };
        let d_avail = if self.decisions.len() > min_keep {
            if non_protected_only {
                self.decisions.iter().filter(|i| !i.protected).count()
            } else {
                self.decisions.len()
            }
        } else {
            0
        };
        match (p_avail > 0, d_avail > 0) {
            (false, false) => false,
            (true, false) => Self::pop_from_bucket(
                &mut self.pitfalls,
                min_keep,
                true,
                non_protected_only,
                stats,
            ),
            (false, true) => Self::pop_from_bucket(
                &mut self.decisions,
                min_keep,
                true,
                non_protected_only,
                stats,
            ),
            (true, true) => {
                if p_avail >= d_avail {
                    Self::pop_from_bucket(
                        &mut self.pitfalls,
                        min_keep,
                        true,
                        non_protected_only,
                        stats,
                    )
                } else {
                    Self::pop_from_bucket(
                        &mut self.decisions,
                        min_keep,
                        true,
                        non_protected_only,
                        stats,
                    )
                }
            }
        }
    }

    fn pop_any(&mut self, min_keep: usize, stats: &mut ConvergenceStats) -> bool {
        // Strict reverse-priority order:
        // progress -> open_items -> verified_facts -> acceptance_criteria -> pitfalls/decisions -> constraints.
        Self::pop_from_bucket(&mut self.progress, min_keep, false, false, stats)
            || Self::pop_from_bucket(&mut self.open_items, min_keep, false, false, stats)
            || Self::pop_from_bucket(&mut self.verified_facts, min_keep, false, false, stats)
            || Self::pop_from_bucket(&mut self.acceptance_criteria, min_keep, true, false, stats)
            || self.pop_tier4_balanced(min_keep, false, stats)
            || Self::pop_from_bucket(&mut self.constraints, min_keep, true, false, stats)
    }

    fn collect_absorbed_ids(&self) -> Vec<i64> {
        let mut ids = Vec::new();
        for bucket in [
            &self.constraints,
            &self.decisions,
            &self.pitfalls,
            &self.acceptance_criteria,
            &self.verified_facts,
            &self.open_items,
            &self.progress,
        ] {
            for item in bucket {
                for &(obs_id, obs_is_protected) in &item.obs_ids {
                    // Protected observations are only considered absorbed when retained untruncated.
                    if !obs_is_protected || !item.truncated {
                        ids.push(obs_id);
                    }
                }
            }
        }
        dedup_i64_preserve_order(&mut ids);
        ids
    }

    fn retained_model_buckets(&self) -> RetainedModelBuckets {
        RetainedModelBuckets {
            constraints: self.constraints.iter().any(|i| i.from_model),
            decisions: self.decisions.iter().any(|i| i.from_model),
            verified_facts: self.verified_facts.iter().any(|i| i.from_model),
            acceptance_criteria: self.acceptance_criteria.iter().any(|i| i.from_model),
            pitfalls: self.pitfalls.iter().any(|i| i.from_model),
            open_items: self.open_items.iter().any(|i| i.from_model),
            progress: self.progress.iter().any(|i| i.from_model),
        }
    }

    fn fits(&self, limit: usize, omission_reserve: usize, stats: &ConvergenceStats) -> bool {
        let effective_limit = if stats.omitted_total > 0 {
            limit.saturating_sub(omission_reserve)
        } else {
            limit
        };
        self.rendered_chars() <= effective_limit
    }

    fn finish(
        self,
        stats: ConvergenceStats,
    ) -> (SessionCapsule, Vec<i64>, ConvergenceStats, RetainedModelBuckets) {
        let absorbed = self.collect_absorbed_ids();
        let model_buckets = self.retained_model_buckets();
        (self.to_session_capsule(), absorbed, stats, model_buckets)
    }

    fn converge(
        mut self,
        mode: CapsuleBudgetMode,
        omission_reserve: usize,
    ) -> (SessionCapsule, Vec<i64>, ConvergenceStats, RetainedModelBuckets) {
        self.sanitize_and_dedup();
        let budget = mode.max_chars();
        let mut stats = ConvergenceStats::default();
        if self.rendered_chars() <= budget {
            return self.finish(stats);
        }

        let (t1_goal, t1_item, t1_std, t1_minor) = match mode {
            CapsuleBudgetMode::Normal => (300, 240, 12, 10),
            CapsuleBudgetMode::Compact => (180, 140, 6, 5),
        };
        let (t2_goal, t2_item) = match mode {
            CapsuleBudgetMode::Normal => (200, 140),
            CapsuleBudgetMode::Compact => (120, 90),
        };

        // Tier 1: trim goal and progress first, popping progress down to 0 before other buckets.
        self.goal = truncate_utf8_chars(&self.goal, t1_goal);
        Self::cap_non_protected_bucket(&mut self.progress, t1_std, t1_item, false, &mut stats);
        if self.fits(budget, omission_reserve, &stats) {
            return self.finish(stats);
        }
        Self::cap_non_protected_bucket(&mut self.progress, usize::MAX, t2_item, false, &mut stats);
        while !self.fits(budget, omission_reserve, &stats)
            && Self::pop_from_bucket(&mut self.progress, 0, false, true, &mut stats)
        {}
        if self.fits(budget, omission_reserve, &stats) {
            return self.finish(stats);
        }

        // Tier 2: tighten and prune open_items before touching facts, acceptance, pitfalls, decisions, or constraints.
        self.goal = truncate_utf8_chars(&self.goal, t2_goal);
        Self::cap_non_protected_bucket(&mut self.open_items, t1_minor, t1_item, false, &mut stats);
        if self.fits(budget, omission_reserve, &stats) {
            return self.finish(stats);
        }
        Self::cap_non_protected_bucket(
            &mut self.open_items,
            usize::MAX,
            t2_item,
            false,
            &mut stats,
        );
        while !self.fits(budget, omission_reserve, &stats)
            && Self::pop_from_bucket(&mut self.open_items, 1, false, true, &mut stats)
        {}
        while !self.fits(budget, omission_reserve, &stats)
            && Self::pop_from_bucket(&mut self.open_items, 0, false, true, &mut stats)
        {}
        if self.fits(budget, omission_reserve, &stats) {
            return self.finish(stats);
        }

        // Tier 3: truncate verified_facts and acceptance_criteria item lengths first, then pop as needed.
        Self::cap_non_protected_bucket(
            &mut self.verified_facts,
            usize::MAX,
            t1_item,
            false,
            &mut stats,
        );
        if !self.fits(budget, omission_reserve, &stats) {
            Self::cap_non_protected_bucket(
                &mut self.acceptance_criteria,
                usize::MAX,
                t1_item,
                true,
                &mut stats,
            );
        }
        if !self.fits(budget, omission_reserve, &stats) {
            Self::cap_non_protected_bucket(
                &mut self.verified_facts,
                usize::MAX,
                t2_item,
                false,
                &mut stats,
            );
        }
        if !self.fits(budget, omission_reserve, &stats) {
            Self::cap_non_protected_bucket(
                &mut self.acceptance_criteria,
                usize::MAX,
                t2_item,
                true,
                &mut stats,
            );
        }
        while !self.fits(budget, omission_reserve, &stats)
            && self.pop_tier3_non_protected(1, &mut stats)
        {}
        while !self.fits(budget, omission_reserve, &stats)
            && self.pop_tier3_non_protected(0, &mut stats)
        {}
        if self.fits(budget, omission_reserve, &stats) {
            return self.finish(stats);
        }

        // Tier 4: pitfalls and decisions share equal protection; shorten lengths before balanced popping.
        Self::cap_non_protected_bucket(&mut self.pitfalls, usize::MAX, t1_item, true, &mut stats);
        if !self.fits(budget, omission_reserve, &stats) {
            Self::cap_non_protected_bucket(
                &mut self.decisions,
                usize::MAX,
                t1_item,
                true,
                &mut stats,
            );
        }
        if !self.fits(budget, omission_reserve, &stats) {
            Self::cap_non_protected_bucket(
                &mut self.pitfalls,
                usize::MAX,
                t2_item,
                true,
                &mut stats,
            );
        }
        if !self.fits(budget, omission_reserve, &stats) {
            Self::cap_non_protected_bucket(
                &mut self.decisions,
                usize::MAX,
                t2_item,
                true,
                &mut stats,
            );
        }
        while !self.fits(budget, omission_reserve, &stats)
            && self.pop_tier4_balanced(1, true, &mut stats)
        {}
        while !self.fits(budget, omission_reserve, &stats)
            && self.pop_tier4_balanced(0, true, &mut stats)
        {}
        if self.fits(budget, omission_reserve, &stats) {
            return self.finish(stats);
        }

        // Tier 5: non-protected constraints are touched last.
        Self::cap_non_protected_bucket(&mut self.constraints, t1_std, t1_item, true, &mut stats);
        if !self.fits(budget, omission_reserve, &stats) {
            Self::cap_non_protected_bucket(
                &mut self.constraints,
                usize::MAX,
                t2_item,
                true,
                &mut stats,
            );
        }
        while !self.fits(budget, omission_reserve, &stats)
            && Self::pop_from_bucket(&mut self.constraints, 1, true, true, &mut stats)
        {}
        while !self.fits(budget, omission_reserve, &stats)
            && Self::pop_from_bucket(&mut self.constraints, 0, true, true, &mut stats)
        {}
        if self.fits(budget, omission_reserve, &stats) {
            return self.finish(stats);
        }

        // Phase 3: protected items alone exceed budget; drop oldest items in reverse-priority order
        // so remaining protected constraints/decisions/pitfalls stay untruncated whenever possible.
        let p3_goal = match mode {
            CapsuleBudgetMode::Normal => 120,
            CapsuleBudgetMode::Compact => 80,
        };
        self.goal = truncate_utf8_chars(&self.goal, p3_goal);
        while !self.fits(budget, omission_reserve, &stats) && self.pop_any(1, &mut stats) {}
        if self.fits(budget, omission_reserve, &stats) {
            return self.finish(stats);
        }

        // Phase 4: hard-guarantee convergence for oversized individual items.
        for (goal_cap, item_cap) in [(100, 140), (80, 90), (64, 44)] {
            self.goal = truncate_utf8_chars(&self.goal, goal_cap);
            for bucket in [
                &mut self.progress,
                &mut self.open_items,
                &mut self.verified_facts,
                &mut self.acceptance_criteria,
                &mut self.pitfalls,
                &mut self.decisions,
                &mut self.constraints,
            ] {
                Self::cap_all_bucket(bucket, item_cap);
            }
            while !self.fits(budget, omission_reserve, &stats) && self.pop_any(0, &mut stats) {}
            if self.fits(budget, omission_reserve, &stats) {
                break;
            }
        }
        self.finish(stats)
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct RetainedModelBuckets {
    constraints: bool,
    decisions: bool,
    verified_facts: bool,
    acceptance_criteria: bool,
    pitfalls: bool,
    open_items: bool,
    progress: bool,
}

fn dedup_tracked_bucket(items: &mut Vec<TrackedItem>) {
    items.sort_by_key(|item| (!item.protected, item.priority_rank));
    let mut index_by_key: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(items.len());
    let mut out: Vec<TrackedItem> = Vec::with_capacity(items.len());
    for mut item in items.drain(..) {
        let clean = normalize_single_line(&item.text);
        if clean.is_empty() {
            continue;
        }
        let key = clean.to_lowercase();
        if let Some(&idx) = index_by_key.get(&key) {
            let existing = &mut out[idx];
            existing.protected |= item.protected;
            existing.priority_rank = existing.priority_rank.min(item.priority_rank);
            existing.truncated &= item.truncated;
            existing.from_model |= item.from_model;
            existing.obs_ids.extend(item.obs_ids);
        } else {
            item.text = clean;
            let idx = out.len();
            index_by_key.insert(key, idx);
            out.push(item);
        }
    }
    *items = out;
}

fn collect_board_signals_tracked(
    db: &Connection,
    requirement: &str,
    tracked: &mut TrackedCapsule,
    covered_board_post_ids: &HashSet<i64>,
    max_post_id: Option<i64>,
    contracts_and_decisions_only: bool,
) -> Result<()> {
    let mut stmt = db.prepare_cached(
        "SELECT p.id, p.kind, p.author_key, p.body, p.pinned
         FROM board_posts p
         WHERE p.requirement = ?1
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.pinned DESC, p.id DESC
         LIMIT 40",
    )?;
    let rows = stmt
        .query_map([requirement], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    for (post_id, kind, author_key, body, _pinned) in rows {
        if covered_board_post_ids.contains(&post_id) {
            continue;
        }
        if let Some(limit_id) = max_post_id
            && post_id > limit_id
        {
            continue;
        }
        let is_contract_or_decision = matches!(kind.as_str(), "contract" | "decision");
        if contracts_and_decisions_only && !is_contract_or_decision {
            continue;
        }
        let cap = if is_contract_or_decision {
            MAX_OBSERVATION_CHARS
        } else {
            220
        };
        let excerpt = truncate_utf8_chars(&normalize_single_line(&body), cap);
        if excerpt.is_empty() {
            continue;
        }
        let line = format!("[board#{post_id} {author_key}] {excerpt}");
        match kind.as_str() {
            "contract" => tracked
                .constraints
                .push(TrackedItem::plain(line, true, 0)),
            "decision" => tracked.decisions.push(TrackedItem::plain(line, true, 1)),
            "blocker" => {
                tracked
                    .pitfalls
                    .push(TrackedItem::plain(line.clone(), false, 2));
                tracked.open_items.push(TrackedItem::plain(line, false, 2));
            }
            "handoff" => tracked.progress.push(TrackedItem::plain(line, false, 3)),
            "question" | "request" => tracked.open_items.push(TrackedItem::plain(line, false, 2)),
            _ => {}
        }
    }
    Ok(())
}

fn collect_task_signals_tracked(
    db: &Connection,
    requirement: &str,
    current_rev: Option<i64>,
    current_candidate: Option<&str>,
    tracked: &mut TrackedCapsule,
) -> Result<()> {
    let latest_verification_passed = db
        .prepare_cached(
            "SELECT event FROM timeline
             WHERE requirement = ?1
               AND json_valid(event)
               AND json_extract(event, '$.kind') = 'verification'
             ORDER BY id DESC
             LIMIT 1",
        )?
        .query_row([requirement], |r| r.get::<_, String>(0))
        .optional()?
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .is_some_and(|val| {
            let status = val["status"].as_str().unwrap_or("");
            super::compaction_facts::verification_event_matches_session(
                &val,
                current_rev,
                current_candidate,
            ) && status != "unverified"
                && (val["passed"].as_bool().unwrap_or(false) || status == "passed")
        });

    let mut stmt = db.prepare_cached(
        "SELECT t.id, t.plan_key, t.definition, t.state, t.stage, t.error,
                (SELECT json_extract(e.event, '$.text')
                 FROM timeline e
                 WHERE e.requirement = t.requirement
                   AND e.task = t.id
                   AND json_valid(e.event)
                   AND json_extract(e.event, '$.kind') = 'summary'
                 ORDER BY e.id DESC LIMIT 1)
         FROM tasks t
         WHERE t.requirement = ?1 AND t.enabled = 1
         ORDER BY t.ordinal ASC, t.rowid ASC",
    )?;
    let rows = stmt
        .query_map([requirement], |r| {
            Ok((
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    for (plan_key, definition, state, stage, error, summary) in rows {
        let parsed_def = serde_json::from_str::<Value>(&definition).ok();
        let title = parsed_def
            .as_ref()
            .and_then(|v| v["title"].as_str().map(normalize_single_line))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| plan_key.clone());
        let delivery = parsed_def
            .as_ref()
            .and_then(|v| v["delivery"].as_str().map(normalize_single_line))
            .filter(|s| !s.is_empty());
        let label = if title == plan_key {
            plan_key
        } else {
            format!("{plan_key}({title})")
        };
        let accept_tag = match state.as_str() {
            "failed" | "resume_failed" | "inspect" => "[失败]",
            "merged" | "applied" => "[已验证]",
            "artifact_ready" if latest_verification_passed => "[已验证]",
            _ => "[未验证]",
        };
        let accept_line = if let Some(delivery) = delivery {
            format!(
                "{accept_tag} 任务 {label}：{}",
                truncate_utf8_chars(&delivery, 180)
            )
        } else if accept_tag == "[失败]"
            && let Some(err) = error
                .as_deref()
                .map(normalize_single_line)
                .filter(|s| !s.is_empty())
        {
            format!(
                "{accept_tag} 任务 {label}：{}",
                truncate_utf8_chars(&err, 160)
            )
        } else {
            format!("{accept_tag} 任务 {label} [{state}]")
        };
        tracked
            .acceptance_criteria
            .push(TrackedItem::plain(accept_line, false, 3));

        match state.as_str() {
            "artifact_ready" | "merged" | "applied" => {
                let detail = summary
                    .as_deref()
                    .map(normalize_single_line)
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("：{}", truncate_utf8_chars(&s, 160)))
                    .unwrap_or_default();
                tracked.progress.push(TrackedItem::plain(
                    format!("任务 {label} [{state}]{detail}"),
                    false,
                    5,
                ));
            }
            "failed" | "resume_failed" | "inspect" => {
                let err = error
                    .as_deref()
                    .map(normalize_single_line)
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("：{}", truncate_utf8_chars(&s, 160)))
                    .unwrap_or_default();
                let line = format!("任务 {label} [{state}]{err}");
                tracked
                    .pitfalls
                    .push(TrackedItem::plain(line.clone(), false, 2));
                tracked.open_items.push(TrackedItem::plain(line, false, 4));
            }
            _ => {
                let stg = normalize_single_line(&stage);
                tracked.open_items.push(TrackedItem::plain(
                    format!("任务 {label} [{state}/{stg}]"),
                    false,
                    4,
                ));
            }
        }
    }
    Ok(())
}

fn collect_timeline_and_message_signals_tracked(
    db: &Connection,
    requirement: &str,
    session_error: Option<&str>,
    tracked: &mut TrackedCapsule,
) -> Result<()> {
    if let Some(err) = session_error
        .map(normalize_single_line)
        .filter(|s| !s.is_empty())
    {
        tracked.pitfalls.push(TrackedItem::plain(
            format!("会话错误：{}", truncate_utf8_chars(&err, 200)),
            false,
            2,
        ));
    }

    let mut tl_stmt = db.prepare_cached(
        "SELECT id, event
         FROM timeline
         WHERE requirement = ?1
           AND json_valid(event)
           AND json_extract(event, '$.kind') IN ('verification', 'integration_conflict', 'error')
         ORDER BY id DESC
         LIMIT 12",
    )?;
    let events = tl_stmt
        .query_map([requirement], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    for (tl_id, raw_event) in events {
        let Ok(val) = serde_json::from_str::<Value>(&raw_event) else {
            continue;
        };
        match val["kind"].as_str().unwrap_or("") {
            "verification" => {
                let passed = val["passed"].as_bool().unwrap_or(false);
                let status = val["status"].as_str().unwrap_or("");
                let cmd = val["command"]
                    .as_str()
                    .map(normalize_single_line)
                    .unwrap_or_default();
                if status == "unverified" {
                    let detail = if cmd.is_empty() {
                        "未配置或跳过完整验证".to_owned()
                    } else {
                        truncate_utf8_chars(&cmd, 120)
                    };
                    tracked.acceptance_criteria.push(TrackedItem::plain(
                        format!("[未验证] [tl#{tl_id}] 未完整验证：{detail}"),
                        false,
                        3,
                    ));
                } else if passed || status == "passed" {
                    let detail = if cmd.is_empty() {
                        "已通过".to_owned()
                    } else {
                        truncate_utf8_chars(&cmd, 120)
                    };
                    tracked.verified_facts.push(TrackedItem::plain(
                        format!("[tl#{tl_id}] 验证通过：{detail}"),
                        false,
                        3,
                    ));
                    tracked.acceptance_criteria.push(TrackedItem::plain(
                        format!("[已验证] [tl#{tl_id}] 验证通过：{detail}"),
                        false,
                        3,
                    ));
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
                        .unwrap_or(cmd);
                    let line = format!(
                        "[tl#{tl_id}] 验证失败：{}",
                        truncate_utf8_chars(&detail, 180)
                    );
                    tracked
                        .pitfalls
                        .push(TrackedItem::plain(line.clone(), false, 2));
                    tracked.acceptance_criteria.push(TrackedItem::plain(
                        format!("[失败] {line}"),
                        false,
                        3,
                    ));
                    tracked.open_items.push(TrackedItem::plain(line, false, 4));
                }
            }
            "integration_conflict" => {
                let paths = val["paths"].to_string();
                let line = format!(
                    "[tl#{tl_id}] 候选整合冲突：{}",
                    truncate_utf8_chars(&paths, 160)
                );
                tracked
                    .pitfalls
                    .push(TrackedItem::plain(line.clone(), false, 2));
                tracked.open_items.push(TrackedItem::plain(line, false, 2));
            }
            "error" => {
                if let Some(err) = val["error"].as_str().map(normalize_single_line)
                    && !err.is_empty()
                {
                    tracked.pitfalls.push(TrackedItem::plain(
                        format!("[tl#{tl_id}] 错误：{}", truncate_utf8_chars(&err, 180)),
                        false,
                        2,
                    ));
                }
            }
            _ => {}
        }
    }

    // Pull confirmed discussion consensus items if present.
    let latest_discussion: Option<String> = db
        .query_row(
            "SELECT discussion FROM messages
             WHERE requirement = ?1 AND discussion IS NOT NULL
             ORDER BY id DESC LIMIT 1",
            [requirement],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if let Some(raw) = latest_discussion
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(items) = val["confirmedItems"].as_array()
    {
        for item in items.iter().filter_map(Value::as_str) {
            let clean = normalize_single_line(item);
            if !clean.is_empty() {
                tracked.decisions.push(TrackedItem::plain(clean, true, 1));
            }
        }
    }

    // Surface latest user message when no open items exist yet.
    if tracked.open_items.is_empty()
        && let Some((msg_id, content)) = db
            .query_row(
                "SELECT id, content FROM messages
                 WHERE requirement = ?1 AND role = 'user' AND length(trim(content)) > 0
                 ORDER BY id DESC LIMIT 1",
                [requirement],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
    {
        let excerpt = truncate_utf8_chars(&normalize_single_line(&content), 200);
        if !excerpt.is_empty() {
            tracked.open_items.push(TrackedItem::plain(
                format!("[msg#{msg_id}] 最近用户诉求：{excerpt}"),
                false,
                2,
            ));
        }
    }
    Ok(())
}

/// Finalizes a model-extracted `PrefixedHandoff` capsule by excluding explicitly superseded old
/// constraints, preserving valid high-priority constraints and key decisions independently of the
/// model summary, merging concurrent newer capsules, and computing the exact subset of
/// `seen_obs_ids` confirmed absorbed.
///
/// # Errors
/// Returns an error if SQLite queries fail.
pub(crate) fn finalize_extracted_capsule(
    db: &Connection,
    requirement: &str,
    mut extracted: SessionCapsule,
    prev: Option<&SessionCapsuleRecord>,
    seen_capsule_version: i64,
    seen_obs_ids: &[i64],
    mode: CapsuleBudgetMode,
) -> Result<(SessionCapsule, Vec<i64>)> {
    let superseded = SupersededRefs::load(db, requirement)?;
    superseded.prune_capsule(&mut extracted);

    if let Some(latest) = prev
        && latest.version > seen_capsule_version
    {
        let mut latest_clean = latest.clone();
        superseded.prune_capsule(&mut latest_clean.capsule);
        merge_capsule_preserving_newer(&mut extracted, &latest_clean);
    }

    let mut tracked = TrackedCapsule::new(extracted.goal.clone(), extracted.watermarks);
    let seen_set: HashSet<i64> = seen_obs_ids.iter().copied().collect();
    let mut covered_board_post_ids = HashSet::new();
    let mut tracked_obs_ids = HashSet::new();

    // Preserve still-valid high-priority constraints and decisions independently of model summary:
    // include all previously absorbed protected observations plus any active ones seen by the hot
    // thread (including board posts already inlined in context.board up to the hot post watermark).
    let valid_protected = load_valid_protected_observations_with_refs(db, requirement, &superseded)?;
    for obs in &valid_protected {
        let board_post_id = if obs.source_type == ObservationSourceType::BoardPost {
            parse_board_post_ref_id(obs.source_ref.as_deref())
        } else {
            None
        };
        let covered_by_board_watermark = board_post_id.is_some_and(|pid| {
            extracted.watermarks.post_id > 0 && pid <= extracted.watermarks.post_id
        });
        let is_seen_active = obs.superseded_by_capsule_version.is_none()
            && (seen_set.contains(&obs.id) || covered_by_board_watermark);
        let is_prev_absorbed = obs.superseded_by_capsule_version.is_some();
        if !is_seen_active && !is_prev_absorbed {
            continue;
        }
        if let Some(pid) = board_post_id {
            covered_board_post_ids.insert(pid);
        }
        let track_id = is_seen_active.then_some(obs.id);
        if track_id.is_some() {
            tracked_obs_ids.insert(obs.id);
        }
        tracked.push_observation(obs, true, track_id);
    }

    // Also protect non-superseded board contracts/decisions up to the hot watermark that have no
    // observation row yet (for example, legacy or direct SQL records).
    if extracted.watermarks.post_id > 0 {
        collect_board_signals_tracked(
            db,
            requirement,
            &mut tracked,
            &covered_board_post_ids,
            Some(extracted.watermarks.post_id),
            true,
        )?;
    }

    // Track non-protected active observations that were seen by the hot thread.
    let mut superseded_seen_ids = Vec::new();
    let mut summarized_candidates = Vec::new();
    if !seen_set.is_empty() {
        let active = load_active_observations(db, requirement)?;
        let mut seen_active: Vec<SessionObservation> = active
            .into_iter()
            .filter(|obs| seen_set.contains(&obs.id) && !tracked_obs_ids.contains(&obs.id))
            .collect();
        seen_active.sort_by(|a, b| {
            observation_retention_rank(a)
                .cmp(&observation_retention_rank(b))
                .then_with(|| b.id.cmp(&a.id))
        });
        for obs in &seen_active {
            if superseded.is_observation_superseded(obs) {
                superseded_seen_ids.push(obs.id);
                continue;
            }
            // Important observations (High priority or Constraint) must survive explicitly in the capsule.
            if obs.priority == ObservationPriority::High || obs.kind == ObservationKind::Constraint {
                tracked.push_observation(obs, is_active_protected_observation(obs), Some(obs.id));
            } else {
                summarized_candidates.push((obs.id, obs.kind));
            }
        }
    }

    // Append model-extracted entries after protected items so dedup keeps protected rank.
    for item in extracted.constraints {
        tracked.constraints.push(TrackedItem::from_model(item, 1));
    }
    for item in extracted.decisions {
        tracked.decisions.push(TrackedItem::from_model(item, 2));
    }
    for item in extracted.pitfalls {
        tracked.pitfalls.push(TrackedItem::from_model(item, 2));
    }
    for item in extracted.acceptance_criteria {
        tracked
            .acceptance_criteria
            .push(TrackedItem::from_model(item, 3));
    }
    for item in extracted.verified_facts {
        tracked
            .verified_facts
            .push(TrackedItem::from_model(item, 3));
    }
    for item in extracted.open_items {
        tracked.open_items.push(TrackedItem::from_model(item, 4));
    }
    for item in extracted.progress {
        tracked.progress.push(TrackedItem::from_model(item, 5));
    }

    let (converged, mut absorbed_ids, _, retained_model) = tracked.converge(mode, 0);
    absorbed_ids.extend(superseded_seen_ids);
    for (obs_id, kind) in summarized_candidates {
        let bucket_retained = match kind {
            ObservationKind::Decision => retained_model.decisions,
            ObservationKind::Constraint => retained_model.constraints,
            ObservationKind::Pitfall => retained_model.pitfalls,
            ObservationKind::Progress => retained_model.progress,
            ObservationKind::OpenItem => retained_model.open_items,
            ObservationKind::Fact => {
                retained_model.verified_facts
                    || retained_model.acceptance_criteria
                    || retained_model.constraints
                    || retained_model.decisions
                    || retained_model.progress
            }
        };
        if bucket_retained {
            absorbed_ids.push(obs_id);
        }
    }
    dedup_i64_preserve_order(&mut absorbed_ids);
    Ok((converged, absorbed_ids))
}

/// Deterministically synthesizes a budget-bounded [`SessionCapsule`] for `requirement` and
/// returns `(capsule, absorbed_observation_ids)` where `absorbed_observation_ids` contains only
/// active observations confirmed retained after convergence.
///
/// # Errors
/// Returns an error if the session does not exist or SQLite queries fail.
pub(crate) fn synthesize_deterministic_capsule_with_absorbed(
    db: &Connection,
    requirement: &str,
    mode: CapsuleBudgetMode,
) -> Result<(SessionCapsule, Vec<i64>)> {
    ensure_session_exists(db, requirement)?;
    let (goal, session_error, current_rev, current_candidate): (
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
    ) = db.query_row(
        "SELECT goal, error, rev, candidate FROM sessions WHERE id = ?1",
        [requirement],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let superseded = SupersededRefs::load(db, requirement)?;
    let existing = load_capsule_raw(db, requirement)?;
    let active_obs = load_active_observations(db, requirement)?;
    // Preserve existing watermarks unchanged so unsummarized messages, non-signal posts,
    // and timeline entries remain visible after deterministic fallback synthesis.
    let watermarks = existing
        .as_ref()
        .map_or_else(CapsuleWatermarks::default, |prev| prev.watermarks.clamped());

    let mut tracked = TrackedCapsule::new(resolve_goal(&goal, existing.as_ref()), watermarks);
    let mut covered_board_post_ids = HashSet::new();
    let mut added_obs_ids = HashSet::new();

    let valid_protected = load_valid_protected_observations_with_refs(db, requirement, &superseded)?;
    for obs in &valid_protected {
        if obs.source_type == ObservationSourceType::BoardPost
            && let Some(pid) = parse_board_post_ref_id(obs.source_ref.as_deref())
        {
            covered_board_post_ids.insert(pid);
        }
        let track_id = obs.superseded_by_capsule_version.is_none().then_some(obs.id);
        if track_id.is_some() {
            added_obs_ids.insert(obs.id);
        }
        tracked.push_observation(obs, true, track_id);
    }

    let mut superseded_active_ids = Vec::new();
    let mut ordered_active: Vec<&SessionObservation> = active_obs.iter().collect();
    ordered_active.sort_by(|a, b| {
        observation_retention_rank(a)
            .cmp(&observation_retention_rank(b))
            .then_with(|| b.id.cmp(&a.id))
    });
    for obs in ordered_active {
        if added_obs_ids.contains(&obs.id) {
            continue;
        }
        if superseded.is_observation_superseded(obs) {
            superseded_active_ids.push(obs.id);
            continue;
        }
        if obs.source_type == ObservationSourceType::BoardPost
            && let Some(pid) = parse_board_post_ref_id(obs.source_ref.as_deref())
        {
            covered_board_post_ids.insert(pid);
        }
        tracked.push_observation(obs, is_active_protected_observation(obs), Some(obs.id));
    }

    collect_board_signals_tracked(
        db,
        requirement,
        &mut tracked,
        &covered_board_post_ids,
        None,
        false,
    )?;
    collect_task_signals_tracked(
        db,
        requirement,
        current_rev,
        current_candidate.as_deref(),
        &mut tracked,
    )?;
    collect_timeline_and_message_signals_tracked(
        db,
        requirement,
        session_error.as_deref(),
        &mut tracked,
    )?;
    if let Some(prev) = existing {
        tracked.push_existing_capsule(&prev.capsule, &superseded);
    }

    let (converged, mut absorbed_ids, _, _) = tracked.converge(mode, 0);
    absorbed_ids.extend(superseded_active_ids);
    dedup_i64_preserve_order(&mut absorbed_ids);
    Ok((converged, absorbed_ids))
}

/// Deterministically synthesizes a budget-bounded [`SessionCapsule`] for `requirement` from
/// existing capsule state, active observations, board posts, tasks, timeline, and messages.
///
/// Guarantees that [`format_capsule_for_prompt`] on the returned capsule stays strictly within
/// `mode.max_chars()` (`5000` for Normal, `2400` for Compact) via priority-ordered convergence.
///
/// # Errors
/// Returns an error if the session does not exist or SQLite queries fail.
pub fn synthesize_deterministic_capsule(
    db: &Connection,
    requirement: &str,
    mode: CapsuleBudgetMode,
) -> Result<SessionCapsule> {
    Ok(synthesize_deterministic_capsule_with_absorbed(db, requirement, mode)?.0)
}

fn dedup_clean_vec(items: &mut Vec<String>) {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for raw in items.drain(..) {
        let clean = normalize_single_line(&raw);
        if clean.is_empty() {
            continue;
        }
        let key = clean.to_lowercase();
        if seen.insert(key) {
            out.push(clean);
        }
    }
    *items = out;
}

fn sanitize_capsule_in_place(capsule: &mut SessionCapsule) {
    capsule.goal = normalize_single_line(&capsule.goal);
    dedup_clean_vec(&mut capsule.decisions);
    dedup_clean_vec(&mut capsule.constraints);
    dedup_clean_vec(&mut capsule.verified_facts);
    dedup_clean_vec(&mut capsule.acceptance_criteria);
    dedup_clean_vec(&mut capsule.progress);
    dedup_clean_vec(&mut capsule.pitfalls);
    dedup_clean_vec(&mut capsule.open_items);
    capsule.watermarks = capsule.watermarks.clamped();
}

fn converge_capsule_in_place(capsule: &mut SessionCapsule, mode: CapsuleBudgetMode) {
    let tracked = TrackedCapsule::from_capsule_for_prompt(capsule);
    let (converged, _, _, _) = tracked.converge(mode, 0);
    *capsule = converged;
}

fn format_capsule_omission_footer(stats: ConvergenceStats) -> String {
    if stats.omitted_total == 0 {
        return String::new();
    }
    if stats.omitted_key > 0 {
        format!(
            "\n（受预算限制已省略 {} 条胶囊条目，含 {} 条约束/裁决/错误路径/验收条件，可调用 context_search / context_read 回查）",
            stats.omitted_total, stats.omitted_key
        )
    } else {
        format!(
            "\n（受预算限制已省略 {} 条较低优先级胶囊条目，可调用 context_search / context_read 回查）",
            stats.omitted_total
        )
    }
}

fn render_capsule_raw(capsule: &SessionCapsule) -> String {
    let wm = capsule.watermarks.clamped();
    let mut out = String::new();
    let _ = write!(
        out,
        "会话交接胶囊（水印: msg#{} / post#{} / tl#{}）：",
        wm.message_id, wm.post_id, wm.timeline_id
    );
    if !capsule.goal.is_empty() {
        let _ = write!(out, "\n目标：{}", capsule.goal);
    }
    let sections: [(&str, &[String]); 7] = [
        ("硬性约束与契约", &capsule.constraints),
        ("已确认决策", &capsule.decisions),
        ("已排查错误路径与阻塞（切勿重蹈）", &capsule.pitfalls),
        ("验收条件与验证状态", &capsule.acceptance_criteria),
        ("已验证事实", &capsule.verified_facts),
        ("待办与未决事项", &capsule.open_items),
        ("当前进展", &capsule.progress),
    ];
    for (heading, items) in sections {
        if items.is_empty() {
            continue;
        }
        let _ = write!(out, "\n{heading}：");
        for item in items {
            let _ = write!(out, "\n- {item}");
        }
    }
    out
}

/// Formats `capsule` for coordinator, native, or handoff prompt injection while strictly enforcing
/// `mode.max_chars()` (`5000` for Normal, `2400` for Compact).
#[must_use]
pub fn format_capsule_for_prompt(capsule: &SessionCapsule, mode: CapsuleBudgetMode) -> String {
    const OMISSION_FOOTER_RESERVE: usize = 88;
    let tracked = TrackedCapsule::from_capsule_for_prompt(capsule);
    let (bounded, _, stats, _) = tracked.converge(mode, OMISSION_FOOTER_RESERVE);
    let mut rendered = render_capsule_raw(&bounded);
    let limit = mode.max_chars();
    let footer = format_capsule_omission_footer(stats);
    if !footer.is_empty()
        && rendered.chars().count() + footer.chars().count() <= limit
    {
        rendered.push_str(&footer);
    }
    if rendered.chars().count() <= limit {
        rendered
    } else {
        truncate_utf8_chars(&rendered, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::State;
    use std::sync::Arc;

    fn setup_state() -> Result<(tempfile::TempDir, Arc<State>)> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo', '构建无损回查与胶囊底座', 'running', 1, 'main', 'base1'),
                       ('s2', '/repo', '另一个隔离会话', 'draft', 1, 'main', 'base1')",
                [],
            )?;
            Ok(())
        })?;
        Ok((dir, st))
    }

    #[test]
    fn session_capsule_schema_is_valid_and_rejects_unknown_fields() -> Result<()> {
        let raw = session_capsule_schema()?;
        let doc: Value = serde_json::from_str(&raw)?;
        let validator = jsonschema::validator_for(&doc)?;

        let valid = SessionCapsule {
            goal: "实现 Schema 131".into(),
            decisions: vec!["采用独立 FTS5 虚表".into()],
            constraints: vec!["禁止外部内容表导致级联删损坏".into()],
            verified_facts: vec!["cargo check --tests 已通过".into()],
            acceptance_criteria: vec!["[已验证] Schema 131 迁移幂等".into()],
            progress: vec!["已完成迁移脚本".into()],
            pitfalls: vec!["trigram 短词需回退".into()],
            open_items: vec!["补齐单元测试".into()],
            watermarks: CapsuleWatermarks {
                message_id: 10,
                post_id: 4,
                timeline_id: 22,
            },
        };
        let mut val = serde_json::to_value(&valid)?;
        validator.validate(&val).expect("valid capsule matches schema");

        val["unexpected"] = serde_json::json!(true);
        assert!(
            validator.validate(&val).is_err(),
            "schema must forbid unknown properties"
        );
        assert!(serde_json::from_value::<SessionCapsule>(val).is_err());

        for &s in CapsuleSource::ALL {
            assert_eq!(CapsuleSource::from_str(s.as_str())?, s);
            assert_eq!(s.to_string(), s.as_str());
        }
        for &k in ObservationKind::ALL {
            assert_eq!(ObservationKind::from_str(k.as_str())?, k);
            assert_eq!(k.to_string(), k.as_str());
        }
        for &p in ObservationPriority::ALL {
            assert_eq!(ObservationPriority::from_str(p.as_str())?, p);
            assert_eq!(p.to_string(), p.as_str());
        }
        for &st_ty in ObservationSourceType::ALL {
            assert_eq!(ObservationSourceType::from_str(st_ty.as_str())?, st_ty);
            assert_eq!(st_ty.to_string(), st_ty.as_str());
        }
        Ok(())
    }

    #[test]
    fn deterministic_synthesis_and_three_tier_convergence_enforce_hard_char_caps() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO messages(requirement, role, content, discussion)
                 VALUES('s1', 'user', '请保留全量无损回查并确保预算收敛', '{\"confirmedItems\":[\"必须支持 trigram 与短词回退\"]}')",
                [],
            )?;
            db.execute(
                "INSERT INTO board_posts(
                    requirement, rev, author_kind, author_key, kind, body, mentions, pinned, created_at
                 ) VALUES
                   ('s1', 1, 'coordinator', 'coordinator', 'contract', '核心契约：严格隔离 root 与 requirement', '[]', 1, 100),
                   ('s1', 1, 'worker', 'w1', 'blocker', '发现 Windows 路径前缀差异需要规范化', '[]', 0, 101),
                   ('s1', 1, 'worker', 'w1', 'handoff', '已完成 FTS5 触发器与回填 SQL', '[]', 0, 102)",
                [],
            )?;
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, stage, error)
                 VALUES
                   ('t1', 's1', 'core', '{\"title\":\"底座实现\"}', 0, 'artifact_ready', '已完成', NULL),
                   ('t2', 's1', 'mcp', '{\"title\":\"MCP 工具\"}', 1, 'failed', '失败', '编译错误：缺少导出')",
                [],
            )?;
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event)
                 VALUES
                   ('s1', 't1', 'a1', 200, '{\"kind\":\"summary\",\"text\":\"完成 schema 131\"}'),
                   ('s1', NULL, NULL, 201, '{\"kind\":\"verification\",\"passed\":false,\"command\":\"cargo test\",\"firstFailedCase\":\"tests::fts_escape\"}')",
                [],
            )?;

            let normal = synthesize_deterministic_capsule(db, "s1", CapsuleBudgetMode::Normal)?;
            assert_eq!(normal.watermarks, CapsuleWatermarks::default());
            let normal_prompt = format_capsule_for_prompt(&normal, CapsuleBudgetMode::Normal);
            assert!(normal_prompt.chars().count() <= NORMAL_CAPSULE_MAX_CHARS);
            assert!(normal_prompt.contains("核心契约：严格隔离 root 与 requirement"));
            assert!(normal_prompt.contains("必须支持 trigram 与短词回退"));
            assert!(normal_prompt.contains("tests::fts_escape"));

            // Stress-test three-tier convergence with oversized multilingual data.
            let huge = SessionCapsule {
                goal: "超长中文目标描述".repeat(80),
                decisions: (0..40)
                    .map(|i| format!("决策 #{i}：{}", "详细技术方案说明".repeat(30)))
                    .collect(),
                constraints: (0..40)
                    .map(|i| format!("硬性约束 #{i}：{}", "不可破坏的协议边界".repeat(30)))
                    .collect(),
                verified_facts: (0..20)
                    .map(|i| format!("已验证事实 #{i}：{}", "验证命令输出证据".repeat(25)))
                    .collect(),
                acceptance_criteria: (0..20)
                    .map(|i| format!("[未验证] 验收 #{i}：{}", "模块交付与验收边界".repeat(25)))
                    .collect(),
                progress: (0..40)
                    .map(|i| format!("进展 #{i}：{}", "已完成模块清单".repeat(30)))
                    .collect(),
                pitfalls: (0..40)
                    .map(|i| format!("踩坑 #{i}：{}", "排查结论与规避策略".repeat(30)))
                    .collect(),
                open_items: (0..40)
                    .map(|i| format!("待办 #{i}：{}", "后续接线任务".repeat(30)))
                    .collect(),
                watermarks: normal.watermarks,
            };

            let normal_huge = format_capsule_for_prompt(&huge, CapsuleBudgetMode::Normal);
            assert!(
                normal_huge.chars().count() <= NORMAL_CAPSULE_MAX_CHARS,
                "normal cap exceeded: {}",
                normal_huge.chars().count()
            );
            assert!(normal_huge.contains("硬性约束 #0"));

            let compact_huge = format_capsule_for_prompt(&huge, CapsuleBudgetMode::Compact);
            assert!(
                compact_huge.chars().count() <= COMPACT_CAPSULE_MAX_CHARS,
                "compact cap exceeded: {}",
                compact_huge.chars().count()
            );
            assert!(compact_huge.contains("硬性约束 #0"));
            Ok(())
        })
    }
}
