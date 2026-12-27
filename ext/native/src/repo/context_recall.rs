//! Lossless FTS5 trigram recall search and UTF-8 character-paginated item reader
//! scoped to one repository (`root`), supporting single-session (default) and same-repository
//! cross-session recall without ever crossing repository boundaries.

use crate::repo::{canvas, capsule, memory};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    fmt::{self, Write as _},
    str::FromStr,
};

/// Default number of hits returned by [`search`] when `limit` is omitted.
pub const DEFAULT_SEARCH_LIMIT: usize = 10;
/// Maximum number of hits returned by [`search`].
pub const MAX_SEARCH_LIMIT: usize = 30;
/// Maximum UTF-8 characters kept in a single search hit snippet.
pub const MAX_SNIPPET_CHARS: usize = 320;
/// Default UTF-8 character window returned by [`read_item`] when `max_chars` is omitted.
pub const DEFAULT_READ_MAX_CHARS: usize = 4_000;
/// Maximum UTF-8 character window allowed by [`read_item`].
pub const MAX_READ_MAX_CHARS: usize = 12_000;
/// Maximum UTF-8 characters accepted in a raw search query string.
pub const MAX_QUERY_CHARS: usize = 512;
/// Maximum distinct whitespace-separated terms processed per search query.
const MAX_QUERY_TERMS: usize = 24;

const VERIFICATION_KINDS_SQL: &str =
    "('verification','verification_decision','verification_repair')";
const FULL_OUTPUT_HEADER: &str = "\nfullOutput:\n";

/// Error returned when parsing a recall enum string fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseRecallEnumError {
    kind: &'static str,
    value: String,
}

impl fmt::Display for ParseRecallEnumError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {}: {}", self.kind, self.value)
    }
}

impl std::error::Error for ParseRecallEnumError {}

/// Strict tenant boundary binding every recall query and read to one repository and caller session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecallScope<'a> {
    pub root: &'a str,
    pub requirement: &'a str,
}

/// Search scope boundary accepted by [`ContextSearchQuery::scope`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RecallSearchScope {
    /// Restrict session-bound records to the caller's current session (plus active repository memories).
    #[default]
    Session,
    /// Search across all historical sessions belonging to the caller's repository (`sessions.root = scope.root`).
    Repository,
}

impl RecallSearchScope {
    /// All supported [`RecallSearchScope`] variants.
    pub const ALL: &'static [Self] = &[Self::Session, Self::Repository];

    /// Canonical wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Repository => "repository",
        }
    }
}

impl fmt::Display for RecallSearchScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RecallSearchScope {
    type Err = ParseRecallEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "session" => Ok(Self::Session),
            "repository" => Ok(Self::Repository),
            _ => Err(ParseRecallEnumError {
                kind: "RecallSearchScope",
                value: s.to_owned(),
            }),
        }
    }
}

/// Summary metadata for the session owning a recalled record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecallSessionMeta {
    pub id: String,
    pub goal: String,
    pub state: String,
    pub branch: String,
    pub current: bool,
}

/// Searchable corpus bucket accepted by [`ContextSearchQuery::sources`].
///
/// `Verification` covers verification timeline events (`verification`, `verification_decision`,
/// `verification_repair`); `Timeline` covers non-verification text timeline events
/// (`integration_conflict`, `conflict_resolved`, `summary`, `command`, `error`, `delivery_reason`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RecallSearchSource {
    Messages,
    Board,
    Verification,
    Timeline,
    Memories,
    Canvases,
}

impl RecallSearchSource {
    /// All supported [`RecallSearchSource`] variants.
    pub const ALL: &'static [Self] = &[
        Self::Messages,
        Self::Board,
        Self::Verification,
        Self::Timeline,
        Self::Memories,
        Self::Canvases,
    ];

    /// Canonical wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Messages => "messages",
            Self::Board => "board",
            Self::Verification => "verification",
            Self::Timeline => "timeline",
            Self::Memories => "memories",
            Self::Canvases => "canvases",
        }
    }
}

impl fmt::Display for RecallSearchSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RecallSearchSource {
    type Err = ParseRecallEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "messages" => Ok(Self::Messages),
            "board" => Ok(Self::Board),
            "verification" => Ok(Self::Verification),
            "timeline" => Ok(Self::Timeline),
            "memories" => Ok(Self::Memories),
            "canvases" => Ok(Self::Canvases),
            _ => Err(ParseRecallEnumError {
                kind: "RecallSearchSource",
                value: s.to_owned(),
            }),
        }
    }
}

/// Concrete item source accepted by [`read_item`] and emitted by [`ContextSearchHit::source`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RecallItemSource {
    Message,
    BoardPost,
    Timeline,
    Memory,
    Capsule,
    Canvas,
}

impl RecallItemSource {
    /// All supported [`RecallItemSource`] variants.
    pub const ALL: &'static [Self] = &[
        Self::Message,
        Self::BoardPost,
        Self::Timeline,
        Self::Memory,
        Self::Capsule,
        Self::Canvas,
    ];

    /// Canonical wire string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::BoardPost => "board_post",
            Self::Timeline => "timeline",
            Self::Memory => "memory",
            Self::Capsule => "capsule",
            Self::Canvas => "canvas",
        }
    }
}

impl fmt::Display for RecallItemSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RecallItemSource {
    type Err = ParseRecallEnumError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "message" => Ok(Self::Message),
            "board_post" => Ok(Self::BoardPost),
            "timeline" => Ok(Self::Timeline),
            "memory" => Ok(Self::Memory),
            "capsule" => Ok(Self::Capsule),
            "canvas" => Ok(Self::Canvas),
            _ => Err(ParseRecallEnumError {
                kind: "RecallItemSource",
                value: s.to_owned(),
            }),
        }
    }
}

/// Query parameters for [`search`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchQuery {
    /// Free-text search query (non-empty after trimming).
    pub query: String,
    /// Optional search scope (`"session"` default, or `"repository"` for same-repository cross-session search).
    #[serde(default)]
    pub scope: RecallSearchScope,
    /// Optional corpus bucket filters; empty searches all buckets.
    #[serde(default)]
    pub sources: Vec<RecallSearchSource>,
    /// Maximum hits returned, clamped to `1..=MAX_SEARCH_LIMIT` (default [`DEFAULT_SEARCH_LIMIT`]).
    pub limit: Option<usize>,
    /// Optional inclusive upper ID filter applied to `messages`, `board`, `verification`, and `timeline`.
    pub before_id: Option<i64>,
    /// Optional exclusive lower ID filter applied to `messages`, `board`, `verification`, and `timeline`.
    pub after_id: Option<i64>,
}

/// Single search hit returned by [`search`], directly addressable via [`read_item`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchHit {
    pub source: RecallItemSource,
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub snippet: String,
    pub total_chars: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<RecallSessionMeta>,
}

/// Aggregated search response returned by [`search`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchResult {
    pub query: String,
    #[serde(default)]
    pub scope: RecallSearchScope,
    pub used_fts: bool,
    pub truncated: bool,
    pub hits: Vec<ContextSearchHit>,
}

/// Paginated lossless read request for [`read_item`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextReadRequest {
    pub source: RecallItemSource,
    /// Item identifier (required for `message`, `board_post`, `timeline`, `memory`; optional for `capsule`).
    #[serde(default)]
    pub id: Option<String>,
    /// Optional target session ID within the caller's repository (`sessions.root == scope.root`).
    /// Defaults to the caller's current session (`scope.requirement`).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Zero-based UTF-8 character offset into the full item content.
    #[serde(default)]
    pub offset_chars: usize,
    /// Maximum UTF-8 characters to return (clamped to `1..=MAX_READ_MAX_CHARS`, default [`DEFAULT_READ_MAX_CHARS`]).
    pub max_chars: Option<usize>,
}

/// Paginated lossless content slice returned by [`read_item`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextReadResult {
    pub source: RecallItemSource,
    pub id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<RecallSessionMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    pub content: String,
    pub offset_chars: usize,
    pub returned_chars: usize,
    pub total_chars: usize,
    pub next_offset: Option<usize>,
    pub has_more: bool,
}

fn is_fts_case_fold_safe_char(ch: char) -> bool {
    if ch == '\0' {
        return false;
    }
    if ch.is_ascii() {
        return true;
    }
    // Reject characters where Rust's `str::to_lowercase()` and SQLite FTS5's
    // `sqlite3Fts5UnicodeFold` diverge: multi-scalar lowercase expansion (U+0130 'İ'),
    // pre-lowercased combining dot above (U+0307), context-sensitive Greek sigma
    // (U+03A3/U+03C2/U+03C3), sharp s (U+00DF/U+1E9E), and CaseFolding-only symbol variants.
    if matches!(
        ch,
        '\u{00B5}'
            | '\u{00DF}'
            | '\u{0130}'
            | '\u{0131}'
            | '\u{017F}'
            | '\u{0307}'
            | '\u{03A3}'
            | '\u{03C2}'
            | '\u{03C3}'
            | '\u{03D0}'
            | '\u{03D1}'
            | '\u{03D5}'
            | '\u{03D6}'
            | '\u{03F0}'
            | '\u{03F1}'
            | '\u{03F5}'
            | '\u{1E9B}'
            | '\u{1E9E}'
            | '\u{1FBE}'
    ) {
        return false;
    }
    ch.to_lowercase().count() == 1
}

/// Returns whether `term` (original, un-lowercased) can be safely and accurately queried through
/// SQLite FTS5 `trigram`.
///
/// Requires at least 3 Unicode scalar values, no NUL bytes, and characters whose Unicode case
/// folding in SQLite FTS5 agrees with Rust `str::to_lowercase()`.
#[must_use]
pub(crate) fn is_fts_trigram_phrase(term: &str) -> bool {
    let char_count = term.chars().count();
    char_count >= 3
        && term.chars().all(is_fts_case_fold_safe_char)
        && term.to_lowercase().chars().count() == char_count
}

