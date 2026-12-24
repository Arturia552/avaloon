//! Lossless FTS5 trigram recall search and UTF-8 character-paginated item reader
//! strictly scoped to one `(root, requirement)` tenant boundary.

use crate::repo::{capsule, memory};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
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

/// Strict tenant boundary binding every recall query and read to one repository and session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecallScope<'a> {
    pub root: &'a str,
    pub requirement: &'a str,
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
}

impl RecallSearchSource {
    /// All supported [`RecallSearchSource`] variants.
    pub const ALL: &'static [Self] = &[
        Self::Messages,
        Self::Board,
        Self::Verification,
        Self::Timeline,
        Self::Memories,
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
}

impl RecallItemSource {
    /// All supported [`RecallItemSource`] variants.
    pub const ALL: &'static [Self] = &[
        Self::Message,
        Self::BoardPost,
        Self::Timeline,
        Self::Memory,
        Self::Capsule,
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
}

/// Aggregated search response returned by [`search`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchResult {
    pub query: String,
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

fn ensure_scope_valid(db: &Connection, scope: RecallScope<'_>) -> Result<()> {
    ensure!(!scope.root.trim().is_empty(), "仓库根目录不能为空");
    ensure!(!scope.requirement.trim().is_empty(), "会话 ID 不能为空");
    let valid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1 AND root = ?2)",
        params![scope.requirement, scope.root],
        |r| r.get(0),
    )?;
    ensure!(valid, "会话不存在或不属于当前仓库");
    Ok(())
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
    requirement: &str,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT m.id, m.role, m.content, m.created_at, bm25(messages_fts)
             FROM messages_fts
             JOIN messages m ON m.id = messages_fts.rowid
             WHERE messages_fts MATCH ? AND messages_fts.requirement = ? AND m.requirement = ?",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(requirement.to_owned()));
        values.push(SqlValue::Text(requirement.to_owned()));
    } else {
        sql.push_str(
            "SELECT m.id, m.role, m.content, m.created_at, 0.0
             FROM messages m
             WHERE m.requirement = ?",
        );
        values.push(SqlValue::Text(requirement.to_owned()));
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
        let role: String = row.get(1)?;
        let content: String = row.get(2)?;
        if has_rust_filter && !matches_all_terms_lower(&content, &parsed.rust_short_terms_lower) {
            continue;
        }
        let created_at: Option<i64> = row.get(3)?;
        let bm25: f64 = row.get(4)?;
        let total_chars = content.chars().count();
        let snippet = build_centered_snippet(&content, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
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
    requirement: &str,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT p.id, p.kind, p.author_key, p.body, p.created_at, bm25(board_posts_fts)
             FROM board_posts_fts
             JOIN board_posts p ON p.id = board_posts_fts.rowid
             WHERE board_posts_fts MATCH ? AND board_posts_fts.requirement = ? AND p.requirement = ?",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(requirement.to_owned()));
        values.push(SqlValue::Text(requirement.to_owned()));
    } else {
        sql.push_str(
            "SELECT p.id, p.kind, p.author_key, p.body, p.created_at, 0.0
             FROM board_posts p
             WHERE p.requirement = ?",
        );
        values.push(SqlValue::Text(requirement.to_owned()));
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
        let kind: String = row.get(1)?;
        let author_key: String = row.get(2)?;
        let body: String = row.get(3)?;
        if has_rust_filter && !matches_all_terms_lower(&body, &parsed.rust_short_terms_lower) {
            continue;
        }
        let created_at: i64 = row.get(4)?;
        let bm25: f64 = row.get(5)?;
        let total_chars = body.chars().count();
        let snippet = build_centered_snippet(&body, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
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

fn search_timeline(
    db: &Connection,
    requirement: &str,
    parsed: &ParsedQuery,
    query: &ContextSearchQuery,
    kind_filter: TimelineKindFilter,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT t.id, timeline_fts.kind, timeline_fts.text, t.event, t.task, t.at, bm25(timeline_fts)
             FROM timeline_fts
             JOIN timeline t ON t.id = timeline_fts.rowid
             WHERE timeline_fts MATCH ? AND timeline_fts.requirement = ? AND t.requirement = ?",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(requirement.to_owned()));
        values.push(SqlValue::Text(requirement.to_owned()));
    } else {
        sql.push_str(
            "SELECT t.id, timeline_fts.kind, timeline_fts.text, t.event, t.task, t.at, 0.0
             FROM timeline t
             CROSS JOIN timeline_fts ON timeline_fts.rowid = t.id
             WHERE t.requirement = ?",
        );
        values.push(SqlValue::Text(requirement.to_owned()));
    }
    for term in &parsed.sql_short_terms_lower {
        sql.push_str(" AND instr(lower(timeline_fts.text), ?) > 0");
        values.push(SqlValue::Text(term.clone()));
    }

    match kind_filter {
        TimelineKindFilter::All => {}
        TimelineKindFilter::VerificationOnly => {
            let _ = write!(sql, " AND timeline_fts.kind IN {VERIFICATION_KINDS_SQL}");
        }
        TimelineKindFilter::NonVerificationOnly => {
            let _ = write!(sql, " AND timeline_fts.kind NOT IN {VERIFICATION_KINDS_SQL}");
        }
    }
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
        let kind: String = row.get(1)?;
        let indexed_text: String = row.get(2)?;
        if has_rust_filter && !matches_all_terms_lower(&indexed_text, &parsed.rust_short_terms_lower)
        {
            continue;
        }
        let raw_event: String = row.get(3)?;
        let task_id: Option<String> = row.get(4)?;
        let at: i64 = row.get(5)?;
        let bm25: f64 = row.get(6)?;
        let (_, rendered) = render_timeline_event(&raw_event);
        let total_chars = rendered.chars().count();
        let snippet = build_centered_snippet(&indexed_text, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
        let title = task_id.map(|tid| format!("{kind} ({tid})"));
        out.push(ScoredHit {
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
            },
        });
        matched += 1;
        if matched >= bucket_limit {
            break;
        }
    }
    Ok(())
}

fn search_memories(
    db: &Connection,
    root: &str,
    parsed: &ParsedQuery,
    bucket_limit: usize,
    out: &mut Vec<ScoredHit>,
) -> Result<()> {
    let mut sql = String::new();
    let mut values: Vec<SqlValue> = Vec::new();
    if let Some(ref fts) = parsed.fts_expr {
        sql.push_str(
            "SELECT m.id, m.kind, m.title, m.body, m.tags, m.updated_at,
                    bm25(repo_memories_fts, 0.0, 0.0, 2.0, 1.0, 1.5)
             FROM repo_memories_fts
             JOIN repo_memories m ON m.id = repo_memories_fts.memory_id
             WHERE repo_memories_fts MATCH ?
               AND repo_memories_fts.root = ?
               AND m.root = ?
               AND m.status = 'active'",
        );
        values.push(SqlValue::Text(fts.clone()));
        values.push(SqlValue::Text(root.to_owned()));
        values.push(SqlValue::Text(root.to_owned()));
    } else {
        sql.push_str(
            "SELECT m.id, m.kind, m.title, m.body, m.tags, m.updated_at, 0.0
             FROM repo_memories m
             WHERE m.root = ? AND m.status = 'active'",
        );
        values.push(SqlValue::Text(root.to_owned()));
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
        let bm25: f64 = row.get(6)?;
        let total_chars = body.chars().count();
        let snippet_src = if find_earliest_char_match(&body, &parsed.all_terms_lower).is_some() {
            body
        } else if parsed_tags.is_empty() {
            format!("{title}\n{body}")
        } else {
            format!("{title} [{}]\n{body}", parsed_tags.join(" "))
        };
        let snippet = build_centered_snippet(&snippet_src, &parsed.all_terms_lower, MAX_SNIPPET_CHARS);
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
            },
        });
        matched += 1;
        if matched >= bucket_limit {
            break;
        }
    }
    Ok(())
}

