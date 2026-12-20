//! Unified cross-platform session search engine for desktop SQLite and mobile offline cache.

use crate::deserialize_null_default;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    borrow::{Borrow, Cow},
    collections::{HashMap, HashSet, hash_map::Entry},
    convert::Infallible,
    ops::ControlFlow,
};

/// Maximum number of search hits returned by [`search_sessions`].
pub const MAX_SEARCH_LIMIT: usize = 40;
/// Maximum number of repository roots accepted in a remote search request.
pub const MAX_REMOTE_ROOTS: usize = 128;
/// Maximum number of tokens accepted in a remote search request.
pub const MAX_REMOTE_TOKENS: usize = 32;
/// Maximum combined UTF-8 byte length of tokens in a remote search request.
pub const MAX_REMOTE_TOKEN_BYTES: usize = 2048;
/// Maximum combined UTF-8 byte length of all strings in a remote search request.
pub const MAX_REMOTE_TEXT_BYTES: usize = 64 * 1024;

/// UTF-16 code units kept before the earliest token match in a snippet.
const SNIPPET_LOOKBACK_UTF16: usize = 24;
/// Maximum UTF-16 code units returned for a matched message snippet (excluding `"…"`).
const SNIPPET_MATCHED_UTF16: usize = 110;
/// Maximum UTF-16 code units returned for an unmatched or empty-query snippet.
const SNIPPET_UNMATCHED_UTF16: usize = 120;

const fn default_search_limit() -> usize {
    MAX_SEARCH_LIMIT
}

/// Candidate review status affecting the display label of `artifact_ready` sessions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CandidateReviewState {
    /// No active candidate review is running.
    #[default]
    Idle,
    /// Automated candidate review is currently running.
    Running,
}

impl CandidateReviewState {
    /// Maps a serialized candidate review status string (`"running"` vs others).
    #[must_use]
    pub fn from_status(status: &str) -> Self {
        if status == "running" {
            Self::Running
        } else {
            Self::Idle
        }
    }
}

/// Display label and priority group rank (`0..=3`) derived from a session state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct StatusRank<'a> {
    /// Localized status text included in metadata search and empty-message subtitles.
    pub label: &'a str,
    /// Status priority tier (`0` action-needed, `1` active, `2` queued, `3` other).
    pub rank: u8,
}

/// Repository root and branch scope entry in a [`SearchQuery`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SearchRoot {
    /// Repository root path.
    pub root: String,
    /// Current branch name associated with `root`.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub branch: String,
}

/// Cross-platform session search request matching JS `SessionSearchQuery`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SearchQuery {
    /// Ordered repository roots to search (deduplicated by `root`, keeping first occurrence).
    #[serde(default)]
    pub roots: Vec<SearchRoot>,
    /// Display name of the machine owning the sessions.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub pc_name: String,
    /// Query tokens matched case-insensitively with multi-word AND semantics.
    #[serde(default)]
    pub tokens: Vec<String>,
    /// Maximum hits to return (clamped to `1..=MAX_SEARCH_LIMIT`).
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            pc_name: String::new(),
            tokens: Vec::new(),
            limit: default_search_limit(),
        }
    }
}

impl SearchQuery {
    /// Parses and validates a remote JSON search body before allocating unbounded arrays.
    ///
    /// # Errors
    /// Returns an error if remote array/byte bounds are exceeded or JSON deserialization fails.
    pub fn from_remote_json(body: &Value) -> Result<Self> {
        ensure!(
            body["roots"]
                .as_array()
                .is_none_or(|a| a.len() <= MAX_REMOTE_ROOTS),
            "远程搜索最多支持 {MAX_REMOTE_ROOTS} 个仓库"
        );
        ensure!(
            body["tokens"]
                .as_array()
                .is_none_or(|a| a.len() <= MAX_REMOTE_TOKENS),
            "远程搜索最多支持 {MAX_REMOTE_TOKENS} 个搜索词"
        );
        let query = Self::deserialize(body)?;
        query.validate_remote_bounds()?;
        Ok(query)
    }