/// Wraps `term` as a literal FTS5 double-quoted phrase, escaping embedded quotes safely so
/// punctuation and FTS5 operators (`AND`, `OR`, `NOT`, `NEAR`, `:`, `-`, `*`, etc.) never fail.
#[must_use]
pub(crate) fn fts_escape_phrase(term: &str) -> String {
    let mut out = String::with_capacity(term.len() + 2);
    out.push('"');
    for ch in term.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

struct ParsedQuery {
    normalized: String,
    fts_expr: Option<String>,
    sql_short_terms_lower: Vec<String>,
    rust_short_terms_lower: Vec<String>,
    all_terms_lower: Vec<String>,
}

fn parse_query(raw: &str) -> Result<ParsedQuery> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "检索关键词不能为空");
    ensure!(!trimmed.contains('\0'), "检索关键词包含非法空字符");
    ensure!(
        trimmed.chars().count() <= MAX_QUERY_CHARS,
        "检索关键词超过字数上限 ({MAX_QUERY_CHARS})"
    );

    let mut seen = HashSet::new();
    let mut fts_terms = Vec::new();
    let mut sql_short_terms_lower = Vec::new();
    let mut rust_short_terms_lower = Vec::new();
    let mut all_terms_lower = Vec::new();

    for token in trimmed.split_whitespace() {
        let lower = token.to_lowercase();
        if !seen.insert(lower.clone()) {
            continue;
        }
        if all_terms_lower.len() >= MAX_QUERY_TERMS {
            break;
        }
        if is_fts_trigram_phrase(token) {
            fts_terms.push(fts_escape_phrase(token));
        } else if token.is_ascii() {
            sql_short_terms_lower.push(lower.clone());
        } else {
            rust_short_terms_lower.push(lower.clone());
        }
        all_terms_lower.push(lower);
    }

    ensure!(!all_terms_lower.is_empty(), "检索关键词不能为空");
    let fts_expr = (!fts_terms.is_empty()).then(|| fts_terms.join(" "));
    Ok(ParsedQuery {
        normalized: trimmed.to_owned(),
        fts_expr,
        sql_short_terms_lower,
        rust_short_terms_lower,
        all_terms_lower,
    })
}

fn matches_all_terms_lower(text: &str, terms_lower: &[String]) -> bool {
    if terms_lower.is_empty() {
        return true;
    }
    let lower = text.to_lowercase();
    terms_lower.iter().all(|term| lower.contains(term.as_str()))
}

fn parse_tags_json(tags_raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(tags_raw).unwrap_or_default()
}

fn memory_matches_all_terms_lower(
    title: &str,
    body: &str,
    tags: &[String],
    terms_lower: &[String],
) -> bool {
    if terms_lower.is_empty() {
        return true;
    }
    let title_lower = title.to_lowercase();
    let body_lower = body.to_lowercase();
    let tags_lower: Vec<String> = tags.iter().map(|t| t.to_lowercase()).collect();
    terms_lower.iter().all(|term| {
        title_lower.contains(term.as_str())
            || body_lower.contains(term.as_str())
            || tags_lower.iter().any(|tag| tag.contains(term.as_str()))
    })
}

fn read_session_meta(
    row: &rusqlite::Row<'_>,
    start_col: usize,
    current_requirement: &str,
) -> rusqlite::Result<RecallSessionMeta> {
    Ok(make_session_meta(
        row.get(start_col)?,
        row.get(start_col + 1)?,
        row.get(start_col + 2)?,
        row.get(start_col + 3)?,
        current_requirement,
    ))
}

fn append_session_scope(
    sql: &mut String,
    values: &mut Vec<SqlValue>,
    cols: &[&str],
    scope: RecallScope<'_>,
    search_scope: RecallSearchScope,
) {
    if search_scope == RecallSearchScope::Session {
        for col in cols {
            let _ = write!(sql, " AND {col} = ?");
            values.push(SqlValue::Text(scope.requirement.to_owned()));
        }
    }
}

fn load_session_meta(
    db: &Connection,
    root: &str,
    session_id: &str,
    current_requirement: &str,
) -> Result<Option<RecallSessionMeta>> {
    db.prepare_cached("SELECT id, goal, state, branch FROM sessions WHERE id = ?1 AND root = ?2")?
        .query_row(params![session_id, root], |r| {
            read_session_meta(r, 0, current_requirement)
        })
        .optional()
        .map_err(Into::into)
}

fn ensure_scope_valid(db: &Connection, scope: RecallScope<'_>) -> Result<RecallSessionMeta> {
    ensure!(!scope.root.trim().is_empty(), "仓库根目录不能为空");
    ensure!(!scope.requirement.trim().is_empty(), "会话 ID 不能为空");
    load_session_meta(db, scope.root, scope.requirement, scope.requirement)?
        .context("会话不存在或不属于当前仓库")
}

fn make_session_meta(
    id: String,
    goal: String,
    state: String,
    branch: String,
    current_requirement: &str,
) -> RecallSessionMeta {
    let current = id == current_requirement;
    RecallSessionMeta {
        id,
        goal,
        state,
        branch,
        current,
    }
}

struct ScoredHit {
    rank_score: i64,
    recency: i64,
    hit: ContextSearchHit,
}

fn bm25_to_rank(bm25: f64) -> i64 {
    if bm25.is_finite() {
        (bm25 * 1_000.0).clamp(-1_000_000_000.0, 1_000_000_000.0) as i64
    } else {
        0
    }
}

fn find_earliest_char_match(text: &str, terms_lower: &[String]) -> Option<usize> {
    if terms_lower.is_empty() || text.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    let earliest_byte = terms_lower
        .iter()
        .filter(|t| !t.is_empty())
        .filter_map(|term| lower.find(term.as_str()))
        .min()?;
    let char_offset = lower[..earliest_byte].chars().count();
    let total_chars = text.chars().count();
    Some(char_offset.min(total_chars.saturating_sub(1)))
}

fn build_centered_snippet(text: &str, terms_lower: &[String], max_chars: usize) -> String {
    let cleaned = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }
    let total_chars = trimmed.chars().count();
    if total_chars <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars <= 6 {
        let cut = trimmed
            .char_indices()
            .nth(max_chars)
            .map_or(trimmed.len(), |(idx, _)| idx);
        return trimmed[..cut].to_owned();
    }

    let match_pos = find_earliest_char_match(trimmed, terms_lower).unwrap_or(0);
    let lookback = max_chars / 4;
    let mut start_char = match_pos.saturating_sub(lookback);
    let prefix_len = if start_char > 0 { 3 } else { 0 };
    let mut inner_budget = max_chars.saturating_sub(prefix_len);
    let mut end_char = start_char.saturating_add(inner_budget).min(total_chars);
    if end_char < total_chars {
        inner_budget = inner_budget.saturating_sub(3);
        end_char = start_char.saturating_add(inner_budget).min(total_chars);
    } else if start_char > 0 && end_char - start_char < inner_budget {
        start_char = total_chars.saturating_sub(inner_budget);
        end_char = total_chars;
    }

    let start_byte = trimmed
        .char_indices()
        .nth(start_char)
        .map_or(trimmed.len(), |(idx, _)| idx);
    let end_byte = if end_char >= total_chars {
        trimmed.len()
    } else {
        trimmed
            .char_indices()
            .nth(end_char)
            .map_or(trimmed.len(), |(idx, _)| idx)
    };

    let mut out = String::with_capacity(end_byte.saturating_sub(start_byte) + 6);
    if start_char > 0 {
        out.push_str("...");
    }
    out.push_str(&trimmed[start_byte..end_byte]);
    if end_char < total_chars {
        out.push_str("...");
    }
    out
}

fn append_id_bounds(sql: &mut String, values: &mut Vec<SqlValue>, col: &str, query: &ContextSearchQuery) {
    if let Some(before) = query.before_id {
        let _ = write!(sql, " AND {col} <= ?");
        values.push(SqlValue::Integer(before));
    }
    if let Some(after) = query.after_id {
        let _ = write!(sql, " AND {col} > ?");
        values.push(SqlValue::Integer(after));
    }
}

fn search_messages(
    db: &Connection,
    scope: RecallScope<'_>,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT m.id, m.requirement, s.goal, s.state, s.branch, m.role, m.content, m.created_at, bm25(messages_fts)
             FROM messages_fts
             JOIN messages m ON m.id = messages_fts.rowid
             JOIN sessions s ON s.id = m.requirement
             WHERE messages_fts MATCH ? AND s.root = ?",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(scope.root.to_owned()));
        append_session_scope(
            &mut sql,
            &mut values,
            &["messages_fts.requirement", "m.requirement"],
            scope,
            query.scope,
        );
    } else {
        sql.push_str(
            "SELECT m.id, m.requirement, s.goal, s.state, s.branch, m.role, m.content, m.created_at, 0.0
             FROM messages m
             JOIN sessions s ON s.id = m.requirement
             WHERE s.root = ?",
        );
        values.push(SqlValue::Text(scope.root.to_owned()));
        append_session_scope(&mut sql, &mut values, &["m.requirement"], scope, query.scope);
    }
    for term in &parsed.sql_short_terms_lower {
        sql.push_str(" AND instr(lower(m.content), ?) > 0");
        values.push(SqlValue::Text(term.clone()));
    }
    append_id_bounds(&mut sql, &mut values, "m.id", query);
    if parsed.fts_expr.is_some() {
        sql.push_str(" ORDER BY bm25(messages_fts) ASC, m.id DESC");
    } else {
        sql.push_str(" ORDER BY m.id DESC");
    }
    let has_rust_filter = !parsed.rust_short_terms_lower.is_empty();
    if !has_rust_filter {
        sql.push_str(" LIMIT ?");
        values.push(SqlValue::Integer(bucket_limit as i64));
    }

    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values))?;
    let mut matched = 0usize;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let session = read_session_meta(row, 1, scope.requirement)?;
        let role: String = row.get(5)?;
        let content: String = row.get(6)?;
        if has_rust_filter && !matches_all_terms_lower(&content, &parsed.rust_short_terms_lower) {
            continue;
        }
        let created_at: Option<i64> = row.get(7)?;
        let bm25: f64 = row.get(8)?;
        let total_chars = content.chars().count();
        let snippet = build_centered_snippet(&content, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
        let session_id = session.id.clone();
        out.push(ScoredHit {
            rank_score: bm25_to_rank(bm25),
            recency: created_at.unwrap_or(id),
            hit: ContextSearchHit {
                source: RecallItemSource::Message,
                id: id.to_string(),
                kind: role,
                title: None,
                snippet,
                total_chars,
                created_at,
                session_id: Some(session_id),
                session: Some(session),
            },
        });
        matched += 1;
        if matched >= bucket_limit {
            break;
        }
    }
    Ok(())
}

