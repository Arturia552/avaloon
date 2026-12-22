//! Session-scoped coordination board storage, query, sleep-watermark, and circuit-breaker rules.

use crate::state::{State, now};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashSet, fmt, str::FromStr, sync::Arc};

/// Canonical key and cursor ID used by the session coordinator.
pub const COORDINATOR_KEY: &str = "coordinator";
/// Canonical cursor ID used when the coordinator tracks its read position in `board_cursors`.
pub const COORDINATOR_CURSOR_ID: &str = COORDINATOR_KEY;
/// Alias key used in `@lead` mentions to escalate to the session coordinator.
pub const LEAD_ALIAS_KEY: &str = "lead";
/// Canonical author key for human user posts when no explicit key is supplied.
pub const USER_KEY: &str = "user";
/// Broadcast mention key notifying all currently running workers without waking sleeping tasks.
pub const ALL_MENTION_KEY: &str = "all";
/// Canonical author key for runtime/watchdog/breaker system posts.
pub const SYSTEM_KEY: &str = "system";

/// Maximum UTF-8 character count accepted for a board post body.
pub const MAX_POST_BODY_CHARS: usize = 16_000;
/// Maximum UTF-8 character count accepted for a normalized key or mention.
pub const MAX_KEY_CHARS: usize = 128;
/// Maximum normalized mentions stored on a single board post.
pub const MAX_MENTIONS_PER_POST: usize = 32;
/// Maximum UTF-8 character count accepted for a sleep reason.
pub const MAX_SLEEP_REASON_CHARS: usize = 1_000;
/// Default page size for [`read_posts`] when `limit` is omitted.
pub const DEFAULT_READ_LIMIT: usize = 50;
/// Maximum page size allowed by [`read_posts`].
pub const MAX_READ_LIMIT: usize = 500;

const BOARD_POST_COLUMNS: &str = "p.id, p.requirement, p.rev, p.author_kind, p.author_task_id, \
    p.author_key, p.author_attempt, p.kind, p.body, p.mentions, p.reply_to, p.supersedes, \
    p.pinned, p.created_at";

const BOARD_CURSOR_COLUMNS: &str = "requirement, task_id, last_read_post_id, \
    sleep_after_post_id, sleep_reason, sleep_wait_for, wake_count, rework_wake_count, \
    last_waker_key, ping_pong_count, updated_at";

/// Error returned when parsing a [`BoardAuthorKind`] or [`BoardPostKind`] string fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseBoardEnumError {
    kind: &'static str,
    value: String,
}

impl fmt::Display for ParseBoardEnumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {}", self.kind, self.value)
    }
}

impl std::error::Error for ParseBoardEnumError {}

/// Actor role that authored a board post or initiated a wake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardAuthorKind {
    Coordinator,
    Worker,
    User,
    System,
}

impl BoardAuthorKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Worker => "worker",
            Self::User => "user",
            Self::System => "system",
        }
    }

    #[must_use]
    pub const fn default_key(self) -> &'static str {
        match self {
            Self::Coordinator => COORDINATOR_KEY,
            Self::Worker => "",
            Self::User => USER_KEY,
            Self::System => SYSTEM_KEY,
        }
    }
}

impl fmt::Display for BoardAuthorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BoardAuthorKind {
    type Err = ParseBoardEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "coordinator" => Ok(Self::Coordinator),
            "worker" => Ok(Self::Worker),
            "user" => Ok(Self::User),
            "system" => Ok(Self::System),
            _ => Err(ParseBoardEnumError {
                kind: "BoardAuthorKind",
                value: s.to_owned(),
            }),
        }
    }
}

/// Semantic category of a board post.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BoardPostKind {
    Contract,
    Decision,
    Question,
    Answer,
    Request,
    Handoff,
    Blocker,
    Status,
    Notice,
}

impl BoardPostKind {
    pub const ALL: &'static [Self] = &[
        Self::Contract,
        Self::Decision,
        Self::Question,
        Self::Answer,
        Self::Request,
        Self::Handoff,
        Self::Blocker,
        Self::Status,
        Self::Notice,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Contract => "contract",
            Self::Decision => "decision",
            Self::Question => "question",
            Self::Answer => "answer",
            Self::Request => "request",
            Self::Handoff => "handoff",
            Self::Blocker => "blocker",
            Self::Status => "status",
            Self::Notice => "notice",
        }
    }
}

impl fmt::Display for BoardPostKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BoardPostKind {
    type Err = ParseBoardEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "contract" => Ok(Self::Contract),
            "decision" => Ok(Self::Decision),
            "question" => Ok(Self::Question),
            "answer" => Ok(Self::Answer),
            "request" => Ok(Self::Request),
            "handoff" => Ok(Self::Handoff),
            "blocker" => Ok(Self::Blocker),
            "status" => Ok(Self::Status),
            "notice" => Ok(Self::Notice),
            _ => Err(ParseBoardEnumError {
                kind: "BoardPostKind",
                value: s.to_owned(),
            }),
        }
    }
}

/// A persisted row in `board_posts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardPost {
    pub id: i64,
    pub requirement: String,
    pub rev: i64,
    pub author_kind: BoardAuthorKind,
    pub author_task_id: Option<String>,
    pub author_key: String,
    pub author_attempt: Option<String>,
    pub kind: BoardPostKind,
    pub body: String,
    pub mentions: Vec<String>,
    pub reply_to: Option<i64>,
    pub supersedes: Option<i64>,
    pub pinned: bool,
    pub created_at: i64,
}

/// A persisted row in `board_cursors`, tracking read watermark, sleep intent, and breaker counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardCursor {
    pub requirement: String,
    pub task_id: String,
    pub last_read_post_id: i64,
    pub sleep_after_post_id: Option<i64>,
    pub sleep_reason: Option<String>,
    pub sleep_wait_for: Vec<String>,
    pub wake_count: u32,
    pub rework_wake_count: u32,
    pub last_waker_key: Option<String>,
    pub ping_pong_count: u32,
    pub updated_at: i64,
}

impl BoardCursor {
    /// Returns whether this cursor currently holds a pending or active sleep intent.
    #[must_use]
    pub fn is_sleeping(&self) -> bool {
        self.sleep_after_post_id.is_some()
    }
}

/// Query parameters for incremental or filtered reads via [`read_posts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardReadQuery {
    /// Return posts strictly newer than this ID; defaults to cursor's `last_read_post_id` when unset.
    pub after_id: Option<i64>,
    /// Optional task (or [`COORDINATOR_CURSOR_ID`]) whose read cursor provides default `after_id` and update target.
    pub cursor_task_id: Option<String>,
    /// Advance `board_cursors.last_read_post_id` monotonically to the max returned post ID.
    #[serde(default)]
    pub advance_cursor: bool,
    /// Optional filter by post kinds (empty means all kinds).
    #[serde(default)]
    pub kinds: Vec<BoardPostKind>,
    /// Optional exact author key filter (normalized before matching).
    pub author_key: Option<String>,
    /// Optional mention key filter (normalized before matching against `mentions` JSON array).
    pub mention: Option<String>,
    /// Optional filter by `reply_to` post ID.
    pub reply_to: Option<i64>,
    /// Restrict results to pinned posts.
    #[serde(default)]
    pub pinned_only: bool,
    /// Include posts superseded by a newer post (`false` returns only active posts).
    #[serde(default)]
    pub include_superseded: bool,
    /// Maximum posts returned, clamped to `1..=MAX_READ_LIMIT` (default [`DEFAULT_READ_LIMIT`]).
    pub limit: Option<usize>,
}

/// Paginated result returned by [`read_posts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardReadResult {
    pub posts: Vec<BoardPost>,
    pub latest_post_id: i64,
    pub cursor_post_id: Option<i64>,
    pub has_more: bool,
}

/// Input payload for creating a new post via [`create_post`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardPostInput {
    pub requirement: String,
    /// Session revision; defaults to the session's current `rev` when `None`.
    pub rev: Option<i64>,
    pub author_kind: BoardAuthorKind,
    /// Required for `Worker` posts; must be `None` for non-worker authors.
    pub author_task_id: Option<String>,
    /// Author key (`plan_key` for workers; defaults automatically when empty).
    #[serde(default)]
    pub author_key: String,
    /// Optional attempt ID (defaults to `tasks.current_attempt` for workers when `None`).
    pub author_attempt: Option<String>,
    pub kind: BoardPostKind,
    pub body: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    pub reply_to: Option<i64>,
    pub supersedes: Option<i64>,
    #[serde(default)]
    pub pinned: bool,
}

/// Input payload for registering a watermark-guarded sleep intent via [`record_sleep_intent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardSleepInput {
    pub requirement: String,
    pub task_id: String,
    /// Last post ID observed before sleeping; falls back to cursor `last_read_post_id` (or `0`) when `None`.
    pub after_post_id: Option<i64>,
    pub reason: String,
    #[serde(default)]
    pub wait_for: Vec<String>,
}

/// Outcome of an atomic [`record_sleep_intent`] check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum BoardSleepOutcome {
    /// No relevant posts arrived after the watermark; sleep intent is recorded in `board_cursors`.
    Sleeping { cursor: BoardCursor },
    /// Relevant posts arrived after the watermark; sleep is aborted to prevent lost wakeups.
    AbortedNewPosts {
        watermark: i64,
        latest_post_id: i64,
        new_posts: Vec<BoardPost>,
        cursor: Option<BoardCursor>,
    },
}

/// Input payload for evaluating and recording a task wake via [`check_and_record_wake`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardWakeInput {
    pub requirement: String,
    pub target_task_id: String,
    pub waker_kind: BoardAuthorKind,
    pub waker_task_id: Option<String>,
    #[serde(default)]
    pub waker_key: String,
    /// Explicit rework flag; also inferred when the target task is already `artifact_ready`.
    #[serde(default)]
    pub rework: bool,
}

/// Outcome of evaluating circuit breakers and recording a wake via [`check_and_record_wake`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum BoardWakeOutcome {
    /// Waker and target resolve to the same task/key; ignored without mutating cursor counters.
    IgnoredSelfMention,
    /// Wake is permitted, counters are updated, and any pending sleep intent is cleared.
    Allowed {
        cursor: BoardCursor,
        rework: bool,
        ping_pong_count: u32,
    },
    /// Hard circuit breaker tripped; counters and sleep state were not mutated.
    Tripped {
        reason: BoardBreakerReason,
        cursor: Option<BoardCursor>,
    },
}

/// Hard circuit-breaker thresholds for board posting and worker wake routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardCircuitLimits {
    /// Maximum posts a single worker task may publish within a session.
    pub max_posts_per_task: u32,
    /// Maximum total posts in a session before worker posts are blocked.
    pub max_posts_per_session: u32,
    /// Maximum total wakes allowed for a single worker task.
    pub max_wakes_per_task: u32,
    /// Maximum rework wakes (waking an `artifact_ready` task) allowed per task.
    pub max_rework_wakes_per_task: u32,
    /// Maximum reciprocal A<->B ping-pong wake bounces allowed before tripping.
    pub max_ping_pong_rounds: u32,
}

impl BoardCircuitLimits {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_posts_per_task: 24,
            max_posts_per_session: 200,
            max_wakes_per_task: 6,
            max_rework_wakes_per_task: 3,
            max_ping_pong_rounds: 3,
        }
    }
}

impl Default for BoardCircuitLimits {
    fn default() -> Self {
        Self::new()
    }
}

/// Structured reason identifying which hard circuit breaker tripped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "camelCase")]
pub enum BoardBreakerReason {
    TaskPostLimit {
        task_id: String,
        author_key: String,
        count: u32,
        limit: u32,
    },
    SessionPostLimit {
        count: u32,
        limit: u32,
    },
    WakeLimit {
        task_id: String,
        target_key: String,
        wake_count: u32,
        limit: u32,
    },
    ReworkWakeLimit {
        task_id: String,
        target_key: String,
        rework_wake_count: u32,
        limit: u32,
    },
    PingPongLimit {
        task_id: String,
        target_key: String,
        waker_key: String,
        ping_pong_count: u32,
        limit: u32,
    },
}

/// Typed error returned inside `anyhow::Error` when [`create_post`] trips a hard post circuit breaker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardCircuitBreakerError {
    pub reason: BoardBreakerReason,
}

impl BoardCircuitBreakerError {
    #[must_use]
    pub const fn new(reason: BoardBreakerReason) -> Self {
        Self { reason }
    }
}

impl fmt::Display for BoardCircuitBreakerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.reason {
            BoardBreakerReason::TaskPostLimit {
                author_key,
                count,
                limit,
                ..
            } => write!(
                f,
                "任务 {author_key} 公告板发帖已触发熔断 ({count}/{limit})"
            ),
            BoardBreakerReason::SessionPostLimit { count, limit } => {
                write!(f, "会话公告板总发帖数已触发熔断 ({count}/{limit})")
            }
            BoardBreakerReason::WakeLimit {
                target_key,
                wake_count,
                limit,
                ..
            } => write!(
                f,
                "任务 {target_key} 唤醒次数已触发熔断 ({wake_count}/{limit})"
            ),
            BoardBreakerReason::ReworkWakeLimit {
                target_key,
                rework_wake_count,
                limit,
                ..
            } => write!(
                f,
                "任务 {target_key} 返工唤醒次数已触发熔断 ({rework_wake_count}/{limit})"
            ),
            BoardBreakerReason::PingPongLimit {
                target_key,
                waker_key,
                ping_pong_count,
                limit,
                ..
            } => write!(
                f,
                "任务 {waker_key} 与 {target_key} 往返唤醒已触发 A-B 乒乓熔断 ({ping_pong_count}/{limit})"
            ),
        }
    }
}

impl std::error::Error for BoardCircuitBreakerError {}