    /// Validates that this query stays within the remote RPC size caps.
    ///
    /// # Errors
    /// Returns an error if roots, tokens, or total text byte limits are exceeded.
    pub fn validate_remote_bounds(&self) -> Result<()> {
        ensure!(
            self.roots.len() <= MAX_REMOTE_ROOTS,
            "远程搜索最多支持 {MAX_REMOTE_ROOTS} 个仓库"
        );
        ensure!(
            self.tokens.len() <= MAX_REMOTE_TOKENS,
            "远程搜索最多支持 {MAX_REMOTE_TOKENS} 个搜索词"
        );
        let token_bytes: usize = self.tokens.iter().map(String::len).sum();
        ensure!(
            token_bytes <= MAX_REMOTE_TOKEN_BYTES,
            "远程搜索词合计最多 {MAX_REMOTE_TOKEN_BYTES} 字节"
        );
        let root_bytes: usize = self
            .roots
            .iter()
            .map(|r| r.root.len() + r.branch.len())
            .sum();
        ensure!(
            root_bytes + self.pc_name.len() + token_bytes <= MAX_REMOTE_TEXT_BYTES,
            "远程搜索文本合计最多 {MAX_REMOTE_TEXT_BYTES} 字节"
        );
        Ok(())
    }
}

/// Ranked session search result matching JS `SessionSearchHit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SearchHit {
    /// Repository root containing the matched session.
    pub root: String,
    /// Session / requirement identifier.
    pub id: String,
    /// Raw session state string.
    pub state: String,
    /// Trimmed session title (or `"未命名会话"` when blank).
    pub title: String,
    /// Matched snippet, status label, or `"暂无消息记录"`.
    pub subtitle: String,
    /// `0` when all tokens match session metadata, `1` when message history is required.
    pub score: u8,
    /// Status priority group rank (`0..=3`).
    pub rank: u8,
    /// Monotonic traversal ordinal preserving deterministic tie-breaking.
    pub order: usize,
}

/// Lightweight borrowed session metadata yielded in newest-first order by a [`SessionSearchSource`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionRecord<'a> {
    /// Session / requirement identifier.
    pub id: &'a str,
    /// Raw session goal text.
    pub goal: &'a str,
    /// Effective session state string.
    pub state: &'a str,
    /// Whether automated candidate review is currently running.
    pub review: CandidateReviewState,
}

/// Lazy newest-first message stream for a single session.
pub trait MessageCursor<E> {
    /// Visits message bodies for the current session from newest to oldest.
    ///
    /// Returning `ControlFlow::Break(())` stops reading remaining messages immediately.
    ///
    /// # Errors
    /// Returns the storage error if reading a message fails.
    fn for_each_message(
        &mut self,
        visit: &mut dyn FnMut(&str) -> std::result::Result<ControlFlow<()>, E>,
    ) -> std::result::Result<(), E>;
}

/// Callback invoked by [`SessionSearchSource::for_each_session`] for each session record.
pub type SessionVisitor<'a, E> =
    dyn FnMut(SessionRecord<'_>, &mut dyn MessageCursor<E>) -> std::result::Result<(), E> + 'a;

/// Data-source abstraction adapting desktop SQLite or mobile offline caches to [`search_sessions`].
pub trait SessionSearchSource {
    /// Error type surfaced when reading sessions or messages fails.
    type Error;

    /// Visits sessions belonging to `root` in newest-first order.
    ///
    /// Implementations may skip unauthorized or uncached roots by returning `Ok(())`.
    ///
    /// # Errors
    /// Returns [`Self::Error`] if enumerating sessions or messages fails.
    fn for_each_session(
        &mut self,
        root: &str,
        visit: &mut SessionVisitor<'_, Self::Error>,
    ) -> std::result::Result<(), Self::Error>;
}

/// Candidate review sub-object deserialized from a cached JS `RepoSnapshot`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SnapshotCandidateReview {
    /// Candidate review status (`"running"`, `"succeeded"`, `"failed"`, etc.).
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub status: String,
}

/// Requirement entry deserialized from a cached JS `RepoSnapshot` (oldest-to-newest order).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SnapshotRequirement {
    /// Session / requirement identifier.
    pub id: String,
    /// Session goal text.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub goal: String,
    /// Session state string.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub state: String,
    /// Optional candidate review status object.
    #[serde(default)]
    pub candidate_review: Option<SnapshotCandidateReview>,
}

/// Message entry deserialized from a cached JS `RepoSnapshot` (oldest-to-newest order).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SnapshotMessage {
    /// Owning requirement identifier.
    pub requirement: String,
    /// Message markdown content.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub content: String,
}

