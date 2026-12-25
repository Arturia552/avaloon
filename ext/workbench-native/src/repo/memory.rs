//! Repository-scoped persistent memory store, proposal workflow, context budgeting,
//! Markdown export, and idempotent cross-PC handoff merging.

use crate::{
    repo::board::{self, BoardAuthorKind, BoardPostKind},
    state::{id, now},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fmt::{self, Write as _},
    str::FromStr,
};

/// Maximum UTF-8 character count accepted for a repository memory title.
pub const MAX_TITLE_CHARS: usize = 200;
/// Maximum UTF-8 character count accepted for a repository memory body.
pub const MAX_BODY_CHARS: usize = 8_000;
/// Maximum normalized tags stored on a single repository memory.
pub const MAX_TAGS_PER_MEMORY: usize = 16;
/// Maximum UTF-8 character count accepted for a single normalized tag.
pub const MAX_TAG_CHARS: usize = 64;
/// Default page size for [`list`] when `limit` is omitted.
pub const DEFAULT_LIST_LIMIT: usize = 200;
/// Maximum page size allowed by [`list`].
pub const MAX_LIST_LIMIT: usize = 1_000;
/// Maximum pending (`proposed`) memories allowed per repository to prevent runaway agent spam.
pub const MAX_PENDING_PROPOSALS_PER_REPO: usize = 64;
/// Default item cap for coordinator prompt context via [`active_memories_for_context`].
pub const DEFAULT_CONTEXT_MAX_ITEMS: usize = 32;
/// Default character budget for coordinator prompt context via [`active_memories_for_context`].
pub const DEFAULT_CONTEXT_MAX_CHARS: usize = 6_000;
/// Default item cap for worker pinned memories via [`pinned_memories_for_worker`].
pub const DEFAULT_WORKER_PINNED_MAX_ITEMS: usize = 12;
/// Default character budget for worker pinned memories via [`pinned_memories_for_worker`].
pub const DEFAULT_WORKER_PINNED_MAX_CHARS: usize = 2_400;
/// Per-item body cap applied inside context projection slices.
pub const MAX_MEMORY_ITEM_CHARS: usize = 1_200;

const MEMORY_COLUMNS: &str = "id, root, kind, status, title, body, tags, pinned, \
    source_session_id, source_post_id, supersedes_id, author_kind, author_key, \
    created_at, updated_at";

/// Error returned when parsing a [`RepoMemoryKind`] or [`RepoMemoryStatus`] string fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseMemoryEnumError {
    kind: &'static str,
    value: String,
}

impl fmt::Display for ParseMemoryEnumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {}", self.kind, self.value)
    }
}

impl std::error::Error for ParseMemoryEnumError {}

/// Semantic category of a repository memory entry.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RepoMemoryKind {
    Architecture,
    Contract,
    Decision,
    Convention,
    Pitfall,
    Workflow,
}

impl RepoMemoryKind {
    pub const ALL: &'static [Self] = &[
        Self::Architecture,
        Self::Contract,
        Self::Decision,
        Self::Convention,
        Self::Pitfall,
        Self::Workflow,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Architecture => "architecture",
            Self::Contract => "contract",
            Self::Decision => "decision",
            Self::Convention => "convention",
            Self::Pitfall => "pitfall",
            Self::Workflow => "workflow",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Architecture => "架构",
            Self::Contract => "契约",
            Self::Decision => "裁决",
            Self::Convention => "约定",
            Self::Pitfall => "踩坑",
            Self::Workflow => "流程",
        }
    }

    /// Maps a session board post kind into its default persistent repository memory kind.
    #[must_use]
    pub const fn from_board_post_kind(kind: BoardPostKind) -> Self {
        match kind {
            BoardPostKind::Contract => Self::Contract,
            BoardPostKind::Decision => Self::Decision,
            BoardPostKind::Blocker => Self::Pitfall,
            BoardPostKind::Handoff | BoardPostKind::Answer => Self::Architecture,
            BoardPostKind::Notice
            | BoardPostKind::Request
            | BoardPostKind::Question
            | BoardPostKind::Status => Self::Convention,
        }
    }
}

impl fmt::Display for RepoMemoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RepoMemoryKind {
    type Err = ParseMemoryEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "architecture" => Ok(Self::Architecture),
            "contract" => Ok(Self::Contract),
            "decision" => Ok(Self::Decision),
            "convention" => Ok(Self::Convention),
            "pitfall" => Ok(Self::Pitfall),
            "workflow" => Ok(Self::Workflow),
            _ => Err(ParseMemoryEnumError {
                kind: "RepoMemoryKind",
                value: s.to_owned(),
            }),
        }
    }
}

/// Lifecycle state of a repository memory entry.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RepoMemoryStatus {
    /// Proposed by an agent and awaiting user approval.
    Proposed,
    /// Accepted and active; eligible for prompt context injection and pinning.
    Active,
    /// Replaced by a newer active memory via [`supersede`].
    Superseded,
    /// Soft-archived by the user; excluded from context but preserved in history.
    Archived,
    /// Rejected proposal; excluded from pending count and context.
    Rejected,
}

impl RepoMemoryStatus {
    pub const ALL: &'static [Self] = &[
        Self::Proposed,
        Self::Active,
        Self::Superseded,
        Self::Archived,
        Self::Rejected,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Archived => "archived",
            Self::Rejected => "rejected",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Proposed => "待审",
            Self::Active => "生效中",
            Self::Superseded => "已替代",
            Self::Archived => "已归档",
            Self::Rejected => "已拒绝",
        }
    }
}

impl fmt::Display for RepoMemoryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RepoMemoryStatus {
    type Err = ParseMemoryEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "proposed" => Ok(Self::Proposed),
            "active" => Ok(Self::Active),
            "superseded" => Ok(Self::Superseded),
            "archived" => Ok(Self::Archived),
            "rejected" => Ok(Self::Rejected),
            _ => Err(ParseMemoryEnumError {
                kind: "RepoMemoryStatus",
                value: s.to_owned(),
            }),
        }
    }
}

/// A persisted row in `repo_memories`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMemory {
    pub id: String,
    pub root: String,
    pub kind: RepoMemoryKind,
    pub status: RepoMemoryStatus,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pinned: bool,
    pub source_session_id: Option<String>,
    pub source_post_id: Option<i64>,
    pub supersedes_id: Option<String>,
    pub author_kind: BoardAuthorKind,
    pub author_key: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Filter parameters for querying repository memories via [`list`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoMemoryQuery {
    /// Restrict results to these statuses (empty returns all statuses).
    #[serde(default)]
    pub statuses: Vec<RepoMemoryStatus>,
    /// Restrict results to these kinds (empty returns all kinds).
    #[serde(default)]
    pub kinds: Vec<RepoMemoryKind>,
    /// Restrict results to memories containing this normalized tag.
    pub tag: Option<String>,
    /// Case-insensitive substring filter over title, body, and tags.
    pub search: Option<String>,
    /// Restrict results to pinned memories only.
    #[serde(default)]
    pub pinned_only: bool,
    /// Maximum results returned, clamped to `1..=MAX_LIST_LIMIT` (default [`DEFAULT_LIST_LIMIT`]).
    pub limit: Option<usize>,
}

/// Input payload for creating a repository memory via [`create`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateRepoMemoryInput {
    pub kind: RepoMemoryKind,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pinned: bool,
    /// Initial lifecycle status; defaults to [`RepoMemoryStatus::Active`].
    pub status: Option<RepoMemoryStatus>,
    pub source_session_id: Option<String>,
    pub source_post_id: Option<i64>,
    pub supersedes_id: Option<String>,
    pub author_kind: Option<BoardAuthorKind>,
    pub author_key: Option<String>,
}

/// Input payload for mutating fields of an existing repository memory via [`update`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRepoMemoryInput {
    pub kind: Option<RepoMemoryKind>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub tags: Option<Vec<String>>,
    pub pinned: Option<bool>,
}

/// Input payload for superseding an existing memory via [`supersede`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SupersedeRepoMemoryInput {
    /// Optional kind override; inherits the superseded memory's kind when `None`.
    pub kind: Option<RepoMemoryKind>,
    pub title: String,
    pub body: String,
    /// Optional tag override; inherits the superseded memory's tags when `None`.
    pub tags: Option<Vec<String>>,
    /// Optional pin override; inherits the superseded memory's pin state when `None`.
    pub pinned: Option<bool>,
    pub source_session_id: Option<String>,
    pub source_post_id: Option<i64>,
    pub author_kind: Option<BoardAuthorKind>,
    pub author_key: Option<String>,
}

/// Result returned by [`supersede`] containing both the superseded row and its replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SupersedeOutcome {
    pub superseded: RepoMemory,
    pub replacement: RepoMemory,
}