fn search_board(
    db: &Connection,
    scope: RecallScope<'_>,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT p.id, p.requirement, s.goal, s.state, s.branch, p.kind, p.author_key, p.body, p.created_at, bm25(board_posts_fts)
             FROM board_posts_fts
             JOIN board_posts p ON p.id = board_posts_fts.rowid
             JOIN sessions s ON s.id = p.requirement
             WHERE board_posts_fts MATCH ? AND s.root = ?",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(scope.root.to_owned()));
        append_session_scope(
            &mut sql,
            &mut values,
            &["board_posts_fts.requirement", "p.requirement"],
            scope,
            query.scope,
        );
    } else {
        sql.push_str(
            "SELECT p.id, p.requirement, s.goal, s.state, s.branch, p.kind, p.author_key, p.body, p.created_at, 0.0
             FROM board_posts p
             JOIN sessions s ON s.id = p.requirement
             WHERE s.root = ?",
        );
        values.push(SqlValue::Text(scope.root.to_owned()));
        append_session_scope(&mut sql, &mut values, &["p.requirement"], scope, query.scope);
    }
    for term in &parsed.sql_short_terms_lower {
        sql.push_str(" AND instr(lower(p.body), ?) > 0");
        values.push(SqlValue::Text(term.clone()));
    }
    append_id_bounds(&mut sql, &mut values, "p.id", query);
    if parsed.fts_expr.is_some() {
        sql.push_str(" ORDER BY bm25(board_posts_fts) ASC, p.id DESC");
    } else {
        sql.push_str(" ORDER BY p.id DESC");
    }
    let has_rust_filter = !parsed.rust_short_terms_lower.is_empty();
    if !has_rust_filter {
        sql.push_str(" LIMIT ?");
        values.push(SqlValue::Integer(bucket_limit as i64));
    }

    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values))?;
    let mut matched = 0usize;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let session = read_session_meta(row, 1, scope.requirement)?;
        let kind: String = row.get(5)?;
        let author_key: String = row.get(6)?;
        let body: String = row.get(7)?;
        if has_rust_filter && !matches_all_terms_lower(&body, &parsed.rust_short_terms_lower) {
            continue;
        }
        let created_at: i64 = row.get(8)?;
        let bm25: f64 = row.get(9)?;
        let total_chars = body.chars().count();
        let snippet = build_centered_snippet(&body, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
        let session_id = session.id.clone();
        out.push(ScoredHit {
            rank_score: bm25_to_rank(bm25),
            recency: created_at,
            hit: ContextSearchHit {
                source: RecallItemSource::BoardPost,
                id: id.to_string(),
                kind: kind.clone(),
                title: Some(format!("#{id} {author_key} ({kind})")),
                snippet,
                total_chars,
                created_at: Some(created_at),
                session_id: Some(session_id),
                session: Some(session),
            },
        });
        matched += 1;
        if matched >= bucket_limit {
            break;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum TimelineKindFilter {
    All,
    VerificationOnly,
    NonVerificationOnly,
}

fn append_timeline_kind_filter(sql: &mut String, col: &str, kind_filter: TimelineKindFilter) {
    match kind_filter {
        TimelineKindFilter::All => {}
        TimelineKindFilter::VerificationOnly => {
            let _ = write!(sql, " AND {col} IN {VERIFICATION_KINDS_SQL}");
        }
        TimelineKindFilter::NonVerificationOnly => {
            let _ = write!(sql, " AND {col} NOT IN {VERIFICATION_KINDS_SQL}");
        }
    }
}

fn merge_timeline_hit(dedup: &mut HashMap<i64, ScoredHit>, id: i64, candidate: ScoredHit) {
    match dedup.entry(id) {
        Entry::Vacant(slot) => {
            slot.insert(candidate);
        }
        Entry::Occupied(mut slot) => {
            if candidate.rank_score < slot.get().rank_score {
                slot.insert(candidate);
            }
        }
    }
}

fn search_timeline_events(
    db: &Connection,
    scope: RecallScope<'_>,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    kind_filter: TimelineKindFilter,
    bucket_limit: usize,
    dedup: &mut HashMap<i64, ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT t.id, t.requirement, s.goal, s.state, s.branch,
                    timeline_fts.kind, timeline_fts.text, t.event, t.task, t.at,
                    length(o.content), bm25(timeline_fts)
             FROM timeline_fts
             JOIN timeline t ON t.id = timeline_fts.rowid
             JOIN sessions s ON s.id = t.requirement
             LEFT JOIN timeline_outputs o
               ON o.timeline_id = t.id AND o.requirement = t.requirement
             WHERE timeline_fts MATCH ? AND s.root = ?",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(scope.root.to_owned()));
        append_session_scope(
            &mut sql,
            &mut values,
            &["timeline_fts.requirement", "t.requirement"],
            scope,
            query.scope,
        );
    } else {
        sql.push_str(
            "SELECT t.id, t.requirement, s.goal, s.state, s.branch,
                    timeline_fts.kind, timeline_fts.text, t.event, t.task, t.at,
                    length(o.content), 0.0
             FROM timeline t
             JOIN sessions s ON s.id = t.requirement
             CROSS JOIN timeline_fts ON timeline_fts.rowid = t.id
             LEFT JOIN timeline_outputs o
               ON o.timeline_id = t.id AND o.requirement = t.requirement
             WHERE s.root = ?",
        );
        values.push(SqlValue::Text(scope.root.to_owned()));
        append_session_scope(&mut sql, &mut values, &["t.requirement"], scope, query.scope);
    }
    for term in &parsed.sql_short_terms_lower {
        sql.push_str(" AND instr(lower(timeline_fts.text), ?) > 0");
        values.push(SqlValue::Text(term.clone()));
    }

    append_timeline_kind_filter(&mut sql, "timeline_fts.kind", kind_filter);
    append_id_bounds(&mut sql, &mut values, "t.id", query);
    if parsed.fts_expr.is_some() {
        sql.push_str(" ORDER BY bm25(timeline_fts) ASC, t.id DESC");
    } else {
        sql.push_str(" ORDER BY t.id DESC");
    }
    let has_rust_filter = !parsed.rust_short_terms_lower.is_empty();
    if !has_rust_filter {
        sql.push_str(" LIMIT ?");
        values.push(SqlValue::Integer(bucket_limit as i64));
    }

    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values))?;
    let mut matched = 0usize;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let session = read_session_meta(row, 1, scope.requirement)?;
        let kind: String = row.get(5)?;
        let indexed_text: String = row.get(6)?;
        if has_rust_filter && !matches_all_terms_lower(&indexed_text, &parsed.rust_short_terms_lower)
        {
            continue;
        }
        let raw_event: String = row.get(7)?;
        let task_id: Option<String> = row.get(8)?;
        let at: i64 = row.get(9)?;
        let full_output_chars = row
            .get::<_, Option<i64>>(10)?
            .and_then(|n| usize::try_from(n).ok());
        let bm25: f64 = row.get(11)?;
        let total_chars = timeline_total_chars(&raw_event, full_output_chars);
        let snippet = build_centered_snippet(&indexed_text, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
        let title = task_id.map(|tid| format!("{kind} ({tid})"));
        let session_id = session.id.clone();
        merge_timeline_hit(
            dedup,
            id,
            ScoredHit {
                rank_score: bm25_to_rank(bm25),
                recency: at,
                hit: ContextSearchHit {
                    source: RecallItemSource::Timeline,
                    id: id.to_string(),
                    kind,
                    title,
                    snippet,
                    total_chars,
                    created_at: Some(at),
                    session_id: Some(session_id),
                    session: Some(session),
                },
            },
        );
        matched += 1;
        if matched >= bucket_limit {
            break;
        }
    }
    Ok(())
}

fn search_timeline_outputs(
    db: &Connection,
    scope: RecallScope<'_>,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    kind_filter: TimelineKindFilter,
    bucket_limit: usize,
    dedup: &mut HashMap<i64, ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT t.id, t.requirement, s.goal, s.state, s.branch,
                    o.kind, o.content, t.event, t.task, t.at, bm25(timeline_outputs_fts)
             FROM timeline_outputs_fts
             JOIN timeline_outputs o ON o.timeline_id = timeline_outputs_fts.rowid
             JOIN timeline t ON t.id = o.timeline_id AND t.requirement = o.requirement
             JOIN sessions s ON s.id = t.requirement
             WHERE timeline_outputs_fts MATCH ? AND s.root = ?",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(scope.root.to_owned()));
        append_session_scope(
            &mut sql,
            &mut values,
            &["timeline_outputs_fts.requirement", "o.requirement", "t.requirement"],
            scope,
            query.scope,
        );
    } else {
        sql.push_str(
            "SELECT t.id, t.requirement, s.goal, s.state, s.branch,
                    o.kind, o.content, t.event, t.task, t.at, 0.0
             FROM timeline_outputs o
             JOIN timeline t ON t.id = o.timeline_id AND t.requirement = o.requirement
             JOIN sessions s ON s.id = t.requirement
             WHERE s.root = ?",
        );
        values.push(SqlValue::Text(scope.root.to_owned()));
        append_session_scope(
            &mut sql,
            &mut values,
            &["o.requirement", "t.requirement"],
            scope,
            query.scope,
        );
    }
    for term in &parsed.sql_short_terms_lower {
        sql.push_str(" AND instr(lower(o.content), ?) > 0");
        values.push(SqlValue::Text(term.clone()));
    }

    append_timeline_kind_filter(&mut sql, "o.kind", kind_filter);
    append_id_bounds(&mut sql, &mut values, "o.timeline_id", query);
    if parsed.fts_expr.is_some() {
        sql.push_str(" ORDER BY bm25(timeline_outputs_fts) ASC, o.timeline_id DESC");
    } else {
        sql.push_str(" ORDER BY o.timeline_id DESC");
    }
    let has_rust_filter = !parsed.rust_short_terms_lower.is_empty();
    if !has_rust_filter {
        sql.push_str(" LIMIT ?");
        values.push(SqlValue::Integer(bucket_limit as i64));
    }

    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values))?;
    let mut matched = 0usize;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let session = read_session_meta(row, 1, scope.requirement)?;
        let kind: String = row.get(5)?;
        let content: String = row.get(6)?;
        if has_rust_filter && !matches_all_terms_lower(&content, &parsed.rust_short_terms_lower) {
            continue;
        }
        let raw_event: String = row.get(7)?;
        let task_id: Option<String> = row.get(8)?;
        let at: i64 = row.get(9)?;
        let bm25: f64 = row.get(10)?;
        let total_chars = timeline_total_chars(&raw_event, Some(content.chars().count()));
        let snippet = build_centered_snippet(&content, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
        let title = task_id.map(|tid| format!("{kind} ({tid})"));
        let session_id = session.id.clone();
        merge_timeline_hit(
            dedup,
            id,
            ScoredHit {
                rank_score: bm25_to_rank(bm25),
                recency: at,
                hit: ContextSearchHit {
                    source: RecallItemSource::Timeline,
                    id: id.to_string(),
                    kind,
                    title,
                    snippet,
                    total_chars,
                    created_at: Some(at),
                    session_id: Some(session_id),
                    session: Some(session),
                },
            },
        );
        matched += 1;
        if matched >= bucket_limit {
            break;
        }
    }
    Ok(())
}