/// Session board context assembled for a worker prompt or wake turn via [`worker_board_context`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkerBoardContext {
    pub requirement: String,
    pub task_id: String,
    pub task_key: String,
    pub depends_on: Vec<String>,
    pub latest_post_id: i64,
    pub cursor: Option<BoardCursor>,
    pub active_contracts: Vec<BoardPost>,
    pub pinned_posts: Vec<BoardPost>,
    pub upstream_handoffs: Vec<BoardPost>,
    pub unread_mentions: Vec<BoardPost>,
}

/// Runtime board lifecycle events emitted after a database transaction commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardEvent {
    PostCreated {
        root: String,
        post: BoardPost,
    },
    SleepIntentRecorded {
        root: String,
        requirement: String,
        task_id: String,
        cursor: BoardCursor,
    },
    SleepIntentAborted {
        root: String,
        requirement: String,
        task_id: String,
        watermark: i64,
        latest_post_id: i64,
        new_post_ids: Vec<i64>,
    },
    SleepStateCleared {
        root: String,
        requirement: String,
        task_id: String,
    },
    WakeRecorded {
        root: String,
        requirement: String,
        task_id: String,
        waker_key: String,
        rework: bool,
        cursor: BoardCursor,
    },
    CircuitBreakerTripped {
        root: String,
        requirement: String,
        reason: BoardBreakerReason,
    },
}

/// Lightweight runtime hook for board side effects (mention routing, waking sleeping workers,
/// watchdog scheduling). Mounted onto [`State`] via [`RuntimeBoardRouter`].
pub trait BoardEventHook: Send + Sync {
    fn on_board_event(&self, st: &Arc<State>, event: BoardEvent);
}

/// Returns whether `key` refers to the session coordinator (`coordinator` or `@lead` alias).
#[must_use]
pub(crate) fn is_lead_key(key: &str) -> bool {
    key.eq_ignore_ascii_case(COORDINATOR_KEY) || key.eq_ignore_ascii_case(LEAD_ALIAS_KEY)
}

/// Normalizes a single mention or actor key by trimming whitespace and stripping one leading `@`.
///
/// # Errors
/// Returns an error if the non-empty key contains whitespace, control characters, `@`, or exceeds [`MAX_KEY_CHARS`].
pub fn normalize_key(raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let key = trimmed.strip_prefix('@').unwrap_or(trimmed);
    ensure!(
        !key.is_empty()
            && key.chars().count() <= MAX_KEY_CHARS
            && !key
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '@'),
        "无效的公告板标识: {trimmed}"
    );
    if key.eq_ignore_ascii_case(COORDINATOR_KEY) {
        return Ok(Some(COORDINATOR_KEY.to_owned()));
    }
    if key.eq_ignore_ascii_case(LEAD_ALIAS_KEY) {
        return Ok(Some(LEAD_ALIAS_KEY.to_owned()));
    }
    if key.eq_ignore_ascii_case(USER_KEY) {
        return Ok(Some(USER_KEY.to_owned()));
    }
    if key.eq_ignore_ascii_case(ALL_MENTION_KEY) {
        return Ok(Some(ALL_MENTION_KEY.to_owned()));
    }
    Ok(Some(key.to_owned()))
}

/// Normalizes, deduplicates, and filters out self-mentions from a list of mention keys.
///
/// # Errors
/// Returns an error if any entry has invalid syntax or the normalized list exceeds [`MAX_MENTIONS_PER_POST`].
pub fn normalize_mentions(raw: &[String], self_key: Option<&str>) -> Result<Vec<String>> {
    let self_normalized = match self_key {
        Some(key) => normalize_key(key)?,
        None => None,
    };
    let mut out = Vec::with_capacity(raw.len());
    let mut seen = HashSet::with_capacity(raw.len());
    for entry in raw {
        let Some(key) = normalize_key(entry)? else {
            continue;
        };
        if self_normalized.as_deref() == Some(key.as_str()) {
            continue;
        }
        if seen.insert(key.clone()) {
            out.push(key);
        }
    }
    ensure!(
        out.len() <= MAX_MENTIONS_PER_POST,
        "公告板 @提及 数量超过上限 ({MAX_MENTIONS_PER_POST})"
    );
    Ok(out)
}

fn from_sql_err<E: std::error::Error + Send + Sync + 'static>(
    idx: usize,
    ty: rusqlite::types::Type,
    err: E,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(idx, ty, Box::new(err))
}

fn row_to_post(row: &rusqlite::Row<'_>) -> rusqlite::Result<BoardPost> {
    let author_kind_raw: String = row.get(3)?;
    let author_kind = BoardAuthorKind::from_str(&author_kind_raw)
        .map_err(|err| from_sql_err(3, rusqlite::types::Type::Text, err))?;
    let kind_raw: String = row.get(7)?;
    let kind = BoardPostKind::from_str(&kind_raw)
        .map_err(|err| from_sql_err(7, rusqlite::types::Type::Text, err))?;
    let mentions_raw: String = row.get(9)?;
    let mentions: Vec<String> = serde_json::from_str(&mentions_raw)
        .map_err(|err| from_sql_err(9, rusqlite::types::Type::Text, err))?;
    let pinned_raw: i64 = row.get(12)?;
    Ok(BoardPost {
        id: row.get(0)?,
        requirement: row.get(1)?,
        rev: row.get(2)?,
        author_kind,
        author_task_id: row.get(4)?,
        author_key: row.get(5)?,
        author_attempt: row.get(6)?,
        kind,
        body: row.get(8)?,
        mentions,
        reply_to: row.get(10)?,
        supersedes: row.get(11)?,
        pinned: pinned_raw != 0,
        created_at: row.get(13)?,
    })
}

fn row_to_cursor(row: &rusqlite::Row<'_>) -> rusqlite::Result<BoardCursor> {
    let wait_for_raw: String = row.get(5)?;
    let sleep_wait_for: Vec<String> = serde_json::from_str(&wait_for_raw)
        .map_err(|err| from_sql_err(5, rusqlite::types::Type::Text, err))?;
    let wake_raw: i64 = row.get(6)?;
    let rework_raw: i64 = row.get(7)?;
    let ping_pong_raw: i64 = row.get(9)?;
    Ok(BoardCursor {
        requirement: row.get(0)?,
        task_id: row.get(1)?,
        last_read_post_id: row.get(2)?,
        sleep_after_post_id: row.get(3)?,
        sleep_reason: row.get(4)?,
        sleep_wait_for,
        wake_count: u32::try_from(wake_raw)
            .map_err(|err| from_sql_err(6, rusqlite::types::Type::Integer, err))?,
        rework_wake_count: u32::try_from(rework_raw)
            .map_err(|err| from_sql_err(7, rusqlite::types::Type::Integer, err))?,
        last_waker_key: row.get(8)?,
        ping_pong_count: u32::try_from(ping_pong_raw)
            .map_err(|err| from_sql_err(9, rusqlite::types::Type::Integer, err))?,
        updated_at: row.get(10)?,
    })
}

fn extract_depends_on(definition: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<Value>(definition) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut deps = Vec::new();
    for raw in parsed["dependsOn"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if let Ok(Some(key)) = normalize_key(raw)
            && seen.insert(key.clone())
        {
            deps.push(key);
        }
    }
    deps
}

fn load_task_meta(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<(String, String, Option<String>, String)> {
    db.query_row(
        "SELECT plan_key, state, current_attempt, definition
         FROM tasks WHERE id = ?1 AND requirement = ?2",
        params![task_id, requirement],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()?
    .context("任务不存在或不属于当前会话")
}

/// Returns the latest `board_posts.id` in `requirement`, or `0` if the session board is empty.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn latest_post_id(db: &Connection, requirement: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(id), 0) FROM board_posts WHERE requirement = ?1",
        [requirement],
        |r| r.get(0),
    )?)
}

/// Fetches the `board_cursors` row for `(requirement, task_id)`, if present.
///
/// # Errors
/// Returns an error if the SQLite query or row deserialization fails.
pub fn cursor(db: &Connection, requirement: &str, task_id: &str) -> Result<Option<BoardCursor>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT {BOARD_CURSOR_COLUMNS} FROM board_cursors WHERE requirement = ?1 AND task_id = ?2"
            ),
            params![requirement, task_id],
            row_to_cursor,
        )
        .optional()?)
}

/// Lists all `board_cursors` rows for `requirement`, ordered by `task_id`.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn list_cursors(db: &Connection, requirement: &str) -> Result<Vec<BoardCursor>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_CURSOR_COLUMNS} FROM board_cursors WHERE requirement = ?1 ORDER BY task_id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_cursor)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Lists every post in `requirement` (including superseded posts) ordered by ascending `id`.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn list_all_posts(db: &Connection, requirement: &str) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS} FROM board_posts p WHERE p.requirement = ?1 ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn advance_read_cursor(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    post_id: i64,
) -> Result<i64> {
    let updated_at = now();
    let last_read: i64 = db.query_row(
        "INSERT INTO board_cursors(requirement, task_id, last_read_post_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             last_read_post_id = max(board_cursors.last_read_post_id, excluded.last_read_post_id),
             updated_at = excluded.updated_at
         RETURNING last_read_post_id",
        params![requirement, task_id, post_id, updated_at],
        |r| r.get(0),
    )?;
    Ok(last_read)
}

/// Validates input, normalizes mentions, enforces worker post circuit breakers, and inserts a post.
///
/// # Errors
/// Returns an error if the session/task/references are invalid, validation fails, or a hard post
/// circuit breaker trips (downcastable to [`BoardCircuitBreakerError`]).
pub fn create_post(
    db: &Connection,
    input: &BoardPostInput,
    limits: &BoardCircuitLimits,
) -> Result<BoardPost> {
    let session_rev: i64 = db
        .query_row(
            "SELECT rev FROM sessions WHERE id = ?1",
            [&input.requirement],
            |r| r.get(0),
        )
        .optional()?
        .context("会话不存在")?;
    let rev = input.rev.unwrap_or(session_rev);
    ensure!(rev >= 0, "无效的会话版本号");

    let (author_task_id, author_key, author_attempt) = match input.author_kind {
        BoardAuthorKind::Worker => {
            let task_id = input
                .author_task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("worker 发帖必须指定 authorTaskId")?
                .to_owned();
            let (plan_key, _state, current_attempt, _def) =
                load_task_meta(db, &input.requirement, &task_id)?;
            let expected_key = normalize_key(&plan_key)?.context("任务标识无效")?;
            let author_key = match normalize_key(&input.author_key)? {
                Some(provided) => {
                    ensure!(
                        provided == expected_key,
                        "worker authorKey ({provided}) 与任务标识 ({expected_key}) 不匹配"
                    );
                    provided
                }
                None => expected_key,
            };
            let attempt = input
                .author_attempt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or(current_attempt);
            (Some(task_id), author_key, attempt)
        }
        BoardAuthorKind::Coordinator | BoardAuthorKind::User | BoardAuthorKind::System => {
            ensure!(
                input
                    .author_task_id
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty),
                "非 worker 发帖不能指定 authorTaskId"
            );
            let author_key = match normalize_key(&input.author_key)? {
                Some(provided) => provided,
                None => input.author_kind.default_key().to_owned(),
            };
            let attempt = input
                .author_attempt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            (None, author_key, attempt)
        }
    };

    let body = input.body.trim();
    ensure!(!body.is_empty(), "公告板帖子内容不能为空");
    ensure!(
        body.chars().count() <= MAX_POST_BODY_CHARS,
        "公告板帖子内容超过字数上限 ({MAX_POST_BODY_CHARS})"
    );

    let mentions = normalize_mentions(&input.mentions, Some(&author_key))?;

    if let Some(reply_to) = input.reply_to {
        ensure!(reply_to > 0, "无效的 replyTo 帖子编号");
        ensure!(
            db.prepare_cached("SELECT 1 FROM board_posts WHERE id = ?1 AND requirement = ?2")?
                .exists(params![reply_to, &input.requirement])?,
            "回复的目标帖子不存在或不属于当前会话"
        );
    }

    if let Some(supersedes) = input.supersedes {
        ensure!(supersedes > 0, "无效的 supersedes 帖子编号");
        ensure!(
            db.prepare_cached("SELECT 1 FROM board_posts WHERE id = ?1 AND requirement = ?2")?
                .exists(params![supersedes, &input.requirement])?,
            "替代的目标帖子不存在或不属于当前会话"
        );
    }

    if input.author_kind == BoardAuthorKind::Worker {
        let task_id = author_task_id
            .as_deref()
            .expect("worker posts always carry author_task_id");
        let task_posts: i64 = db.query_row(
            "SELECT count(*) FROM board_posts WHERE requirement = ?1 AND author_task_id = ?2",
            params![&input.requirement, task_id],
            |r| r.get(0),
        )?;
        if task_posts >= i64::from(limits.max_posts_per_task) {
            return Err(BoardCircuitBreakerError::new(BoardBreakerReason::TaskPostLimit {
                task_id: task_id.to_owned(),
                author_key,
                count: u32::try_from(task_posts).unwrap_or(u32::MAX),
                limit: limits.max_posts_per_task,
            })
            .into());
        }
        let session_posts: i64 = db.query_row(
            "SELECT count(*) FROM board_posts WHERE requirement = ?1",
            [&input.requirement],
            |r| r.get(0),
        )?;
        if session_posts >= i64::from(limits.max_posts_per_session) {
            return Err(BoardCircuitBreakerError::new(BoardBreakerReason::SessionPostLimit {
                count: u32::try_from(session_posts).unwrap_or(u32::MAX),
                limit: limits.max_posts_per_session,
            })
            .into());
        }
    }

    let created_at = now();
    let mentions_json = serde_json::to_string(&mentions)?;
    let pinned_int = i64::from(input.pinned);
    let id: i64 = db.query_row(
        "INSERT INTO board_posts(
            requirement, rev, author_kind, author_task_id, author_key, author_attempt,
            kind, body, mentions, reply_to, supersedes, pinned, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         RETURNING id",
        params![
            &input.requirement,
            rev,
            input.author_kind.as_str(),
            author_task_id.as_deref(),
            &author_key,
            author_attempt.as_deref(),
            input.kind.as_str(),
            body,
            mentions_json,
            input.reply_to,
            input.supersedes,
            pinned_int,
            created_at,
        ],
        |r| r.get(0),
    )?;

    Ok(BoardPost {
        id,
        requirement: input.requirement.clone(),
        rev,
        author_kind: input.author_kind,
        author_task_id,
        author_key,
        author_attempt,
        kind: input.kind,
        body: body.to_owned(),
        mentions,
        reply_to: input.reply_to,
        supersedes: input.supersedes,
        pinned: input.pinned,
        created_at,
    })
}