/// Searches historical session records and active repository memories strictly within `scope`.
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
        search_messages(db, scope.requirement, &parsed, query, bucket_limit, &mut scored)?;
    }
    if has(RecallSearchSource::Board) {
        search_board(db, scope.requirement, &parsed, query, bucket_limit, &mut scored)?;
    }
    match (has(RecallSearchSource::Verification), has(RecallSearchSource::Timeline)) {
        (true, true) => {
            search_timeline(
                db,
                scope.requirement,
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
                scope.requirement,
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
                scope.requirement,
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
        search_memories(db, scope.root, &parsed, bucket_limit, &mut scored)?;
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

fn render_timeline_event(raw_event: &str) -> (String, String) {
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

    // Pure single-text events such as `{"kind":"summary","text":"..."}` return their verbatim text.
    if obj.len() == 2
        && let Some(text) = obj.get("text").and_then(Value::as_str)
    {
        return (kind, text.to_owned());
    }

    const TEXT_KEYS: &[&str] = &[
        "status",
        "command",
        "failedCommand",
        "firstFailedCase",
        "lastObservedState",
        "text",
        "reason",
        "message",
        "summary",
        "error",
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
    metadata: Option<Value>,
    full_text: &str,
    offset_chars: usize,
    max_chars: usize,
) -> ContextReadResult {
    let (content, returned_chars, total_chars, next_offset) =
        slice_utf8_chars(full_text, offset_chars, max_chars);
    ContextReadResult {
        source,
        id,
        kind,
        title,
        created_at,
        metadata,
        content,
        offset_chars,
        returned_chars,
        total_chars,
        next_offset,
        has_more: next_offset.is_some(),
    }
}

/// Losslessly reads one record belonging to `scope` with UTF-8 character pagination.
///
/// Enforces tenant ownership for every supported source (`message`, `board_post`, `timeline`,
/// `memory`, `capsule`) and clamps `max_chars` to `1..=MAX_READ_MAX_CHARS` (default `4000`).
///
/// # Errors
/// Returns an error if `scope` is invalid, `id` is malformed, the target item does not exist or
/// belongs to another session/repository, or SQLite queries fail.
pub fn read_item(
    db: &Connection,
    scope: RecallScope<'_>,
    req: &ContextReadRequest,
) -> Result<ContextReadResult> {
    ensure_scope_valid(db, scope)?;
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
                .query_row(params![msg_id, scope.requirement], |r| {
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
                .context("消息不存在或不属于当前会话")?;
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
                Some(meta),
                &row.2,
                req.offset_chars,
                max_chars,
            ))
        }
        RecallItemSource::BoardPost => {
            let post_id = parse_positive_i64_id(req.id.as_deref(), "board_post")?;
            let post = crate::repo::board::get_post(db, scope.requirement, post_id)?
                .context("公告板帖子不存在或不属于当前会话")?;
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
                    "SELECT id, task, attempt, at, event
                     FROM timeline
                     WHERE id = ?1 AND requirement = ?2",
                )?
                .query_row(params![tl_id, scope.requirement], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })
                .optional()?
                .context("时间线记录不存在或不属于当前会话")?;
            let (kind, rendered) = render_timeline_event(&row.4);
            let title = row.1.as_ref().map(|tid| format!("{kind} ({tid})"));
            let meta = json!({
                "task": row.1,
                "attempt": row.2,
            });
            Ok(build_read_result(
                RecallItemSource::Timeline,
                row.0.to_string(),
                kind,
                title,
                Some(row.3),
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
                Some(meta),
                &mem.body,
                req.offset_chars,
                max_chars,
            ))
        }
        RecallItemSource::Capsule => {
            if let Some(raw_id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && raw_id != "current"
                && raw_id != scope.requirement
            {
                bail!("交接胶囊不属于当前会话");
            }
            let record = capsule::load_capsule(db, scope.requirement)?
                .context("当前会话尚未生成交接胶囊")?;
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
                Some(meta),
                &pretty,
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
            capsule::{CapsuleSource, CapsuleWatermarks, SessionCapsule},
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
    fn strict_cross_session_and_cross_repo_isolation_and_cascade_cleanup() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES
                   ('s-a1', 'user', 'secret_alpha_token in s-a1', 100),
                   ('s-a2', 'user', 'secret_alpha_token in s-a2', 101),
                   ('s-b1', 'user', 'secret_alpha_token in s-b1', 102)",
                [],
            )?;
            let a2_msg_id: i64 = db.query_row(
                "SELECT id FROM messages WHERE requirement='s-a2'",
                [],
                |r| r.get(0),
            )?;
            let mem_b = memory::create(
                db,
                "/repo-b",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Contract,
                    title: "secret_alpha_token repo-b".into(),
                    body: "must never leak to repo-a".into(),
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

            let scope_a1 = RecallScope {
                root: "/repo-a",
                requirement: "s-a1",
            };
            let res = search(
                db,
                scope_a1,
                &ContextSearchQuery {
                    query: "secret_alpha_token".into(),
                    ..Default::default()
                },
            )?;
            assert_eq!(res.hits.len(), 1);
            assert!(res.hits[0].snippet.contains("in s-a1"));

            // Cross-session read_item and cross-repo memory read_item are rejected.
            assert!(
                read_item(
                    db,
                    scope_a1,
                    &ContextReadRequest {
                        source: RecallItemSource::Message,
                        id: Some(a2_msg_id.to_string()),
                        offset_chars: 0,
                        max_chars: None,
                    },
                )
                .is_err()
            );
            assert!(
                read_item(
                    db,
                    scope_a1,
                    &ContextReadRequest {
                        source: RecallItemSource::Memory,
                        id: Some(mem_b.id.clone()),
                        offset_chars: 0,
                        max_chars: None,
                    },
                )
                .is_err()
            );
            // Mismatched (root, requirement) scope is rejected.
            assert!(
                search(
                    db,
                    RecallScope {
                        root: "/repo-a",
                        requirement: "s-b1",
                    },
                    &ContextSearchQuery {
                        query: "secret_alpha_token".into(),
                        ..Default::default()
                    },
                )
                .is_err()
            );

            // Deleting session s-b1 + project /repo-b cascades cleanly out of all FTS5 tables.
            db.execute("DELETE FROM sessions WHERE id='s-b1'", [])?;
            db.execute("DELETE FROM projects WHERE root='/repo-b'", [])?;
            let rem_msg: i64 = db.query_row(
                "SELECT count(*) FROM messages_fts WHERE requirement='s-b1'",
                [],
                |r| r.get(0),
            )?;
            let rem_mem: i64 = db.query_row(
                "SELECT count(*) FROM repo_memories_fts WHERE root='/repo-b'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!((rem_msg, rem_mem), (0, 0));
            Ok(())
        })
    }

    #[test]
    fn read_item_utf8_pagination_is_lossless_across_all_sources() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            let full_msg = "第一段中文🚀与ASCII混合内容\n第二段表情🎉与符号<>&\"'end".repeat(5);
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES('s-a1', 'user', ?1, 100)",
                [&full_msg],
            )?;
            let msg_id = db.last_insert_rowid();

            let post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-a1".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Decision,
                    body: "裁决正文：全量保留 UTF-8 字符边界✅".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;

            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event)
                 VALUES('s-a1', 't1', 'a1', 300, '{\"kind\":\"verification\",\"status\":\"failed\",\"command\":\"cargo test\",\"error\":\"line1\\nline2🔥\"}')",
                [],
            )?;
            let tl_id = db.last_insert_rowid();

            let mem = memory::create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Architecture,
                    title: "记忆标题".into(),
                    body: "长期记忆完整正文📘".into(),
                    tags: vec!["fts5".into()],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;

            let _saved_cap = capsule::save_capsule(
                db,
                "s-a1",
                CapsuleSource::Deterministic,
                &SessionCapsule {
                    goal: "验证胶囊读取".into(),
                    decisions: vec!["保留原始 JSON".into()],
                    watermarks: CapsuleWatermarks {
                        message_id: msg_id,
                        post_id: post.id,
                        timeline_id: tl_id,
                    },
                    ..SessionCapsule::default()
                },
            )?;

            let scope = RecallScope {
                root: "/repo-a",
                requirement: "s-a1",
            };

            // Paginate full_msg in small 17-char chunks and confirm byte-for-byte lossless reassembly.
            let mut reassembled = String::new();
            let mut offset = 0usize;
            loop {
                let page = read_item(
                    db,
                    scope,
                    &ContextReadRequest {
                        source: RecallItemSource::Message,
                        id: Some(msg_id.to_string()),
                        offset_chars: offset,
                        max_chars: Some(17),
                    },
                )?;
                assert_eq!(page.total_chars, full_msg.chars().count());
                assert_eq!(page.offset_chars, offset);
                assert_eq!(page.returned_chars, page.content.chars().count());
                reassembled.push_str(&page.content);
                match page.next_offset {
                    Some(next) => {
                        assert!(page.has_more);
                        offset = next;
                    }
                    None => {
                        assert!(!page.has_more);
                        break;
                    }
                }
            }
            assert_eq!(reassembled, full_msg);

            // Offset past end returns empty content with has_more=false.
            let past_end = read_item(
                db,
                scope,
                &ContextReadRequest {
                    source: RecallItemSource::Message,
                    id: Some(msg_id.to_string()),
                    offset_chars: 99_999,
                    max_chars: Some(100),
                },
            )?;
            assert!(past_end.content.is_empty());
            assert_eq!(past_end.returned_chars, 0);
            assert!(!past_end.has_more);
            assert_eq!(past_end.next_offset, None);

            // Read board_post, timeline, memory, and capsule cleanly.
            let bp = read_item(
                db,
                scope,
                &ContextReadRequest {
                    source: RecallItemSource::BoardPost,
                    id: Some(post.id.to_string()),
                    offset_chars: 0,
                    max_chars: None,
                },
            )?;
            assert_eq!(bp.content, post.body);

            let tl = read_item(
                db,
                scope,
                &ContextReadRequest {
                    source: RecallItemSource::Timeline,
                    id: Some(tl_id.to_string()),
                    offset_chars: 0,
                    max_chars: None,
                },
            )?;
            assert!(tl.content.contains("line1\nline2🔥"));

            let mm = read_item(
                db,
                scope,
                &ContextReadRequest {
                    source: RecallItemSource::Memory,
                    id: Some(mem.id),
                    offset_chars: 0,
                    max_chars: None,
                },
            )?;
            assert_eq!(mm.content, "长期记忆完整正文📘");

            let cap = read_item(
                db,
                scope,
                &ContextReadRequest {
                    source: RecallItemSource::Capsule,
                    id: None,
                    offset_chars: 0,
                    max_chars: Some(99_999),
                },
            )?;
            assert!(cap.content.contains("验证胶囊读取"));
            assert!(!cap.has_more);
            Ok(())
        })
    }

    #[test]
    fn search_handles_non_ascii_short_and_unicode_case_folding_plus_special_memory_tags()
    -> Result<()> {
        // Verify trigram safety classification on raw tokens.
        assert!(!is_fts_trigram_phrase("Üb"));
        assert!(!is_fts_trigram_phrase("É"));
        assert!(!is_fts_trigram_phrase("Пр"));
        assert!(!is_fts_trigram_phrase("Ω"));
        assert!(!is_fts_trigram_phrase("İst"));
        assert!(!is_fts_trigram_phrase("İa"));
        assert!(!is_fts_trigram_phrase("i\u{0307}st"));
        assert!(!is_fts_trigram_phrase("ΛΟΓΟΣ"));
        assert!(!is_fts_trigram_phrase("λογος"));
        assert!(!is_fts_trigram_phrase("λογοσ"));
        assert!(is_fts_trigram_phrase("std::sync::Arc"));
        assert!(is_fts_trigram_phrase("无损回查"));
        assert!(is_fts_trigram_phrase("arr[0]"));
        assert!(is_fts_trigram_phrase(r"c:\work"));
        assert!(is_fts_trigram_phrase("a,b"));

        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // Insert target Unicode records before several newer non-matching rows to verify limit-after-filter.
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES
                   ('s-a1', 'user', 'Übung Époque Привет Ωmega İstanbul ΛΟΓΟΣ DatabaseError', 100)",
                [],
            )?;
            for i in 0..8 {
                db.execute(
                    "INSERT INTO messages(requirement, role, content, created_at) VALUES
                       ('s-a1', 'user', ?1, ?2)",
                    params![format!("DatabaseError filler message #{i}"), 200 + i],
                )?;
            }
            let _post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-a1".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Notice,
                    body: "公告板含 Übung 与 İstanbul 及 ΛΟΓΟΣ".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            db.execute(
                "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
                   ('s-a1', NULL, NULL, 300, '{\"kind\":\"verification\",\"status\":\"failed\",\"command\":\"cargo test\",\"error\":\"Übung fail in İstanbul with ΛΟΓΟΣ\"}')",
                [],
            )?;
            let _mem = memory::create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Convention,
                    title: "Übung 与 İstanbul 标签".into(),
                    body: "包含 Époque、Привет、Ωmega 与 ΛΟΓΟΣ".into(),
                    tags: vec![
                        "arr[0]".into(),
                        r"c:\work".into(),
                        "a,b".into(),
                        "say\"hi".into(),
                    ],
                    pinned: false,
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

            // Short & special-folding non-ASCII queries must match uppercase text across all sources.
            for term in ["Üb", "üb", "İst", "ΛΟΓΟΣ", "λογος"] {
                let res = search(
                    db,
                    scope,
                    &ContextSearchQuery {
                        query: term.into(),
                        limit: Some(10),
                        ..Default::default()
                    },
                )?;
                assert!(!res.used_fts, "expected non-FTS fallback for {term:?}");
                assert_eq!(
                    res.hits.len(),
                    4,
                    "expected message+board+timeline+memory hits for {term:?}, got {:?}",
                    res.hits
                );
            }

            // Single-char / 2-char non-ASCII queries matching message & memory (with limit=1 despite newer fillers).
            for term in ["É", "é", "Пр", "пр", "Ω", "ω"] {
                let res = search(
                    db,
                    scope,
                    &ContextSearchQuery {
                        query: term.into(),
                        sources: vec![RecallSearchSource::Messages],
                        limit: Some(1),
                        ..Default::default()
                    },
                )?;
                assert!(!res.used_fts);
                assert_eq!(res.hits.len(), 1, "expected 1 message hit for {term:?}");
            }

            // Mixed FTS + non-ASCII fallback query skips non-matching filler rows before applying limit.
            let mixed = search(
                db,
                scope,
                &ContextSearchQuery {
                    query: "DatabaseError Üb".into(),
                    sources: vec![RecallSearchSource::Messages],
                    limit: Some(1),
                    ..Default::default()
                },
            )?;
            assert!(mixed.used_fts);
            assert_eq!(mixed.hits.len(), 1);
            assert!(mixed.hits[0].snippet.contains("Übung"));

            // Special-character tags are indexed via json_each and rendered cleanly from JSON in snippets.
            for tag in ["arr[0]", r"c:\work", "a,b", "say\"hi"] {
                let res = search(
                    db,
                    scope,
                    &ContextSearchQuery {
                        query: tag.into(),
                        sources: vec![RecallSearchSource::Memories],
                        ..Default::default()
                    },
                )?;
                assert!(res.used_fts, "expected FTS for tag {tag:?}");
                assert_eq!(res.hits.len(), 1, "expected memory hit for tag {tag:?}");
                assert!(
                    res.hits[0].snippet.contains(tag),
                    "snippet {:?} must preserve parsed JSON tag {tag:?}",
                    res.hits[0].snippet
                );
            }
            Ok(())
        })
    }
}