/// In-memory repository snapshot slice compatible with JS `RepoSnapshot` JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SnapshotRepo {
    /// Requirements in oldest-to-newest order.
    #[serde(default)]
    pub requirements: Vec<SnapshotRequirement>,
    /// Messages in oldest-to-newest order.
    #[serde(default)]
    pub messages: Vec<SnapshotMessage>,
}

/// Ordered repository root, branch, and in-memory snapshot slice for [`search_snapshot_sessions`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SnapshotSessionRepo {
    /// Repository root path.
    pub root: String,
    /// Current branch name associated with `root`.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub branch: String,
    /// Requirements in oldest-to-newest order.
    #[serde(default)]
    pub requirements: Vec<SnapshotRequirement>,
    /// Messages in oldest-to-newest order.
    #[serde(default)]
    pub messages: Vec<SnapshotMessage>,
}

/// Returns whether `ch` matches ECMAScript `\s` whitespace.
///
/// ECMAScript excludes `U+0085` (NEL, included by Rust `char::is_whitespace`)
/// and includes `U+FEFF` (BOM, excluded by Rust `char::is_whitespace`).
#[must_use]
pub fn is_js_whitespace(ch: char) -> bool {
    (ch.is_whitespace() && ch != '\u{0085}') || ch == '\u{feff}'
}

/// Splits a raw query string into lowercase non-empty tokens using JS-compatible whitespace.
#[must_use]
pub fn tokenize_query(query: &str) -> Vec<String> {
    query
        .trim_matches(is_js_whitespace)
        .to_lowercase()
        .split(is_js_whitespace)
        .filter(|tok| !tok.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Returns whether `haystack` contains every non-empty token case-insensitively.
#[must_use]
pub fn matches_all_tokens<T: AsRef<str>>(haystack: &str, tokens: &[T]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let lower = haystack.to_lowercase();
    tokens.iter().all(|tok| {
        let raw = tok.as_ref();
        if raw.is_empty() {
            return true;
        }
        let needle = to_lowercase_cow(raw);
        lower.contains(needle.as_ref())
    })
}

/// Extracts the final path component of `root`, falling back to `"本地仓库"`.
#[must_use]
pub fn repo_basename(root: &str) -> &str {
    root.rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or("本地仓库")
}

/// Resolves the localized status label and sort rank (`0..=3`) for a session state.
#[must_use]
pub fn status_rank(state: &str, review: CandidateReviewState) -> StatusRank<'_> {
    let (label, rank) = match state {
        "ready" => ("待确认", 0),
        "artifact_ready" => (
            match review {
                CandidateReviewState::Running => "审查中",
                CandidateReviewState::Idle => "待合并",
            },
            0,
        ),
        "failed" | "inspect" => ("需处理", 0),
        "paused" => ("已暂停", 0),
        "integration_conflict" => ("整合冲突", 0),
        "delivery_interrupted" => ("交付中断", 0),
        "planning" => ("分析中", 1),
        "running" => ("执行中", 1),
        "building" => ("处理候选", 1),
        "waiting" | "queued" => ("排队中", 2),
        "draft" => ("讨论中", 3),
        "stopped" => ("已停止", 3),
        "merged" => ("已合并", 3),
        "applied" => ("已应用到工作区", 3),
        "delivering" => ("交付中", 3),
        "deleting" => ("清理中", 3),
        "handing_off" => ("迁移中", 3),
        "handed_off" => ("已迁移", 3),
        _ => (state, 3),
    };
    StatusRank { label, rank }
}

/// Replaces closed triple-backtick code blocks with `" [代码] "` and normalizes JS whitespace.
#[must_use]
pub fn clean_snippet(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(512));
    let mut need_space = false;
    let mut pos = 0;

    while pos < raw.len() {
        let Some(rel_open) = raw[pos..].find("```") else {
            push_normalized_segment(&mut out, &mut need_space, &raw[pos..]);
            break;
        };
        let open = pos + rel_open;
        let after_open = open + 3;
        if let Some(rel_close) = raw[after_open..].find("```") {
            push_normalized_segment(&mut out, &mut need_space, &raw[pos..open]);
            push_normalized_segment(&mut out, &mut need_space, " [代码] ");
            pos = after_open + rel_close + 3;
        } else {
            push_normalized_segment(&mut out, &mut need_space, &raw[pos..]);
            break;
        }
    }
    out
}

/// Builds a UTF-16-safe message preview snippet centered near the earliest token match.
///
/// Never splits UTF-16 surrogate pairs (such as Emoji) at either truncation boundary.
#[must_use]
pub fn build_snippet<T: AsRef<str>>(content: &str, tokens: &[T]) -> String {
    build_snippet_inner(content, tokens, false)
}

