//! Session handoff capsule storage, incremental observation log with deduplication,
//! deterministic Reflector compression, and budget-convergent prompt synthesis.

use crate::state::now;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashSet,
    fmt::{self, Write as _},
    str::FromStr,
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
    /// Hard constraints, contracts, invariants, and verified facts that must be preserved.
    #[serde(default)]
    pub constraints: Vec<String>,
    /// Completed milestones, delivered tasks, and verified progress.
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

/// Loads the persisted [`SessionCapsuleRecord`] for `requirement`, if present.
///
/// # Errors
/// Returns an error if the SQLite query or JSON deserialization fails.
pub fn load_capsule(db: &Connection, requirement: &str) -> Result<Option<SessionCapsuleRecord>> {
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
/// whenever active observations exceed soft count or character thresholds.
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
        let (active_count, active_chars): (i64, i64) = db.query_row(
            "SELECT count(*), COALESCE(SUM(length(content)), 0)
             FROM session_observations
             WHERE requirement = ?1 AND superseded_by_capsule_version IS NULL",
            [requirement],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let exceeds_soft_limit = usize::try_from(active_count).unwrap_or(0)
            > REFLECTOR_SOFT_MAX_OBSERVATIONS
            || usize::try_from(active_chars).unwrap_or(0) > REFLECTOR_SOFT_MAX_CHARS;
        if exceeds_soft_limit
            && let Some(reflected) = reflect_observations(db, requirement)?
        {
            obs.superseded_by_capsule_version = Some(reflected.version);
        }
    }
    Ok(obs)
}

/// Deterministically compresses all active observations for `requirement` into
/// `session_capsules` (`source = 'reflector'`) and marks those observations superseded.
///
/// Returns `Ok(None)` when no active observations exist.
///
/// # Errors
/// Returns an error if the session does not exist or SQLite queries/writes fail.
pub fn reflect_observations(
    db: &Connection,
    requirement: &str,
) -> Result<Option<SessionCapsuleRecord>> {
    ensure_session_exists(db, requirement)?;
    let active = load_active_observations(db, requirement)?;
    let Some(max_obs_id) = active.last().map(|obs| obs.id) else {
        return Ok(None);
    };

    let existing = load_capsule(db, requirement)?;
    let session_goal: String = db.query_row(
        "SELECT goal FROM sessions WHERE id = ?1",
        [requirement],
        |r| r.get(0),
    )?;
    // Preserve existing watermarks unchanged (all zero when no prior capsule exists) because
    // Reflector only compresses observations and never reads raw messages/posts/timeline.
    let watermarks = existing
        .as_ref()
        .map_or_else(CapsuleWatermarks::default, |prev| prev.watermarks.clamped());

    let mut capsule = SessionCapsule {
        goal: resolve_goal(&session_goal, existing.as_ref()),
        watermarks,
        ..SessionCapsule::default()
    };

    append_observations_to_capsule(&mut capsule, &active);
    if let Some(prev) = existing {
        merge_capsule_lists(&mut capsule, &prev.capsule);
    }
    converge_capsule_in_place(&mut capsule, CapsuleBudgetMode::Normal);

    let saved = save_capsule(db, requirement, CapsuleSource::Reflector, &capsule)?;
    supersede_active_observations(db, requirement, Some(max_obs_id), saved.version)?;
    Ok(Some(saved))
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

fn append_observations_to_capsule(capsule: &mut SessionCapsule, active: &[SessionObservation]) {
    let mut ordered: Vec<&SessionObservation> = active.iter().collect();
    ordered.sort_by(|a, b| a.priority.rank().cmp(&b.priority.rank()).then_with(|| b.id.cmp(&a.id)));

    // Add explicit constraints before general facts so hard invariants retain priority.
    for obs in &ordered {
        let text = normalize_single_line(&obs.content);
        if text.is_empty() {
            continue;
        }
        match obs.kind {
            ObservationKind::Decision => capsule.decisions.push(text),
            ObservationKind::Constraint => capsule.constraints.push(text),
            ObservationKind::Pitfall => capsule.pitfalls.push(text),
            ObservationKind::Progress => capsule.progress.push(text),
            ObservationKind::OpenItem => capsule.open_items.push(text),
            ObservationKind::Fact => {}
        }
    }
    for obs in &ordered {
        if obs.kind == ObservationKind::Fact {
            let text = normalize_single_line(&obs.content);
            if !text.is_empty() {
                capsule.constraints.push(text);
            }
        }
    }
}

fn merge_capsule_lists(dst: &mut SessionCapsule, src: &SessionCapsule) {
    dst.decisions.extend(src.decisions.iter().cloned());
    dst.constraints.extend(src.constraints.iter().cloned());
    dst.progress.extend(src.progress.iter().cloned());
    dst.pitfalls.extend(src.pitfalls.iter().cloned());
    dst.open_items.extend(src.open_items.iter().cloned());
}

fn collect_board_signals(db: &Connection, requirement: &str, capsule: &mut SessionCapsule) -> Result<()> {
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
        let excerpt = truncate_utf8_chars(&normalize_single_line(&body), 220);
        if excerpt.is_empty() {
            continue;
        }
        let line = format!("[board#{post_id} {author_key}] {excerpt}");
        match kind.as_str() {
            "contract" => capsule.constraints.push(line),
            "decision" => capsule.decisions.push(line),
            "blocker" => {
                capsule.pitfalls.push(line.clone());
                capsule.open_items.push(line);
            }
            "handoff" => capsule.progress.push(line),
            "question" | "request" => capsule.open_items.push(line),
            _ => {}
        }
    }
    Ok(())
}