fn search_timeline(
    db: &Connection,
    scope: RecallScope<'_>,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    kind_filter: TimelineKindFilter,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut dedup: HashMap<i64, ScoredHit> = HashMap::new();
    search_timeline_events(
        db,
        scope,
        parsed,
        query,
        kind_filter,
        bucket_limit,
        &mut dedup,
    )?;
    search_timeline_outputs(
        db,
        scope,
        parsed,
        query,
        kind_filter,
        bucket_limit,
        &mut dedup,
    )?;
    let mut merged: Vec<(i64, ScoredHit)> = dedup.into_iter().collect();
    merged.sort_by(|(id_a, a), (id_b, b)| {
        a.rank_score
            .cmp(&b.rank_score)
            .then_with(|| b.recency.cmp(&a.recency))
            .then_with(|| id_b.cmp(id_a))
    });
    out.extend(merged.into_iter().take(bucket_limit).map(|(_, hit)| hit));
    Ok(())
}

fn search_memories(
    db: &Connection,
    scope: RecallScope<'_>,
    parsed: &ParsedQuery,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT m.id, m.kind, m.title, m.body, m.tags, m.updated_at,
                    s.id, s.goal, s.state, s.branch,
                    bm25(repo_memories_fts, 0.0, 0.0, 2.0, 1.0, 1.5)
             FROM repo_memories_fts
             JOIN repo_memories m ON m.id = repo_memories_fts.memory_id
             LEFT JOIN sessions s ON s.id = m.source_session_id AND s.root = m.root
             WHERE repo_memories_fts MATCH ?
               AND repo_memories_fts.root = ?
               AND m.root = ?
               AND m.status = 'active'",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(scope.root.to_owned()));
        values.push(SqlValue::Text(scope.root.to_owned()));
    } else {
        sql.push_str(
            "SELECT m.id, m.kind, m.title, m.body, m.tags, m.updated_at,
                    s.id, s.goal, s.state, s.branch, 0.0
             FROM repo_memories m
             LEFT JOIN sessions s ON s.id = m.source_session_id AND s.root = m.root
             WHERE m.root = ? AND m.status = 'active'",
        );
        values.push(SqlValue::Text(scope.root.to_owned()));
    }
    for term in &parsed.sql_short_terms_lower {
        sql.push_str(
            " AND (instr(lower(m.title), ?) > 0 \
               OR instr(lower(m.body), ?) > 0 \
               OR EXISTS(SELECT 1 FROM json_each(m.tags) jt WHERE instr(lower(jt.value), ?) > 0))",
        );
        values.push(SqlValue::Text(term.clone()));
        values.push(SqlValue::Text(term.clone()));
        values.push(SqlValue::Text(term.clone()));
    }
    if parsed.fts_expr.is_some() {
        sql.push_str(
            " ORDER BY bm25(repo_memories_fts, 0.0, 0.0, 2.0, 1.0, 1.5) ASC, m.pinned DESC, m.updated_at DESC",
        );
    } else {
        sql.push_str(" ORDER BY m.pinned DESC, m.updated_at DESC");
    }
    let has_rust_filter = !parsed.rust_short_terms_lower.is_empty();
    if !has_rust_filter {
        sql.push_str(" LIMIT ?");
        values.push(SqlValue::Integer(bucket_limit as i64));
    }

    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values))?;
    let mut matched = 0usize;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let title: String = row.get(2)?;
        let body: String = row.get(3)?;
        let tags_raw: String = row.get(4)?;
        let parsed_tags = parse_tags_json(&tags_raw);
        if has_rust_filter
            && !memory_matches_all_terms_lower(
                &title,
                &body,
                &parsed_tags,
                &parsed.rust_short_terms_lower,
            )
        {
            continue;
        }
        let updated_at: i64 = row.get(5)?;
        let session_id: Option<String> = row.get(6)?;
        let session_goal: Option<String> = row.get(7)?;
        let session_state: Option<String> = row.get(8)?;
        let session_branch: Option<String> = row.get(9)?;
        let bm25: f64 = row.get(10)?;
        let total_chars = body.chars().count();
        let snippet_src = if find_earliest_char_match(&body, &parsed.all_terms_lower).is_some() {
            body
        } else if parsed_tags.is_empty() {
            format!("{title}\n{body}")
        } else {
            format!("{title} [{}]\n{body}", parsed_tags.join(" "))
        };
        let snippet = build_centered_snippet(&snippet_src, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
        let session = match (session_id.as_ref(), session_goal, session_state, session_branch) {
            (Some(sid), Some(goal), Some(state), Some(branch)) => Some(make_session_meta(
                sid.clone(),
                goal,
                state,
                branch,
                scope.requirement,
            )),
            _ => None,
        };
        out.push(ScoredHit {
            rank_score: bm25_to_rank(bm25),
            recency: updated_at,
            hit: ContextSearchHit {
                source: RecallItemSource::Memory,
                id,
                kind,
                title: Some(title),
                snippet,
                total_chars,
                created_at: Some(updated_at),
                session_id,
                session,
            },
        });
        matched += 1;
        if matched >= bucket_limit {
            break;
        }
    }
    Ok(())
}

/// Extracted recall keyword with specificity and concept-group metadata for relevance gating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecallKeyword {
    pub(crate) text: String,
    pub(crate) specific: bool,
    pub(crate) group: String,
}

fn is_internal_memory_tag(tag_lower: &str) -> bool {
    matches!(
        tag_lower,
        "auto-distilled" | "auto-delivery" | "verification-recovery"
    ) || tag_lower.starts_with("fp:")
}

fn contains_ascii_word(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    let last_start = h.len() - n.len();
    for start in 0..=last_start {
        let end = start + n.len();
        if !h[start..end].eq_ignore_ascii_case(n) {
            continue;
        }
        let left_ok = start == 0
            || !h[start - 1].is_ascii_alphanumeric()
            || (h[start - 1].is_ascii_lowercase() && h[start].is_ascii_uppercase())
            || (h[start - 1].is_ascii_uppercase()
                && h[start].is_ascii_uppercase()
                && h.get(start + 1).is_some_and(u8::is_ascii_lowercase));
        if !left_ok {
            continue;
        }
        let right_ok = end == h.len()
            || !h[end].is_ascii_alphanumeric()
            || (h[end - 1].is_ascii_lowercase() && h[end].is_ascii_uppercase())
            || (h[end - 1].is_ascii_uppercase()
                && h[end].is_ascii_uppercase()
                && h.get(end + 1).is_some_and(u8::is_ascii_lowercase))
            || (matches!(h[end], b's' | b'S')
                && (end + 1 == h.len() || !h[end + 1].is_ascii_alphanumeric()));
        if right_ok {
            return true;
        }
    }
    false
}

fn contains_keyword(haystack: &str, haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    if needle_lower.bytes().all(|b| b.is_ascii_alphanumeric()) {
        contains_ascii_word(haystack, needle_lower)
    } else {
        haystack_lower.contains(needle_lower)
    }
}

fn evaluate_memory_evidence(
    title: &str,
    body: &str,
    tags: &[String],
    keywords: &[RecallKeyword],
    total_query_concepts: usize,
) -> Option<usize> {
    if keywords.is_empty() || total_query_concepts == 0 {
        return None;
    }
    let title_lower = title.to_lowercase();
    let body_lower = body.to_lowercase();
    let semantic_tags: Vec<(&str, String)> = tags
        .iter()
        .filter_map(|tag| {
            let lower = tag.to_lowercase();
            (!is_internal_memory_tag(&lower)).then_some((tag.as_str(), lower))
        })
        .collect();

    let mut title_or_tag_groups: HashSet<&str> = HashSet::new();
    let mut all_groups: HashSet<&str> = HashSet::new();
    let mut specific_groups: HashSet<&str> = HashSet::new();
    let mut has_specific_title_or_tag = false;
    let mut score = 0usize;

    for kw in keywords {
        let term = kw.text.to_lowercase();
        let in_title = contains_keyword(title, &title_lower, &term);
        let in_tags = semantic_tags
            .iter()
            .any(|(raw, lower)| lower == &term || contains_keyword(raw, lower, &term));
        let in_body = contains_keyword(body, &body_lower, &term);
        if !(in_title || in_tags || in_body) {
            continue;
        }
        let is_new_group = all_groups.insert(kw.group.as_str());
        if kw.specific {
            specific_groups.insert(kw.group.as_str());
        }
        if in_title || in_tags {
            let is_new_header = title_or_tag_groups.insert(kw.group.as_str());
            if kw.specific {
                has_specific_title_or_tag = true;
            }
            if is_new_header {
                score += if in_title { 3 } else { 2 };
            }
        } else if is_new_group {
            score += 1;
        }
    }

    let title_or_tag_hits = title_or_tag_groups.len();
    let total_hits = all_groups.len();
    let specific_hits = specific_groups.len();

    // Require clear relevance evidence: a single broad keyword hit never triggers auto-injection,
    // and body-only matches require strong multi-concept specific corroboration.
    let qualified = (title_or_tag_hits >= 1 && total_hits >= 2)
        || has_specific_title_or_tag
        || specific_hits >= 3
        || (total_hits >= 2 && specific_hits >= 2 && total_hits == total_query_concepts);

    qualified.then_some(score.max(1))
}