fn build_snippet_inner<T: AsRef<str>>(
    content: &str,
    tokens: &[T],
    tokens_lowercased: bool,
) -> String {
    let text = clean_snippet(content);
    if text.is_empty() {
        return String::new();
    }
    let first = if tokens.is_empty() {
        None
    } else {
        let lower = to_lowercase_cow(&text);
        tokens
            .iter()
            .filter_map(|tok| {
                let raw = tok.as_ref();
                if raw.is_empty() {
                    return None;
                }
                if tokens_lowercased {
                    lower.find(raw)
                } else {
                    let needle = to_lowercase_cow(raw);
                    lower.find(needle.as_ref())
                }
            })
            .min()
            .map(|at| utf16_len(&lower[..at]))
    };

    let start_utf16 = first.map_or(0, |at| at.saturating_sub(SNIPPET_LOOKBACK_UTF16));
    let max_utf16 = if first.is_some() {
        SNIPPET_MATCHED_UTF16
    } else {
        SNIPPET_UNMATCHED_UTF16
    };

    let byte_start = utf16_ceil_byte_index(&text, start_utf16);
    let byte_end = utf16_floor_end_byte_index(&text, byte_start, max_utf16);
    let slice = &text[byte_start..byte_end];
    if byte_start > 0 {
        let mut out = String::with_capacity('…'.len_utf8() + slice.len());
        out.push('…');
        out.push_str(slice);
        out
    } else {
        slice.to_owned()
    }
}

/// Runs unified multi-word session search against any [`SessionSearchSource`].
///
/// Deduplicates `query.roots` and `query.tokens` (preserving first occurrence), prunes
/// sessions whose `(score, rank)` cannot enter the top `limit` before reading messages,
/// and returns hits ordered by `(score, rank, order)`.
///
/// # Errors
/// Propagates any error returned by `source`.
pub fn search_sessions<S: SessionSearchSource>(
    query: &SearchQuery,
    source: &mut S,
) -> std::result::Result<Vec<SearchHit>, S::Error> {
    let limit = query.limit.clamp(1, MAX_SEARCH_LIMIT);
    let mut seen_roots = HashSet::new();
    let roots: Vec<&SearchRoot> = query
        .roots
        .iter()
        .filter(|r| seen_roots.insert(r.root.as_str()))
        .collect();

    let mut seen_tokens = HashSet::new();
    let tokens: Vec<String> = query
        .tokens
        .iter()
        .map(|t| t.to_lowercase())
        .filter(|t| !t.is_empty() && seen_tokens.insert(t.clone()))
        .collect();

    let mut hits: Vec<SearchHit> = Vec::with_capacity(limit.min(16));
    let mut scratch = SearchScratch {
        metadata: String::new(),
        covered: vec![false; tokens.len()],
    };
    let mut order = 0usize;

    for SearchRoot { root, branch } in roots {
        if hits.len() >= limit && hits[limit - 1].score == 0 && hits[limit - 1].rank == 0 {
            break;
        }
        let root_meta = if tokens.is_empty() {
            String::new()
        } else {
            format!(" {} {} {branch}", repo_basename(root), query.pc_name).to_lowercase()
        };
        let ctx = RootSearchContext {
            root,
            root_meta: &root_meta,
            tokens: &tokens,
            limit,
        };
        source.for_each_session(root, &mut |record, messages| {
            let ordinal = order;
            order = order.saturating_add(1);
            evaluate_session(&ctx, ordinal, record, messages, &mut scratch, &mut hits)
        })?;
    }

    Ok(hits)
}

struct RootSearchContext<'a> {
    root: &'a str,
    root_meta: &'a str,
    tokens: &'a [String],
    limit: usize,
}

struct SearchScratch {
    metadata: String,
    covered: Vec<bool>,
}