/// Optional overrides when promoting a session board post via [`promote_board_post`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromoteBoardPostInput {
    /// Optional kind override; defaults via [`RepoMemoryKind::from_board_post_kind`].
    pub kind: Option<RepoMemoryKind>,
    /// Optional title override; defaults to a derived heading from `post.body`.
    pub title: Option<String>,
    /// Optional body override; defaults to `post.body` (truncated if exceeding [`MAX_BODY_CHARS`]).
    pub body: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Optional pin override; defaults to `post.pinned` when `status` is `Active`.
    pub pinned: Option<bool>,
    /// Optional initial status; defaults to [`RepoMemoryStatus::Active`].
    pub status: Option<RepoMemoryStatus>,
    pub author_kind: Option<BoardAuthorKind>,
    pub author_key: Option<String>,
}

/// Input payload for submitting a pending agent memory proposal via [`propose_memory`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProposeRepoMemoryInput {
    pub kind: RepoMemoryKind,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub source_session_id: Option<String>,
    pub source_post_id: Option<i64>,
    pub supersedes_id: Option<String>,
    pub author_kind: BoardAuthorKind,
    pub author_key: String,
}

/// A single repository memory entry trimmed to fit a prompt character budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextMemoryItem {
    pub id: String,
    pub kind: RepoMemoryKind,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub pinned: bool,
    pub truncated: bool,
    pub updated_at: i64,
}

/// Budget-trimmed collection of repository memories for coordinator or worker prompt injection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryContextSlice {
    pub items: Vec<ContextMemoryItem>,
    pub total_matching: usize,
    pub omitted_count: usize,
    pub used_chars: usize,
}

impl MemoryContextSlice {
    /// Returns whether no memory entries were included in this slice.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Controls which memory statuses are exported by [`export_markdown`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemoryExportScope {
    /// Export only `active` memories.
    #[default]
    ActiveOnly,
    /// Export `active` and `proposed` memories.
    ActiveAndProposed,
    /// Export memories in every status.
    All,
}

/// Summary counters returned by [`merge_handoff_memories`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MemoryMergeSummary {
    pub inserted: usize,
    pub updated: usize,
    pub skipped: usize,
}

fn from_sql_err<E: std::error::Error + Send + Sync + 'static>(
    idx: usize,
    ty: rusqlite::types::Type,
    err: E,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(idx, ty, Box::new(err))
}

fn row_to_memory(row: &rusqlite::Row<'_>) -> rusqlite::Result<RepoMemory> {
    let kind_raw: String = row.get(2)?;
    let kind = RepoMemoryKind::from_str(&kind_raw)
        .map_err(|err| from_sql_err(2, rusqlite::types::Type::Text, err))?;
    let status_raw: String = row.get(3)?;
    let status = RepoMemoryStatus::from_str(&status_raw)
        .map_err(|err| from_sql_err(3, rusqlite::types::Type::Text, err))?;
    let tags_raw: String = row.get(6)?;
    let tags: Vec<String> = serde_json::from_str(&tags_raw)
        .map_err(|err| from_sql_err(6, rusqlite::types::Type::Text, err))?;
    let pinned_raw: i64 = row.get(7)?;
    let author_kind_raw: String = row.get(11)?;
    let author_kind = BoardAuthorKind::from_str(&author_kind_raw)
        .map_err(|err| from_sql_err(11, rusqlite::types::Type::Text, err))?;
    Ok(RepoMemory {
        id: row.get(0)?,
        root: row.get(1)?,
        kind,
        status,
        title: row.get(4)?,
        body: row.get(5)?,
        tags,
        pinned: pinned_raw != 0,
        source_session_id: row.get(8)?,
        source_post_id: row.get(9)?,
        supersedes_id: row.get(10)?,
        author_kind,
        author_key: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

/// Normalizes and validates a memory title (single line, non-empty, within [`MAX_TITLE_CHARS`]).
///
/// # Errors
/// Returns an error if the normalized title is empty, contains control characters, or exceeds [`MAX_TITLE_CHARS`].
pub fn validate_title(raw: &str) -> Result<String> {
    let normalized = raw
        .replace("\r\n", " ")
        .replace(['\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    ensure!(!normalized.is_empty(), "仓库记忆标题不能为空");
    ensure!(
        !normalized.chars().any(char::is_control),
        "仓库记忆标题包含非法控制字符"
    );
    ensure!(
        normalized.chars().count() <= MAX_TITLE_CHARS,
        "仓库记忆标题超过字数上限 ({MAX_TITLE_CHARS})"
    );
    Ok(normalized)
}

/// Normalizes line endings and validates a memory body (non-empty, within [`MAX_BODY_CHARS`]).
///
/// # Errors
/// Returns an error if the trimmed body is empty or exceeds [`MAX_BODY_CHARS`].
pub fn validate_body(raw: &str) -> Result<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    ensure!(!trimmed.is_empty(), "仓库记忆内容不能为空");
    ensure!(
        trimmed.chars().count() <= MAX_BODY_CHARS,
        "仓库记忆内容超过字数上限 ({MAX_BODY_CHARS})"
    );
    Ok(trimmed.to_owned())
}

/// Normalizes and deduplicates a single tag (trims whitespace, strips leading `#`, lowercases ASCII).
///
/// # Errors
/// Returns an error if a non-empty tag contains whitespace/control characters/`#` or exceeds [`MAX_TAG_CHARS`].
pub fn normalize_tag(raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let tag = trimmed.strip_prefix('#').unwrap_or(trimmed);
    ensure!(
        !tag.is_empty()
            && tag.chars().count() <= MAX_TAG_CHARS
            && !tag
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '#'),
        "无效的仓库记忆标签: {trimmed}"
    );
    Ok(Some(tag.to_ascii_lowercase()))
}

/// Normalizes, deduplicates, and bounds a list of memory tags.
///
/// # Errors
/// Returns an error if any tag is invalid or the deduplicated list exceeds [`MAX_TAGS_PER_MEMORY`].
pub fn normalize_tags(raw: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut seen = HashSet::with_capacity(raw.len());
    for entry in raw {
        let Some(tag) = normalize_tag(entry)? else {
            continue;
        };
        if seen.insert(tag.clone()) {
            out.push(tag);
        }
    }
    ensure!(
        out.len() <= MAX_TAGS_PER_MEMORY,
        "仓库记忆标签数量超过上限 ({MAX_TAGS_PER_MEMORY})"
    );
    Ok(out)
}

pub(super) fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    if max_chars == 0 {
        return (String::new(), !text.is_empty());
    }
    if text.char_indices().nth(max_chars).is_none() {
        return (text.to_owned(), false);
    }
    if max_chars <= 3 {
        let cut = text
            .char_indices()
            .nth(max_chars)
            .map_or(text.len(), |(idx, _)| idx);
        return (text[..cut].to_owned(), true);
    }
    let keep = max_chars - 3;
    let cut = text
        .char_indices()
        .nth(keep)
        .map_or(text.len(), |(idx, _)| idx);
    let prefix = text[..cut].trim_end();
    (format!("{prefix}..."), true)
}

fn derive_title_from_body(body: &str, post_id: i64) -> String {
    const DERIVED_TITLE_LIMIT: usize = 80;
    let candidate = body
        .lines()
        .map(str::trim)
        .find_map(|line| {
            let cleaned = line
                .trim_start_matches(['#', '-', '*', '>', ' ', '\t'])
                .trim();
            (!cleaned.is_empty()).then_some(cleaned)
        })
        .unwrap_or("");
    if candidate.is_empty() {
        return format!("公告板记忆 #{post_id}");
    }
    let (short, _) = truncate_chars(candidate, DERIVED_TITLE_LIMIT);
    validate_title(&short).unwrap_or_else(|_| format!("公告板记忆 #{post_id}"))
}

fn ensure_project_exists(db: &Connection, root: &str) -> Result<()> {
    ensure!(!root.trim().is_empty(), "仓库根目录不能为空");
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE root = ?1)",
        [root],
        |r| r.get(0),
    )?;
    ensure!(exists, "仓库不存在");
    Ok(())
}

fn resolve_source_refs(
    db: &Connection,
    root: &str,
    source_session_id: Option<&str>,
    source_post_id: Option<i64>,
) -> Result<(Option<String>, Option<i64>)> {
    let session_id = source_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(sid) = session_id.as_deref() {
        let valid: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1 AND root = ?2)",
            params![sid, root],
            |r| r.get(0),
        )?;
        ensure!(valid, "来源会话不存在或不属于当前仓库");
    }
    let post_session: Option<String> = match source_post_id {
        Some(pid) => {
            ensure!(pid > 0, "无效的来源公告板帖子编号");
            let post_req: Option<String> = db
                .query_row(
                    "SELECT p.requirement
                     FROM board_posts p
                     JOIN sessions s ON s.id = p.requirement
                     WHERE p.id = ?1 AND s.root = ?2",
                    params![pid, root],
                    |r| r.get(0),
                )
                .optional()?;
            let post_req = post_req.context("来源公告板帖子不存在或不属于当前仓库")?;
            if let Some(sid) = session_id.as_deref() {
                ensure!(post_req == sid, "来源公告板帖子不属于指定会话");
            }
            Some(post_req)
        }
        None => None,
    };
    Ok((session_id.or(post_session), source_post_id))
}