/// Recalls up to `limit` relevant active non-pinned memory IDs for `root` using the existing
/// `repo_memories_fts` BM25 trigram index with automatic short-term fallback and strict
/// relevance-evidence gating (allowing zero recall when no candidate qualifies).
///
/// # Errors
/// Returns an error if SQLite queries fail.
pub(crate) fn recall_relevant_non_pinned_memory_ids(
    db: &Connection,
    root: &str,
    keywords: &[RecallKeyword],
    limit: usize,
) -> Result<Vec<String>> {
    if root.trim().is_empty() || keywords.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }

    let mut seen_terms = HashSet::with_capacity(keywords.len());
    let mut fts_phrases = Vec::new();
    let mut sql_short_terms_lower = Vec::new();
    let mut rust_short_terms_lower = Vec::new();
    let mut unique_groups = HashSet::with_capacity(keywords.len());

    for kw in keywords {
        let token = kw.text.trim();
        if token.is_empty() || token.contains('\0') {
            continue;
        }
        unique_groups.insert(kw.group.as_str());
        let lower = token.to_lowercase();
        if !seen_terms.insert(lower.clone()) {
            continue;
        }
        if is_fts_trigram_phrase(token) {
            fts_phrases.push(fts_escape_phrase(token));
        } else if token.is_ascii() {
            sql_short_terms_lower.push(lower);
        } else {
            rust_short_terms_lower.push(lower);
        }
    }

    let total_query_concepts = unique_groups.len();
    if total_query_concepts == 0 {
        return Ok(Vec::new());
    }

    let mut matched_ids = Vec::with_capacity(limit);
    let mut evaluated_ids = HashSet::with_capacity(limit * 4);
    let candidate_limit = limit.saturating_mul(6).clamp(20, 60);

    if !fts_phrases.is_empty() {
        let fts_expr = fts_phrases.join(" OR ");
        let mut stmt = db.prepare_cached(
            "SELECT m.id, m.title, m.body, m.tags
             FROM repo_memories_fts
             JOIN repo_memories m ON m.id = repo_memories_fts.memory_id
             WHERE repo_memories_fts MATCH ?1
               AND repo_memories_fts.root = ?2
               AND m.root = ?3
               AND m.status = 'active'
               AND m.pinned = 0
             ORDER BY bm25(repo_memories_fts, 0.0, 0.0, 2.0, 1.0, 1.5) ASC,
                      m.updated_at DESC,
                      m.created_at DESC,
                      m.id ASC
             LIMIT ?4",
        )?;
        let mut rows = stmt.query(params![fts_expr, root, root, candidate_limit as i64])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            if !evaluated_ids.insert(id.clone()) {
                continue;
            }
            let title: String = row.get(1)?;
            let body: String = row.get(2)?;
            let tags_raw: String = row.get(3)?;
            let parsed_tags = parse_tags_json(&tags_raw);
            if evaluate_memory_evidence(&title, &body, &parsed_tags, keywords, total_query_concepts)
                .is_some()
            {
                matched_ids.push(id);
                if matched_ids.len() >= limit {
                    return Ok(matched_ids);
                }
            }
        }
    }

    if matched_ids.len() < limit
        && (!sql_short_terms_lower.is_empty() || !rust_short_terms_lower.is_empty())
    {
        let mut sql = String::from(
            "SELECT id, title, body, tags, updated_at, created_at
             FROM repo_memories
             WHERE root = ? AND status = 'active' AND pinned = 0",
        );
        let mut values: Vec<SqlValue> = vec![SqlValue::Text(root.to_owned())];
        if rust_short_terms_lower.is_empty() {
            sql.push_str(" AND (");
            for (idx, term) in sql_short_terms_lower.iter().enumerate() {
                if idx > 0 {
                    sql.push_str(" OR ");
                }
                sql.push_str(
                    "(instr(lower(title), ?) > 0 \
                      OR instr(lower(body), ?) > 0 \
                      OR EXISTS(SELECT 1 FROM json_each(tags) jt WHERE instr(lower(jt.value), ?) > 0))",
                );
                values.push(SqlValue::Text(term.clone()));
                values.push(SqlValue::Text(term.clone()));
                values.push(SqlValue::Text(term.clone()));
            }
            sql.push(')');
        }
        sql.push_str(" ORDER BY updated_at DESC, created_at DESC, id ASC");

        let mut candidates: Vec<(usize, i64, i64, String)> = Vec::new();
        let mut stmt = db.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            if !evaluated_ids.insert(id.clone()) {
                continue;
            }
            let title: String = row.get(1)?;
            let body: String = row.get(2)?;
            let tags_raw: String = row.get(3)?;
            let updated_at: i64 = row.get(4)?;
            let created_at: i64 = row.get(5)?;
            let parsed_tags = parse_tags_json(&tags_raw);
            if let Some(score) = evaluate_memory_evidence(
                &title,
                &body,
                &parsed_tags,
                keywords,
                total_query_concepts,
            ) {
                candidates.push((score, updated_at, created_at, id));
            }
        }
        candidates.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.3.cmp(&b.3))
        });
        for (_, _, _, id) in candidates {
            matched_ids.push(id);
            if matched_ids.len() >= limit {
                break;
            }
        }
    }

    Ok(matched_ids)
}

fn search_canvases(
    db: &Connection,
    scope: RecallScope<'_>,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT c.id, c.kind, c.slug, c.title,
                    coalesce(v.content, ''), c.updated_at,
                    s.id, s.goal, s.state, s.branch,
                    bm25(session_canvases_fts, 0.0, 0.0, 2.0, 1.5, 1.0)
             FROM session_canvases_fts
             JOIN session_canvases c ON c.id = session_canvases_fts.canvas_id
             JOIN sessions s ON s.id = c.requirement AND s.root = c.root
             LEFT JOIN session_canvas_versions v
               ON v.canvas_id = c.id AND v.version = c.current_version AND v.content_encoding = 'plain'
             WHERE session_canvases_fts MATCH ?
               AND c.root = ?",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(scope.root.to_owned()));
    } else {
        sql.push_str(
            "SELECT c.id, c.kind, c.slug, c.title,
                    coalesce(v.content, ''), c.updated_at,
                    s.id, s.goal, s.state, s.branch, 0.0
             FROM session_canvases c
             JOIN sessions s ON s.id = c.requirement AND s.root = c.root
             LEFT JOIN session_canvas_versions v
               ON v.canvas_id = c.id AND v.version = c.current_version AND v.content_encoding = 'plain'
             WHERE c.root = ?",
        );
        values.push(SqlValue::Text(scope.root.to_owned()));
    }
    if query.scope == RecallSearchScope::Session {
        sql.push_str(" AND c.requirement = ?");
        values.push(SqlValue::Text(scope.requirement.to_owned()));
    }
    for term in &parsed.sql_short_terms_lower {
        sql.push_str(
            " AND (instr(lower(c.title), ?) > 0 \
               OR instr(lower(c.slug), ?) > 0 \
               OR instr(lower(coalesce(v.content, '')), ?) > 0)",
        );
        values.push(SqlValue::Text(term.clone()));
        values.push(SqlValue::Text(term.clone()));
        values.push(SqlValue::Text(term.clone()));
    }
    if parsed.fts_expr.is_some() {
        sql.push_str(
            " ORDER BY bm25(session_canvases_fts, 0.0, 0.0, 2.0, 1.5, 1.0) ASC, c.pinned DESC, c.updated_at DESC",
        );
    } else {
        sql.push_str(" ORDER BY c.pinned DESC, c.updated_at DESC");
    }
    let has_rust_filter = !parsed.rust_short_terms_lower.is_empty();
    if !has_rust_filter {
        sql.push_str(" LIMIT ?");
        values.push(SqlValue::Integer(bucket_limit as i64));
    }

    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(values))?;
    let mut matched = 0usize;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let slug: String = row.get(2)?;
        let title: String = row.get(3)?;
        let body: String = row.get(4)?;
        if has_rust_filter {
            let title_l = title.to_lowercase();
            let slug_l = slug.to_lowercase();
            let body_l = body.to_lowercase();
            let all_hit = parsed
                .rust_short_terms_lower
                .iter()
                .all(|t| title_l.contains(t) || slug_l.contains(t) || body_l.contains(t));
            if !all_hit {
                continue;
            }
        }
        let updated_at: i64 = row.get(5)?;
        let session_id: String = row.get(6)?;
        let session_goal: String = row.get(7)?;
        let session_state: String = row.get(8)?;
        let session_branch: String = row.get(9)?;
        let bm25: f64 = row.get(10)?;
        let total_chars = body.chars().count();
        let snippet_src = if find_earliest_char_match(&body, &parsed.all_terms_lower).is_some() {
            body
        } else {
            format!("{title} ({slug})\n{body}")
        };
        let snippet =
            build_centered_snippet(&snippet_src, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
        let session = make_session_meta(
            session_id.clone(),
            session_goal,
            session_state,
            session_branch,
            scope.requirement,
        );
        out.push(ScoredHit {
            rank_score: bm25_to_rank(bm25),
            recency: updated_at,
            hit: ContextSearchHit {
                source: RecallItemSource::Canvas,
                id,
                kind,
                title: Some(title),
                snippet,
                total_chars,
                created_at: Some(updated_at),
                session_id: Some(session_id),
                session: Some(session),
            },
        });
        matched += 1;
        if matched >= bucket_limit {
            break;
        }
    }
    Ok(())
}