/// Queries posts from `requirement` with optional cursor incremental reading and filters.
///
/// # Errors
/// Returns an error if query parameters are invalid or SQLite access fails.
pub fn read_posts(
    db: &Connection,
    requirement: &str,
    query: &BoardReadQuery,
) -> Result<BoardReadResult> {
    let cursor_task_id = query
        .cursor_task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    ensure!(
        !query.advance_cursor || cursor_task_id.is_some(),
        "更新公告板读游标需要指定 cursorTaskId"
    );

    let existing_cursor_id = match cursor_task_id {
        Some(task_id) => cursor(db, requirement, task_id)?.map(|c| c.last_read_post_id),
        None => None,
    };
    let effective_after_id = match query.after_id {
        Some(id) => {
            ensure!(id >= 0, "无效的 afterId");
            Some(id)
        }
        None => existing_cursor_id,
    };

    let limit = query
        .limit
        .unwrap_or(DEFAULT_READ_LIMIT)
        .clamp(1, MAX_READ_LIMIT);

    let mut sql = format!("SELECT {BOARD_POST_COLUMNS} FROM board_posts p WHERE p.requirement = ?");
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(requirement.to_owned())];

    if let Some(after_id) = effective_after_id {
        sql.push_str(" AND p.id > ?");
        values.push(SqlValue::Integer(after_id));
    }

    if !query.kinds.is_empty() {
        let mut unique_kinds = Vec::with_capacity(query.kinds.len());
        for &kind in &query.kinds {
            if !unique_kinds.contains(&kind) {
                unique_kinds.push(kind);
            }
        }
        sql.push_str(" AND p.kind IN (");
        for (idx, kind) in unique_kinds.iter().enumerate() {
            if idx > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(SqlValue::Text(kind.as_str().to_owned()));
        }
        sql.push(')');
    }

    if let Some(raw_author) = query.author_key.as_deref()
        && let Some(author_key) = normalize_key(raw_author)?
    {
        sql.push_str(" AND p.author_key = ?");
        values.push(SqlValue::Text(author_key));
    }

    if let Some(raw_mention) = query.mention.as_deref()
        && let Some(mention) = normalize_key(raw_mention)?
    {
        sql.push_str(" AND EXISTS(SELECT 1 FROM json_each(p.mentions) m WHERE m.value = ?)");
        values.push(SqlValue::Text(mention));
    }

    if let Some(reply_to) = query.reply_to {
        ensure!(reply_to > 0, "无效的 replyTo");
        sql.push_str(" AND p.reply_to = ?");
        values.push(SqlValue::Integer(reply_to));
    }

    if query.pinned_only {
        sql.push_str(" AND p.pinned = 1");
    }

    if !query.include_superseded {
        sql.push_str(
            " AND NOT EXISTS(SELECT 1 FROM board_posts newer \
              WHERE newer.requirement = p.requirement AND newer.supersedes = p.id)",
        );
    }

    sql.push_str(" ORDER BY p.id ASC LIMIT ?");
    values.push(SqlValue::Integer((limit + 1) as i64));

    let mut stmt = db.prepare(&sql)?;
    let mut posts = stmt
        .query_map(params_from_iter(values), row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let has_more = posts.len() > limit;
    if has_more {
        posts.truncate(limit);
    }

    let latest = latest_post_id(db, requirement)?;
    let cursor_post_id = if let Some(task_id) = cursor_task_id {
        if query.advance_cursor {
            let target_id = posts
                .last()
                .map(|p| p.id)
                .unwrap_or_else(|| effective_after_id.unwrap_or(0));
            Some(advance_read_cursor(db, requirement, task_id, target_id)?)
        } else {
            Some(existing_cursor_id.unwrap_or(0))
        }
    } else {
        None
    };

    Ok(BoardReadResult {
        posts,
        latest_post_id: latest,
        cursor_post_id,
        has_more,
    })
}