fn evaluate_session<E>(
    ctx: &RootSearchContext<'_>,
    ordinal: usize,
    record: SessionRecord<'_>,
    messages: &mut dyn MessageCursor<E>,
    scratch: &mut SearchScratch,
    hits: &mut Vec<SearchHit>,
) -> std::result::Result<(), E> {
    let StatusRank {
        label: status,
        rank,
    } = status_rank(record.state, record.review);
    if hits.len() >= ctx.limit && (hits[ctx.limit - 1].score, hits[ctx.limit - 1].rank) <= (0, rank)
    {
        return Ok(());
    }

    let trimmed = record.goal.trim_matches(is_js_whitespace);
    let title = if trimmed.is_empty() {
        "未命名会话"
    } else {
        trimmed
    };

    let score = if ctx.tokens.is_empty() {
        0
    } else {
        scratch.metadata.clear();
        scratch.metadata.push_str(to_lowercase_cow(title).as_ref());
        scratch.metadata.push(' ');
        scratch.metadata.push_str(to_lowercase_cow(status).as_ref());
        scratch.metadata.push_str(ctx.root_meta);
        let mut all_meta = true;
        for (token, seen) in ctx.tokens.iter().zip(&mut scratch.covered) {
            let matched = scratch.metadata.contains(token.as_str());
            *seen = matched;
            all_meta &= matched;
        }
        u8::from(!all_meta)
    };

    let pos = hits.partition_point(|hit| (hit.score, hit.rank) <= (score, rank));
    if pos >= ctx.limit {
        return Ok(());
    }

    let mut selected: Option<String> = None;
    messages.for_each_message(&mut |body| {
        if ctx.tokens.is_empty() {
            selected = Some(body.to_owned());
            return Ok(ControlFlow::Break(()));
        }
        let lower = to_lowercase_cow(body);
        let mut full = true;
        for (token, seen) in ctx.tokens.iter().zip(&mut scratch.covered) {
            if !full && *seen {
                continue;
            }
            let found = lower.contains(token.as_str());
            *seen |= found;
            full &= found;
        }
        if full || selected.is_none() {
            selected = Some(body.to_owned());
        }
        if full {
            Ok(ControlFlow::Break(()))
        } else {
            Ok(ControlFlow::Continue(()))
        }
    })?;

    if !ctx.tokens.is_empty() && !scratch.covered.iter().all(|&seen| seen) {
        return Ok(());
    }

    let subtitle = match selected.as_deref() {
        None | Some("") if status.is_empty() => "暂无消息记录".to_owned(),
        None | Some("") => status.to_owned(),
        Some(body) => build_snippet_inner(body, ctx.tokens, true),
    };
    hits.insert(
        pos,
        SearchHit {
            root: ctx.root.to_owned(),
            id: record.id.to_owned(),
            state: record.state.to_owned(),
            title: title.to_owned(),
            subtitle,
            score,
            rank,
            order: ordinal,
        },
    );
    hits.truncate(ctx.limit);
    Ok(())
}

struct SliceMessages<'a> {
    items: &'a [&'a str],
}

impl MessageCursor<Infallible> for SliceMessages<'_> {
    fn for_each_message(
        &mut self,
        visit: &mut dyn FnMut(&str) -> std::result::Result<ControlFlow<()>, Infallible>,
    ) -> std::result::Result<(), Infallible> {
        for &body in self.items.iter().rev() {
            if visit(body)?.is_break() {
                break;
            }
        }
        Ok(())
    }
}

fn visit_snapshot_sessions(
    requirements: &[SnapshotRequirement],
    messages: &[SnapshotMessage],
    visit: &mut SessionVisitor<'_, Infallible>,
) -> std::result::Result<(), Infallible> {
    let mut by_req: HashMap<&str, Vec<&str>> = HashMap::new();
    for msg in messages {
        by_req
            .entry(msg.requirement.as_str())
            .or_default()
            .push(msg.content.as_str());
    }
    for req in requirements.iter().rev() {
        let review = req
            .candidate_review
            .as_ref()
            .map_or(CandidateReviewState::Idle, |cr| {
                CandidateReviewState::from_status(&cr.status)
            });
        let items = by_req.get(req.id.as_str()).map_or(&[][..], Vec::as_slice);
        let mut cursor = SliceMessages { items };
        visit(
            SessionRecord {
                id: &req.id,
                goal: &req.goal,
                state: &req.state,
                review,
            },
            &mut cursor,
        )?;
    }
    Ok(())
}

/// Searches in-memory repository snapshots keyed by root path.
#[must_use]
pub fn search_snapshots(
    snapshots: &HashMap<String, SnapshotRepo>,
    query: &SearchQuery,
) -> Vec<SearchHit> {
    search_snapshot_lookup(query, |root| snapshots.get(root))
}