/// Searches historical session records and active repository memories within `scope`.
///
/// When `query.scope` is [`RecallSearchScope::Session`] (default), searches records belonging to
/// `scope.requirement` plus active memories for `scope.root`. When [`RecallSearchScope::Repository`],
/// expands search across all sessions whose `sessions.root == scope.root` and attaches owning
/// `session_id` and [`RecallSessionMeta`] to each hit.
///
/// Queries containing terms of at least 3 Unicode characters run through SQLite FTS5 `trigram`
/// with full operator/punctuation escaping; short terms (`< 3` chars) automatically fall back to
/// `instr(lower(...))`. Results are capped at `limit <= 30` with snippets bounded to `<= 320` chars.
///
/// # Errors
/// Returns an error if `scope` does not match an existing `(root, requirement)` pair, `query.query`
/// is invalid, or SQLite queries fail.
pub fn search(
    db: &Connection,
    scope: RecallScope<'_>,
    query: &ContextSearchQuery,
) -> Result<ContextSearchResult> {
    ensure_scope_valid(db, scope)?;
    let parsed = parse_query(&query.query)?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    let bucket_limit = limit.saturating_add(1);

    let all_enabled = query.sources.is_empty();
    let has = |src: RecallSearchSource| all_enabled || query.sources.contains(&src);

    let mut scored = Vec::new();
    if has(RecallSearchSource::Messages) {
        search_messages(db, scope, &parsed, query, bucket_limit, &mut scored)?;
    }
    if has(RecallSearchSource::Board) {
        search_board(db, scope, &parsed, query, bucket_limit, &mut scored)?;
    }
    match (has(RecallSearchSource::Verification), has(RecallSearchSource::Timeline)) {
        (true, true) => {
            search_timeline(
                db,
                scope,
                &parsed,
                query,
                TimelineKindFilter::All,
                bucket_limit,
                &mut scored,
            )?;
        }
        (true, false) => {
            search_timeline(
                db,
                scope,
                &parsed,
                query,
                TimelineKindFilter::VerificationOnly,
                bucket_limit,
                &mut scored,
            )?;
        }
        (false, true) => {
            search_timeline(
                db,
                scope,
                &parsed,
                query,
                TimelineKindFilter::NonVerificationOnly,
                bucket_limit,
                &mut scored,
            )?;
        }
        (false, false) => {}
    }
    if has(RecallSearchSource::Memories) {
        search_memories(db, scope, &parsed, bucket_limit, &mut scored)?;
    }
    if has(RecallSearchSource::Canvases) {
        search_canvases(db, scope, &parsed, query, bucket_limit, &mut scored)?;
    }

    scored.sort_by(|a, b| {
        a.rank_score
            .cmp(&b.rank_score)
            .then_with(|| b.recency.cmp(&a.recency))
            .then_with(|| a.hit.source.cmp(&b.hit.source))
            .then_with(|| b.hit.id.cmp(&a.hit.id))
    });

    let truncated = scored.len() > limit;
    let hits = scored.into_iter().take(limit).map(|s| s.hit).collect();
    Ok(ContextSearchResult {
        query: parsed.normalized,
        scope: query.scope,
        used_fts: parsed.fts_expr.is_some(),
        truncated,
        hits,
    })
}

fn slice_utf8_chars(text: &str, offset_chars: usize, max_chars: usize) -> (String, usize, usize, Option<usize>) {
    let total_chars = text.chars().count();
    if offset_chars >= total_chars || max_chars == 0 {
        return (String::new(), 0, total_chars, None);
    }
    let start_byte = text
        .char_indices()
        .nth(offset_chars)
        .map_or(text.len(), |(idx, _)| idx);
    let end_char = offset_chars.saturating_add(max_chars).min(total_chars);
    let end_byte = if end_char >= total_chars {
        text.len()
    } else {
        text.char_indices()
            .nth(end_char)
            .map_or(text.len(), |(idx, _)| idx)
    };
    let slice = text[start_byte..end_byte].to_owned();
    let returned_chars = end_char - offset_chars;
    let next_offset = (end_char < total_chars).then_some(end_char);
    (slice, returned_chars, total_chars, next_offset)
}

fn render_timeline_event_parts(raw_event: &str, has_full_output: bool) -> (String, String) {
    let Ok(val) = serde_json::from_str::<Value>(raw_event) else {
        return ("raw".to_owned(), raw_event.to_owned());
    };
    let Some(obj) = val.as_object() else {
        return ("json".to_owned(), raw_event.to_owned());
    };
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();

    // Pure single-text events such as `{"kind":"summary","text":"..."}` return their verbatim text
    // unless an external `timeline_outputs` record is attached.
    if !has_full_output
        && obj.len() == 2
        && let Some(text) = obj.get("text").and_then(Value::as_str)
    {
        return (kind, text.to_owned());
    }

    const TEXT_KEYS: &[&str] = &[
        "status",
        "command",
        "failedCommand",
        "exitCode",
        "failedPhase",
        "firstFailedCase",
        "failedCases",
        "lastObservedState",
        "text",
        "reason",
        "message",
        "summary",
        "error",
        "keyTail",
        "output",
    ];

    let mut out = format!("kind: {kind}");
    let mut rendered_keys: HashSet<&str> = HashSet::with_capacity(TEXT_KEYS.len() + 1);
    rendered_keys.insert("kind");

    for &key in TEXT_KEYS {
        let Some(v) = obj.get(key) else {
            continue;
        };
        if v.is_null() {
            continue;
        }
        rendered_keys.insert(key);
        if let Some(s) = v.as_str() {
            if s.contains('\n') {
                let _ = write!(out, "\n{key}:\n{s}");
            } else {
                let _ = write!(out, "\n{key}: {s}");
            }
        } else {
            let _ = write!(out, "\n{key}: {v}");
        }
    }

    let mut remaining: Vec<(&String, &Value)> = obj
        .iter()
        .filter(|(k, v)| !rendered_keys.contains(k.as_str()) && !v.is_null())
        .collect();
    remaining.sort_by(|a, b| a.0.cmp(b.0));
    for (key, v) in remaining {
        if let Some(s) = v.as_str() {
            if s.contains('\n') {
                let _ = write!(out, "\n{key}:\n{s}");
            } else {
                let _ = write!(out, "\n{key}: {s}");
            }
        } else {
            let _ = write!(out, "\n{key}: {v}");
        }
    }
    (kind, out)
}

fn render_timeline_event(raw_event: &str, full_output: Option<&str>) -> (String, String) {
    let full = full_output.filter(|s| !s.is_empty());
    let (kind, mut out) = render_timeline_event_parts(raw_event, full.is_some());
    if let Some(full) = full {
        out.reserve(FULL_OUTPUT_HEADER.len() + full.len());
        out.push_str(FULL_OUTPUT_HEADER);
        out.push_str(full);
    }
    (kind, out)
}

fn timeline_total_chars(raw_event: &str, full_output_chars: Option<usize>) -> usize {
    let output_chars = full_output_chars.filter(|&n| n > 0);
    let (_, base) = render_timeline_event_parts(raw_event, output_chars.is_some());
    match output_chars {
        Some(n) => base.chars().count() + FULL_OUTPUT_HEADER.chars().count() + n,
        None => base.chars().count(),
    }
}

fn parse_positive_i64_id(raw: Option<&str>, label: &str) -> Result<i64> {
    let text = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("读取 {label} 时必须提供 id"))?;
    let parsed: i64 = text
        .parse()
        .with_context(|| format!("无效的 {label} ID: {text}"))?;
    ensure!(parsed > 0, "无效的 {label} ID: {text}");
    Ok(parsed)
}

fn build_read_result(
    source: RecallItemSource,
    id: String,
    kind: String,
    title: Option<String>,
    created_at: Option<i64>,
    session: Option<RecallSessionMeta>,
    metadata: Option<Value>,
    full_text: &str,
    offset_chars: usize,
    max_chars: usize,
) -> ContextReadResult {
    let (content, returned_chars, total_chars, next_offset) =
        slice_utf8_chars(full_text, offset_chars, max_chars);
    let session_id = session.as_ref().map(|s| s.id.clone());
    ContextReadResult {
        source,
        id,
        kind,
        title,
        created_at,
        session_id,
        session,
        metadata,
        content,
        offset_chars,
        returned_chars,
        total_chars,
        next_offset,
        has_more: next_offset.is_some(),
    }
}