fn collect_task_signals(db: &Connection, requirement: &str, capsule: &mut SessionCapsule) -> Result<()> {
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
        let title = serde_json::from_str::<Value>(&definition)
            .ok()
            .and_then(|v| v["title"].as_str().map(normalize_single_line))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| plan_key.clone());
        let label = if title == plan_key {
            plan_key
        } else {
            format!("{plan_key}({title})")
        };
        match state.as_str() {
            "artifact_ready" | "merged" | "applied" => {
                let detail = summary
                    .as_deref()
                    .map(normalize_single_line)
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("：{}", truncate_utf8_chars(&s, 160)))
                    .unwrap_or_default();
                capsule.progress.push(format!("任务 {label} [{state}]{detail}"));
            }
            "failed" | "resume_failed" | "inspect" => {
                let err = error
                    .as_deref()
                    .map(normalize_single_line)
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("：{}", truncate_utf8_chars(&s, 160)))
                    .unwrap_or_default();
                let line = format!("任务 {label} [{state}]{err}");
                capsule.pitfalls.push(line.clone());
                capsule.open_items.push(line);
            }
            _ => {
                let stg = normalize_single_line(&stage);
                capsule
                    .open_items
                    .push(format!("任务 {label} [{state}/{stg}]"));
            }
        }
    }
    Ok(())
}

fn collect_timeline_and_message_signals(
    db: &Connection,
    requirement: &str,
    session_error: Option<&str>,
    capsule: &mut SessionCapsule,
) -> Result<()> {
    if let Some(err) = session_error
        .map(normalize_single_line)
        .filter(|s| !s.is_empty())
    {
        capsule
            .pitfalls
            .push(format!("会话错误：{}", truncate_utf8_chars(&err, 200)));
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
                    capsule
                        .progress
                        .push(format!("[tl#{tl_id}] 未完整验证：{detail}"));
                } else if passed || status == "passed" {
                    let detail = if cmd.is_empty() {
                        "已通过".to_owned()
                    } else {
                        truncate_utf8_chars(&cmd, 120)
                    };
                    capsule
                        .progress
                        .push(format!("[tl#{tl_id}] 验证通过：{detail}"));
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
                    capsule.pitfalls.push(line.clone());
                    capsule.open_items.push(line);
                }
            }
            "integration_conflict" => {
                let paths = val["paths"].to_string();
                let line = format!(
                    "[tl#{tl_id}] 候选整合冲突：{}",
                    truncate_utf8_chars(&paths, 160)
                );
                capsule.pitfalls.push(line.clone());
                capsule.open_items.push(line);
            }
            "error" => {
                if let Some(err) = val["error"].as_str().map(normalize_single_line)
                    && !err.is_empty()
                {
                    capsule.pitfalls.push(format!(
                        "[tl#{tl_id}] 错误：{}",
                        truncate_utf8_chars(&err, 180)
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
                capsule.decisions.push(clean);
            }
        }
    }

    // Surface latest user message when no open items exist yet.
    if capsule.open_items.is_empty()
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
            capsule
                .open_items
                .push(format!("[msg#{msg_id}] 最近用户诉求：{excerpt}"));
        }
    }
    Ok(())
}