/// Searches ordered in-memory repository snapshots without requiring an intermediate root map.
#[must_use]
pub fn search_snapshot_sessions(
    repos: &[SnapshotSessionRepo],
    pc_name: &str,
    tokens: &[String],
    limit: usize,
) -> Vec<SearchHit> {
    if repos.is_empty() {
        return Vec::new();
    }
    struct SliceRepoSource<'a> {
        by_root: HashMap<&'a str, &'a SnapshotSessionRepo>,
    }

    impl SessionSearchSource for SliceRepoSource<'_> {
        type Error = Infallible;

        fn for_each_session(
            &mut self,
            root: &str,
            visit: &mut SessionVisitor<'_, Self::Error>,
        ) -> std::result::Result<(), Self::Error> {
            let Some(repo) = self.by_root.get(root) else {
                return Ok(());
            };
            visit_snapshot_sessions(&repo.requirements, &repo.messages, visit)
        }
    }

    let mut by_root: HashMap<&str, &SnapshotSessionRepo> = HashMap::with_capacity(repos.len());
    let mut roots = Vec::with_capacity(repos.len());
    for repo in repos {
        if let Entry::Vacant(entry) = by_root.entry(repo.root.as_str()) {
            entry.insert(repo);
            roots.push(SearchRoot {
                root: repo.root.clone(),
                branch: repo.branch.clone(),
            });
        }
    }

    let query = SearchQuery {
        roots,
        pc_name: pc_name.to_owned(),
        tokens: tokens.to_vec(),
        limit,
    };
    let mut source = SliceRepoSource { by_root };
    let Ok(hits) = search_sessions(&query, &mut source);
    hits
}

/// Searches repository snapshots resolved lazily via `lookup` (borrowed or owned).
#[must_use]
pub fn search_snapshot_lookup<B: Borrow<SnapshotRepo>>(
    query: &SearchQuery,
    lookup: impl FnMut(&str) -> Option<B>,
) -> Vec<SearchHit> {
    struct SnapshotSource<F> {
        lookup: F,
    }

    impl<B, F> SessionSearchSource for SnapshotSource<F>
    where
        B: Borrow<SnapshotRepo>,
        F: FnMut(&str) -> Option<B>,
    {
        type Error = Infallible;

        fn for_each_session(
            &mut self,
            root: &str,
            visit: &mut SessionVisitor<'_, Self::Error>,
        ) -> std::result::Result<(), Self::Error> {
            let Some(snap_handle) = (self.lookup)(root) else {
                return Ok(());
            };
            let snap = snap_handle.borrow();
            visit_snapshot_sessions(&snap.requirements, &snap.messages, visit)
        }
    }

    let mut source = SnapshotSource { lookup };
    let Ok(hits) = search_sessions(query, &mut source);
    hits
}

fn push_normalized_segment(out: &mut String, need_space: &mut bool, segment: &str) {
    for part in segment.split(is_js_whitespace).filter(|s| !s.is_empty()) {
        if *need_space {
            out.push(' ');
        }
        out.push_str(part);
        *need_space = true;
    }
}

#[inline]
fn char_changes_on_lowercase(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_uppercase();
    }
    let mut lower = c.to_lowercase();
    lower.next() != Some(c) || lower.next().is_some()
}

pub(crate) fn to_lowercase_cow(s: &str) -> Cow<'_, str> {
    if !s.chars().any(char_changes_on_lowercase) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_lowercase())
    }
}

#[inline]
pub(crate) fn utf16_len(s: &str) -> usize {
    let mut units = 0;
    for &b in s.as_bytes() {
        units += usize::from((b & 0xC0) != 0x80) + usize::from(b >= 0xF0);
    }
    units
}

fn utf16_ceil_byte_index(s: &str, target_utf16: usize) -> usize {
    if target_utf16 == 0 {
        return 0;
    }
    let mut utf16 = 0;
    for (byte_idx, ch) in s.char_indices() {
        if utf16 >= target_utf16 {
            return byte_idx;
        }
        utf16 += ch.len_utf16();
    }
    s.len()
}

fn utf16_floor_end_byte_index(s: &str, byte_start: usize, max_utf16: usize) -> usize {
    let mut taken = 0;
    let mut byte_end = byte_start;
    for (rel_idx, ch) in s[byte_start..].char_indices() {
        let len = ch.len_utf16();
        if taken + len > max_utf16 {
            break;
        }
        taken += len;
        byte_end = byte_start + rel_idx + ch.len_utf8();
    }
    byte_end
}