fn resolve_supersedes_id(
    db: &Connection,
    root: &str,
    supersedes_id: Option<&str>,
) -> Result<Option<String>> {
    let Some(target_id) = supersedes_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM repo_memories WHERE id = ?1 AND root = ?2)",
        params![target_id, root],
        |r| r.get(0),
    )?;
    ensure!(exists, "替代的目标仓库记忆不存在或不属于当前仓库");
    Ok(Some(target_id.to_owned()))
}

fn resolve_author(
    author_kind: Option<BoardAuthorKind>,
    author_key: Option<&str>,
) -> Result<(BoardAuthorKind, String)> {
    let kind = author_kind.unwrap_or(BoardAuthorKind::User);
    let key = match author_key.and_then(|raw| board::normalize_key(raw).transpose()) {
        Some(res) => res?,
        None => {
            let default = kind.default_key();
            ensure!(!default.is_empty(), "worker 仓库记忆必须指定 authorKey");
            default.to_owned()
        }
    };
    Ok((kind, key))
}

/// Fetches a single repository memory by `(root, id)`, if present.
///
/// # Errors
/// Returns an error if the SQLite query or row deserialization fails.
pub fn get(db: &Connection, root: &str, memory_id: &str) -> Result<Option<RepoMemory>> {
    if memory_id.trim().is_empty() {
        return Ok(None);
    }
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {MEMORY_COLUMNS} FROM repo_memories WHERE root = ?1 AND id = ?2"
    ))?;
    Ok(stmt
        .query_row(params![root, memory_id], row_to_memory)
        .optional()?)
}

/// Lists repository memories for `root` filtered by `query`, ordered by `pinned DESC, updated_at DESC`.
///
/// # Errors
/// Returns an error if query filters are invalid or SQLite queries fail.
pub fn list(db: &Connection, root: &str, query: &RepoMemoryQuery) -> Result<Vec<RepoMemory>> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);

    let mut sql = format!("SELECT {MEMORY_COLUMNS} FROM repo_memories WHERE root = ?");
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(root.to_owned())];

    if !query.statuses.is_empty() {
        let mut unique = Vec::with_capacity(query.statuses.len());
        for &status in &query.statuses {
            if !unique.contains(&status) {
                unique.push(status);
            }
        }
        sql.push_str(" AND status IN (");
        for (idx, status) in unique.iter().enumerate() {
            if idx > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(SqlValue::Text(status.as_str().to_owned()));
        }
        sql.push(')');
    }

    if !query.kinds.is_empty() {
        let mut unique = Vec::with_capacity(query.kinds.len());
        for &kind in &query.kinds {
            if !unique.contains(&kind) {
                unique.push(kind);
            }
        }
        sql.push_str(" AND kind IN (");
        for (idx, kind) in unique.iter().enumerate() {
            if idx > 0 {
                sql.push(',');
            }
            sql.push('?');
            values.push(SqlValue::Text(kind.as_str().to_owned()));
        }
        sql.push(')');
    }

    if let Some(raw_tag) = query.tag.as_deref()
        && let Some(tag) = normalize_tag(raw_tag)?
    {
        sql.push_str(" AND EXISTS(SELECT 1 FROM json_each(tags) t WHERE t.value = ?)");
        values.push(SqlValue::Text(tag));
    }

    let mut rust_search_lower: Option<String> = None;
    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if crate::repo::context_recall::is_fts_trigram_phrase(search) {
            let fts_expr = crate::repo::context_recall::fts_escape_phrase(search);
            sql.push_str(
                " AND id IN (SELECT memory_id FROM repo_memories_fts WHERE root = ? AND repo_memories_fts MATCH ?)",
            );
            values.push(SqlValue::Text(root.to_owned()));
            values.push(SqlValue::Text(fts_expr));
        } else if search.is_ascii() {
            let needle = search.to_lowercase();
            sql.push_str(
                " AND (instr(lower(title), ?) > 0 \
                  OR instr(lower(body), ?) > 0 \
                  OR EXISTS(SELECT 1 FROM json_each(tags) t WHERE instr(lower(t.value), ?) > 0))",
            );
            values.push(SqlValue::Text(needle.clone()));
            values.push(SqlValue::Text(needle.clone()));
            values.push(SqlValue::Text(needle));
        } else {
            rust_search_lower = Some(search.to_lowercase());
        }
    }

    if query.pinned_only {
        sql.push_str(" AND pinned = 1");
    }

    sql.push_str(" ORDER BY pinned DESC, updated_at DESC, created_at DESC, id ASC");
    if rust_search_lower.is_none() {
        sql.push_str(" LIMIT ?");
        values.push(SqlValue::Integer(limit as i64));
    }

    let mut stmt = db.prepare(&sql)?;
    if let Some(needle) = rust_search_lower {
        let mut rows = stmt.query(params_from_iter(values))?;
        let mut out = Vec::with_capacity(limit.min(32));
        while let Some(row) = rows.next()? {
            let mem = row_to_memory(row)?;
            let matched = mem.title.to_lowercase().contains(&needle)
                || mem.body.to_lowercase().contains(&needle)
                || mem.tags.iter().any(|t| t.to_lowercase().contains(&needle));
            if matched {
                out.push(mem);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    } else {
        let rows = stmt
            .query_map(params_from_iter(values), row_to_memory)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

/// Creates a new repository memory entry after validating metadata and foreign references.
///
/// # Errors
/// Returns an error if `root` does not exist, fields fail validation, non-active memories attempt
/// to pin, or SQLite writes fail.
pub fn create(
    db: &Connection,
    root: &str,
    input: &CreateRepoMemoryInput,
) -> Result<RepoMemory> {
    ensure_project_exists(db, root)?;
    let status = input.status.unwrap_or(RepoMemoryStatus::Active);
    ensure!(
        !input.pinned || status == RepoMemoryStatus::Active,
        "仅生效中的仓库记忆可以置顶"
    );
    let title = validate_title(&input.title)?;
    let body = validate_body(&input.body)?;
    let tags = normalize_tags(&input.tags)?;
    let (source_session_id, source_post_id) = resolve_source_refs(
        db,
        root,
        input.source_session_id.as_deref(),
        input.source_post_id,
    )?;
    let supersedes_id = resolve_supersedes_id(db, root, input.supersedes_id.as_deref())?;
    let (author_kind, author_key) =
        resolve_author(input.author_kind, input.author_key.as_deref())?;

    let memory_id = id();
    let ts = now();
    let tags_json = serde_json::to_string(&tags)?;
    db.execute(
        "INSERT INTO repo_memories(
            id, root, kind, status, title, body, tags, pinned,
            source_session_id, source_post_id, supersedes_id,
            author_kind, author_key, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            &memory_id,
            root,
            input.kind.as_str(),
            status.as_str(),
            &title,
            &body,
            tags_json,
            i64::from(input.pinned),
            source_session_id.as_deref(),
            source_post_id,
            supersedes_id.as_deref(),
            author_kind.as_str(),
            &author_key,
            ts,
            ts,
        ],
    )?;

    Ok(RepoMemory {
        id: memory_id,
        root: root.to_owned(),
        kind: input.kind,
        status,
        title,
        body,
        tags,
        pinned: input.pinned,
        source_session_id,
        source_post_id,
        supersedes_id,
        author_kind,
        author_key,
        created_at: ts,
        updated_at: ts,
    })
}

/// Updates editable fields (`kind`, `title`, `body`, `tags`, `pinned`) on an existing memory.
///
/// # Errors
/// Returns an error if the memory does not exist, validation fails, or pinning is requested on a
/// non-active memory.
pub fn update(
    db: &Connection,
    root: &str,
    memory_id: &str,
    input: &UpdateRepoMemoryInput,
) -> Result<RepoMemory> {
    let existing = get(db, root, memory_id)?.context("仓库记忆不存在")?;
    let kind = input.kind.unwrap_or(existing.kind);
    let title = match input.title.as_deref() {
        Some(raw) => validate_title(raw)?,
        None => existing.title,
    };
    let body = match input.body.as_deref() {
        Some(raw) => validate_body(raw)?,
        None => existing.body,
    };
    let tags = match input.tags.as_deref() {
        Some(raw) => normalize_tags(raw)?,
        None => existing.tags,
    };
    let pinned = match input.pinned {
        Some(true) => {
            ensure!(
                existing.status == RepoMemoryStatus::Active,
                "仅生效中的仓库记忆可以置顶"
            );
            true
        }
        Some(false) => false,
        None => existing.pinned,
    };
    let updated_at = now();
    let tags_json = serde_json::to_string(&tags)?;
    db.execute(
        "UPDATE repo_memories
         SET kind = ?1, title = ?2, body = ?3, tags = ?4, pinned = ?5, updated_at = ?6
         WHERE root = ?7 AND id = ?8",
        params![
            kind.as_str(),
            &title,
            &body,
            tags_json,
            i64::from(pinned),
            updated_at,
            root,
            memory_id,
        ],
    )?;

    Ok(RepoMemory {
        kind,
        title,
        body,
        tags,
        pinned,
        updated_at,
        ..existing
    })
}

/// Permanently deletes a repository memory row, returning `true` if a row was removed.
///
/// # Errors
/// Returns an error if the SQLite delete fails.
pub fn delete(db: &Connection, root: &str, memory_id: &str) -> Result<bool> {
    let changed = db.execute(
        "DELETE FROM repo_memories WHERE root = ?1 AND id = ?2",
        params![root, memory_id],
    )?;
    Ok(changed == 1)
}

/// Transitions a repository memory's status (e.g. accept `Proposed -> Active`, reject, archive,
/// or reactivate), clearing `pinned` whenever leaving `Active`.
///
/// # Errors
/// Returns an error if the memory does not exist in `root` or SQLite update fails.
pub fn set_status(
    db: &Connection,
    root: &str,
    memory_id: &str,
    status: RepoMemoryStatus,
) -> Result<RepoMemory> {
    let existing = get(db, root, memory_id)?.context("仓库记忆不存在")?;
    let pinned = existing.pinned && status == RepoMemoryStatus::Active;
    let updated_at = now();
    db.execute(
        "UPDATE repo_memories
         SET status = ?1, pinned = ?2, updated_at = ?3
         WHERE root = ?4 AND id = ?5",
        params![status.as_str(), i64::from(pinned), updated_at, root, memory_id],
    )?;
    Ok(RepoMemory {
        status,
        pinned,
        updated_at,
        ..existing
    })
}

/// Pins or unpins an active repository memory.
///
/// # Errors
/// Returns an error if the memory does not exist or `pinned == true` on a non-active memory.
pub fn set_pinned(
    db: &Connection,
    root: &str,
    memory_id: &str,
    pinned: bool,
) -> Result<RepoMemory> {
    let existing = get(db, root, memory_id)?.context("仓库记忆不存在")?;
    ensure!(
        !pinned || existing.status == RepoMemoryStatus::Active,
        "仅生效中的仓库记忆可以置顶"
    );
    let updated_at = now();
    db.execute(
        "UPDATE repo_memories
         SET pinned = ?1, updated_at = ?2
         WHERE root = ?3 AND id = ?4",
        params![i64::from(pinned), updated_at, root, memory_id],
    )?;
    Ok(RepoMemory {
        pinned,
        updated_at,
        ..existing
    })
}

/// Replaces `target_id` with a new `Active` memory linked via `supersedes_id`, marking the old
/// entry `Superseded` and clearing its `pinned` flag.
///
/// # Errors
/// Returns an error if `target_id` does not exist, is already `Superseded`, or replacement
/// validation fails.
pub fn supersede(
    db: &Connection,
    root: &str,
    target_id: &str,
    input: &SupersedeRepoMemoryInput,
) -> Result<SupersedeOutcome> {
    let target = get(db, root, target_id)?.context("要替代的仓库记忆不存在")?;
    ensure!(
        target.status != RepoMemoryStatus::Superseded,
        "该仓库记忆已被替代"
    );

    let replacement_input = CreateRepoMemoryInput {
        kind: input.kind.unwrap_or(target.kind),
        title: input.title.clone(),
        body: input.body.clone(),
        tags: input.tags.clone().unwrap_or_else(|| target.tags.clone()),
        pinned: input.pinned.unwrap_or(target.pinned),
        status: Some(RepoMemoryStatus::Active),
        source_session_id: input
            .source_session_id
            .clone()
            .or_else(|| target.source_session_id.clone()),
        source_post_id: input.source_post_id.or(target.source_post_id),
        supersedes_id: Some(target.id.clone()),
        author_kind: input.author_kind,
        author_key: input.author_key.clone(),
    };
    let replacement = create(db, root, &replacement_input)?;
    let superseded = set_status(db, root, &target.id, RepoMemoryStatus::Superseded)?;
    Ok(SupersedeOutcome {
        superseded,
        replacement,
    })
}

/// Promotes a session board post into persistent repository memory, preserving source provenance.
///
/// # Errors
/// Returns an error if the session/post does not exist in `root`, an active or pending memory
/// already exists for `post_id`, or override validation fails.
pub fn promote_board_post(
    db: &Connection,
    root: &str,
    requirement: &str,
    post_id: i64,
    input: &PromoteBoardPostInput,
) -> Result<RepoMemory> {
    ensure_project_exists(db, root)?;
    let session_ok: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1 AND root = ?2)",
        params![requirement, root],
        |r| r.get(0),
    )?;
    ensure!(session_ok, "会话不存在或不属于当前仓库");
    let post = board::get_post(db, requirement, post_id)?
        .context("公告板帖子不存在或不属于当前会话")?;

    let duplicate: bool = db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM repo_memories
            WHERE root = ?1 AND source_post_id = ?2 AND status IN ('active', 'proposed')
        )",
        params![root, post.id],
        |r| r.get(0),
    )?;
    ensure!(!duplicate, "该公告板帖子已提升为仓库记忆");

    let status = input.status.unwrap_or(RepoMemoryStatus::Active);
    let kind = input
        .kind
        .unwrap_or_else(|| RepoMemoryKind::from_board_post_kind(post.kind));
    let body = match input.body.as_deref() {
        Some(raw) => raw.to_owned(),
        None => truncate_chars(&post.body, MAX_BODY_CHARS).0,
    };
    let title = match input.title.as_deref() {
        Some(raw) => raw.to_owned(),
        None => derive_title_from_body(&body, post.id),
    };
    let pinned = match input.pinned {
        Some(flag) => flag,
        None => post.pinned && status == RepoMemoryStatus::Active,
    };

    create(
        db,
        root,
        &CreateRepoMemoryInput {
            kind,
            title,
            body,
            tags: input.tags.clone(),
            pinned,
            status: Some(status),
            source_session_id: Some(requirement.to_owned()),
            source_post_id: Some(post.id),
            supersedes_id: None,
            author_kind: input.author_kind.or(Some(BoardAuthorKind::User)),
            author_key: input.author_key.clone(),
        },
    )
}