/// Losslessly reads one record belonging to `scope` (or another session in the same repository
/// when `req.session_id` is explicitly provided) with UTF-8 character pagination.
///
/// Enforces repository ownership (`sessions.root == scope.root`) for every supported source
/// (`message`, `board_post`, `timeline`, `memory`, `capsule`) and clamps `max_chars` to
/// `1..=MAX_READ_MAX_CHARS` (default `4000`).
///
/// # Errors
/// Returns an error if `scope` or `req.session_id` is invalid or belongs to another repository,
/// `id` is malformed, the target item does not exist in the target session/repository, or SQLite
/// queries fail.
pub fn read_item(
    db: &Connection,
    scope: RecallScope<'_>,
    req: &ContextReadRequest,
) -> Result<ContextReadResult> {
    let caller_session = ensure_scope_valid(db, scope)?;
    let target_session = match req.session_id.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            ensure!(!trimmed.is_empty(), "sessionId 不能为空");
            if trimmed == caller_session.id {
                caller_session
            } else {
                load_session_meta(db, scope.root, trimmed, scope.requirement)?
                    .context("目标会话不存在或不属于当前仓库")?
            }
        }
        None => caller_session,
    };
    let max_chars = req
        .max_chars
        .unwrap_or(DEFAULT_READ_MAX_CHARS)
        .clamp(1, MAX_READ_MAX_CHARS);

    match req.source {
        RecallItemSource::Message => {
            let msg_id = parse_positive_i64_id(req.id.as_deref(), "message")?;
            let row = db
                .prepare_cached(
                    "SELECT id, role, content, attachments, author_name, target_task_id, created_at
                     FROM messages
                     WHERE id = ?1 AND requirement = ?2",
                )?
                .query_row(params![msg_id, &target_session.id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                    ))
                })
                .optional()?
                .context("消息不存在或不属于目标会话")?;
            let attachments: Value = serde_json::from_str(&row.3).unwrap_or_else(|_| json!([]));
            let meta = json!({
                "authorName": row.4,
                "targetTaskId": row.5,
                "attachments": attachments,
            });
            Ok(build_read_result(
                RecallItemSource::Message,
                row.0.to_string(),
                row.1,
                None,
                row.6,
                Some(target_session),
                Some(meta),
                &row.2,
                req.offset_chars,
                max_chars,
            ))
        }
        RecallItemSource::BoardPost => {
            let post_id = parse_positive_i64_id(req.id.as_deref(), "board_post")?;
            let post = crate::repo::board::get_post(db, &target_session.id, post_id)?
                .context("公告板帖子不存在或不属于目标会话")?;
            let title = format!("#{} {} ({})", post.id, post.author_key, post.kind);
            let meta = json!({
                "rev": post.rev,
                "authorKind": post.author_kind,
                "authorKey": post.author_key,
                "authorTaskId": post.author_task_id,
                "mentions": post.mentions,
                "replyTo": post.reply_to,
                "supersedes": post.supersedes,
                "pinned": post.pinned,
                "attachments": post.attachments,
            });
            Ok(build_read_result(
                RecallItemSource::BoardPost,
                post.id.to_string(),
                post.kind.as_str().to_owned(),
                Some(title),
                Some(post.created_at),
                Some(target_session),
                Some(meta),
                &post.body,
                req.offset_chars,
                max_chars,
            ))
        }
        RecallItemSource::Timeline => {
            let tl_id = parse_positive_i64_id(req.id.as_deref(), "timeline")?;
            let row = db
                .prepare_cached(
                    "SELECT t.id, t.task, t.attempt, t.at, t.event, o.content
                     FROM timeline t
                     LEFT JOIN timeline_outputs o
                       ON o.timeline_id = t.id AND o.requirement = t.requirement
                     WHERE t.id = ?1 AND t.requirement = ?2",
                )?
                .query_row(params![tl_id, &target_session.id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                })
                .optional()?
                .context("时间线记录不存在或不属于目标会话")?;
            let full_output = row.5.as_deref().filter(|s| !s.is_empty());
            let full_output_chars = full_output.map(|s| s.chars().count());
            let (kind, rendered) = render_timeline_event(&row.4, full_output);
            let title = row.1.as_ref().map(|tid| format!("{kind} ({tid})"));
            let meta = json!({
                "task": row.1,
                "attempt": row.2,
                "hasFullOutput": full_output_chars.is_some(),
                "fullOutputChars": full_output_chars,
            });
            Ok(build_read_result(
                RecallItemSource::Timeline,
                row.0.to_string(),
                kind,
                title,
                Some(row.3),
                Some(target_session),
                Some(meta),
                &rendered,
                req.offset_chars,
                max_chars,
            ))
        }
        RecallItemSource::Memory => {
            let mem_id = req
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("读取 memory 时必须提供 id")?;
            let mem = memory::get(db, scope.root, mem_id)?.context("仓库记忆不存在或不属于当前仓库")?;
            let source_session = mem
                .source_session_id
                .as_deref()
                .map(|sid| load_session_meta(db, scope.root, sid, scope.requirement))
                .transpose()?
                .flatten();
            let meta = json!({
                "status": mem.status,
                "tags": mem.tags,
                "pinned": mem.pinned,
                "authorKind": mem.author_kind,
                "authorKey": mem.author_key,
                "sourceSessionId": mem.source_session_id,
                "sourcePostId": mem.source_post_id,
                "supersedesId": mem.supersedes_id,
            });
            Ok(build_read_result(
                RecallItemSource::Memory,
                mem.id,
                mem.kind.as_str().to_owned(),
                Some(mem.title),
                Some(mem.updated_at),
                source_session,
                Some(meta),
                &mem.body,
                req.offset_chars,
                max_chars,
            ))
        }
        RecallItemSource::Capsule => {
            if let Some(raw_id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && raw_id != "current"
                && raw_id != target_session.id
            {
                bail!("交接胶囊不属于目标会话");
            }
            let record = capsule::load_capsule(db, &target_session.id)?
                .context("目标会话尚未生成交接胶囊")?;
            let pretty = serde_json::to_string_pretty(&record.capsule)?;
            let meta = json!({
                "version": record.version,
                "source": record.source,
                "watermarks": record.watermarks,
            });
            Ok(build_read_result(
                RecallItemSource::Capsule,
                record.requirement,
                record.source.as_str().to_owned(),
                Some(format!("session_capsule v{}", record.version)),
                Some(record.updated_at),
                Some(target_session),
                Some(meta),
                &pretty,
                req.offset_chars,
                max_chars,
            ))
        }
        RecallItemSource::Canvas => {
            let canvas_ref = req
                .id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("读取 canvas 时必须提供 id 或 slug")?;
            let detail = canvas::get_canvas_by_id_or_slug(
                db,
                scope.root,
                &target_session.id,
                canvas_ref,
                None,
                None,
            )?
            .context("画布不存在或不属于目标会话")?;
            let meta = json!({
                "slug": detail.summary.slug,
                "kind": detail.summary.kind,
                "language": detail.summary.language,
                "version": detail.version,
                "currentVersion": detail.summary.current_version,
                "pinned": detail.summary.pinned,
                "archived": detail.summary.archived,
                "createdByKind": detail.summary.created_by_kind,
                "createdByKey": detail.summary.created_by_key,
            });
            Ok(build_read_result(
                RecallItemSource::Canvas,
                detail.summary.id,
                detail.summary.kind.as_str().to_owned(),
                Some(detail.summary.title),
                Some(detail.summary.updated_at),
                Some(target_session),
                Some(meta),
                &detail.content,
                req.offset_chars,
                max_chars,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        repo::{
            board::{self, BoardAuthorKind, BoardCircuitLimits, BoardPostInput, BoardPostKind},
            capsule::{CapsuleSource, SessionCapsule},
            memory::{CreateRepoMemoryInput, RepoMemoryKind, RepoMemoryStatus},
        },
        state::State,
    };
    use std::sync::Arc;

    fn setup_state() -> Result<(tempfile::TempDir, Arc<State>)> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo-a'), ('/repo-b')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
                   ('s-a1', '/repo-a', '主会话', 'running', 1, 'main', 'base1'),
                   ('s-a2', '/repo-a', '同仓库另一会话', 'running', 1, 'main', 'base1'),
                   ('s-b1', '/repo-b', '另一仓库会话', 'running', 1, 'main', 'base1')",
                [],
            )?;
            Ok(())
        })?;
        Ok((dir, st))
    }

    #[test]
    fn search_handles_multilingual_symbols_short_fallback_source_filters_and_caps() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            let long_prefix = "前置背景说明。".repeat(40);
            let long_suffix = "后续补充说明。".repeat(40);
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES
                   ('s-a1', 'user', ?1, 100),
                   ('s-a1', 'assistant', '排查 C++ std::sync::Arc 与 \"quoted-token\" AND NOT 语法符号，缓存命中率为 98%。', 101)",
                params![format!("{long_prefix}核心关键线索 DatabaseError::Timeout 发生于第 42 行{long_suffix}")],
            )?;
            let _post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-a1".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body: "公告板契约：支持无损回查与短词缓存回退".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &BoardCircuitLimits::default(),
            )?;
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
                   ('s-a1', NULL, NULL, 200, '{\"kind\":\"verification\",\"status\":\"failed\",\"command\":\"cargo test\",\"error\":\"DatabaseError::Timeout in verify_suite\"}'),
                   ('s-a1', 't1', 'a1', 201, '{\"kind\":\"summary\",\"text\":\"子任务摘要：完成 DatabaseError 重试逻辑\"}'),
                   ('s-a1', NULL, NULL, 202, '{\"kind\":\"usage\",\"text\":\"DatabaseError ignored usage\"}')",
                [],
            )?;
            let _mem = memory::create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Pitfall,
                    title: "DatabaseError 踩坑".into(),
                    body: "发生 timeout 时应保留 WAL 日志并检查缓存。".into(),
                    tags: vec!["sqlite".into(), "timeout".into()],
                    pinned: true,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: Some("s-a1".into()),
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;

            let scope = RecallScope {
                root: "/repo-a",
                requirement: "s-a1",
            };

            // 1. Trigram FTS5 across all buckets + snippet <= 320 chars + non-text timeline excluded.
            let res = search(
                db,
                scope,
                &ContextSearchQuery {
                    query: "DatabaseError".into(),
                    limit: Some(50),
                    ..Default::default()
                },
            )?;
            assert!(res.used_fts);
            assert_eq!(res.hits.len(), 4);
            for hit in &res.hits {
                assert!(
                    hit.snippet.chars().count() <= MAX_SNIPPET_CHARS,
                    "snippet too long: {}",
                    hit.snippet.chars().count()
                );
            }

            // 2. Symbols, quotes, and FTS5 operator words never cause syntax errors.
            for tricky in [
                "std::sync::Arc",
                "\"quoted-token\"",
                "C++",
                "AND NOT",
                "无损回查",
            ] {
                let r = search(
                    db,
                    scope,
                    &ContextSearchQuery {
                        query: tricky.into(),
                        ..Default::default()
                    },
                )?;
                assert!(r.used_fts, "expected FTS for {tricky:?}");
                assert!(!r.hits.is_empty(), "expected hits for {tricky:?}");
            }

            // 3. < 3 char queries (both CJK 2-char and ASCII 2-char) fall back to instr(lower(...)).
            let short_zh = search(
                db,
                scope,
                &ContextSearchQuery {
                    query: "缓存".into(),
                    ..Default::default()
                },
            )?;
            assert!(!short_zh.used_fts);
            assert_eq!(short_zh.hits.len(), 3); // message + board_post + repo_memory

            let short_en = search(
                db,
                scope,
                &ContextSearchQuery {
                    query: "98".into(),
                    ..Default::default()
                },
            )?;
            assert!(!short_en.used_fts);
            assert_eq!(short_en.hits.len(), 1);

            // 4. Mixed >=3 char + <3 char query uses FTS5 + short-term SQL filter.
            let mixed = search(
                db,
                scope,
                &ContextSearchQuery {
                    query: "DatabaseError 42".into(),
                    ..Default::default()
                },
            )?;
            assert!(mixed.used_fts);
            assert_eq!(mixed.hits.len(), 1);
            assert_eq!(mixed.hits[0].source, RecallItemSource::Message);

            // 5. Disjoint Verification vs Timeline filters.
            let only_verify = search(
                db,
                scope,
                &ContextSearchQuery {
                    query: "DatabaseError".into(),
                    sources: vec![RecallSearchSource::Verification],
                    ..Default::default()
                },
            )?;
            assert_eq!(only_verify.hits.len(), 1);
            assert_eq!(only_verify.hits[0].source, RecallItemSource::Timeline);
            assert_eq!(only_verify.hits[0].kind, "verification");

            let only_tl = search(
                db,
                scope,
                &ContextSearchQuery {
                    query: "DatabaseError".into(),
                    sources: vec![RecallSearchSource::Timeline],
                    ..Default::default()
                },
            )?;
            assert_eq!(only_tl.hits.len(), 1);
            assert_eq!(only_tl.hits[0].source, RecallItemSource::Timeline);
            assert_eq!(only_tl.hits[0].kind, "summary");

            // 6. Hard limit <= MAX_SEARCH_LIMIT (30).
            for i in 0..40 {
                db.execute(
                    "INSERT INTO messages(requirement, role, content, created_at) VALUES('s-a1', 'user', ?1, ?2)",
                    params![format!("bulk_recall_token item #{i}"), 1000 + i],
                )?;
            }
            let capped = search(
                db,
                scope,
                &ContextSearchQuery {
                    query: "bulk_recall_token".into(),
                    sources: vec![RecallSearchSource::Messages],
                    limit: Some(100),
                    ..Default::default()
                },
            )?;
            assert_eq!(capped.hits.len(), MAX_SEARCH_LIMIT);
            assert!(capped.truncated);

            for &s in RecallSearchSource::ALL {
                assert_eq!(RecallSearchSource::from_str(s.as_str())?, s);
            }
            for &s in RecallItemSource::ALL {
                assert_eq!(RecallItemSource::from_str(s.as_str())?, s);
            }
            Ok(())
        })
    }

    #[test]
    fn repository_scope_cross_session_search_and_read_enforce_same_root_boundary() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // Update s-a2 metadata to verify session metadata returned in cross-session hits.
            db.execute(
                "UPDATE sessions SET goal = '历史迁移会话', state = 'merged', branch = 'feat/recall' WHERE id = 's-a2'",
                [],
            )?;
            let a2_long_msg = format!(
                "{}CrossSessionNeedle::RepoA 历史对话详细片段🚀短词死锁\n{}",
                "历史对话前缀。".repeat(30),
                "历史对话后缀。".repeat(30),
            );
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES
                   ('s-a1', 'user', 'CrossSessionNeedle::RepoA 当前会话消息', 100),
                   ('s-a2', 'assistant', ?1, 200),
                   ('s-b1', 'user', 'CrossSessionNeedle::RepoA 跨仓库绝不可泄露 短词死锁', 300)",
                params![a2_long_msg],
            )?;
            let a2_msg_id: i64 = db.query_row(
                "SELECT id FROM messages WHERE requirement = 's-a2'",
                [],
                |r| r.get(0),
            )?;
            let b1_msg_id: i64 = db.query_row(
                "SELECT id FROM messages WHERE requirement = 's-b1'",
                [],
                |r| r.get(0),
            )?;

            let a2_post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-a2".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Decision,
                    body: "CrossSessionNeedle::RepoA 历史公告板裁决 短词死锁".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            let b1_post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-b1".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Decision,
                    body: "CrossSessionNeedle::RepoA 跨仓库公告板".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;

            let a2_verify_id = crate::repo::log_with_output(
                db,
                "s-a2",
                None,
                Some("verify-a2"),
                &json!({"kind": "verification", "status": "failed", "command": "cargo test"}),
                Some("CrossSessionNeedle::RepoA 历史验证日志完整堆栈 短词死锁"),
            )?;
            let a2_cmd_id = crate::repo::log_with_output(
                db,
                "s-a2",
                Some("t-old"),
                Some("att-old"),
                &json!({"kind": "command", "command": "cargo check"}),
                Some("CrossSessionNeedle::RepoA 历史命令输出"),
            )?;
            let b1_verify_id = crate::repo::log_with_output(
                db,
                "s-b1",
                None,
                Some("verify-b1"),
                &json!({"kind": "verification", "status": "failed"}),
                Some("CrossSessionNeedle::RepoA 跨仓库验证日志"),
            )?;

            let _mem_a = memory::create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Pitfall,
                    title: "CrossSessionNeedle::RepoA 仓库记忆".into(),
                    body: "同仓库长期记忆正文 短词死锁".into(),
                    tags: vec!["recall".into()],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: Some("s-a2".into()),
                    source_post_id: Some(a2_post.id),
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            let _mem_b = memory::create(
                db,
                "/repo-b",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Pitfall,
                    title: "CrossSessionNeedle::RepoA 跨仓库记忆".into(),
                    body: "绝不可跨仓库泄露".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: Some("s-b1".into()),
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;

            let _a2_cap = capsule::save_capsule(
                db,
                "s-a2",
                CapsuleSource::Deterministic,
                &SessionCapsule {
                    goal: "历史胶囊目标".into(),
                    ..SessionCapsule::default()
                },
            )?;
            let _b1_cap = capsule::save_capsule(
                db,
                "s-b1",
                CapsuleSource::Deterministic,
                &SessionCapsule {
                    goal: "跨仓库胶囊".into(),
                    ..SessionCapsule::default()
                },
            )?;

            let scope_a1 = RecallScope {
                root: "/repo-a",
                requirement: "s-a1",
            };

            // Default scope ("session") returns only s-a1 message + /repo-a active memory.
            let sess_only = search(
                db,
                scope_a1,
                &ContextSearchQuery {
                    query: "CrossSessionNeedle::RepoA".into(),
                    ..Default::default()
                },
            )?;
            assert_eq!(sess_only.scope, RecallSearchScope::Session);
            assert_eq!(sess_only.hits.len(), 2);
            assert!(
                sess_only
                    .hits
                    .iter()
                    .any(|h| h.source == RecallItemSource::Message && h.session_id.as_deref() == Some("s-a1"))
            );

            // Repository scope returns s-a1 + s-a2 across all 5 buckets, never leaking /repo-b.
            let repo_wide = search(
                db,
                scope_a1,
                &ContextSearchQuery {
                    query: "CrossSessionNeedle::RepoA".into(),
                    scope: RecallSearchScope::Repository,
                    limit: Some(20),
                    ..Default::default()
                },
            )?;
            assert_eq!(repo_wide.scope, RecallSearchScope::Repository);
            assert!(repo_wide.used_fts);
            assert_eq!(repo_wide.hits.len(), 6, "hits={:?}", repo_wide.hits);
            for hit in &repo_wide.hits {
                assert_ne!(hit.session_id.as_deref(), Some("s-b1"));
                assert!(!hit.snippet.contains("跨仓库"));
            }
            let a2_board_hit = repo_wide
                .hits
                .iter()
                .find(|h| h.source == RecallItemSource::BoardPost && h.id == a2_post.id.to_string())
                .expect("s-a2 board hit");
            assert_eq!(a2_board_hit.session_id.as_deref(), Some("s-a2"));
            let a2_meta = a2_board_hit.session.as_ref().expect("session meta");
            assert_eq!(a2_meta.id, "s-a2");
            assert_eq!(a2_meta.goal, "历史迁移会话");
            assert_eq!(a2_meta.state, "merged");
            assert_eq!(a2_meta.branch, "feat/recall");
            assert!(!a2_meta.current);

            // Short-term fallback also works across same-repository sessions without leaking /repo-b.
            let short_repo = search(
                db,
                scope_a1,
                &ContextSearchQuery {
                    query: "死锁".into(),
                    scope: RecallSearchScope::Repository,
                    limit: Some(20),
                    ..Default::default()
                },
            )?;
            assert!(!short_repo.used_fts);
            assert_eq!(short_repo.hits.len(), 4);
            assert!(short_repo.hits.iter().all(|h| h.session_id.as_deref() == Some("s-a2")));

            // Paginated lossless context_read with explicit same-repo session_id succeeds for all sources.
            let mut reassembled = String::new();
            let mut offset = 0usize;
            loop {
                let page = read_item(
                    db,
                    scope_a1,
                    &ContextReadRequest {
                        source: RecallItemSource::Message,
                        id: Some(a2_msg_id.to_string()),
                        session_id: Some("s-a2".into()),
                        offset_chars: offset,
                        max_chars: Some(43),
                    },
                )?;
                assert_eq!(page.session_id.as_deref(), Some("s-a2"));
                assert_eq!(
                    page.session.as_ref().map(|s| (s.goal.as_str(), s.current)),
                    Some(("历史迁移会话", false))
                );
                reassembled.push_str(&page.content);
                match page.next_offset {
                    Some(next) => offset = next,
                    None => break,
                }
            }
            assert_eq!(reassembled, a2_long_msg);

            let a2_bp = read_item(
                db,
                scope_a1,
                &ContextReadRequest {
                    source: RecallItemSource::BoardPost,
                    id: Some(a2_post.id.to_string()),
                    session_id: Some("s-a2".into()),
                    offset_chars: 0,
                    max_chars: None,
                },
            )?;
            assert!(a2_bp.content.contains("历史公告板裁决"));

            let a2_tl = read_item(
                db,
                scope_a1,
                &ContextReadRequest {
                    source: RecallItemSource::Timeline,
                    id: Some(a2_verify_id.to_string()),
                    session_id: Some("s-a2".into()),
                    offset_chars: 0,
                    max_chars: None,
                },
            )?;
            assert!(a2_tl.content.contains("历史验证日志完整堆栈"));

            let a2_cmd = read_item(
                db,
                scope_a1,
                &ContextReadRequest {
                    source: RecallItemSource::Timeline,
                    id: Some(a2_cmd_id.to_string()),
                    session_id: Some("s-a2".into()),
                    offset_chars: 0,
                    max_chars: None,
                },
            )?;
            assert!(a2_cmd.content.contains("历史命令输出"));

            let a2_cap = read_item(
                db,
                scope_a1,
                &ContextReadRequest {
                    source: RecallItemSource::Capsule,
                    id: None,
                    session_id: Some("s-a2".into()),
                    offset_chars: 0,
                    max_chars: None,
                },
            )?;
            assert!(a2_cap.content.contains("历史胶囊目标"));
            assert_eq!(a2_cap.session_id.as_deref(), Some("s-a2"));

            // Cross-repo session_id is strictly rejected across all item sources.
            for req in [
                ContextReadRequest {
                    source: RecallItemSource::Message,
                    id: Some(b1_msg_id.to_string()),
                    session_id: Some("s-b1".into()),
                    offset_chars: 0,
                    max_chars: None,
                },
                ContextReadRequest {
                    source: RecallItemSource::BoardPost,
                    id: Some(b1_post.id.to_string()),
                    session_id: Some("s-b1".into()),
                    offset_chars: 0,
                    max_chars: None,
                },
                ContextReadRequest {
                    source: RecallItemSource::Timeline,
                    id: Some(b1_verify_id.to_string()),
                    session_id: Some("s-b1".into()),
                    offset_chars: 0,
                    max_chars: None,
                },
                ContextReadRequest {
                    source: RecallItemSource::Capsule,
                    id: None,
                    session_id: Some("s-b1".into()),
                    offset_chars: 0,
                    max_chars: None,
                },
            ] {
                assert!(
                    read_item(db, scope_a1, &req).is_err(),
                    "cross-repo read must be rejected: {req:?}"
                );
            }

            for &s in RecallSearchScope::ALL {
                assert_eq!(RecallSearchScope::from_str(s.as_str())?, s);
            }
            Ok(())
        })
    }
}