/// Returns all non-superseded `contract` posts in `requirement`, ordered chronologically.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn active_contracts(db: &Connection, requirement: &str) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.kind = 'contract'
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn active_pinned_posts(db: &Connection, requirement: &str) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.pinned = 1
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map([requirement], row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn active_upstream_handoffs(
    db: &Connection,
    requirement: &str,
    depends_on: &[String],
) -> Result<Vec<BoardPost>> {
    if depends_on.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?
           AND p.kind = 'handoff'
           AND p.author_key IN ("
    );
    let mut values = Vec::with_capacity(depends_on.len() + 1);
    values.push(SqlValue::Text(requirement.to_owned()));
    for (idx, dep) in depends_on.iter().enumerate() {
        if idx > 0 {
            sql.push(',');
        }
        sql.push('?');
        values.push(SqlValue::Text(dep.clone()));
    }
    sql.push_str(
        ")
           AND (
               p.author_task_id IS NULL
               OR EXISTS(
                   SELECT 1 FROM tasks t
                   WHERE t.id = p.author_task_id
                     AND t.requirement = p.requirement
                     AND t.enabled = 1
               )
           )
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.id ASC",
    );
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(values), row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn unread_mentions_for_task(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    task_key: &str,
    after_post_id: i64,
) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.id > ?2
           AND (p.author_task_id IS NULL OR p.author_task_id != ?3)
           AND p.author_key != ?4
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
           AND (
               EXISTS(SELECT 1 FROM json_each(p.mentions) m WHERE m.value = ?4)
               OR (
                   p.reply_to IS NOT NULL
                   AND EXISTS(
                       SELECT 1 FROM board_posts parent
                       WHERE parent.id = p.reply_to
                         AND parent.requirement = p.requirement
                         AND (parent.author_task_id = ?3 OR parent.author_key = ?4)
                   )
               )
           )
         ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map(params![requirement, after_post_id, task_id, task_key], row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Assembles active contracts, pinned posts, upstream dependency handoffs, and unread mentions for a task.
///
/// # Errors
/// Returns an error if the task does not exist in `requirement` or SQLite queries fail.
pub fn worker_board_context(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<WorkerBoardContext> {
    let (plan_key, _state, _attempt, definition) = load_task_meta(db, requirement, task_id)?;
    let task_key = normalize_key(&plan_key)?.context("任务标识无效")?;
    let depends_on = extract_depends_on(&definition);
    let task_cursor = cursor(db, requirement, task_id)?;
    let last_read = task_cursor.as_ref().map_or(0, |c| c.last_read_post_id);
    let latest = latest_post_id(db, requirement)?;

    let contracts = active_contracts(db, requirement)?;
    let pinned = active_pinned_posts(db, requirement)?;
    let handoffs = active_upstream_handoffs(db, requirement, &depends_on)?;
    let unread = unread_mentions_for_task(db, requirement, task_id, &task_key, last_read)?;

    Ok(WorkerBoardContext {
        requirement: requirement.to_owned(),
        task_id: task_id.to_owned(),
        task_key,
        depends_on,
        latest_post_id: latest,
        cursor: task_cursor,
        active_contracts: contracts,
        pinned_posts: pinned,
        upstream_handoffs: handoffs,
        unread_mentions: unread,
    })
}

fn relevant_posts_after_watermark(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    task_key: &str,
    watermark: i64,
    wait_for: &[String],
    depends_on: &[String],
) -> Result<Vec<BoardPost>> {
    let mut sql = format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?
           AND p.id > ?
           AND (p.author_task_id IS NULL OR p.author_task_id != ?)
           AND p.author_key != ?
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
           AND (
               EXISTS(SELECT 1 FROM json_each(p.mentions) m WHERE m.value = ?)
               OR (
                   p.reply_to IS NOT NULL
                   AND EXISTS(
                       SELECT 1 FROM board_posts parent
                       WHERE parent.id = p.reply_to
                         AND parent.requirement = p.requirement
                         AND (parent.author_task_id = ? OR parent.author_key = ?)
                   )
               )
               OR p.kind IN ('contract', 'decision')
               OR p.pinned = 1"
    );
    let mut values: Vec<SqlValue> = vec![
        SqlValue::Text(requirement.to_owned()),
        SqlValue::Integer(watermark),
        SqlValue::Text(task_id.to_owned()),
        SqlValue::Text(task_key.to_owned()),
        SqlValue::Text(task_key.to_owned()),
        SqlValue::Text(task_id.to_owned()),
        SqlValue::Text(task_key.to_owned()),
    ];

    if !wait_for.is_empty() {
        let mut expanded: Vec<&str> = Vec::with_capacity(wait_for.len() + 1);
        for key in wait_for {
            if !expanded.contains(&key.as_str()) {
                expanded.push(key.as_str());
            }
            if key.eq_ignore_ascii_case(LEAD_ALIAS_KEY) && !expanded.contains(&COORDINATOR_KEY) {
                expanded.push(COORDINATOR_KEY);
            }
        }
        sql.push_str(" OR p.author_key IN (");
        for (idx, key) in expanded.iter().enumerate() {
            if idx > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(SqlValue::Text((*key).to_owned()));
        }
        sql.push(')');
    }

    if !depends_on.is_empty() {
        sql.push_str(
            " OR (p.kind = 'handoff' AND (p.author_task_id IS NULL OR EXISTS(\
             SELECT 1 FROM tasks t WHERE t.id = p.author_task_id \
             AND t.requirement = p.requirement AND t.enabled = 1)) AND p.author_key IN (",
        );
        for (idx, dep) in depends_on.iter().enumerate() {
            if idx > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(SqlValue::Text(dep.clone()));
        }
        sql.push_str("))");
    }

    sql.push_str(") ORDER BY p.id ASC");

    let mut stmt = db.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(values), row_to_post)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Atomically checks for missed relevant posts after the watermark and records sleep intent if none arrived.
///
/// # Errors
/// Returns an error if the task does not exist, inputs are invalid, or SQLite operations fail.
pub fn record_sleep_intent(
    db: &Connection,
    input: &BoardSleepInput,
) -> Result<BoardSleepOutcome> {
    let (plan_key, _state, _attempt, definition) =
        load_task_meta(db, &input.requirement, &input.task_id)?;
    let task_key = normalize_key(&plan_key)?.context("任务标识无效")?;
    let depends_on = extract_depends_on(&definition);

    let reason = input.reason.trim();
    ensure!(!reason.is_empty(), "休眠原因不能为空");
    ensure!(
        reason.chars().count() <= MAX_SLEEP_REASON_CHARS,
        "休眠原因超过字数上限 ({MAX_SLEEP_REASON_CHARS})"
    );
    let wait_for = normalize_mentions(&input.wait_for, Some(&task_key))?;

    let existing = cursor(db, &input.requirement, &input.task_id)?;
    let watermark = input
        .after_post_id
        .unwrap_or_else(|| existing.as_ref().map_or(0, |c| c.last_read_post_id));
    ensure!(watermark >= 0, "无效的公告板水位线");

    let new_posts = relevant_posts_after_watermark(
        db,
        &input.requirement,
        &input.task_id,
        &task_key,
        watermark,
        &wait_for,
        &depends_on,
    )?;
    if !new_posts.is_empty() {
        let latest = latest_post_id(db, &input.requirement)?;
        let current_cursor = if existing.as_ref().is_some_and(BoardCursor::is_sleeping) {
            clear_sleep_state(db, &input.requirement, &input.task_id)?
        } else {
            existing
        };
        return Ok(BoardSleepOutcome::AbortedNewPosts {
            watermark,
            latest_post_id: latest,
            new_posts,
            cursor: current_cursor,
        });
    }

    let updated_at = now();
    let wait_for_json = serde_json::to_string(&wait_for)?;
    db.execute(
        "INSERT INTO board_cursors(
            requirement, task_id, last_read_post_id,
            sleep_after_post_id, sleep_reason, sleep_wait_for, updated_at
         ) VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             sleep_after_post_id = excluded.sleep_after_post_id,
             sleep_reason = excluded.sleep_reason,
             sleep_wait_for = excluded.sleep_wait_for,
             updated_at = excluded.updated_at",
        params![
            &input.requirement,
            &input.task_id,
            watermark,
            reason,
            wait_for_json,
            updated_at,
        ],
    )?;

    let saved = cursor(db, &input.requirement, &input.task_id)?
        .expect("cursor row exists immediately after upsert");
    Ok(BoardSleepOutcome::Sleeping { cursor: saved })
}

fn find_waker_cursor(
    db: &Connection,
    requirement: &str,
    waker_task_id: Option<&str>,
    waker_key: &str,
) -> Result<Option<BoardCursor>> {
    if let Some(task_id) = waker_task_id.map(str::trim).filter(|s| !s.is_empty()) {
        return cursor(db, requirement, task_id);
    }
    let resolved_task_id: Option<String> = db
        .query_row(
            "SELECT id FROM tasks
             WHERE requirement = ?1 AND plan_key = ?2
             ORDER BY enabled DESC, ordinal DESC, rowid DESC
             LIMIT 1",
            params![requirement, waker_key],
            |r| r.get(0),
        )
        .optional()?;
    match resolved_task_id {
        Some(task_id) => cursor(db, requirement, &task_id),
        None => Ok(None),
    }
}

/// Evaluates self-mention ignore and wake/rework/A-B ping-pong hard circuit breakers, atomically
/// updating `board_cursors` and clearing sleep intent when the wake is permitted.
///
/// # Errors
/// Returns an error if the target task does not exist, waker key is invalid, or SQLite fails.
pub fn check_and_record_wake(
    db: &Connection,
    input: &BoardWakeInput,
    limits: &BoardCircuitLimits,
) -> Result<BoardWakeOutcome> {
    let (target_plan_key, target_state, _attempt, _def) =
        load_task_meta(db, &input.requirement, &input.target_task_id)?;
    let target_key = normalize_key(&target_plan_key)?.context("目标任务标识无效")?;
    let is_rework = input.rework || target_state == "artifact_ready";

    let waker_task_id = input
        .waker_task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let waker_key = match normalize_key(&input.waker_key)? {
        Some(key) => key,
        None => match (input.waker_kind, waker_task_id) {
            (BoardAuthorKind::Worker, Some(wid)) => {
                let (plan_key, _, _, _) = load_task_meta(db, &input.requirement, wid)?;
                normalize_key(&plan_key)?.context("唤醒来源任务标识无效")?
            }
            (BoardAuthorKind::Worker, None) => anyhow::bail!("worker 唤醒必须指定 wakerKey 或 wakerTaskId"),
            (kind, _) => kind.default_key().to_owned(),
        },
    };

    if waker_task_id == Some(input.target_task_id.as_str()) || waker_key == target_key {
        return Ok(BoardWakeOutcome::IgnoredSelfMention);
    }

    let existing_target = cursor(db, &input.requirement, &input.target_task_id)?;
    let current_wakes = existing_target.as_ref().map_or(0, |c| c.wake_count);
    let current_rework_wakes = existing_target.as_ref().map_or(0, |c| c.rework_wake_count);
    let target_ping_pong = existing_target.as_ref().map_or(0, |c| c.ping_pong_count);

    if current_wakes >= limits.max_wakes_per_task {
        return Ok(BoardWakeOutcome::Tripped {
            reason: BoardBreakerReason::WakeLimit {
                task_id: input.target_task_id.clone(),
                target_key,
                wake_count: current_wakes,
                limit: limits.max_wakes_per_task,
            },
            cursor: existing_target,
        });
    }

    if is_rework && current_rework_wakes >= limits.max_rework_wakes_per_task {
        return Ok(BoardWakeOutcome::Tripped {
            reason: BoardBreakerReason::ReworkWakeLimit {
                task_id: input.target_task_id.clone(),
                target_key,
                rework_wake_count: current_rework_wakes,
                limit: limits.max_rework_wakes_per_task,
            },
            cursor: existing_target,
        });
    }

    let next_ping_pong = if input.waker_kind == BoardAuthorKind::Worker {
        let waker_cursor =
            find_waker_cursor(db, &input.requirement, waker_task_id, &waker_key)?;
        let is_reciprocal = waker_cursor
            .as_ref()
            .and_then(|c| c.last_waker_key.as_deref())
            == Some(target_key.as_str());
        if is_reciprocal {
            let waker_pp = waker_cursor.as_ref().map_or(0, |c| c.ping_pong_count);
            let prev_pp = target_ping_pong.max(waker_pp);
            if prev_pp >= limits.max_ping_pong_rounds {
                return Ok(BoardWakeOutcome::Tripped {
                    reason: BoardBreakerReason::PingPongLimit {
                        task_id: input.target_task_id.clone(),
                        target_key,
                        waker_key,
                        ping_pong_count: prev_pp,
                        limit: limits.max_ping_pong_rounds,
                    },
                    cursor: existing_target,
                });
            }
            prev_pp.saturating_add(1)
        } else {
            0
        }
    } else {
        0
    };

    let updated_at = now();
    let rework_delta = i64::from(is_rework);
    db.execute(
        "INSERT INTO board_cursors(
            requirement, task_id, last_read_post_id,
            sleep_after_post_id, sleep_reason, sleep_wait_for,
            wake_count, rework_wake_count, last_waker_key, ping_pong_count, updated_at
         ) VALUES (?1, ?2, 0, NULL, NULL, '[]', 1, ?3, ?4, ?5, ?6)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             sleep_after_post_id = NULL,
             sleep_reason = NULL,
             sleep_wait_for = '[]',
             wake_count = board_cursors.wake_count + 1,
             rework_wake_count = board_cursors.rework_wake_count + excluded.rework_wake_count,
             last_waker_key = excluded.last_waker_key,
             ping_pong_count = excluded.ping_pong_count,
             updated_at = excluded.updated_at",
        params![
            &input.requirement,
            &input.target_task_id,
            rework_delta,
            &waker_key,
            i64::from(next_ping_pong),
            updated_at,
        ],
    )?;

    let saved = cursor(db, &input.requirement, &input.target_task_id)?
        .expect("cursor row exists immediately after wake upsert");
    Ok(BoardWakeOutcome::Allowed {
        cursor: saved,
        rework: is_rework,
        ping_pong_count: next_ping_pong,
    })
}

/// Clears sleep intent fields on `(requirement, task_id)` while preserving read cursor and breaker counters.
///
/// # Errors
/// Returns an error if SQLite update or cursor lookup fails.
pub fn clear_sleep_state(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<Option<BoardCursor>> {
    let updated_at = now();
    db.execute(
        "UPDATE board_cursors
         SET sleep_after_post_id = NULL,
             sleep_reason = NULL,
             sleep_wait_for = '[]',
             updated_at = ?3
         WHERE requirement = ?1 AND task_id = ?2",
        params![requirement, task_id, updated_at],
    )?;
    cursor(db, requirement, task_id)
}

/// Result of atomically re-validating a worker's sleep watermark before committing `state='sleeping'`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SleepCommitCheck {
    /// No relevant posts arrived after `sleep_after_post_id`; task may safely enter `sleeping`.
    Confirmed(BoardCursor),
    /// Sleep intent was already cleared or invalidated by newer relevant posts; task should resume.
    Aborted,
}

/// Atomically re-checks a task's `sleep_after_post_id` watermark before committing `sleeping`.
/// Clears sleep state if relevant newer posts arrived to guarantee zero lost wakeups.
///
/// # Errors
/// Returns an error if the task does not exist or SQLite queries fail.
pub(crate) fn verify_sleep_before_commit(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<SleepCommitCheck> {
    let Some(existing) = cursor(db, requirement, task_id)? else {
        return Ok(SleepCommitCheck::Aborted);
    };
    let Some(watermark) = existing.sleep_after_post_id else {
        return Ok(SleepCommitCheck::Aborted);
    };
    let (plan_key, _state, _attempt, definition) = load_task_meta(db, requirement, task_id)?;
    let task_key = normalize_key(&plan_key)?.context("任务标识无效")?;
    let depends_on = extract_depends_on(&definition);
    let missed = relevant_posts_after_watermark(
        db,
        requirement,
        task_id,
        &task_key,
        watermark,
        &existing.sleep_wait_for,
        &depends_on,
    )?;
    if !missed.is_empty() {
        clear_sleep_state(db, requirement, task_id)?;
        return Ok(SleepCommitCheck::Aborted);
    }
    Ok(SleepCommitCheck::Confirmed(existing))
}

/// Updates `board_posts.pinned` for a post within `requirement` and returns the updated row.
///
/// # Errors
/// Returns an error if `post_id` is invalid, the post does not exist in `requirement`, or SQLite fails.
pub fn set_post_pinned(
    db: &Connection,
    requirement: &str,
    post_id: i64,
    pinned: bool,
) -> Result<BoardPost> {
    ensure!(post_id > 0, "无效的公告板帖子编号");
    let changed = db.execute(
        "UPDATE board_posts SET pinned = ?1 WHERE id = ?2 AND requirement = ?3",
        params![i64::from(pinned), post_id, requirement],
    )?;
    ensure!(changed == 1, "公告板帖子不存在或不属于当前会话");
    db.query_row(
        &format!(
            "SELECT {BOARD_POST_COLUMNS} FROM board_posts p WHERE p.id = ?1 AND p.requirement = ?2"
        ),
        params![post_id, requirement],
        row_to_post,
    )
    .map_err(Into::into)
}

/// Lists non-superseded posts strictly newer than `after_post_id` that should be pushed live to
/// a running worker (`@<task_key>`, `@all`, or direct replies to this worker's posts).
///
/// # Errors
/// Returns an error if SQLite queries fail.
pub(crate) fn live_mentions_after(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    task_key: &str,
    after_post_id: i64,
) -> Result<Vec<BoardPost>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {BOARD_POST_COLUMNS}
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.id > ?2
           AND (p.author_task_id IS NULL OR p.author_task_id != ?3)
           AND p.author_key != ?4
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
           AND (
               EXISTS(
                   SELECT 1 FROM json_each(p.mentions) m
                   WHERE m.value = ?4 OR m.value = ?5
               )
               OR (
                   p.reply_to IS NOT NULL
                   AND EXISTS(
                       SELECT 1 FROM board_posts parent
                       WHERE parent.id = p.reply_to
                         AND parent.requirement = p.requirement
                         AND (parent.author_task_id = ?3 OR parent.author_key = ?4)
                   )
               )
           )
         ORDER BY p.id ASC"
    ))?;
    let rows = stmt
        .query_map(
            params![requirement, after_post_id, task_id, task_key, ALL_MENTION_KEY],
            row_to_post,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Records that live board mentions up to `post_id` were appended to a running worker, advancing
/// its read watermark and clearing any older sleep intent superseded by `post_id`.
///
/// # Errors
/// Returns an error if SQLite upsert fails.
pub(crate) fn mark_live_mentions_delivered(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    post_id: i64,
) -> Result<i64> {
    let updated_at = now();
    let last_read: i64 = db.query_row(
        "INSERT INTO board_cursors(requirement, task_id, last_read_post_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             last_read_post_id = max(board_cursors.last_read_post_id, excluded.last_read_post_id),
             sleep_after_post_id = CASE
                 WHEN board_cursors.sleep_after_post_id IS NOT NULL
                      AND board_cursors.sleep_after_post_id < excluded.last_read_post_id
                 THEN NULL
                 ELSE board_cursors.sleep_after_post_id
             END,
             sleep_reason = CASE
                 WHEN board_cursors.sleep_after_post_id IS NOT NULL
                      AND board_cursors.sleep_after_post_id < excluded.last_read_post_id
                 THEN NULL
                 ELSE board_cursors.sleep_reason
             END,
             sleep_wait_for = CASE
                 WHEN board_cursors.sleep_after_post_id IS NOT NULL
                      AND board_cursors.sleep_after_post_id < excluded.last_read_post_id
                 THEN '[]'
                 ELSE board_cursors.sleep_wait_for
             END,
             updated_at = excluded.updated_at
         RETURNING last_read_post_id",
        params![requirement, task_id, post_id, updated_at],
        |r| r.get(0),
    )?;
    Ok(last_read)
}

/// Returns whether `(requirement, task_id, attempt)` already published a `handoff` post.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub(crate) fn has_attempt_handoff_post(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    attempt: &str,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM board_posts
             WHERE requirement = ?1
               AND author_task_id = ?2
               AND author_attempt = ?3
               AND kind = 'handoff'
         )",
        params![requirement, task_id, attempt],
        |r| r.get(0),
    )?)
}