/// Validates project existence, optional `(source_session_id, source_post_id)` ownership,
/// and optional `supersedes_id` ownership for a repository memory proposal.
///
/// # Errors
/// Returns an error if the repository, session, board post, or target memory reference is invalid.
fn validate_proposal_refs(
    db: &Connection,
    root: &str,
    source_session_id: Option<&str>,
    source_post_id: Option<i64>,
    supersedes_id: Option<&str>,
) -> Result<()> {
    ensure_project_exists(db, root)?;
    let _ = resolve_source_refs(db, root, source_session_id, source_post_id)?;
    let _ = resolve_supersedes_id(db, root, supersedes_id)?;
    Ok(())
}

fn find_pending_proposal(
    db: &Connection,
    root: &str,
    kind: RepoMemoryKind,
    title: &str,
    body: &str,
) -> Result<Option<RepoMemory>> {
    Ok(db
        .prepare_cached(&format!(
            "SELECT {MEMORY_COLUMNS}
             FROM repo_memories
             WHERE root = ?1
               AND status = 'proposed'
               AND kind = ?2
               AND lower(title) = lower(?3)
               AND body = ?4
             ORDER BY updated_at DESC LIMIT 1"
        ))?
        .query_row(params![root, kind.as_str(), title, body], row_to_memory)
        .optional()?)
}