/// Deterministically synthesizes a budget-bounded [`SessionCapsule`] for `requirement` from
/// existing capsule state, active observations, board posts, tasks, timeline, and messages.
///
/// Guarantees that [`format_capsule_for_prompt`] on the returned capsule stays strictly within
/// `mode.max_chars()` (`5000` for Normal, `2400` for Compact) via three-tier convergence.
///
/// # Errors
/// Returns an error if the session does not exist or SQLite queries fail.
pub fn synthesize_deterministic_capsule(
    db: &Connection,
    requirement: &str,
    mode: CapsuleBudgetMode,
) -> Result<SessionCapsule> {
    ensure_session_exists(db, requirement)?;
    let (goal, session_error): (String, Option<String>) = db.query_row(
        "SELECT goal, error FROM sessions WHERE id = ?1",
        [requirement],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let existing = load_capsule(db, requirement)?;
    let active_obs = load_active_observations(db, requirement)?;
    // Preserve existing watermarks unchanged so unsummarized messages, non-signal posts,
    // and timeline entries remain visible after deterministic fallback synthesis.
    let watermarks = existing
        .as_ref()
        .map_or_else(CapsuleWatermarks::default, |prev| prev.watermarks.clamped());

    let mut capsule = SessionCapsule {
        goal: resolve_goal(&goal, existing.as_ref()),
        watermarks,
        ..SessionCapsule::default()
    };

    append_observations_to_capsule(&mut capsule, &active_obs);
    collect_board_signals(db, requirement, &mut capsule)?;
    collect_task_signals(db, requirement, &mut capsule)?;
    collect_timeline_and_message_signals(db, requirement, session_error.as_deref(), &mut capsule)?;
    if let Some(prev) = existing {
        merge_capsule_lists(&mut capsule, &prev.capsule);
    }

    converge_capsule_in_place(&mut capsule, mode);
    Ok(capsule)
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
    dedup_clean_vec(&mut capsule.progress);
    dedup_clean_vec(&mut capsule.pitfalls);
    dedup_clean_vec(&mut capsule.open_items);
    capsule.watermarks = capsule.watermarks.clamped();
}

fn cap_items(items: &mut Vec<String>, max_count: usize, max_item_chars: usize) {
    items.truncate(max_count);
    for item in items.iter_mut() {
        *item = truncate_utf8_chars(item, max_item_chars);
    }
    dedup_clean_vec(items);
}

fn pop_lowest_priority_item(capsule: &mut SessionCapsule, min_keep: usize) -> bool {
    // Prune progress -> decisions -> open_items -> pitfalls -> constraints last.
    let buckets = [
        &mut capsule.progress,
        &mut capsule.decisions,
        &mut capsule.open_items,
        &mut capsule.pitfalls,
        &mut capsule.constraints,
    ];
    for bucket in buckets {
        if bucket.len() > min_keep {
            bucket.pop();
            return true;
        }
    }
    false
}

fn converge_capsule_in_place(capsule: &mut SessionCapsule, mode: CapsuleBudgetMode) {
    sanitize_capsule_in_place(capsule);
    let budget = mode.max_chars();
    if render_capsule_raw(capsule).chars().count() <= budget {
        return;
    }

    // Tier 1: soft item-length and per-bucket count caps.
    let (t1_goal, t1_item, t1_std, t1_minor) = match mode {
        CapsuleBudgetMode::Normal => (300, 240, 12, 10),
        CapsuleBudgetMode::Compact => (180, 140, 6, 5),
    };
    capsule.goal = truncate_utf8_chars(&capsule.goal, t1_goal);
    cap_items(&mut capsule.decisions, t1_std, t1_item);
    cap_items(&mut capsule.constraints, t1_std, t1_item);
    cap_items(&mut capsule.progress, t1_std, t1_item);
    cap_items(&mut capsule.pitfalls, t1_minor, t1_item);
    cap_items(&mut capsule.open_items, t1_minor, t1_item);
    if render_capsule_raw(capsule).chars().count() <= budget {
        return;
    }

    // Tier 2: tighter item caps and priority-ordered progressive pruning (preserving >= 1 item per bucket first).
    let (t2_goal, t2_item) = match mode {
        CapsuleBudgetMode::Normal => (200, 140),
        CapsuleBudgetMode::Compact => (120, 90),
    };
    capsule.goal = truncate_utf8_chars(&capsule.goal, t2_goal);
    for bucket in [
        &mut capsule.decisions,
        &mut capsule.constraints,
        &mut capsule.progress,
        &mut capsule.pitfalls,
        &mut capsule.open_items,
    ] {
        cap_items(bucket, bucket.len(), t2_item);
    }
    while render_capsule_raw(capsule).chars().count() > budget
        && pop_lowest_priority_item(capsule, 1)
    {}
    if render_capsule_raw(capsule).chars().count() <= budget {
        return;
    }

    // Tier 3: hard-guarantee convergence down to minimal skeleton.
    for (goal_cap, item_cap) in [(100, 72), (64, 44)] {
        capsule.goal = truncate_utf8_chars(&capsule.goal, goal_cap);
        for bucket in [
            &mut capsule.decisions,
            &mut capsule.constraints,
            &mut capsule.progress,
            &mut capsule.pitfalls,
            &mut capsule.open_items,
        ] {
            cap_items(bucket, bucket.len(), item_cap);
        }
        while render_capsule_raw(capsule).chars().count() > budget
            && pop_lowest_priority_item(capsule, 0)
        {}
        if render_capsule_raw(capsule).chars().count() <= budget {
            return;
        }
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
    let sections: [(&str, &[String]); 5] = [
        ("已确认决策", &capsule.decisions),
        ("硬性约束与契约", &capsule.constraints),
        ("当前进展", &capsule.progress),
        ("已知踩坑与阻塞", &capsule.pitfalls),
        ("待办与未决事项", &capsule.open_items),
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
    let mut bounded = capsule.clone();
    converge_capsule_in_place(&mut bounded, mode);
    let rendered = render_capsule_raw(&bounded);
    let limit = mode.max_chars();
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
    fn capsule_crud_versions_monotonically_and_isolates_sessions() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            assert!(load_capsule(db, "s1")?.is_none());
            assert!(save_capsule(db, "missing", CapsuleSource::Deterministic, &SessionCapsule::default()).is_err());

            let cap1 = SessionCapsule {
                goal: "  初版目标 \n ".into(),
                decisions: vec!["决策 A".into(), "决策 a".into()],
                constraints: vec!["约束 1".into()],
                progress: vec![],
                pitfalls: vec![],
                open_items: vec!["待办 1".into()],
                watermarks: CapsuleWatermarks {
                    message_id: 5,
                    post_id: 2,
                    timeline_id: 9,
                },
            };
            let r1 = save_capsule(db, "s1", CapsuleSource::Deterministic, &cap1)?;
            assert_eq!(r1.version, 1);
            assert_eq!(r1.source, CapsuleSource::Deterministic);
            assert_eq!(r1.capsule.goal, "初版目标");
            assert_eq!(r1.capsule.decisions, vec!["决策 A"]);
            assert_eq!(r1.watermarks.message_id, 5);

            let cap2 = SessionCapsule {
                goal: "二版目标".into(),
                watermarks: CapsuleWatermarks {
                    message_id: 8,
                    post_id: 3,
                    timeline_id: 15,
                },
                ..cap1
            };
            let r2 = save_capsule(db, "s1", CapsuleSource::PrefixedHandoff, &cap2)?;
            assert_eq!(r2.version, 2);
            assert_eq!(r2.source, CapsuleSource::PrefixedHandoff);
            assert_eq!(load_capsule(db, "s1")?.expect("loaded").version, 2);
            assert!(load_capsule(db, "s2")?.is_none());

            assert!(delete_capsule(db, "s1")?);
            assert!(!delete_capsule(db, "s1")?);
            assert!(load_capsule(db, "s1")?.is_none());
            Ok(())
        })
    }

    #[test]
    fn observation_deduplication_and_reflector_compression_work_deterministically() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // Identical (requirement, source_type, source_ref) deduplicates idempotently.
            let first = record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Decision,
                    priority: ObservationPriority::Normal,
                    source_type: ObservationSourceType::BoardPost,
                    source_ref: Some("post:77".into()),
                    content: "共享接口使用 camelCase".into(),
                },
            )?;
            let dup = record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Decision,
                    priority: ObservationPriority::Normal,
                    source_type: ObservationSourceType::BoardPost,
                    source_ref: Some("post:77".into()),
                    content: "共享接口使用 camelCase".into(),
                },
            )?;
            assert_eq!(first.id, dup.id);
            assert_eq!(load_active_observations(db, "s1")?.len(), 1);

            // Updated content with the same source_ref updates in place without creating a second row.
            let updated = record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Constraint,
                    priority: ObservationPriority::High,
                    source_type: ObservationSourceType::BoardPost,
                    source_ref: Some("post:77".into()),
                    content: "共享接口严格使用 camelCase 且禁止额外字段".into(),
                },
            )?;
            assert_eq!(updated.id, first.id);
            assert_eq!(updated.kind, ObservationKind::Constraint);
            assert_eq!(updated.priority, ObservationPriority::High);
            assert_eq!(load_active_observations(db, "s1")?.len(), 1);

            // Cross-session isolation: same source_ref in s2 creates its own row.
            let s2_obs = record_observation(
                db,
                "s2",
                &RecordObservationInput {
                    kind: ObservationKind::Decision,
                    priority: ObservationPriority::Normal,
                    source_type: ObservationSourceType::BoardPost,
                    source_ref: Some("post:77".into()),
                    content: "s2 的独立观察".into(),
                },
            )?;
            assert_ne!(s2_obs.id, first.id);
            assert_eq!(load_active_observations(db, "s2")?.len(), 1);

            // Exceed REFLECTOR_SOFT_MAX_OBSERVATIONS to trigger automatic deterministic Reflector compression.
            for idx in 1..=REFLECTOR_SOFT_MAX_OBSERVATIONS {
                record_observation(
                    db,
                    "s1",
                    &RecordObservationInput {
                        kind: if idx % 3 == 0 {
                            ObservationKind::Pitfall
                        } else if idx % 2 == 0 {
                            ObservationKind::Progress
                        } else {
                            ObservationKind::Fact
                        },
                        priority: if idx == 1 {
                            ObservationPriority::High
                        } else {
                            ObservationPriority::Normal
                        },
                        source_type: ObservationSourceType::Task,
                        source_ref: Some(format!("task:{idx}")),
                        content: format!("观察条目 #{idx}：记录关键上下文"),
                    },
                )?;
            }

            let reflected = load_capsule(db, "s1")?.expect("reflector generated capsule");
            assert_eq!(reflected.source, CapsuleSource::Reflector);
            assert_eq!(reflected.version, 1);
            assert!(
                reflected
                    .capsule
                    .constraints
                    .iter()
                    .any(|c| c.contains("共享接口严格使用 camelCase")),
                "high priority constraint must survive reflector merge"
            );
            assert!(
                load_active_observations(db, "s1")?.is_empty(),
                "active observations must be marked superseded after reflector compression"
            );

            let all_obs = load_all_observations(db, "s1")?;
            assert_eq!(all_obs.len(), REFLECTOR_SOFT_MAX_OBSERVATIONS + 1);
            assert!(
                all_obs
                    .iter()
                    .all(|o| o.superseded_by_capsule_version == Some(reflected.version))
            );

            // Re-recording the exact same already-superseded (source_type, source_ref, content) is idempotent.
            let replay = record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Constraint,
                    priority: ObservationPriority::High,
                    source_type: ObservationSourceType::BoardPost,
                    source_ref: Some("post:77".into()),
                    content: "共享接口严格使用 camelCase 且禁止额外字段".into(),
                },
            )?;
            assert_eq!(replay.id, first.id);
            assert!(load_active_observations(db, "s1")?.is_empty());

            // Session s2 remains completely untouched.
            assert_eq!(load_active_observations(db, "s2")?.len(), 1);
            assert!(load_capsule(db, "s2")?.is_none());

            // Also verify character-sum soft threshold triggers Reflector on s2 before hitting count cap.
            for idx in 1..=25 {
                record_observation(
                    db,
                    "s2",
                    &RecordObservationInput {
                        kind: ObservationKind::Fact,
                        priority: ObservationPriority::Normal,
                        source_type: ObservationSourceType::Manual,
                        source_ref: Some(format!("char-load:{idx}")),
                        content: format!("字数阈值触发条目 #{idx}：{}", "甲乙丙丁戊己庚辛壬癸".repeat(55)),
                    },
                )?;
            }
            let s2_capsule = load_capsule(db, "s2")?.expect("char-sum reflector triggered");
            assert_eq!(s2_capsule.source, CapsuleSource::Reflector);
            assert!(load_active_observations(db, "s2")?.len() < 25);
            Ok(())
        })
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

    #[test]
    fn reflector_and_deterministic_capsule_never_advance_watermarks() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO messages(requirement, role, content) VALUES
                   ('s1', 'user', '普通对话 1'),
                   ('s1', 'assistant', '普通回复 2')",
                [],
            )?;
            db.execute(
                "INSERT INTO board_posts(
                    requirement, rev, author_kind, author_key, kind, body, mentions, pinned, created_at
                 ) VALUES
                   ('s1', 1, 'worker', 'w1', 'status', '非高信号进度帖', '[]', 0, 100)",
                [],
            )?;
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
                   ('s1', NULL, NULL, 200, '{\"kind\":\"error\",\"error\":\"未读错误\"}')",
                [],
            )?;
            let table_wm = current_watermarks(db, "s1")?;
            assert!(table_wm.message_id > 0 && table_wm.post_id > 0 && table_wm.timeline_id > 0);

            // Without a prior capsule, both reflect_observations and synthesize_deterministic_capsule keep watermarks at 0.
            record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Decision,
                    priority: ObservationPriority::High,
                    source_type: ObservationSourceType::Manual,
                    source_ref: Some("m:1".into()),
                    content: "首个观察".into(),
                },
            )?;
            let det0 = synthesize_deterministic_capsule(db, "s1", CapsuleBudgetMode::Normal)?;
            assert_eq!(det0.watermarks, CapsuleWatermarks::default());

            let refl0 = reflect_observations(db, "s1")?.expect("reflected");
            assert_eq!(refl0.watermarks, CapsuleWatermarks::default());
            assert_eq!(refl0.capsule.watermarks, CapsuleWatermarks::default());

            // With an existing capsule at pinned watermarks, newer table rows must not advance them.
            let pinned_wm = CapsuleWatermarks {
                message_id: 1,
                post_id: 1,
                timeline_id: 1,
            };
            save_capsule(
                db,
                "s1",
                CapsuleSource::PrefixedHandoff,
                &SessionCapsule {
                    goal: "既有热提取胶囊".into(),
                    decisions: vec!["保留水印".into()],
                    watermarks: pinned_wm,
                    ..SessionCapsule::default()
                },
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content) VALUES('s1', 'user', '水印后的新消息')",
                [],
            )?;
            db.execute(
                "INSERT INTO board_posts(
                    requirement, rev, author_kind, author_key, kind, body, mentions, pinned, created_at
                 ) VALUES('s1', 1, 'worker', 'w1', 'answer', '水印后的答复帖', '[]', 0, 101)",
                [],
            )?;
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
                   ('s1', NULL, NULL, 201, '{\"kind\":\"integration_conflict\",\"paths\":[\"a.rs\"]}')",
                [],
            )?;
            record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Constraint,
                    priority: ObservationPriority::High,
                    source_type: ObservationSourceType::Manual,
                    source_ref: Some("m:2".into()),
                    content: "新增约束".into(),
                },
            )?;

            let det1 = synthesize_deterministic_capsule(db, "s1", CapsuleBudgetMode::Compact)?;
            assert_eq!(det1.watermarks, pinned_wm);

            let refl1 = reflect_observations(db, "s1")?.expect("reflected with existing");
            assert_eq!(refl1.watermarks, pinned_wm);
            assert_eq!(refl1.capsule.watermarks, pinned_wm);
            Ok(())
        })
    }

    #[test]
    fn deterministic_capsule_distinguishes_unverified_from_real_verification_failure() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
                   ('s1', NULL, NULL, 200, '{\"kind\":\"verification\",\"passed\":false,\"status\":\"unverified\",\"command\":\"cargo test -- focused\"}'),
                   ('s1', NULL, NULL, 201, '{\"kind\":\"verification\",\"passed\":false,\"status\":\"unverified\",\"command\":null}')",
                [],
            )?;

            let cap = synthesize_deterministic_capsule(db, "s1", CapsuleBudgetMode::Normal)?;
            assert!(
                cap.pitfalls.is_empty(),
                "unverified must not produce pitfalls: {:?}",
                cap.pitfalls
            );
            assert!(
                !cap.open_items.iter().any(|item| item.contains("验证失败")),
                "unverified must not produce fake failure open_items: {:?}",
                cap.open_items
            );
            assert!(
                cap.progress.iter().any(|item| item.contains("未完整验证")),
                "unverified should be recorded in progress: {:?}",
                cap.progress
            );

            // Real failure still surfaces in both pitfalls and open_items.
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
                   ('s1', NULL, NULL, 202, '{\"kind\":\"verification\",\"passed\":false,\"status\":\"failed\",\"command\":\"cargo test\",\"firstFailedCase\":\"tests::real_failure\"}')",
                [],
            )?;
            let with_fail = synthesize_deterministic_capsule(db, "s1", CapsuleBudgetMode::Normal)?;
            assert!(
                with_fail
                    .pitfalls
                    .iter()
                    .any(|item| item.contains("验证失败") && item.contains("tests::real_failure"))
            );
            assert!(
                with_fail
                    .open_items
                    .iter()
                    .any(|item| item.contains("验证失败") && item.contains("tests::real_failure"))
            );
            Ok(())
        })
    }

    #[test]
    fn supersede_observations_by_ids_only_marks_exact_session_ids() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            let o1 = record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Fact,
                    priority: ObservationPriority::Low,
                    source_type: ObservationSourceType::Manual,
                    source_ref: Some("o:1".into()),
                    content: "低优旧观察 1".into(),
                },
            )?;
            let o2 = record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Fact,
                    priority: ObservationPriority::Normal,
                    source_type: ObservationSourceType::Manual,
                    source_ref: Some("o:2".into()),
                    content: "普通观察 2".into(),
                },
            )?;
            let o3 = record_observation(
                db,
                "s1",
                &RecordObservationInput {
                    kind: ObservationKind::Constraint,
                    priority: ObservationPriority::High,
                    source_type: ObservationSourceType::Manual,
                    source_ref: Some("o:3".into()),
                    content: "高优新观察 3".into(),
                },
            )?;
            let other = record_observation(
                db,
                "s2",
                &RecordObservationInput {
                    kind: ObservationKind::Constraint,
                    priority: ObservationPriority::High,
                    source_type: ObservationSourceType::Manual,
                    source_ref: Some("o:other".into()),
                    content: "另一会话观察".into(),
                },
            )?;

            assert!(supersede_observations_by_ids(db, "s1", &[o3.id], 0).is_err());
            assert_eq!(supersede_observations_by_ids(db, "s1", &[], 1)?, 0);
            assert_eq!(load_active_observations(db, "s1")?.len(), 3);

            // Superseding only o3 (plus duplicate & foreign session ID) keeps lower-ID o1/o2 active.
            let updated =
                supersede_observations_by_ids(db, "s1", &[o3.id, o3.id, other.id], 2)?;
            assert_eq!(updated, 1);

            let active_s1: Vec<i64> = load_active_observations(db, "s1")?
                .into_iter()
                .map(|o| o.id)
                .collect();
            assert_eq!(active_s1, vec![o1.id, o2.id]);
            assert_eq!(load_active_observations(db, "s2")?.len(), 1);

            // Re-superseding already-superseded ID returns 0 and preserves original version.
            assert_eq!(supersede_observations_by_ids(db, "s1", &[o3.id], 5)?, 0);
            let all_s1 = load_all_observations(db, "s1")?;
            let o3_row = all_s1.iter().find(|o| o.id == o3.id).expect("o3 exists");
            assert_eq!(o3_row.superseded_by_capsule_version, Some(2));
            Ok(())
        })
    }

    #[test]
    fn merge_capsule_preserving_newer_retains_reflector_updates_watermarks_and_budget() {
        let latest = SessionCapsuleRecord {
            requirement: "s1".into(),
            version: 3,
            watermarks: CapsuleWatermarks {
                message_id: 10,
                post_id: 9,
                timeline_id: 12,
            },
            source: CapsuleSource::Reflector,
            capsule: SessionCapsule {
                goal: "既有目标".into(),
                decisions: vec!["Reflector 新裁决".into(), "共享裁决".into()],
                constraints: vec!["Reflector 高优契约".into()],
                progress: vec!["Reflector 任务完成".into()],
                pitfalls: vec!["Reflector 验证失败".into()],
                open_items: vec!["Reflector 新待办".into()],
                watermarks: CapsuleWatermarks {
                    message_id: 10,
                    post_id: 9,
                    timeline_id: 12,
                },
            },
            updated_at: 500,
        };

        let mut extracted = SessionCapsule {
            goal: "   ".into(),
            decisions: vec!["共享裁决".into(), "热线程新裁决".into()],
            constraints: vec!["热线程约束".into()],
            progress: vec!["热线程进展".into()],
            pitfalls: vec!["热线程踩坑".into()],
            open_items: vec!["热线程待办".into()],
            watermarks: CapsuleWatermarks {
                message_id: 25,
                post_id: 4,
                timeline_id: 30,
            },
        };

        merge_capsule_preserving_newer(&mut extracted, &latest);

        assert_eq!(extracted.goal, "既有目标");
        assert_eq!(
            extracted.watermarks,
            CapsuleWatermarks {
                message_id: 25,
                post_id: 9,
                timeline_id: 30,
            }
        );
        assert_eq!(extracted.decisions.len(), 3);
        assert!(extracted.decisions.iter().any(|d| d == "Reflector 新裁决"));
        assert!(extracted.decisions.iter().any(|d| d == "热线程新裁决"));
        assert!(extracted.constraints.iter().any(|c| c == "Reflector 高优契约"));
        assert!(extracted.constraints.iter().any(|c| c == "热线程约束"));
        assert!(extracted.pitfalls.iter().any(|p| p == "Reflector 验证失败"));
        assert!(extracted.pitfalls.iter().any(|p| p == "热线程踩坑"));

        // Even under budget saturation, top Reflector items and top extracted items both survive within Normal cap.
        let huge_latest = SessionCapsuleRecord {
            capsule: SessionCapsule {
                goal: "超长最新目标".repeat(40),
                decisions: (0..20)
                    .map(|i| format!("Reflector 决策 #{i}：{}", "重要说明".repeat(20)))
                    .collect(),
                constraints: (0..20)
                    .map(|i| format!("Reflector 约束 #{i}：{}", "核心契约".repeat(20)))
                    .collect(),
                progress: (0..20)
                    .map(|i| format!("Reflector 进展 #{i}：{}", "完成记录".repeat(20)))
                    .collect(),
                pitfalls: (0..20)
                    .map(|i| format!("Reflector 踩坑 #{i}：{}", "失败详情".repeat(20)))
                    .collect(),
                open_items: (0..20)
                    .map(|i| format!("Reflector 待办 #{i}：{}", "未决事项".repeat(20)))
                    .collect(),
                watermarks: latest.watermarks,
            },
            ..latest
        };
        let mut huge_extracted = SessionCapsule {
            goal: "热线程目标".into(),
            decisions: (0..20)
                .map(|i| format!("热线程决策 #{i}：{}", "提取说明".repeat(20)))
                .collect(),
            constraints: (0..20)
                .map(|i| format!("热线程约束 #{i}：{}", "提取契约".repeat(20)))
                .collect(),
            progress: (0..20)
                .map(|i| format!("热线程进展 #{i}：{}", "提取进展".repeat(20)))
                .collect(),
            pitfalls: (0..20)
                .map(|i| format!("热线程踩坑 #{i}：{}", "提取踩坑".repeat(20)))
                .collect(),
            open_items: (0..20)
                .map(|i| format!("热线程待办 #{i}：{}", "提取待办".repeat(20)))
                .collect(),
            watermarks: CapsuleWatermarks {
                message_id: 30,
                post_id: 5,
                timeline_id: 40,
            },
        };

        merge_capsule_preserving_newer(&mut huge_extracted, &huge_latest);
        let rendered = format_capsule_for_prompt(&huge_extracted, CapsuleBudgetMode::Normal);
        assert!(rendered.chars().count() <= NORMAL_CAPSULE_MAX_CHARS);
        assert!(rendered.contains("Reflector 约束 #0"));
        assert!(rendered.contains("热线程约束 #0"));
        assert!(rendered.contains("Reflector 踩坑 #0"));
        assert!(rendered.contains("热线程踩坑 #0"));
    }
}