fn latest_active_task_handoff_id(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT p.id FROM board_posts p
             WHERE p.requirement = ?1
               AND p.author_task_id = ?2
               AND p.kind = 'handoff'
               AND NOT EXISTS(
                   SELECT 1 FROM board_posts newer
                   WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
               )
             ORDER BY p.id DESC LIMIT 1",
            params![requirement, task_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Publishes an automatic completion `handoff` post on behalf of a worker attempt when the worker
/// did not publish one itself, superseding any earlier active handoff from the same task.
/// Bypasses worker post circuit-breaker counts so completed work is never dropped.
///
/// # Errors
/// Returns an error if the task/session does not exist or SQLite insert fails.
pub(crate) fn create_auto_handoff_post(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    attempt: &str,
    body: String,
) -> Result<BoardPost> {
    let supersedes = latest_active_task_handoff_id(db, requirement, task_id)?;
    let unlimited = BoardCircuitLimits {
        max_posts_per_task: u32::MAX,
        max_posts_per_session: u32::MAX,
        ..BoardCircuitLimits::default()
    };
    create_post(
        db,
        &BoardPostInput {
            requirement: requirement.to_owned(),
            rev: None,
            author_kind: BoardAuthorKind::Worker,
            author_task_id: Some(task_id.to_owned()),
            author_key: String::new(),
            author_attempt: Some(attempt.to_owned()),
            kind: BoardPostKind::Handoff,
            body,
            mentions: Vec::new(),
            reply_to: None,
            supersedes,
            pinned: false,
        },
        &unlimited,
    )
}

/// Clears sleep intent and resets ping-pong streak when a human manually wakes a task.
///
/// # Errors
/// Returns an error if SQLite upsert fails.
pub(crate) fn record_manual_wake(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<BoardCursor> {
    let updated_at = now();
    db.execute(
        "INSERT INTO board_cursors(
            requirement, task_id, last_read_post_id,
            sleep_after_post_id, sleep_reason, sleep_wait_for,
            wake_count, rework_wake_count, last_waker_key, ping_pong_count, updated_at
         ) VALUES (?1, ?2, 0, NULL, NULL, '[]', 0, 0, ?3, 0, ?4)
         ON CONFLICT(requirement, task_id) DO UPDATE SET
             sleep_after_post_id = NULL,
             sleep_reason = NULL,
             sleep_wait_for = '[]',
             last_waker_key = excluded.last_waker_key,
             ping_pong_count = 0,
             updated_at = excluded.updated_at",
        params![requirement, task_id, USER_KEY, updated_at],
    )?;
    cursor(db, requirement, task_id)?
        .context("更新人工唤醒游标后记录缺失")
}

/// Wakes any `sleeping` tasks in `requirement` whose `dependsOn` are now all `artifact_ready`
/// and whose `sleep_after_post_id` watermark already has missed relevant posts (for example,
/// when a mention or upstream handoff arrived while the dependency was still running).
///
/// # Errors
/// Returns an error if SQLite queries or wake updates fail.
pub(crate) fn wake_unblocked_sleeping_tasks(
    db: &Connection,
    root: &str,
    requirement: &str,
    limits: &BoardCircuitLimits,
) -> Result<(Vec<BoardEvent>, Vec<BoardBreakerReason>)> {
    let mut stmt = db.prepare_cached(
        "SELECT id, plan_key, definition
         FROM tasks
         WHERE requirement = ?1 AND enabled = 1 AND state = 'sleeping'
         ORDER BY ordinal, rowid",
    )?;
    let sleeping: Vec<(String, String, String)> = stmt
        .query_map([requirement], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut wake_events = Vec::new();
    let mut breaker_trips = Vec::new();
    for (task_id, plan_key, definition) in sleeping {
        let Some(task_key) = normalize_key(&plan_key)? else {
            continue;
        };
        let depends_on = extract_depends_on(&definition);
        if !deps_ready_in_db(db, requirement, &depends_on)? {
            continue;
        }
        let Some(cur) = cursor(db, requirement, &task_id)? else {
            continue;
        };
        let Some(watermark) = cur.sleep_after_post_id else {
            continue;
        };
        let missed = relevant_posts_after_watermark(
            db,
            requirement,
            &task_id,
            &task_key,
            watermark,
            &cur.sleep_wait_for,
            &depends_on,
        )?;
        let Some(trigger_post) = missed.last() else {
            continue;
        };
        match check_and_record_wake(
            db,
            &BoardWakeInput {
                requirement: requirement.to_owned(),
                target_task_id: task_id.clone(),
                waker_kind: trigger_post.author_kind,
                waker_task_id: trigger_post.author_task_id.clone(),
                waker_key: trigger_post.author_key.clone(),
                rework: false,
            },
            limits,
        )? {
            BoardWakeOutcome::IgnoredSelfMention => {}
            BoardWakeOutcome::Allowed { cursor, rework, .. } => {
                let updated = db.execute(
                    "UPDATE tasks SET state = 'waiting', stage = '等待公告板唤醒', error = NULL
                     WHERE id = ?1 AND state = 'sleeping'",
                    [&task_id],
                )?;
                if updated == 1 {
                    wake_events.push(BoardEvent::WakeRecorded {
                        root: root.to_owned(),
                        requirement: requirement.to_owned(),
                        task_id,
                        waker_key: trigger_post.author_key.clone(),
                        rework,
                        cursor,
                    });
                }
            }
            BoardWakeOutcome::Tripped { reason, .. } => {
                breaker_trips.push(reason);
            }
        }
    }
    Ok((wake_events, breaker_trips))
}

/// Checks whether all `depends_on` task keys in `requirement` are currently enabled and `artifact_ready`.
///
/// # Errors
/// Returns an error if SQLite queries fail.
pub(crate) fn deps_ready_in_db(
    db: &Connection,
    requirement: &str,
    depends_on: &[String],
) -> Result<bool> {
    let mut stmt = db.prepare_cached(
        "SELECT EXISTS(
             SELECT 1 FROM tasks
             WHERE requirement = ?1 AND enabled = 1 AND plan_key = ?2 AND state = 'artifact_ready'
         )",
    )?;
    for dep in depends_on {
        let ready: bool = stmt.query_row(params![requirement, dep], |r| r.get(0))?;
        if !ready {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Resets any `artifact_ready` downstream tasks of `root_task_id` back to `waiting` when
/// `root_task_id` is woken for pre-candidate rework, preventing stale downstream commits from
/// masking reworked upstream artifacts during candidate synthesis.
///
/// # Errors
/// Returns an error if dependency traversal or SQLite updates fail.
pub(crate) fn invalidate_ready_downstream_tasks(
    db: &Connection,
    requirement: &str,
    root_task_id: &str,
) -> Result<Vec<String>> {
    let mut invalidated = Vec::new();
    for dep in super::repair_dependencies(db, requirement, &[root_task_id.to_owned()])? {
        if dep["downstream"] != 1 {
            continue;
        }
        let dep_id = crate::state::field(&dep, "id")?;
        let state: Option<String> = db
            .query_row(
                "SELECT state FROM tasks WHERE id = ?1 AND requirement = ?2 AND enabled = 1",
                params![dep_id, requirement],
                |r| r.get(0),
            )
            .optional()?;
        if state.as_deref() != Some("artifact_ready") {
            continue;
        }
        let retained = db.execute(
            "UPDATE tasks SET state = 'waiting', stage = '等待依赖', artifact = NULL, error = NULL
             WHERE id = ?1 AND state = 'artifact_ready' AND fresh_session = 0
               AND EXISTS(SELECT 1 FROM task_runs WHERE attempt = tasks.current_attempt AND provider = 'codex')",
            [dep_id],
        )? == 1;
        if !retained {
            db.execute(
                "UPDATE tasks
                 SET state = 'waiting', stage = '等待依赖', current_attempt = NULL,
                     artifact = NULL, dir = NULL, error = NULL, fresh_session = 1,
                     definition = json_set(definition, '$.reuseAttempt', NULL, '$.reusePaths', json('[]'))
                 WHERE id = ?1 AND state = 'artifact_ready'",
                [dep_id],
            )?;
        }
        clear_sleep_state(db, requirement, dep_id)?;
        invalidated.push(dep_id.to_owned());
    }
    Ok(invalidated)
}

/// Full-role runtime `@mention` router and circuit-breaker escalator mounted on [`State`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RuntimeBoardRouter;

impl BoardEventHook for RuntimeBoardRouter {
    fn on_board_event(&self, st: &Arc<State>, event: BoardEvent) {
        match event {
            BoardEvent::PostCreated { root, post } => {
                if let Err(err) = route_post_created(st, &root, &post) {
                    log::warn!("公告板帖子 #{} 路由失败: {err:#}", post.id);
                }
            }
            BoardEvent::CircuitBreakerTripped {
                root,
                requirement,
                reason,
            } => {
                if let Err(err) = handle_circuit_breaker_tripped(st, &root, &requirement, &reason) {
                    log::warn!("公告板熔断升级处理失败: {err:#}");
                }
            }
            BoardEvent::SleepIntentRecorded {
                root,
                requirement,
                task_id,
                ..
            } => {
                st.watchdog.ensure_started(st);
                let already_sleeping = st
                    .read(|db| {
                        Ok(db
                            .query_row(
                                "SELECT state = 'sleeping' FROM tasks WHERE id = ?1 AND requirement = ?2 AND enabled = 1",
                                params![task_id, requirement],
                                |r| r.get::<_, bool>(0),
                            )
                            .optional()?
                            .unwrap_or(false))
                    })
                    .unwrap_or(false);
                if already_sleeping {
                    super::watchdog::on_transition(st, &root, &requirement);
                }
            }
            BoardEvent::WakeRecorded { requirement, .. }
            | BoardEvent::SleepStateCleared { requirement, .. }
            | BoardEvent::SleepIntentAborted { requirement, .. } => {
                st.watchdog.note_progress(&requirement);
            }
        }
    }
}

struct RoutePlan {
    session_delivered: bool,
    live_notify_tasks: Vec<String>,
    wake_events: Vec<BoardEvent>,
    breaker_trips: Vec<BoardBreakerReason>,
    need_schedule: bool,
}

fn route_post_created(st: &Arc<State>, root: &str, post: &BoardPost) -> Result<()> {
    let requirement = &post.requirement;
    let mentions_user = post.author_kind != BoardAuthorKind::User
        && post
            .mentions
            .iter()
            .any(|m| m.eq_ignore_ascii_case(USER_KEY));
    let mentions_lead = !matches!(
        post.author_kind,
        BoardAuthorKind::Coordinator | BoardAuthorKind::System
    ) && post.mentions.iter().any(|m| is_lead_key(m));
    let mentions_all = post
        .mentions
        .iter()
        .any(|m| m.eq_ignore_ascii_case(ALL_MENTION_KEY));
    let explicit_task_keys: Vec<&str> = post
        .mentions
        .iter()
        .map(String::as_str)
        .filter(|m| {
            !m.eq_ignore_ascii_case(USER_KEY)
                && !m.eq_ignore_ascii_case(ALL_MENTION_KEY)
                && !is_lead_key(m)
        })
        .collect();
    let limits = st.board_limits();
    let candidate_busy = st.is_busy(requirement, "candidate");

    let gate = st.gate("session", requirement);
    let guard = gate.lock().expect("session lock poisoned");
    let plan = st.write(root, |db| -> Result<Option<RoutePlan>> {
        let Some(r) = crate::state::rows(
            db,
            "SELECT id, root, state, rev, candidate, read_only FROM sessions WHERE id = ?1",
            [requirement],
        )?
        .pop() else {
            return Ok(None);
        };
        if r["root"].as_str() != Some(root)
            || r["read_only"] == 1
            || matches!(
                r["state"].as_str(),
                Some("deleting" | "handed_off" | "handing_off")
            )
        {
            return Ok(None);
        }
        let session_state = r["state"].as_str().unwrap_or("");
        let session_delivered = matches!(
            session_state,
            "delivering" | "delivery_interrupted" | "merged" | "applied"
        );
        if session_delivered {
            return Ok(Some(RoutePlan {
                session_delivered: true,
                live_notify_tasks: Vec::new(),
                wake_events: Vec::new(),
                breaker_trips: Vec::new(),
                need_schedule: false,
            }));
        }

        let mut task_stmt = db.prepare_cached(
            "SELECT id, plan_key, state, definition
             FROM tasks
             WHERE requirement = ?1 AND enabled = 1
             ORDER BY ordinal, rowid",
        )?;
        struct ActiveTask {
            id: String,
            key: String,
            state: String,
            depends_on: Vec<String>,
        }
        let active_tasks: Vec<ActiveTask> = task_stmt
            .query_map([requirement], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(id, plan_key, state, definition)| {
                let key = normalize_key(&plan_key).ok()??;
                Some(ActiveTask {
                    id,
                    key,
                    state,
                    depends_on: extract_depends_on(&definition),
                })
            })
            .collect();

        let is_self_task = |t: &ActiveTask| -> bool {
            post.author_task_id.as_deref() == Some(t.id.as_str()) || post.author_key == t.key
        };

        let mut cursors = std::collections::HashMap::new();
        for cur in list_cursors(db, requirement)? {
            cursors.insert(cur.task_id.clone(), cur);
        }

        let reply_parent: Option<(Option<String>, String)> = match post.reply_to {
            Some(parent_id) => db
                .query_row(
                    "SELECT author_task_id, author_key FROM board_posts WHERE id = ?1 AND requirement = ?2",
                    params![parent_id, requirement],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?,
            None => None,
        };

        // Map target task_id -> explicit mention flag (true = explicit @<task_key>, false = implicit).
        let mut target_order: Vec<String> = Vec::new();
        let mut target_explicit: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();
        let mut add_target = |tid: &str, explicit: bool| {
            match target_explicit.entry(tid.to_owned()) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    if explicit {
                        *entry.get_mut() = true;
                    }
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(explicit);
                    target_order.push(tid.to_owned());
                }
            }
        };

        for key in &explicit_task_keys {
            if let Some(task) = active_tasks
                .iter()
                .find(|t| t.key == *key && !is_self_task(t))
            {
                add_target(&task.id, true);
            }
        }

        if let Some((parent_tid, parent_key)) = &reply_parent
            && let Some(task) = active_tasks.iter().find(|t| {
                !is_self_task(t)
                    && (parent_tid.as_deref() == Some(t.id.as_str()) || t.key == *parent_key)
            })
        {
            add_target(&task.id, false);
        }

        for task in &active_tasks {
            if task.state != "sleeping" || is_self_task(task) {
                continue;
            }
            let Some(cur) = cursors.get(&task.id) else {
                continue;
            };
            let Some(watermark) = cur.sleep_after_post_id else {
                continue;
            };
            if post.id <= watermark {
                continue;
            }
            let wait_for_match = cur.sleep_wait_for.iter().any(|w| {
                *w == post.author_key
                    || (post.author_kind == BoardAuthorKind::Coordinator && is_lead_key(w))
            });
            let handoff_dep_match = post.kind == BoardPostKind::Handoff
                && task.depends_on.iter().any(|dep| *dep == post.author_key);
            let open_decision_match = cur.sleep_wait_for.is_empty()
                && !mentions_all
                && explicit_task_keys.is_empty()
                && matches!(
                    post.author_kind,
                    BoardAuthorKind::Coordinator | BoardAuthorKind::User
                )
                && matches!(post.kind, BoardPostKind::Contract | BoardPostKind::Decision);
            if wait_for_match || handoff_dep_match || open_decision_match {
                add_target(&task.id, false);
            }
        }

        let mut live_notify_tasks: Vec<String> = Vec::new();
        let mut live_seen: HashSet<String> = HashSet::new();
        if mentions_all {
            for task in &active_tasks {
                if task.state == "running"
                    && !is_self_task(task)
                    && live_seen.insert(task.id.clone())
                {
                    live_notify_tasks.push(task.id.clone());
                }
            }
        }

        let pre_candidate =
            session_state == "running" && r["candidate"].is_null() && !candidate_busy;
        let allow_sleep_wake = session_state == "running";

        let mut wake_events = Vec::new();
        let mut breaker_trips = Vec::new();
        let mut need_schedule = false;

        for tid in target_order {
            let Some(task) = active_tasks.iter().find(|t| t.id == tid) else {
                continue;
            };
            let explicit = target_explicit.get(&tid).copied().unwrap_or(false);
            match task.state.as_str() {
                "running" => {
                    if live_seen.insert(task.id.clone()) {
                        live_notify_tasks.push(task.id.clone());
                    }
                }
                "waiting" => {
                    // Coalesce concurrent wakes: already queued to run and will read this post.
                    if session_state == "running" {
                        need_schedule = true;
                    }
                }
                "sleeping" if allow_sleep_wake => {
                    if !deps_ready_in_db(db, requirement, &task.depends_on)? {
                        continue;
                    }
                    let outcome = check_and_record_wake(
                        db,
                        &BoardWakeInput {
                            requirement: requirement.clone(),
                            target_task_id: task.id.clone(),
                            waker_kind: post.author_kind,
                            waker_task_id: post.author_task_id.clone(),
                            waker_key: post.author_key.clone(),
                            rework: false,
                        },
                        &limits,
                    )?;
                    match outcome {
                        BoardWakeOutcome::IgnoredSelfMention => {}
                        BoardWakeOutcome::Allowed { cursor, rework, .. } => {
                            let updated = db.execute(
                                "UPDATE tasks SET state = 'waiting', stage = '等待公告板唤醒', error = NULL
                                 WHERE id = ?1 AND state = 'sleeping'",
                                [&task.id],
                            )?;
                            if updated == 1 {
                                need_schedule = true;
                                wake_events.push(BoardEvent::WakeRecorded {
                                    root: root.to_owned(),
                                    requirement: requirement.clone(),
                                    task_id: task.id.clone(),
                                    waker_key: post.author_key.clone(),
                                    rework,
                                    cursor,
                                });
                            }
                        }
                        BoardWakeOutcome::Tripped { reason, .. } => {
                            breaker_trips.push(reason);
                        }
                    }
                }
                "artifact_ready" if explicit && pre_candidate => {
                    if !deps_ready_in_db(db, requirement, &task.depends_on)? {
                        continue;
                    }
                    let outcome = check_and_record_wake(
                        db,
                        &BoardWakeInput {
                            requirement: requirement.clone(),
                            target_task_id: task.id.clone(),
                            waker_kind: post.author_kind,
                            waker_task_id: post.author_task_id.clone(),
                            waker_key: post.author_key.clone(),
                            rework: true,
                        },
                        &limits,
                    )?;
                    match outcome {
                        BoardWakeOutcome::IgnoredSelfMention => {}
                        BoardWakeOutcome::Allowed { cursor, rework, .. } => {
                            let updated = db.execute(
                                "UPDATE tasks SET state = 'waiting', stage = '等待公告板返工', error = NULL
                                 WHERE id = ?1 AND state = 'artifact_ready'",
                                [&task.id],
                            )?;
                            if updated == 1 {
                                invalidate_ready_downstream_tasks(db, requirement, &task.id)?;
                                need_schedule = true;
                                wake_events.push(BoardEvent::WakeRecorded {
                                    root: root.to_owned(),
                                    requirement: requirement.clone(),
                                    task_id: task.id.clone(),
                                    waker_key: post.author_key.clone(),
                                    rework,
                                    cursor,
                                });
                            }
                        }
                        BoardWakeOutcome::Tripped { reason, .. } => {
                            breaker_trips.push(reason);
                        }
                    }
                }
                _ => {}
            }
        }

        Ok(Some(RoutePlan {
            session_delivered: false,
            live_notify_tasks,
            wake_events,
            breaker_trips,
            need_schedule,
        }))
    })?;
    drop(guard);

    let Some(plan) = plan else {
        return Ok(());
    };

    for tid in &plan.live_notify_tasks {
        st.notify(&format!("board_mention:{tid}:{}", post.id));
    }
    if mentions_user {
        st.notify("attention");
        crate::gateway::repo_notice(
            root,
            requirement,
            "公告板有待您关注的消息",
            super::reply_excerpt(&post.body),
        );
    }
    if mentions_lead && !plan.session_delivered {
        if let Err(err) =
            super::enqueue_board_escalation(st, root, requirement, "mention", Some(post.id))
        {
            log::warn!("@lead 公告板升级触发失败: {err:#}");
        }
    }
    for wake_event in plan.wake_events {
        st.emit_board_event(wake_event);
    }
    for reason in plan.breaker_trips {
        st.emit_board_event(BoardEvent::CircuitBreakerTripped {
            root: root.to_owned(),
            requirement: requirement.clone(),
            reason,
        });
    }
    if plan.need_schedule {
        super::worker::schedule(st, root, requirement)?;
    }
    if post.kind == BoardPostKind::Blocker
        && post.author_kind == BoardAuthorKind::Worker
        && !plan.session_delivered
    {
        st.watchdog.ensure_started(st);
    }
    Ok(())
}

fn breaker_dedup_key(reason: &BoardBreakerReason) -> String {
    match reason {
        BoardBreakerReason::TaskPostLimit { task_id, .. } => format!("task_post:{task_id}"),
        BoardBreakerReason::SessionPostLimit { .. } => "session_post".to_owned(),
        BoardBreakerReason::WakeLimit { task_id, .. } => format!("wake:{task_id}"),
        BoardBreakerReason::ReworkWakeLimit { task_id, .. } => format!("rework:{task_id}"),
        BoardBreakerReason::PingPongLimit {
            task_id, waker_key, ..
        } => format!("ping_pong:{task_id}:{waker_key}"),
    }
}

fn handle_circuit_breaker_tripped(
    st: &Arc<State>,
    root: &str,
    requirement: &str,
    reason: &BoardBreakerReason,
) -> Result<()> {
    let key = breaker_dedup_key(reason);
    let message = BoardCircuitBreakerError::new(reason.clone()).to_string();
    let gate = st.gate("session", requirement);
    let guard = gate.lock().expect("session lock poisoned");
    let recorded = st.write(root, |db| -> Result<Option<(i64, String)>> {
        let Some(r) = crate::state::rows(
            db,
            "SELECT root, rev, state, read_only FROM sessions WHERE id = ?1",
            [requirement],
        )?
        .pop() else {
            return Ok(None);
        };
        if r["root"].as_str() != Some(root)
            || r["read_only"] == 1
            || matches!(
                r["state"].as_str(),
                Some("deleting" | "handed_off" | "handing_off" | "merged" | "applied")
            )
        {
            return Ok(None);
        }
        let rev = r["rev"].as_i64().unwrap_or(0);
        let duplicate: bool = db.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM timeline
                 WHERE requirement = ?1 AND task IS NULL
                   AND json_extract(event, '$.kind') = 'board_breaker'
                   AND json_extract(event, '$.rev') = ?2
                   AND json_extract(event, '$.key') = ?3
             )",
            params![requirement, rev, key],
            |row| row.get(0),
        )?;
        if duplicate {
            return Ok(None);
        }
        let post = create_post(
            db,
            &BoardPostInput {
                requirement: requirement.to_owned(),
                rev: Some(rev),
                author_kind: BoardAuthorKind::System,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: BoardPostKind::Blocker,
                body: format!("{message}，已自动升级协调员裁决。"),
                mentions: vec![COORDINATOR_KEY.to_owned()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        super::log(
            db,
            requirement,
            None,
            None,
            &serde_json::json!({
                "kind": "board_breaker",
                "rev": rev,
                "key": key,
                "postId": post.id,
                "reason": reason,
                "text": message,
            }),
        )?;
        Ok(Some((post.id, message.clone())))
    })?;
    drop(guard);

    if let Some((post_id, text)) = recorded {
        let escalated = super::enqueue_board_escalation(
            st,
            root,
            requirement,
            "circuit_breaker",
            Some(post_id),
        )
        .unwrap_or(false);
        if !escalated {
            st.notify("attention");
            crate::gateway::repo_notice(
                root,
                requirement,
                "公告板熔断触发，需要人工介入",
                Some(text),
            );
        }
    }
    Ok(())
}

/// Writes a board post inside a `State` transaction and dispatches [`BoardEvent`] after commit.
///
/// # Errors
/// Propagates any validation, database, or [`BoardCircuitBreakerError`] from [`create_post`].
pub fn publish_post(
    st: &Arc<State>,
    root: &str,
    input: &BoardPostInput,
    limits: &BoardCircuitLimits,
) -> Result<BoardPost> {
    match st.write(root, |db| create_post(db, input, limits)) {
        Ok(post) => {
            st.emit_board_event(BoardEvent::PostCreated {
                root: root.to_owned(),
                post: post.clone(),
            });
            Ok(post)
        }
        Err(err) => {
            if let Some(breaker) = err.downcast_ref::<BoardCircuitBreakerError>() {
                st.emit_board_event(BoardEvent::CircuitBreakerTripped {
                    root: root.to_owned(),
                    requirement: input.requirement.clone(),
                    reason: breaker.reason.clone(),
                });
            }
            Err(err)
        }
    }
}

/// Records or aborts sleep intent inside a `State` transaction and dispatches [`BoardEvent`] after commit.
///
/// # Errors
/// Propagates any validation or database error from [`record_sleep_intent`].
pub fn submit_sleep_intent(
    st: &Arc<State>,
    root: &str,
    input: &BoardSleepInput,
) -> Result<BoardSleepOutcome> {
    let outcome = st.write(root, |db| record_sleep_intent(db, input))?;
    match &outcome {
        BoardSleepOutcome::Sleeping { cursor } => {
            st.emit_board_event(BoardEvent::SleepIntentRecorded {
                root: root.to_owned(),
                requirement: input.requirement.clone(),
                task_id: input.task_id.clone(),
                cursor: cursor.clone(),
            });
        }
        BoardSleepOutcome::AbortedNewPosts {
            watermark,
            latest_post_id,
            new_posts,
            ..
        } => {
            st.emit_board_event(BoardEvent::SleepIntentAborted {
                root: root.to_owned(),
                requirement: input.requirement.clone(),
                task_id: input.task_id.clone(),
                watermark: *watermark,
                latest_post_id: *latest_post_id,
                new_post_ids: new_posts.iter().map(|p| p.id).collect(),
            });
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    fn setup_state() -> Result<(tempfile::TempDir, Arc<State>)> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo', 'board test', 'running', 2, 'main', 'abc123')",
                [],
            )?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s2', '/repo', 'other session', 'running', 1, 'main', 'abc123')",
                [],
            )?;
            Ok(())
        })?;
        Ok((dir, st))
    }

    fn insert_task(
        db: &Connection,
        requirement: &str,
        id: &str,
        key: &str,
        depends_on: &[&str],
        state: &str,
        enabled: i64,
        attempt: Option<&str>,
    ) -> Result<()> {
        let def = json!({
            "key": key,
            "title": key,
            "delivery": format!("deliver {key}"),
            "dependsOn": depends_on,
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "worktree"
        })
        .to_string();
        db.execute(
            "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, current_attempt)
             VALUES(?1, ?2, ?3, ?4, 0, ?5, ?6, ?7)",
            params![id, requirement, key, def, state, enabled, attempt],
        )?;
        Ok(())
    }

    fn post_input(
        requirement: &str,
        author_kind: BoardAuthorKind,
        author_task_id: Option<&str>,
        author_key: &str,
        kind: BoardPostKind,
        body: &str,
    ) -> BoardPostInput {
        BoardPostInput {
            requirement: requirement.to_owned(),
            rev: None,
            author_kind,
            author_task_id: author_task_id.map(str::to_owned),
            author_key: author_key.to_owned(),
            author_attempt: None,
            kind,
            body: body.to_owned(),
            mentions: Vec::new(),
            reply_to: None,
            supersedes: None,
            pinned: false,
        }
    }

    #[test]
    fn create_read_crud_validation_mentions_and_monotonic_cursor() -> Result<()> {
        let (_dir, st) = setup_state()?;
        let limits = BoardCircuitLimits::default();

        st.write_silent(|db| {
            insert_task(db, "s1", "t-a", "worker-a", &[], "running", 1, Some("att-a1"))?;
            insert_task(db, "s1", "t-b", "worker-b", &[], "running", 1, Some("att-b1"))?;
            insert_task(db, "s2", "t-other", "worker-a", &[], "running", 1, None)?;

            // Coordinator post defaults author_key and rev from sessions, normalizes & dedups mentions.
            let mut p1_in = post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "",
                BoardPostKind::Contract,
                "  API v1 contract  ",
            );
            p1_in.mentions = vec![
                " @worker-a ".into(),
                "worker-b".into(),
                "@worker-a".into(),
                "@COORDINATOR".into(), // self-mention stripped
                "   ".into(),          // empty skipped
            ];
            p1_in.pinned = true;
            let p1 = create_post(db, &p1_in, &limits)?;
            assert_eq!(p1.rev, 2);
            assert_eq!(p1.author_key, "coordinator");
            assert_eq!(p1.body, "API v1 contract");
            assert_eq!(p1.mentions, vec!["worker-a", "worker-b"]);
            assert!(p1.pinned);

            // Worker post infers author_key and current_attempt, ignores self-mention.
            let mut p2_in = post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-a"),
                "",
                BoardPostKind::Question,
                "Need DTO field type",
            );
            p2_in.mentions = vec![
                "@worker-a".into(),
                "@worker-b".into(),
                "@Coordinator".into(),
            ];
            p2_in.reply_to = Some(p1.id);
            let p2 = create_post(db, &p2_in, &limits)?;
            assert_eq!(p2.author_key, "worker-a");
            assert_eq!(p2.author_attempt.as_deref(), Some("att-a1"));
            assert_eq!(p2.mentions, vec!["worker-b", "coordinator"]);
            assert_eq!(p2.reply_to, Some(p1.id));

            // Third post in s1 for pagination test.
            let p3 = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-b"),
                    "worker-b",
                    BoardPostKind::Answer,
                    "Use i64 timestamp",
                ),
                &limits,
            )?;

            // Cross-session post in s2.
            let other_post = create_post(
                db,
                &post_input(
                    "s2",
                    BoardAuthorKind::Coordinator,
                    None,
                    "coordinator",
                    BoardPostKind::Notice,
                    "other session notice",
                ),
                &limits,
            )?;

            // Validation failures.
            let mut bad = post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "",
                BoardPostKind::Status,
                "   ",
            );
            assert!(create_post(db, &bad, &limits).is_err());

            bad.body = "valid".into();
            bad.mentions = vec!["bad key".into()];
            assert!(create_post(db, &bad, &limits).is_err());

            bad.mentions = vec!["@@double".into()];
            assert!(create_post(db, &bad, &limits).is_err());

            bad.mentions.clear();
            bad.author_task_id = Some("t-a".into()); // non-worker cannot set author_task_id
            assert!(create_post(db, &bad, &limits).is_err());

            // Worker missing author_task_id or spoofing key.
            let bad_worker = post_input(
                "s1",
                BoardAuthorKind::Worker,
                None,
                "worker-a",
                BoardPostKind::Status,
                "hi",
            );
            assert!(create_post(db, &bad_worker, &limits).is_err());
            let spoof_worker = post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-a"),
                "worker-b",
                BoardPostKind::Status,
                "hi",
            );
            assert!(create_post(db, &spoof_worker, &limits).is_err());

            // Cross-session reply_to and supersedes rejected.
            let mut cross_ref = post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "",
                BoardPostKind::Answer,
                "cross",
            );
            cross_ref.reply_to = Some(other_post.id);
            assert!(create_post(db, &cross_ref, &limits).is_err());
            cross_ref.reply_to = None;
            cross_ref.supersedes = Some(other_post.id);
            assert!(create_post(db, &cross_ref, &limits).is_err());

            // Incremental cursor read with pagination.
            let page1 = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    cursor_task_id: Some("t-b".into()),
                    advance_cursor: true,
                    limit: Some(2),
                    ..Default::default()
                },
            )?;
            assert_eq!(page1.posts.len(), 2);
            assert_eq!(page1.posts[0].id, p1.id);
            assert_eq!(page1.posts[1].id, p2.id);
            assert!(page1.has_more);
            assert_eq!(page1.latest_post_id, p3.id);
            assert_eq!(page1.cursor_post_id, Some(p2.id));

            let page2 = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    cursor_task_id: Some("t-b".into()),
                    advance_cursor: true,
                    limit: Some(2),
                    ..Default::default()
                },
            )?;
            assert_eq!(page2.posts.len(), 1);
            assert_eq!(page2.posts[0].id, p3.id);
            assert!(!page2.has_more);
            assert_eq!(page2.cursor_post_id, Some(p3.id));

            // Re-reading from after_id=0 with advance_cursor=true never moves cursor backwards.
            let reread = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    after_id: Some(0),
                    cursor_task_id: Some("t-b".into()),
                    advance_cursor: true,
                    limit: Some(1),
                    ..Default::default()
                },
            )?;
            assert_eq!(reread.posts.len(), 1);
            assert_eq!(reread.cursor_post_id, Some(p3.id));

            // Exact mention filter does not match prefix substrings.
            let by_mention = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    mention: Some("@worker-b".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(
                by_mention.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
                vec![p1.id, p2.id]
            );
            let prefix_only = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    mention: Some("worker".into()),
                    ..Default::default()
                },
            )?;
            assert!(prefix_only.posts.is_empty());

            // Kinds, pinned_only, and reply_to filters.
            let filtered = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    kinds: vec![BoardPostKind::Question],
                    reply_to: Some(p1.id),
                    ..Default::default()
                },
            )?;
            assert_eq!(filtered.posts.len(), 1);
            assert_eq!(filtered.posts[0].id, p2.id);

            let pinned = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    pinned_only: true,
                    ..Default::default()
                },
            )?;
            assert_eq!(pinned.posts.len(), 1);
            assert_eq!(pinned.posts[0].id, p1.id);

            // Coordinator cursor incremental read + list_cursors + list_all_posts + enum round-trip.
            let coord_read = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    cursor_task_id: Some(COORDINATOR_CURSOR_ID.into()),
                    advance_cursor: true,
                    ..Default::default()
                },
            )?;
            assert_eq!(coord_read.cursor_post_id, Some(p3.id));
            let cursors = list_cursors(db, "s1")?;
            assert_eq!(cursors.len(), 2);
            let all = list_all_posts(db, "s1")?;
            assert_eq!(all.len(), 3);
            for &kind in BoardPostKind::ALL {
                assert_eq!(BoardPostKind::from_str(kind.as_str())?, kind);
                assert_eq!(kind.to_string(), kind.as_str());
            }
            Ok(())
        })
    }

    #[test]
    fn supersedes_filtering_active_contracts_and_worker_board_context() -> Result<()> {
        let (_dir, st) = setup_state()?;
        let limits = BoardCircuitLimits::default();

        st.write_silent(|db| {
            insert_task(db, "s1", "t-up-old", "upstream", &[], "superseded", 0, None)?;
            insert_task(db, "s1", "t-up", "upstream", &[], "artifact_ready", 1, None)?;
            insert_task(db, "s1", "t-other", "unrelated", &[], "artifact_ready", 1, None)?;
            insert_task(db, "s1", "t-down", "downstream", &["upstream"], "running", 1, None)?;

            // Contract supersede chain: c1 <- c2 <- c3.
            let c1 = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Coordinator,
                    None,
                    "coordinator",
                    BoardPostKind::Contract,
                    "v1",
                ),
                &limits,
            )?;
            let mut c2_in = post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "v2",
            );
            c2_in.supersedes = Some(c1.id);
            c2_in.pinned = true;
            let c2 = create_post(db, &c2_in, &limits)?;
            let mut c3_in = post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "v3",
            );
            c3_in.supersedes = Some(c2.id);
            let c3 = create_post(db, &c3_in, &limits)?;

            let contracts = active_contracts(db, "s1")?;
            assert_eq!(contracts.len(), 1);
            assert_eq!(contracts[0].id, c3.id);

            // Default read hides superseded posts; include_superseded reveals full history.
            let active_only = read_posts(db, "s1", &BoardReadQuery::default())?;
            assert_eq!(active_only.posts.len(), 1);
            assert_eq!(active_only.posts[0].id, c3.id);

            let with_history = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    include_superseded: true,
                    ..Default::default()
                },
            )?;
            assert_eq!(
                with_history.posts.iter().map(|p| p.id).collect::<Vec<_>>(),
                vec![c1.id, c2.id, c3.id]
            );

            // Active pinned decision vs superseded pinned c2.
            let mut pinned_dec = post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Decision,
                "Keep strict SQLite",
            );
            pinned_dec.pinned = true;
            let d1 = create_post(db, &pinned_dec, &limits)?;

            // Upstream handoffs: old disabled task handoff excluded, superseded handoff excluded, unrelated excluded.
            let _old_task_handoff = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-up-old"),
                    "upstream",
                    BoardPostKind::Handoff,
                    "stale task handoff",
                ),
                &limits,
            )?;
            let h1 = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-up"),
                    "upstream",
                    BoardPostKind::Handoff,
                    "handoff v1",
                ),
                &limits,
            )?;
            let mut h2_in = post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-up"),
                "upstream",
                BoardPostKind::Handoff,
                "handoff v2",
            );
            h2_in.supersedes = Some(h1.id);
            let h2 = create_post(db, &h2_in, &limits)?;
            let _unrelated_handoff = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-other"),
                    "unrelated",
                    BoardPostKind::Handoff,
                    "unrelated handoff",
                ),
                &limits,
            )?;

            // Downstream posts a question, reads up to that point, then receives a direct mention + reply.
            let q = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-down"),
                    "downstream",
                    BoardPostKind::Question,
                    "Ready?",
                ),
                &limits,
            )?;
            let _ = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    cursor_task_id: Some("t-down".into()),
                    advance_cursor: true,
                    ..Default::default()
                },
            )?;

            let mut reply_no_mention = post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-up"),
                "upstream",
                BoardPostKind::Answer,
                "Yes, check v2",
            );
            reply_no_mention.reply_to = Some(q.id);
            let r1 = create_post(db, &reply_no_mention, &limits)?;

            let mut direct_mention = post_input(
                "s1",
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Notice,
                "Proceed now",
            );
            direct_mention.mentions = vec!["downstream".into()];
            let r2 = create_post(db, &direct_mention, &limits)?;

            let ctx = worker_board_context(db, "s1", "t-down")?;
            assert_eq!(ctx.task_key, "downstream");
            assert_eq!(ctx.depends_on, vec!["upstream"]);
            assert_eq!(ctx.latest_post_id, r2.id);
            assert_eq!(ctx.active_contracts.iter().map(|p| p.id).collect::<Vec<_>>(), vec![c3.id]);
            assert_eq!(ctx.pinned_posts.iter().map(|p| p.id).collect::<Vec<_>>(), vec![d1.id]);
            assert_eq!(ctx.upstream_handoffs.iter().map(|p| p.id).collect::<Vec<_>>(), vec![h2.id]);
            assert_eq!(
                ctx.unread_mentions.iter().map(|p| p.id).collect::<Vec<_>>(),
                vec![r1.id, r2.id]
            );
            Ok(())
        })
    }

    #[test]
    fn sleep_intent_watermark_prevents_lost_wakeups_and_ignores_unrelated_noise() -> Result<()> {
        let (_dir, st) = setup_state()?;
        let limits = BoardCircuitLimits::default();

        st.write_silent(|db| {
            insert_task(db, "s1", "t-a", "worker-a", &["worker-u"], "running", 1, None)?;
            insert_task(db, "s1", "t-b", "worker-b", &[], "running", 1, None)?;
            insert_task(db, "s1", "t-c", "worker-c", &[], "running", 1, None)?;
            insert_task(db, "s1", "t-u", "worker-u", &[], "running", 1, None)?;

            // Worker A posts question #1.
            let mut q_in = post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-a"),
                "worker-a",
                BoardPostKind::Question,
                "Waiting on schema",
            );
            q_in.mentions = vec!["worker-b".into()];
            let q = create_post(db, &q_in, &limits)?;

            // Unrelated chatter from worker-c does NOT abort worker-a's sleep.
            let mut noise = post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-c"),
                "worker-c",
                BoardPostKind::Status,
                "Working on unrelated UI",
            );
            noise.mentions = vec!["worker-u".into()];
            let _noise = create_post(db, &noise, &limits)?;

            // Worker A sleeps using watermark=0 (before its own post q) -> own post and noise do not abort.
            let outcome = record_sleep_intent(
                db,
                &BoardSleepInput {
                    requirement: "s1".into(),
                    task_id: "t-a".into(),
                    after_post_id: Some(0),
                    reason: "Waiting for worker-b".into(),
                    wait_for: vec!["@worker-b".into(), "worker-a".into()],
                },
            )?;
            let BoardSleepOutcome::Sleeping { cursor: saved } = outcome else {
                panic!("expected clean sleep, got {outcome:?}");
            };
            assert!(saved.is_sleeping());
            assert_eq!(saved.sleep_after_post_id, Some(0));
            assert_eq!(saved.sleep_reason.as_deref(), Some("Waiting for worker-b"));
            assert_eq!(saved.sleep_wait_for, vec!["worker-b"]);

            // Race 1: worker-b replies after watermark -> aborts sleep and clears stale sleep state.
            let mut ans_in = post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-b"),
                "worker-b",
                BoardPostKind::Answer,
                "Schema is ready",
            );
            ans_in.mentions = vec!["worker-a".into()];
            ans_in.reply_to = Some(q.id);
            let ans = create_post(db, &ans_in, &limits)?;

            let race = record_sleep_intent(
                db,
                &BoardSleepInput {
                    requirement: "s1".into(),
                    task_id: "t-a".into(),
                    after_post_id: Some(q.id),
                    reason: "Retry sleep with stale watermark".into(),
                    wait_for: vec!["worker-b".into()],
                },
            )?;
            match race {
                BoardSleepOutcome::AbortedNewPosts {
                    watermark,
                    latest_post_id,
                    new_posts,
                    cursor,
                } => {
                    assert_eq!(watermark, q.id);
                    assert_eq!(latest_post_id, ans.id);
                    assert_eq!(new_posts.iter().map(|p| p.id).collect::<Vec<_>>(), vec![ans.id]);
                    assert!(cursor.is_some_and(|c| !c.is_sleeping()));
                }
                other => panic!("expected AbortedNewPosts, got {other:?}"),
            }

            // Race 2: upstream handoff arrives after worker-a's read cursor, with after_post_id=None fallback.
            let _ = read_posts(
                db,
                "s1",
                &BoardReadQuery {
                    cursor_task_id: Some("t-a".into()),
                    advance_cursor: true,
                    ..Default::default()
                },
            )?;
            let handoff = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-u"),
                    "worker-u",
                    BoardPostKind::Handoff,
                    "Upstream complete",
                ),
                &limits,
            )?;
            let race2 = record_sleep_intent(
                db,
                &BoardSleepInput {
                    requirement: "s1".into(),
                    task_id: "t-a".into(),
                    after_post_id: None,
                    reason: "Wait".into(),
                    wait_for: Vec::new(),
                },
            )?;
            match race2 {
                BoardSleepOutcome::AbortedNewPosts {
                    watermark,
                    new_posts,
                    ..
                } => {
                    assert_eq!(watermark, ans.id);
                    assert_eq!(new_posts.iter().map(|p| p.id).collect::<Vec<_>>(), vec![handoff.id]);
                }
                other => panic!("expected AbortedNewPosts for upstream handoff, got {other:?}"),
            }

            // Catch up watermark -> sleep succeeds, then clear_sleep_state preserves read cursor & counters.
            let ok_sleep = record_sleep_intent(
                db,
                &BoardSleepInput {
                    requirement: "s1".into(),
                    task_id: "t-a".into(),
                    after_post_id: Some(handoff.id),
                    reason: "Now caught up".into(),
                    wait_for: vec!["coordinator".into()],
                },
            )?;
            assert!(matches!(ok_sleep, BoardSleepOutcome::Sleeping { .. }));

            let cleared = clear_sleep_state(db, "s1", "t-a")?.expect("cursor exists");
            assert!(!cleared.is_sleeping());
            assert_eq!(cleared.sleep_after_post_id, None);
            assert_eq!(cleared.sleep_reason, None);
            assert!(cleared.sleep_wait_for.is_empty());
            assert_eq!(cleared.last_read_post_id, ans.id);
            Ok(())
        })
    }

    #[test]
    fn circuit_breakers_enforce_post_wake_rework_ping_pong_and_self_ignore() -> Result<()> {
        let (_dir, st) = setup_state()?;

        st.write_silent(|db| {
            insert_task(db, "s1", "t-a", "worker-a", &[], "sleeping", 1, None)?;
            insert_task(db, "s1", "t-b", "worker-b", &[], "sleeping", 1, None)?;
            insert_task(db, "s1", "t-c", "worker-c", &[], "artifact_ready", 1, None)?;

            // 1. Per-task and per-session post circuit breakers; Coordinator/System bypass.
            let post_limits = BoardCircuitLimits {
                max_posts_per_task: 2,
                max_posts_per_session: 3,
                ..Default::default()
            };
            for i in 0..2 {
                create_post(
                    db,
                    &post_input(
                        "s1",
                        BoardAuthorKind::Worker,
                        Some("t-a"),
                        "worker-a",
                        BoardPostKind::Status,
                        &format!("a-{i}"),
                    ),
                    &post_limits,
                )?;
            }
            let err = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-a"),
                    "worker-a",
                    BoardPostKind::Status,
                    "a-overflow",
                ),
                &post_limits,
            )
            .expect_err("task post limit must trip");
            assert!(matches!(
                err.downcast_ref::<BoardCircuitBreakerError>().map(|e| &e.reason),
                Some(BoardBreakerReason::TaskPostLimit {
                    count: 2,
                    limit: 2,
                    ..
                })
            ));

            // Worker B's 1st post brings session total to 3; its 2nd hits SessionPostLimit.
            create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-b"),
                    "worker-b",
                    BoardPostKind::Status,
                    "b-0",
                ),
                &post_limits,
            )?;
            let sess_err = create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-b"),
                    "worker-b",
                    BoardPostKind::Status,
                    "b-session-overflow",
                ),
                &post_limits,
            )
            .expect_err("session post limit must trip");
            assert!(matches!(
                sess_err
                    .downcast_ref::<BoardCircuitBreakerError>()
                    .map(|e| &e.reason),
                Some(BoardBreakerReason::SessionPostLimit { count: 3, limit: 3 })
            ));

            // Coordinator & System can still post resolution notices after worker cap is hit.
            create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::System,
                    None,
                    "system",
                    BoardPostKind::Notice,
                    "breaker notice",
                ),
                &post_limits,
            )?;
            create_post(
                db,
                &post_input(
                    "s1",
                    BoardAuthorKind::Coordinator,
                    None,
                    "coordinator",
                    BoardPostKind::Decision,
                    "coordinator ruling",
                ),
                &post_limits,
            )?;

            // 2. Self-mention ignore does not touch counters or sleep state.
            let _ = record_sleep_intent(
                db,
                &BoardSleepInput {
                    requirement: "s1".into(),
                    task_id: "t-a".into(),
                    after_post_id: Some(100),
                    reason: "sleeping".into(),
                    wait_for: Vec::new(),
                },
            )?;
            let self_wake = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-a".into(),
                    waker_kind: BoardAuthorKind::Worker,
                    waker_task_id: Some("t-a".into()),
                    waker_key: "@worker-a".into(),
                    rework: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            assert_eq!(self_wake, BoardWakeOutcome::IgnoredSelfMention);
            let cur_a = cursor(db, "s1", "t-a")?.expect("cursor exists");
            assert!(cur_a.is_sleeping());
            assert_eq!(cur_a.wake_count, 0);

            // 3. A-B ping-pong hard breaker (limit = 2 bounces: A->B (0), B->A (1), A->B (2), B->A (trip!)).
            let pp_limits = BoardCircuitLimits {
                max_wakes_per_task: 10,
                max_rework_wakes_per_task: 10,
                max_ping_pong_rounds: 2,
                ..Default::default()
            };
            let w1 = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-b".into(),
                    waker_kind: BoardAuthorKind::Worker,
                    waker_task_id: Some("t-a".into()),
                    waker_key: "worker-a".into(),
                    rework: false,
                },
                &pp_limits,
            )?;
            assert!(matches!(
                w1,
                BoardWakeOutcome::Allowed {
                    ping_pong_count: 0,
                    rework: false,
                    ..
                }
            ));

            let w2 = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-a".into(),
                    waker_kind: BoardAuthorKind::Worker,
                    waker_task_id: Some("t-b".into()),
                    waker_key: "worker-b".into(),
                    rework: false,
                },
                &pp_limits,
            )?;
            assert!(matches!(
                w2,
                BoardWakeOutcome::Allowed {
                    ping_pong_count: 1,
                    ..
                }
            ));
            // Waking t-a cleared its sleep intent atomically.
            assert!(!cursor(db, "s1", "t-a")?.expect("t-a cursor").is_sleeping());

            let w3 = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-b".into(),
                    waker_kind: BoardAuthorKind::Worker,
                    waker_task_id: Some("t-a".into()),
                    waker_key: "worker-a".into(),
                    rework: false,
                },
                &pp_limits,
            )?;
            assert!(matches!(
                w3,
                BoardWakeOutcome::Allowed {
                    ping_pong_count: 2,
                    ..
                }
            ));

            let w4 = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-a".into(),
                    waker_kind: BoardAuthorKind::Worker,
                    waker_task_id: Some("t-b".into()),
                    waker_key: "worker-b".into(),
                    rework: false,
                },
                &pp_limits,
            )?;
            assert!(matches!(
                w4,
                BoardWakeOutcome::Tripped {
                    reason: BoardBreakerReason::PingPongLimit {
                        ping_pong_count: 2,
                        limit: 2,
                        ..
                    },
                    ..
                }
            ));

            // Coordinator waking t-a resets its ping-pong streak cleanly.
            let coord_wake = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-a".into(),
                    waker_kind: BoardAuthorKind::Coordinator,
                    waker_task_id: None,
                    waker_key: "coordinator".into(),
                    rework: false,
                },
                &pp_limits,
            )?;
            assert!(matches!(
                coord_wake,
                BoardWakeOutcome::Allowed {
                    ping_pong_count: 0,
                    ..
                }
            ));

            // 4. Rework wake limit (inferred from artifact_ready state) and total wake limit.
            let rework_limits = BoardCircuitLimits {
                max_wakes_per_task: 2,
                max_rework_wakes_per_task: 1,
                max_ping_pong_rounds: 5,
                ..Default::default()
            };
            let rw1 = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-c".into(),
                    waker_kind: BoardAuthorKind::Worker,
                    waker_task_id: Some("t-a".into()),
                    waker_key: "worker-a".into(),
                    rework: false, // inferred true because t-c is artifact_ready
                },
                &rework_limits,
            )?;
            assert!(matches!(
                rw1,
                BoardWakeOutcome::Allowed { rework: true, .. }
            ));

            let rw2 = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-c".into(),
                    waker_kind: BoardAuthorKind::Worker,
                    waker_task_id: Some("t-b".into()),
                    waker_key: "worker-b".into(),
                    rework: false,
                },
                &rework_limits,
            )?;
            assert!(matches!(
                rw2,
                BoardWakeOutcome::Tripped {
                    reason: BoardBreakerReason::ReworkWakeLimit {
                        rework_wake_count: 1,
                        limit: 1,
                        ..
                    },
                    ..
                }
            ));

            // Non-rework wake limit on t-c after moving back to sleeping: 2nd wake succeeds, 3rd trips WakeLimit.
            db.execute("UPDATE tasks SET state = 'sleeping' WHERE id = 't-c'", [])?;
            let nw2 = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-c".into(),
                    waker_kind: BoardAuthorKind::Coordinator,
                    waker_task_id: None,
                    waker_key: "coordinator".into(),
                    rework: false,
                },
                &rework_limits,
            )?;
            assert!(matches!(
                nw2,
                BoardWakeOutcome::Allowed { rework: false, .. }
            ));

            let nw3 = check_and_record_wake(
                db,
                &BoardWakeInput {
                    requirement: "s1".into(),
                    target_task_id: "t-c".into(),
                    waker_kind: BoardAuthorKind::Coordinator,
                    waker_task_id: None,
                    waker_key: "coordinator".into(),
                    rework: false,
                },
                &rework_limits,
            )?;
            assert!(matches!(
                nw3,
                BoardWakeOutcome::Tripped {
                    reason: BoardBreakerReason::WakeLimit {
                        wake_count: 2,
                        limit: 2,
                        ..
                    },
                    ..
                }
            ));
            Ok(())
        })
    }

    #[test]
    fn event_hook_fires_outside_db_lock_and_session_delete_cascades_cleanly() -> Result<()> {
        struct RecordingHook {
            events: Mutex<Vec<BoardEvent>>,
        }
        impl BoardEventHook for RecordingHook {
            fn on_board_event(&self, st: &Arc<State>, event: BoardEvent) {
                // Verify hook runs after DB lock is released by performing a read.
                let _ = st.read(|db| latest_post_id(db, "s1"));
                self.events.lock().expect("events lock").push(event);
            }
        }

        let (_dir, st) = setup_state()?;
        let hook = Arc::new(RecordingHook {
            events: Mutex::default(),
        });
        st.set_board_event_hook(hook.clone());
        st.write_silent(|db| insert_task(db, "s1", "t-a", "worker-a", &[], "running", 1, None))?;

        let limits = BoardCircuitLimits {
            max_posts_per_task: 1,
            ..Default::default()
        };
        let p1 = publish_post(
            &st,
            "/repo",
            &post_input(
                "s1",
                BoardAuthorKind::Worker,
                Some("t-a"),
                "worker-a",
                BoardPostKind::Contract,
                "first",
            ),
            &limits,
        )?;
        let mut p2_in = post_input(
            "s1",
            BoardAuthorKind::Coordinator,
            None,
            "coordinator",
            BoardPostKind::Contract,
            "second",
        );
        p2_in.reply_to = Some(p1.id);
        p2_in.supersedes = Some(p1.id);
        let p2 = publish_post(&st, "/repo", &p2_in, &limits)?;

        // Trigger post breaker through publish_post -> emits CircuitBreakerTripped.
        assert!(
            publish_post(
                &st,
                "/repo",
                &post_input(
                    "s1",
                    BoardAuthorKind::Worker,
                    Some("t-a"),
                    "worker-a",
                    BoardPostKind::Status,
                    "blocked",
                ),
                &limits,
            )
            .is_err()
        );

        let sleep = submit_sleep_intent(
            &st,
            "/repo",
            &BoardSleepInput {
                requirement: "s1".into(),
                task_id: "t-a".into(),
                after_post_id: Some(p2.id),
                reason: "done waiting".into(),
                wait_for: Vec::new(),
            },
        )?;
        let BoardSleepOutcome::Sleeping { cursor: sleep_cur } = sleep else {
            panic!("expected Sleeping outcome");
        };
        st.emit_board_event(BoardEvent::WakeRecorded {
            root: "/repo".into(),
            requirement: "s1".into(),
            task_id: "t-a".into(),
            waker_key: "coordinator".into(),
            rework: false,
            cursor: sleep_cur,
        });
        st.emit_board_event(BoardEvent::SleepStateCleared {
            root: "/repo".into(),
            requirement: "s1".into(),
            task_id: "t-a".into(),
        });

        let recorded = hook.events.lock().expect("events lock").clone();
        assert_eq!(recorded.len(), 6);
        assert!(matches!(recorded[0], BoardEvent::PostCreated { .. }));
        assert!(matches!(recorded[1], BoardEvent::PostCreated { .. }));
        assert!(matches!(
            recorded[2],
            BoardEvent::CircuitBreakerTripped {
                reason: BoardBreakerReason::TaskPostLimit { .. },
                ..
            }
        ));
        assert!(matches!(recorded[3], BoardEvent::SleepIntentRecorded { .. }));
        assert!(matches!(recorded[4], BoardEvent::WakeRecorded { .. }));
        assert!(matches!(recorded[5], BoardEvent::SleepStateCleared { .. }));

        // Cascade delete of session removes posts (with self-FKs and task FKs) and cursors cleanly.
        st.write_silent(|db| {
            db.execute("DELETE FROM sessions WHERE id = 's1'", [])?;
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
            let posts_left: i64 = db.query_row(
                "SELECT count(*) FROM board_posts WHERE requirement = 's1'",
                [],
                |r| r.get(0),
            )?;
            let cursors_left: i64 = db.query_row(
                "SELECT count(*) FROM board_cursors WHERE requirement = 's1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(posts_left, 0);
            assert_eq!(cursors_left, 0);
            Ok(())
        })
    }
}
