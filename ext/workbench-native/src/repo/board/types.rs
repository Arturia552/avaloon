//! Shared types, constants, key normalization, and row deserializers for the session board.

use crate::state::State;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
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
/// Default page size for [`super::read_posts`] when `limit` is omitted.
pub const DEFAULT_READ_LIMIT: usize = 50;
/// Maximum page size allowed by [`super::read_posts`].
pub const MAX_READ_LIMIT: usize = 500;

pub(super) const BOARD_POST_COLUMNS: &str = "p.id, p.requirement, p.rev, p.author_kind, p.author_task_id, \
    p.author_key, p.author_attempt, p.kind, p.body, p.mentions, p.reply_to, p.supersedes, \
    p.pinned, p.created_at, p.attachments";

pub(super) const BOARD_CURSOR_COLUMNS: &str = "requirement, task_id, last_read_post_id, \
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

/// Attachment metadata persisted inside `board_posts.attachments`, pointing to `board-file:<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardPostAttachment {
    /// Snapshot handle formatted as `board-file:<id>`.
    pub path: String,
    /// Sanitized display filename.
    pub name: String,
    /// Detected MIME type (for example `"image/png"` or `"text/plain"`).
    pub mime: String,
    /// Decoded payload size in bytes.
    pub bytes: i64,
}

impl BoardPostAttachment {
    /// Extracts the snapshot file ID when `path` carries the `board-file:` prefix.
    #[must_use]
    pub fn file_id(&self) -> Option<&str> {
        self.path
            .strip_prefix(super::attachments::BOARD_FILE_PREFIX)
            .filter(|s| !s.is_empty())
    }

    /// Returns whether this attachment has an `image/*` MIME type.
    #[must_use]
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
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
    #[serde(default)]
    pub attachments: Vec<BoardPostAttachment>,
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

/// Query parameters for incremental or filtered reads via [`super::read_posts`].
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

/// Paginated result returned by [`super::read_posts`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BoardReadResult {
    pub posts: Vec<BoardPost>,
    pub latest_post_id: i64,
    pub cursor_post_id: Option<i64>,
    pub has_more: bool,
}

/// Input payload for creating a new post via [`super::create_post`] or [`super::create_post_with_attachments`].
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

/// Input payload for registering a watermark-guarded sleep intent via [`super::record_sleep_intent`].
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

/// Outcome of an atomic [`super::record_sleep_intent`] check.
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

/// Input payload for evaluating and recording a task wake via [`super::check_and_record_wake`].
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

/// Outcome of evaluating circuit breakers and recording a wake via [`super::check_and_record_wake`].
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

/// Hard circuit-breaker thresholds for board posting, worker memory proposals, and wake routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, rename_all = "camelCase")]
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
    /// Maximum new repository memory proposals a single worker attempt may submit.
    pub max_memory_proposals_per_attempt: u32,
    /// Maximum new repository memory proposals a single worker task may submit within a session.
    pub max_memory_proposals_per_task: u32,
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
            max_memory_proposals_per_attempt: 2,
            max_memory_proposals_per_task: 4,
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

/// Typed error returned inside `anyhow::Error` when [`super::create_post`] trips a hard post circuit breaker.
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

/// Session board context assembled for a worker prompt or wake turn via [`super::worker_board_context`].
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
/// watchdog scheduling). Mounted onto [`State`] via [`super::RuntimeBoardRouter`].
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

pub(super) fn from_sql_err<E: std::error::Error + Send + Sync + 'static>(
    idx: usize,
    ty: rusqlite::types::Type,
    err: E,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(idx, ty, Box::new(err))
}

pub(super) fn row_to_post(row: &rusqlite::Row<'_>) -> rusqlite::Result<BoardPost> {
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
    let attachments_raw: String = row.get(14)?;
    let attachments: Vec<BoardPostAttachment> = serde_json::from_str(&attachments_raw)
        .map_err(|err| from_sql_err(14, rusqlite::types::Type::Text, err))?;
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
        attachments,
    })
}

pub(super) fn row_to_cursor(row: &rusqlite::Row<'_>) -> rusqlite::Result<BoardCursor> {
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

#[derive(Debug, Clone)]
pub(in crate::repo) struct ActiveTask {
    pub(in crate::repo) id: String,
    pub(in crate::repo) key: String,
    pub(in crate::repo) state: String,
    pub(in crate::repo) depends_on: Vec<String>,
}

pub(in crate::repo) fn extract_depends_on(definition: &str) -> Vec<String> {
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

pub(in crate::repo) fn load_active_tasks(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<ActiveTask>> {
    let mut stmt = db.prepare_cached(
        "SELECT id, plan_key, state, definition
         FROM tasks
         WHERE requirement = ?1 AND enabled = 1
         ORDER BY ordinal, rowid",
    )?;
    let rows = stmt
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
    Ok(rows)
}

pub(super) fn load_task_meta(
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