/// Counts repository memories proposed by a worker `author_key` within a specific session.
///
/// # Errors
/// Returns an error if `author_key` fails normalization or the SQLite query fails.
pub(crate) fn worker_session_proposal_count(
    db: &Connection,
    root: &str,
    session_id: &str,
    author_key: &str,
) -> Result<u32> {
    let normalized_key =
        board::normalize_key(author_key)?.context("worker 仓库记忆统计必须指定 authorKey")?;
    let count: i64 = db.query_row(
        "SELECT count(*)
         FROM repo_memories
         WHERE root = ?1
           AND source_session_id = ?2
           AND author_kind = 'worker'
           AND author_key = ?3",
        params![root, session_id, normalized_key],
        |r| r.get(0),
    )?;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

/// Submits an agent-proposed memory (`status = 'proposed'`, `pinned = false`) for user review,
/// running `before_insert` only when no identical pending proposal exists yet.
///
/// # Errors
/// Returns an error if validation, `before_insert`, or insertion fails, or if pending proposals
/// exceed [`MAX_PENDING_PROPOSALS_PER_REPO`].
pub(crate) fn propose_memory_with_guard<F>(
    db: &Connection,
    root: &str,
    input: &ProposeRepoMemoryInput,
    before_insert: F,
) -> Result<(RepoMemory, bool)>
where
    F: FnOnce(&Connection) -> Result<()>,
{
    validate_proposal_refs(
        db,
        root,
        input.source_session_id.as_deref(),
        input.source_post_id,
        input.supersedes_id.as_deref(),
    )?;
    let title = validate_title(&input.title)?;
    let body = validate_body(&input.body)?;

    if let Some(existing) = find_pending_proposal(db, root, input.kind, &title, &body)? {
        return Ok((existing, false));
    }

    before_insert(db)?;

    let pending = pending_proposal_count(db, root)?;
    ensure!(
        pending < MAX_PENDING_PROPOSALS_PER_REPO,
        "待审仓库记忆提议已达上限 ({MAX_PENDING_PROPOSALS_PER_REPO})"
    );

    let memory = create(
        db,
        root,
        &CreateRepoMemoryInput {
            kind: input.kind,
            title,
            body,
            tags: input.tags.clone(),
            pinned: false,
            status: Some(RepoMemoryStatus::Proposed),
            source_session_id: input.source_session_id.clone(),
            source_post_id: input.source_post_id,
            supersedes_id: input.supersedes_id.clone(),
            author_kind: Some(input.author_kind),
            author_key: Some(input.author_key.clone()),
        },
    )?;
    Ok((memory, true))
}

/// Submits an agent-proposed memory (`status = 'proposed'`, `pinned = false`) for user review.
/// Identical pending proposals `(kind, lower(title), body)` are deduplicated idempotently.
///
/// # Errors
/// Returns an error if validation fails or pending proposals exceed [`MAX_PENDING_PROPOSALS_PER_REPO`].
pub fn propose_memory(
    db: &Connection,
    root: &str,
    input: &ProposeRepoMemoryInput,
) -> Result<RepoMemory> {
    propose_memory_with_guard(db, root, input, |_| Ok(())).map(|(memory, _)| memory)
}

/// Counts `proposed` repository memories awaiting user approval in `root`.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn pending_proposal_count(db: &Connection, root: &str) -> Result<usize> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM repo_memories WHERE root = ?1 AND status = 'proposed'",
        [root],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

fn project_context_slice(
    memories: Vec<RepoMemory>,
    max_items: usize,
    max_chars: usize,
) -> MemoryContextSlice {
    const MIN_TRUNCATED_BODY_CHARS: usize = 16;
    let total_matching = memories.len();
    if max_items == 0 || max_chars == 0 || total_matching == 0 {
        return MemoryContextSlice {
            items: Vec::new(),
            total_matching,
            omitted_count: total_matching,
            used_chars: 0,
        };
    }

    let mut items = Vec::with_capacity(max_items.min(total_matching));
    let mut used_chars = 0usize;

    for mem in memories {
        if items.len() >= max_items || used_chars >= max_chars {
            break;
        }
        let remaining = max_chars - used_chars;
        let title_chars = mem.title.chars().count();
        let tags_chars: usize = mem.tags.iter().map(|t| t.chars().count() + 2).sum();
        let base_chars = title_chars.saturating_add(tags_chars);
        if remaining <= base_chars {
            break;
        }
        let body_budget = (remaining - base_chars).min(MAX_MEMORY_ITEM_CHARS);
        let body_len = mem.body.chars().count();
        if body_len > body_budget && body_budget < MIN_TRUNCATED_BODY_CHARS && !items.is_empty() {
            break;
        }
        let (body, truncated) = truncate_chars(&mem.body, body_budget);
        let item_chars = base_chars.saturating_add(body.chars().count());
        used_chars = used_chars.saturating_add(item_chars);
        items.push(ContextMemoryItem {
            id: mem.id,
            kind: mem.kind,
            title: mem.title,
            body,
            tags: mem.tags,
            pinned: mem.pinned,
            truncated,
            updated_at: mem.updated_at,
        });
    }

    let omitted_count = total_matching.saturating_sub(items.len());
    MemoryContextSlice {
        items,
        total_matching,
        omitted_count,
        used_chars,
    }
}

/// Returns active repository memories trimmed to `(max_items, max_chars)` for coordinator prompts,
/// prioritizing pinned memories and most recently updated entries.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn active_memories_for_context(
    db: &Connection,
    root: &str,
    max_items: usize,
    max_chars: usize,
) -> Result<MemoryContextSlice> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {MEMORY_COLUMNS}
         FROM repo_memories
         WHERE root = ?1 AND status = 'active'
         ORDER BY pinned DESC, updated_at DESC, created_at DESC, id ASC"
    ))?;
    let rows = stmt
        .query_map([root], row_to_memory)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(project_context_slice(rows, max_items, max_chars))
}

/// Returns pinned active repository memories trimmed to `(max_items, max_chars)` for worker prompts.
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn pinned_memories_for_worker(
    db: &Connection,
    root: &str,
    max_items: usize,
    max_chars: usize,
) -> Result<MemoryContextSlice> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {MEMORY_COLUMNS}
         FROM repo_memories
         WHERE root = ?1 AND status = 'active' AND pinned = 1
         ORDER BY updated_at DESC, created_at DESC, id ASC"
    ))?;
    let rows = stmt
        .query_map([root], row_to_memory)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(project_context_slice(rows, max_items, max_chars))
}

/// Exports repository memories in deterministic Markdown grouped by [`RepoMemoryKind`].
///
/// # Errors
/// Returns an error if the SQLite query fails.
pub fn export_markdown(
    db: &Connection,
    root: &str,
    scope: MemoryExportScope,
) -> Result<String> {
    let statuses = match scope {
        MemoryExportScope::ActiveOnly => vec![RepoMemoryStatus::Active],
        MemoryExportScope::ActiveAndProposed => {
            vec![RepoMemoryStatus::Active, RepoMemoryStatus::Proposed]
        }
        MemoryExportScope::All => Vec::new(),
    };
    let memories = list(
        db,
        root,
        &RepoMemoryQuery {
            statuses,
            limit: Some(MAX_LIST_LIMIT),
            ..Default::default()
        },
    )?;

    let mut out = String::from("# 仓库记忆\n");
    if memories.is_empty() {
        out.push_str("\n_暂无仓库记忆。_\n");
        return Ok(out);
    }

    for &kind in RepoMemoryKind::ALL {
        let group: Vec<&RepoMemory> = memories.iter().filter(|m| m.kind == kind).collect();
        if group.is_empty() {
            continue;
        }
        let _ = write!(out, "\n## {} ({})\n", kind.label(), kind.as_str());
        for mem in group {
            out.push_str("\n### ");
            if mem.pinned {
                out.push_str("[置顶] ");
            }
            if mem.status != RepoMemoryStatus::Active {
                let _ = write!(out, "[{}] ", mem.status.label());
            }
            out.push_str(&mem.title);
            out.push('\n');

            let mut meta = Vec::new();
            if !mem.tags.is_empty() {
                let rendered_tags = mem
                    .tags
                    .iter()
                    .map(|t| format!("#{t}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                meta.push(format!("标签: {rendered_tags}"));
            }
            meta.push(format!("来源: {} ({})", mem.author_key, mem.author_kind));
            if let Some(sup) = mem.supersedes_id.as_deref() {
                meta.push(format!("替代: `{sup}`"));
            }
            let _ = writeln!(out, "\n> {}", meta.join(" | "));
            out.push('\n');
            out.push_str(&mem.body);
            out.push('\n');
        }
    }

    Ok(out)
}

/// Idempotently merges incoming repository memories from a cross-PC handoff package into `root`.
///
/// Rewrites `root`, resolves local foreign keys safely (nulling missing session/post references),
/// performs two-pass `supersedes_id` linking, resolves same-root ID collisions via last-write-wins
/// on `updated_at`, and remaps UUIDs if an ID already lives under another local clone root.
///
/// # Errors
/// Returns an error if `root` does not exist or any incoming memory fails field validation.
pub fn merge_handoff_memories(
    db: &Connection,
    root: &str,
    incoming: &[RepoMemory],
) -> Result<MemoryMergeSummary> {
    ensure_project_exists(db, root)?;
    if incoming.is_empty() {
        return Ok(MemoryMergeSummary::default());
    }

    let mut summary = MemoryMergeSummary::default();
    let mut id_map: HashMap<String, String> = HashMap::with_capacity(incoming.len());
    let mut pending_supersedes: Vec<(String, String)> = Vec::new();

    for raw in incoming {
        let orig_id = raw.id.trim();
        ensure!(!orig_id.is_empty(), "迁移仓库记忆缺少 id");
        let title = validate_title(&raw.title)?;
        let body = validate_body(&raw.body)?;
        let tags = normalize_tags(&raw.tags)?;
        let tags_json = serde_json::to_string(&tags)?;
        let (_, author_key) = resolve_author(Some(raw.author_kind), Some(&raw.author_key))?;
        let pinned = raw.pinned && raw.status == RepoMemoryStatus::Active;
        let created_at = raw.created_at.max(0);
        let updated_at = raw.updated_at.max(created_at);

        let local_session_id = raw
            .source_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|sid| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1 AND root = ?2)",
                    params![sid, root],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(false)
            })
            .map(str::to_owned);
        let local_post_id = match (local_session_id.as_deref(), raw.source_post_id) {
            (Some(sid), Some(pid)) if pid > 0 => {
                let exists = db
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM board_posts WHERE id = ?1 AND requirement = ?2)",
                        params![pid, sid],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap_or(false);
                exists.then_some(pid)
            }
            _ => None,
        };

        let existing: Option<(String, i64)> = db
            .query_row(
                "SELECT root, updated_at FROM repo_memories WHERE id = ?1",
                [orig_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let target_id = match existing {
            Some((existing_root, existing_updated_at)) if existing_root == root => {
                id_map.insert(orig_id.to_owned(), orig_id.to_owned());
                if updated_at > existing_updated_at {
                    db.execute(
                        "UPDATE repo_memories
                         SET kind = ?1, status = ?2, title = ?3, body = ?4, tags = ?5,
                             pinned = ?6, author_kind = ?7, author_key = ?8, updated_at = ?9
                         WHERE id = ?10 AND root = ?11",
                        params![
                            raw.kind.as_str(),
                            raw.status.as_str(),
                            &title,
                            &body,
                            &tags_json,
                            i64::from(pinned),
                            raw.author_kind.as_str(),
                            &author_key,
                            updated_at,
                            orig_id,
                            root,
                        ],
                    )?;
                    summary.updated += 1;
                    Some(orig_id.to_owned())
                } else {
                    summary.skipped += 1;
                    None
                }
            }
            Some(_) => {
                // Same UUID exists under a different local clone root; dedup by content or allocate fresh ID.
                let dup_id: Option<String> = db
                    .query_row(
                        "SELECT id FROM repo_memories
                         WHERE root = ?1 AND kind = ?2 AND title = ?3 AND body = ?4
                         LIMIT 1",
                        params![root, raw.kind.as_str(), &title, &body],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(existing_local_id) = dup_id {
                    id_map.insert(orig_id.to_owned(), existing_local_id);
                    summary.skipped += 1;
                    None
                } else {
                    let fresh_id = id();
                    db.execute(
                        "INSERT INTO repo_memories(
                            id, root, kind, status, title, body, tags, pinned,
                            source_session_id, source_post_id, supersedes_id,
                            author_kind, author_key, created_at, updated_at
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?12, ?13, ?14)",
                        params![
                            &fresh_id,
                            root,
                            raw.kind.as_str(),
                            raw.status.as_str(),
                            &title,
                            &body,
                            &tags_json,
                            i64::from(pinned),
                            local_session_id.as_deref(),
                            local_post_id,
                            raw.author_kind.as_str(),
                            &author_key,
                            created_at,
                            updated_at,
                        ],
                    )?;
                    id_map.insert(orig_id.to_owned(), fresh_id.clone());
                    summary.inserted += 1;
                    Some(fresh_id)
                }
            }
            None => {
                db.execute(
                    "INSERT INTO repo_memories(
                        id, root, kind, status, title, body, tags, pinned,
                        source_session_id, source_post_id, supersedes_id,
                        author_kind, author_key, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11, ?12, ?13, ?14)",
                    params![
                        orig_id,
                        root,
                        raw.kind.as_str(),
                        raw.status.as_str(),
                        &title,
                        &body,
                        &tags_json,
                        i64::from(pinned),
                        local_session_id.as_deref(),
                        local_post_id,
                        raw.author_kind.as_str(),
                        &author_key,
                        created_at,
                        updated_at,
                    ],
                )?;
                id_map.insert(orig_id.to_owned(), orig_id.to_owned());
                summary.inserted += 1;
                Some(orig_id.to_owned())
            }
        };

        if let (Some(local_id), Some(raw_sup)) = (
            target_id,
            raw.supersedes_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            pending_supersedes.push((local_id, raw_sup.to_owned()));
        }
    }

    for (local_id, raw_sup) in pending_supersedes {
        let mapped_sup = id_map
            .get(&raw_sup)
            .map(String::as_str)
            .unwrap_or(raw_sup.as_str());
        if mapped_sup == local_id {
            continue;
        }
        let target_exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM repo_memories WHERE id = ?1 AND root = ?2)",
            params![mapped_sup, root],
            |r| r.get(0),
        )?;
        if target_exists {
            db.execute(
                "UPDATE repo_memories SET supersedes_id = ?1 WHERE id = ?2 AND root = ?3",
                params![mapped_sup, &local_id, root],
            )?;
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        repo::board::{self, BoardCircuitLimits, BoardPostInput},
        state::State,
    };
    use std::sync::Arc;

    fn setup_state() -> Result<(tempfile::TempDir, Arc<State>)> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo-a')", [])?;
            db.execute("INSERT INTO projects(root) VALUES('/repo-b')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo-a', 'memory tests', 'running', 1, 'main', 'abc123')",
                [],
            )?;
            Ok(())
        })?;
        Ok((dir, st))
    }

    #[test]
    fn memory_crud_filters_pinning_status_transitions_and_validation() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            let m1 = create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Architecture,
                    title: "  SQLite   STRICT tables \n only ".into(),
                    body: "All tables use STRICT.\r\nKeep FKs clean.".into(),
                    tags: vec!["#SQLite".into(), "schema".into(), "sqlite".into(), "  ".into()],
                    pinned: true,
                    status: None,
                    source_session_id: Some("s1".into()),
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            assert_eq!(m1.status, RepoMemoryStatus::Active);
            assert_eq!(m1.title, "SQLite STRICT tables only");
            assert_eq!(m1.body, "All tables use STRICT.\nKeep FKs clean.");
            assert_eq!(m1.tags, vec!["sqlite", "schema"]);
            assert!(m1.pinned);
            assert_eq!(m1.author_kind, BoardAuthorKind::User);
            assert_eq!(m1.author_key, "user");

            let m2 = create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Workflow,
                    title: "Cargo check rule".into(),
                    body: "Use cargo check --tests for Rust changes.".into(),
                    tags: vec!["rust".into()],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: Some(BoardAuthorKind::Coordinator),
                    author_key: None,
                },
            )?;
            assert_eq!(m2.author_key, "coordinator");

            // Validation failures: missing repo, empty title/body, bad tag, pinning non-active.
            assert!(
                create(
                    db,
                    "/missing",
                    &CreateRepoMemoryInput {
                        kind: RepoMemoryKind::Convention,
                        title: "t".into(),
                        body: "b".into(),
                        tags: vec![],
                        pinned: false,
                        status: None,
                        source_session_id: None,
                        source_post_id: None,
                        supersedes_id: None,
                        author_kind: None,
                        author_key: None,
                    },
                )
                .is_err()
            );
            assert!(
                create(
                    db,
                    "/repo-a",
                    &CreateRepoMemoryInput {
                        kind: RepoMemoryKind::Convention,
                        title: "   ".into(),
                        body: "b".into(),
                        tags: vec![],
                        pinned: false,
                        status: None,
                        source_session_id: None,
                        source_post_id: None,
                        supersedes_id: None,
                        author_kind: None,
                        author_key: None,
                    },
                )
                .is_err()
            );
            assert!(
                create(
                    db,
                    "/repo-a",
                    &CreateRepoMemoryInput {
                        kind: RepoMemoryKind::Convention,
                        title: "t".into(),
                        body: "b".into(),
                        tags: vec!["bad tag".into()],
                        pinned: false,
                        status: None,
                        source_session_id: None,
                        source_post_id: None,
                        supersedes_id: None,
                        author_kind: None,
                        author_key: None,
                    },
                )
                .is_err()
            );
            assert!(
                create(
                    db,
                    "/repo-a",
                    &CreateRepoMemoryInput {
                        kind: RepoMemoryKind::Convention,
                        title: "t".into(),
                        body: "b".into(),
                        tags: vec![],
                        pinned: true,
                        status: Some(RepoMemoryStatus::Proposed),
                        source_session_id: None,
                        source_post_id: None,
                        supersedes_id: None,
                        author_kind: None,
                        author_key: None,
                    },
                )
                .is_err()
            );

            // List filters: pinned_only, tag, search, kind.
            let pinned = list(
                db,
                "/repo-a",
                &RepoMemoryQuery {
                    pinned_only: true,
                    ..Default::default()
                },
            )?;
            assert_eq!(pinned.len(), 1);
            assert_eq!(pinned[0].id, m1.id);

            let by_tag = list(
                db,
                "/repo-a",
                &RepoMemoryQuery {
                    tag: Some("#SQLITE".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(by_tag.len(), 1);
            assert_eq!(by_tag[0].id, m1.id);

            let by_search = list(
                db,
                "/repo-a",
                &RepoMemoryQuery {
                    search: Some("cargo".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(by_search.len(), 1);
            assert_eq!(by_search[0].id, m2.id);

            // FTS5 trigram search matches tags and punctuation, and <3-char queries fall back cleanly.
            let by_fts_tag = list(
                db,
                "/repo-a",
                &RepoMemoryQuery {
                    search: Some("schema".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(by_fts_tag.len(), 1);
            assert_eq!(by_fts_tag[0].id, m1.id);

            let by_fts_punct = list(
                db,
                "/repo-a",
                &RepoMemoryQuery {
                    search: Some("--tests".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(by_fts_punct.len(), 1);
            assert_eq!(by_fts_punct[0].id, m2.id);

            let by_short_fallback = list(
                db,
                "/repo-a",
                &RepoMemoryQuery {
                    search: Some("FK".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(by_short_fallback.len(), 1);
            assert_eq!(by_short_fallback[0].id, m1.id);

            // Update + archive clears pinned + cannot pin while archived + reactivate + delete.
            let updated = update(
                db,
                "/repo-a",
                &m2.id,
                &UpdateRepoMemoryInput {
                    title: Some("Updated cargo rule".into()),
                    pinned: Some(true),
                    ..Default::default()
                },
            )?;
            assert_eq!(updated.title, "Updated cargo rule");
            assert!(updated.pinned);

            let archived = set_status(db, "/repo-a", &m2.id, RepoMemoryStatus::Archived)?;
            assert_eq!(archived.status, RepoMemoryStatus::Archived);
            assert!(!archived.pinned);
            assert!(set_pinned(db, "/repo-a", &m2.id, true).is_err());

            let reactivated = set_status(db, "/repo-a", &m2.id, RepoMemoryStatus::Active)?;
            assert_eq!(reactivated.status, RepoMemoryStatus::Active);
            let repinned = set_pinned(db, "/repo-a", &m2.id, true)?;
            assert!(repinned.pinned);

            assert!(delete(db, "/repo-a", &m2.id)?);
            assert!(!delete(db, "/repo-a", &m2.id)?);
            assert!(get(db, "/repo-a", &m2.id)?.is_none());

            for &kind in RepoMemoryKind::ALL {
                assert_eq!(RepoMemoryKind::from_str(kind.as_str())?, kind);
                assert_eq!(kind.to_string(), kind.as_str());
            }
            for &status in RepoMemoryStatus::ALL {
                assert_eq!(RepoMemoryStatus::from_str(status.as_str())?, status);
                assert_eq!(status.to_string(), status.as_str());
            }
            Ok(())
        })
    }

    #[test]
    fn proposal_promote_supersede_and_session_delete_preservation() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // Propose + idempotent dedup + pending count + accept/reject.
            let prop_in = ProposeRepoMemoryInput {
                kind: RepoMemoryKind::Pitfall,
                title: "Windows path prefix".into(),
                body: "Always canonicalize both root and target before starts_with.".into(),
                tags: vec!["windows".into()],
                source_session_id: Some("s1".into()),
                source_post_id: None,
                supersedes_id: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_key: "coordinator".into(),
            };
            let p1 = propose_memory(db, "/repo-a", &prop_in)?;
            assert_eq!(p1.status, RepoMemoryStatus::Proposed);
            assert!(!p1.pinned);
            assert_eq!(pending_proposal_count(db, "/repo-a")?, 1);

            let p1_dup = propose_memory(db, "/repo-a", &prop_in)?;
            assert_eq!(p1_dup.id, p1.id);
            assert_eq!(pending_proposal_count(db, "/repo-a")?, 1);

            let p2 = propose_memory(
                db,
                "/repo-a",
                &ProposeRepoMemoryInput {
                    title: "Rejected idea".into(),
                    body: "Skip tests".into(),
                    ..prop_in.clone()
                },
            )?;
            assert_eq!(pending_proposal_count(db, "/repo-a")?, 2);

            let accepted = set_status(db, "/repo-a", &p1.id, RepoMemoryStatus::Active)?;
            assert_eq!(accepted.status, RepoMemoryStatus::Active);
            let rejected = set_status(db, "/repo-a", &p2.id, RepoMemoryStatus::Rejected)?;
            assert_eq!(rejected.status, RepoMemoryStatus::Rejected);
            assert_eq!(pending_proposal_count(db, "/repo-a")?, 0);

            // Promote board post -> inherits kind/pinned, derives title, prevents double promote.
            let post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s1".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body: "## Shared API Contract\nUse camelCase JSON payloads.".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &BoardCircuitLimits::default(),
            )?;
            let promoted = promote_board_post(
                db,
                "/repo-a",
                "s1",
                post.id,
                &PromoteBoardPostInput {
                    tags: vec!["api".into()],
                    ..Default::default()
                },
            )?;
            assert_eq!(promoted.kind, RepoMemoryKind::Contract);
            assert_eq!(promoted.title, "Shared API Contract");
            assert!(promoted.pinned);
            assert_eq!(promoted.source_session_id.as_deref(), Some("s1"));
            assert_eq!(promoted.source_post_id, Some(post.id));
            assert!(
                promote_board_post(
                    db,
                    "/repo-a",
                    "s1",
                    post.id,
                    &PromoteBoardPostInput::default()
                )
                .is_err()
            );

            // Supersede promoted memory: old becomes Superseded & unpinned, new inherits pinned.
            let outcome = supersede(
                db,
                "/repo-a",
                &promoted.id,
                &SupersedeRepoMemoryInput {
                    kind: None,
                    title: "Shared API Contract v2".into(),
                    body: "Add attachments array to BoardPost.".into(),
                    tags: None,
                    pinned: None,
                    source_session_id: None,
                    source_post_id: None,
                    author_kind: Some(BoardAuthorKind::Coordinator),
                    author_key: None,
                },
            )?;
            assert_eq!(outcome.superseded.status, RepoMemoryStatus::Superseded);
            assert!(!outcome.superseded.pinned);
            assert_eq!(outcome.replacement.status, RepoMemoryStatus::Active);
            assert!(outcome.replacement.pinned);
            assert_eq!(
                outcome.replacement.supersedes_id.as_deref(),
                Some(promoted.id.as_str())
            );
            assert_eq!(outcome.replacement.tags, vec!["api"]);

            // Superseding an already superseded entry fails.
            assert!(
                supersede(
                    db,
                    "/repo-a",
                    &promoted.id,
                    &SupersedeRepoMemoryInput {
                        kind: None,
                        title: "v3".into(),
                        body: "nope".into(),
                        tags: None,
                        pinned: None,
                        source_session_id: None,
                        source_post_id: None,
                        author_kind: None,
                        author_key: None,
                    },
                )
                .is_err()
            );

            // Deleting source session clears provenance FKs without deleting repo memories.
            db.execute("DELETE FROM sessions WHERE id = 's1'", [])?;
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
            let survived = get(db, "/repo-a", &outcome.replacement.id)?.expect("memory survives");
            assert_eq!(survived.source_session_id, None);
            assert_eq!(survived.source_post_id, None);

            // Promoting a post longer than MAX_BODY_CHARS truncates cleanly instead of failing.
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s2', '/repo-a', 'long body', 'running', 1, 'main', 'abc123')",
                [],
            )?;
            let long_post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s2".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Blocker,
                    body: "长正文说明".repeat(2_000),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            let long_mem = promote_board_post(
                db,
                "/repo-a",
                "s2",
                long_post.id,
                &PromoteBoardPostInput::default(),
            )?;
            assert_eq!(long_mem.kind, RepoMemoryKind::Pitfall);
            assert!(long_mem.body.chars().count() <= MAX_BODY_CHARS);
            Ok(())
        })
    }

    #[test]
    fn context_trimming_worker_pinned_and_markdown_export() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            assert!(export_markdown(db, "/repo-a", MemoryExportScope::ActiveOnly)?
                .contains("暂无仓库记忆"));

            let pinned = create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Decision,
                    title: "核心架构裁决".into(),
                    body: "这是一个包含中文多字节字符的长正文。".repeat(30),
                    tags: vec!["core".into()],
                    pinned: true,
                    status: None,
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: Some(BoardAuthorKind::Coordinator),
                    author_key: None,
                },
            )?;
            let regular = create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Convention,
                    title: "命名习惯".into(),
                    body: "统一使用 camelCase 序列化。".into(),
                    tags: vec!["style".into()],
                    pinned: false,
                    status: None,
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            let _proposed = propose_memory(
                db,
                "/repo-a",
                &ProposeRepoMemoryInput {
                    kind: RepoMemoryKind::Pitfall,
                    title: "待审条目".into(),
                    body: "不应进入活跃上下文。".into(),
                    tags: vec![],
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: BoardAuthorKind::Worker,
                    author_key: "worker-a".into(),
                },
            )?;

            // Coordinator active context prioritizes pinned first and enforces char budget safely.
            let empty_slice = active_memories_for_context(db, "/repo-a", 0, 0)?;
            assert!(empty_slice.is_empty());
            assert_eq!(empty_slice.omitted_count, 2);

            let tight = active_memories_for_context(db, "/repo-a", 10, 60)?;
            assert_eq!(tight.total_matching, 2);
            assert_eq!(tight.items.len(), 1);
            assert_eq!(tight.items[0].id, pinned.id);
            assert!(tight.items[0].truncated);
            assert!(tight.used_chars <= 60);
            assert_eq!(tight.omitted_count, 1);

            let full_active = active_memories_for_context(
                db,
                "/repo-a",
                DEFAULT_CONTEXT_MAX_ITEMS,
                DEFAULT_CONTEXT_MAX_CHARS,
            )?;
            assert_eq!(full_active.items.len(), 2);
            assert_eq!(full_active.items[0].id, pinned.id);
            assert_eq!(full_active.items[1].id, regular.id);
            assert_eq!(full_active.omitted_count, 0);

            // Worker slice returns ONLY pinned active memories.
            let worker_slice = pinned_memories_for_worker(
                db,
                "/repo-a",
                DEFAULT_WORKER_PINNED_MAX_ITEMS,
                DEFAULT_WORKER_PINNED_MAX_CHARS,
            )?;
            assert_eq!(worker_slice.total_matching, 1);
            assert_eq!(worker_slice.items.len(), 1);
            assert_eq!(worker_slice.items[0].id, pinned.id);

            // Markdown export respects scope.
            let md_active = export_markdown(db, "/repo-a", MemoryExportScope::ActiveOnly)?;
            assert!(md_active.contains("## 裁决 (decision)"));
            assert!(md_active.contains("### [置顶] 核心架构裁决"));
            assert!(md_active.contains("## 约定 (convention)"));
            assert!(!md_active.contains("待审条目"));

            let md_with_proposed =
                export_markdown(db, "/repo-a", MemoryExportScope::ActiveAndProposed)?;
            assert!(md_with_proposed.contains("### [待审] 待审条目"));
            Ok(())
        })
    }

    #[test]
    fn merge_handoff_memories_is_idempotent_handles_lww_supersedes_and_clone_collisions()
    -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // Child precedes parent in incoming payload to verify two-pass supersedes linking.
            let remote_old = RepoMemory {
                id: "mem-1".into(),
                root: "C:/remote/repo".into(),
                kind: RepoMemoryKind::Contract,
                status: RepoMemoryStatus::Superseded,
                title: "API v1".into(),
                body: "Old spec".into(),
                tags: vec!["api".into()],
                pinned: true, // non-active pinned gets sanitized to false
                source_session_id: Some("remote-missing-session".into()),
                source_post_id: Some(999),
                supersedes_id: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_key: "coordinator".into(),
                created_at: 100,
                updated_at: 150,
            };
            let remote_new = RepoMemory {
                id: "mem-2".into(),
                root: "C:/remote/repo".into(),
                kind: RepoMemoryKind::Contract,
                status: RepoMemoryStatus::Active,
                title: "API v2".into(),
                body: "New spec".into(),
                tags: vec!["api".into()],
                pinned: true,
                source_session_id: Some("s1".into()),
                source_post_id: None,
                supersedes_id: Some("mem-1".into()),
                author_kind: BoardAuthorKind::Coordinator,
                author_key: "coordinator".into(),
                created_at: 200,
                updated_at: 250,
            };

            let first =
                merge_handoff_memories(db, "/repo-a", &[remote_new.clone(), remote_old.clone()])?;
            assert_eq!(
                first,
                MemoryMergeSummary {
                    inserted: 2,
                    updated: 0,
                    skipped: 0,
                }
            );
            assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);

            let imported_old = get(db, "/repo-a", "mem-1")?.expect("mem-1 imported");
            assert!(!imported_old.pinned);
            assert_eq!(imported_old.source_session_id, None);
            assert_eq!(imported_old.source_post_id, None);

            let imported_new = get(db, "/repo-a", "mem-2")?.expect("mem-2 imported");
            assert_eq!(imported_new.supersedes_id.as_deref(), Some("mem-1"));
            assert_eq!(imported_new.source_session_id.as_deref(), Some("s1"));

            // Re-running with identical data is 100% idempotent.
            let repeat =
                merge_handoff_memories(db, "/repo-a", &[remote_new.clone(), remote_old.clone()])?;
            assert_eq!(
                repeat,
                MemoryMergeSummary {
                    inserted: 0,
                    updated: 0,
                    skipped: 2,
                }
            );

            // Newer updated_at triggers LWW update; older updated_at is skipped.
            let mut newer = remote_new.clone();
            newer.body = "New spec v2.1".into();
            newer.updated_at = 300;
            let mut stale = remote_old.clone();
            stale.body = "Stale edit".into();
            stale.updated_at = 120;
            let third = merge_handoff_memories(db, "/repo-a", &[newer, stale])?;
            assert_eq!(
                third,
                MemoryMergeSummary {
                    inserted: 0,
                    updated: 1,
                    skipped: 1,
                }
            );
            assert_eq!(
                get(db, "/repo-a", "mem-2")?.expect("mem-2").body,
                "New spec v2.1"
            );
            assert_eq!(
                get(db, "/repo-a", "mem-1")?.expect("mem-1").body,
                "Old spec"
            );

            // Merging the same UUIDs into a second clone root (/repo-b) remaps IDs cleanly without PK conflict.
            let clone_merge =
                merge_handoff_memories(db, "/repo-b", &[remote_new.clone(), remote_old.clone()])?;
            assert_eq!(
                clone_merge,
                MemoryMergeSummary {
                    inserted: 2,
                    updated: 0,
                    skipped: 0,
                }
            );
            let repo_b_list = list(db, "/repo-b", &RepoMemoryQuery::default())?;
            assert_eq!(repo_b_list.len(), 2);
            let b_active = repo_b_list
                .iter()
                .find(|m| m.status == RepoMemoryStatus::Active)
                .expect("active in repo-b");
            let b_old = repo_b_list
                .iter()
                .find(|m| m.status == RepoMemoryStatus::Superseded)
                .expect("superseded in repo-b");
            assert_ne!(b_active.id, "mem-2");
            assert_eq!(b_active.supersedes_id.as_deref(), Some(b_old.id.as_str()));

            // Repeating clone merge skips by content dedup.
            let clone_repeat = merge_handoff_memories(db, "/repo-b", &[remote_new, remote_old])?;
            assert_eq!(
                clone_repeat,
                MemoryMergeSummary {
                    inserted: 0,
                    updated: 0,
                    skipped: 2,
                }
            );
            Ok(())
        })
    }

    #[test]
    fn list_search_handles_unicode_fallback_limit_and_special_character_tags() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            let target = create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Convention,
                    title: "Übung Époque Привет Ωmega İstanbul ΛΟΓΟΣ".into(),
                    body: "覆盖非 ASCII 大小写与特殊字符标签检索".into(),
                    tags: vec![
                        "arr[0]".into(),
                        r"c:\work".into(),
                        "a,b".into(),
                        "say\"hi".into(),
                    ],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            // Insert newer pinned fillers to ensure Rust Unicode filter runs before limit truncation.
            for idx in 0..5 {
                create(
                    db,
                    "/repo-a",
                    &CreateRepoMemoryInput {
                        kind: RepoMemoryKind::Workflow,
                        title: format!("Pinned filler #{idx}"),
                        body: "无关置顶条目".into(),
                        tags: vec!["filler".into()],
                        pinned: true,
                        status: Some(RepoMemoryStatus::Active),
                        source_session_id: None,
                        source_post_id: None,
                        supersedes_id: None,
                        author_kind: None,
                        author_key: None,
                    },
                )?;
            }

            for needle in ["Üb", "üb", "É", "é", "Пр", "пр", "Ω", "ω", "İst", "ΛΟΓΟΣ", "λογος"] {
                let hits = list(
                    db,
                    "/repo-a",
                    &RepoMemoryQuery {
                        search: Some(needle.into()),
                        limit: Some(1),
                        ..Default::default()
                    },
                )?;
                assert_eq!(hits.len(), 1, "expected 1 hit for {needle:?}");
                assert_eq!(hits[0].id, target.id);
            }

            for tag in ["arr[0]", r"c:\work", "a,b", "say\"hi"] {
                let hits = list(
                    db,
                    "/repo-a",
                    &RepoMemoryQuery {
                        search: Some(tag.into()),
                        ..Default::default()
                    },
                )?;
                assert_eq!(hits.len(), 1, "expected FTS5 tag hit for {tag:?}");
                assert_eq!(hits[0].id, target.id);
            }
            Ok(())
        })
    }
}
