//! Authoritative repository snapshot delta merging and stateful multi-PC federation store.

use crate::search::{
    self, CandidateReviewState, MAX_SEARCH_LIMIT, MessageCursor, SearchHit, SearchQuery,
    SearchRoot, SessionRecord, SessionSearchSource, SessionVisitor, is_js_whitespace,
    repo_basename,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    convert::Infallible,
    ops::ControlFlow,
    sync::OnceLock,
};

/// Outcome classification produced by [`apply_repo_snapshot_response`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SnapshotMergeKind {
    /// Incoming response was ignored (for example `delta` or `unchanged` without a base or `seq`).
    #[default]
    Ignored,
    /// Existing snapshot already matches or is newer than the incoming response.
    Unchanged,
    /// Snapshot was updated and carries a merged replacement payload.
    Updated,
}

/// Full outcome of merging an incoming `RepoSnapshotResponse` into an optional prior snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct SnapshotApplyOutcome {
    /// Whether the incoming response was ignored, unchanged, or applied as an update.
    pub kind: SnapshotMergeKind,
    /// Resulting snapshot payload (the merged object for `Updated`, or the preserved prior value).
    pub snapshot: Option<Value>,
    /// Whether `messages` changed relative to `prev`.
    pub messages_changed: bool,
    /// Whether `updated` and `attachments_changed` indices and append-tail semantics hold against `prev.messages`.
    pub can_track_delta: bool,
    /// Zero-based indices in `prev.messages` updated in place (populated only when `can_track_delta` is true).
    pub updated: Vec<usize>,
    /// Subset of `updated` indices whose `attachments` or `parsedAttachments` changed.
    pub attachments_changed: Vec<usize>,
    /// Monotonic max numeric message ID (`Some(0)` when empty, `None` when any message lacks a numeric ID).
    pub cursor: Option<i64>,
    /// Whether `timeline` changed relative to `prev`.
    pub timeline_changed: bool,
    /// Monotonic max numeric timeline event ID (`0` when empty).
    pub after_timeline: i64,
    /// Whether `boardPosts` changed relative to `prev`.
    pub board_posts_changed: bool,
    /// Monotonic max numeric board post ID (`0` when empty).
    pub after_board_post: i64,
}

/// Incremental polling cursor derived from a stored repository snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SnapshotCursor {
    /// Snapshot sequence number.
    pub seq: i64,
    /// Optional server state hash.
    pub state_hash: Option<String>,
    /// Monotonic max numeric message ID (`None` if any message lacks a numeric ID).
    pub after_message: Option<i64>,
    /// Monotonic max numeric timeline event ID.
    pub after_timeline: i64,
    /// Monotonic max numeric board post ID.
    pub after_board_post: i64,
}

/// Outcome returned by [`FederationSnapshotStore::ingest_response`].
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct FederationIngestOutcome {
    /// Whether the incoming response was ignored, unchanged, or applied as an update.
    pub kind: SnapshotMergeKind,
    /// Resulting snapshot `seq`, when present.
    pub seq: Option<i64>,
    /// Resulting snapshot `stateHash`, when present.
    pub state_hash: Option<String>,
    /// Whether `messages` changed relative to the prior stored snapshot.
    pub messages_changed: bool,
    /// Whether `updated`, `updated_messages`, and `appended_messages` can patch `prev.messages` in place.
    pub can_track_delta: bool,
    /// Zero-based indices in the prior `messages` array updated in place.
    pub updated: Vec<usize>,
    /// Subset of `updated` indices whose attachments changed.
    pub attachments_changed: Vec<usize>,
    /// Monotonic max numeric message ID across the stored snapshot.
    pub cursor: Option<i64>,
    /// Whether `timeline` changed relative to the prior stored snapshot.
    pub timeline_changed: bool,
    /// Monotonic max numeric timeline event ID across the stored snapshot.
    pub after_timeline: i64,
    /// Whether `boardPosts` changed relative to the prior stored snapshot.
    pub board_posts_changed: bool,
    /// Monotonic max numeric board post ID across the stored snapshot.
    pub after_board_post: i64,
    /// Updated message objects aligned 1-to-1 with `updated` when `can_track_delta` is true.
    pub updated_messages: Vec<Value>,
    /// Newly appended message objects after `prev.messages.len()` when `can_track_delta` is true.
    pub appended_messages: Vec<Value>,
}

/// Machine scope passed to [`FederationSnapshotStore::attention_inbox`] and [`FederationSnapshotStore::repo_summaries`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FederationMachineScope {
    /// Machine identifier (`"local"` or remote peer PC ID).
    pub pc_id: String,
    /// Human-readable display name for the machine.
    pub pc_name: String,
    /// Whether this machine represents the local desktop host.
    pub is_local: bool,
    /// Ordered list of currently listed repository roots on this machine.
    pub roots: Vec<String>,
}

/// Machine scope passed to [`FederationSnapshotStore::search_sessions`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FederationSearchMachine {
    /// Machine identifier (`"local"` or remote peer PC ID).
    pub pc_id: String,
    /// Human-readable display name matched as search metadata and attached to results.
    pub pc_name: String,
    /// Ordered repository roots and branches to search on this machine.
    pub roots: Vec<SearchRoot>,
}

/// Cross-PC attention inbox item matching desktop `CrossPcAttentionItem`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CrossPcAttentionItem {
    /// Stable deduplication key (`"{pc_id}\0{root}\0{requirement_id}"`).
    pub key: String,
    /// Machine identifier (`"local"` or remote peer PC ID).
    pub pc_id: String,
    /// Human-readable machine name.
    pub pc_name: String,
    /// Whether the item belongs to the local machine.
    pub is_local: bool,
    /// Repository root path.
    pub root: String,
    /// Display basename of `root`.
    pub repo_name: String,
    /// Requirement / session identifier.
    pub requirement_id: String,
    /// Trimmed requirement title (or `"未命名会话"` when blank).
    pub title: String,
    /// Localized attention badge (`"需处理"`, `"Watchdog 暂停"`, `"待回答"`, `"公告板 @你"`, `"等待你回应"`, `"待确认计划"`, `"待审查合并"`).
    pub badge: String,
    /// Semantic UI tone (`"danger"`, `"warning"`, `"success"`).
    pub tone: String,
    /// Concise single-line error, question, or board/watchdog summary, when available.
    pub detail: Option<String>,
    /// Trigger or latest session activity timestamp in Unix milliseconds (`0` when unavailable).
    pub updated_at: i64,
}

/// Ranked cross-PC session search hit returned by [`FederationSnapshotStore::search_sessions`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FederatedSessionSearchHit {
    /// Owning machine identifier (`"local"` or remote peer PC ID).
    pub pc_id: String,
    /// Human-readable owning machine name.
    pub pc_name: String,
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
    /// `0` when metadata covers all tokens, `1` when message history is needed.
    pub score: u8,
    /// Status priority group rank (`0..=3`).
    pub rank: u8,
    /// Monotonic traversal ordinal within its machine.
    pub order: usize,
}

/// Lightweight per-requirement metadata included in [`RepoSnapshotSummary`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RequirementSummary {
    /// Requirement identifier.
    pub id: String,
    /// Raw goal text.
    pub goal: String,
    /// Primary session state string.
    pub state: String,
    /// Optional background execution state string.
    pub execution_state: Option<String>,
    /// Whether this session is handing off or handed off to another PC.
    pub handed_off: bool,
    /// Whether an active non-merge question is waiting for an answer.
    pub has_question: bool,
    /// Optional candidate commit ref.
    pub candidate: Option<String>,
    /// Optional candidate review status (`"running"`, `"succeeded"`, `"failed"`).
    pub review_status: Option<String>,
}

/// Lightweight repository summary projected from [`FederationSnapshotStore`] without message payloads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepoSnapshotSummary {
    /// Owning machine identifier (`"local"` or remote peer PC ID).
    pub pc_id: String,
    /// Repository root path.
    pub root: String,
    /// Display basename of `root`.
    pub repo_name: String,
    /// Current git branch reported by `repo.branch`.
    pub branch: String,
    /// Stored snapshot sequence number.
    pub seq: i64,
    /// Optional stored snapshot state hash.
    pub state_hash: Option<String>,
    /// Number of requirements in the repository.
    pub requirement_count: usize,
    /// Number of requirements with active primary `state`.
    pub active_count: usize,
    /// Number of requirements with active `state` or `executionState`.
    pub running_count: usize,
    /// Identifier of the most recent (tail) requirement, if any.
    pub latest_requirement_id: Option<String>,
    /// Ordered requirement summaries.
    pub requirements: Vec<RequirementSummary>,
}

/// Active session slice projected for a single `(pc_id, root, requirement_id)`.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct ActiveSessionSlice {
    /// Stored snapshot sequence number.
    pub seq: i64,
    /// Optional stored snapshot state hash.
    pub state_hash: Option<String>,
    /// Repository info object (`repo`).
    pub repo: Value,
    /// Project info object (`project`).
    pub project: Value,
    /// Workspaces array (`spaces`).
    pub spaces: Value,
    /// Matching requirement object, if found.
    pub requirement: Option<Value>,
    /// Tasks belonging to `requirement_id`.
    pub tasks: Vec<Value>,
    /// Messages belonging to `requirement_id`.
    pub messages: Vec<Value>,
    /// Timeline events belonging to `requirement_id`.
    pub timeline: Vec<Value>,
    /// Board posts belonging to `requirement_id`.
    pub board_posts: Vec<Value>,
    /// Full-repo monotonic message cursor.
    pub cursor: Option<i64>,
    /// Full-repo monotonic timeline cursor.
    pub after_timeline: i64,
    /// Full-repo monotonic board post cursor.
    pub after_board_post: i64,
}

/// Canonical JSON identifier key for message and timeline deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum IdKey {
    Int(i64),
    Uint(u64),
    FloatBits(u64),
    Str(String),
}

struct MessageMergeOutput {
    messages: Vec<Value>,
    changed: bool,
    can_track_delta: bool,
    updated: Vec<usize>,
    attachments_changed: Vec<usize>,
    cursor: Option<i64>,
}

struct TimelineMergeOutput {
    timeline: Vec<Value>,
    changed: bool,
    after_timeline: i64,
}

struct BoardPostsMergeOutput {
    board_posts: Vec<Value>,
    changed: bool,
    after_board_post: i64,
}

#[derive(Debug, Clone)]
struct StoredAttentionEntry {
    rank: u8,
    requirement_id: String,
    title: String,
    badge: &'static str,
    tone: &'static str,
    detail: Option<String>,
    updated_at: i64,
}

#[derive(Debug, Clone)]
struct StoredRepoSnapshot {
    snapshot: Value,
    cursor: Option<i64>,
    after_timeline: i64,
    after_board_post: i64,
    attention: OnceLock<Vec<StoredAttentionEntry>>,
}

/// Computes the monotonic max numeric message ID (`Some(0)` when empty, `None` if any message lacks a numeric ID).
#[must_use]
pub fn message_cursor(messages: &[Value]) -> Option<i64> {
    let mut max = 0i64;
    for msg in messages {
        let id = json_i64_id(msg.get("id")?)?;
        if id > max {
            max = id;
        }
    }
    Some(max)
}

fn max_numeric_id(items: &[Value]) -> i64 {
    let mut max = 0i64;
    for item in items {
        if let Some(id) = item.get("id").and_then(json_i64_id)
            && id > max
        {
            max = id;
        }
    }
    max
}

/// Computes the monotonic max numeric timeline event ID (`0` when empty).
#[must_use]
pub fn timeline_cursor(timeline: &[Value]) -> i64 {
    max_numeric_id(timeline)
}

/// Computes the monotonic max numeric board post ID (`0` when empty).
#[must_use]
pub fn board_post_cursor(board_posts: &[Value]) -> i64 {
    max_numeric_id(board_posts)
}

/// Applies an incoming `RepoSnapshotResponse` (`unchanged`, `delta`, or full snapshot) onto `prev`.
///
/// This is the single authoritative snapshot merge implementation shared by desktop UI stores,
/// multi-PC federation storage, and mobile offline caching.
#[must_use]
pub fn apply_repo_snapshot_response(prev: Option<Value>, response: Value) -> SnapshotApplyOutcome {
    if response.get("unchanged").and_then(Value::as_bool) == Some(true) {
        return merge_unchanged_snapshot(prev, response);
    }
    if response.get("delta").and_then(Value::as_bool) == Some(true) {
        return merge_delta_snapshot(prev, response);
    }
    if !response.is_object() {
        return ignored_outcome(prev);
    }
    if let Some(prev_val) = prev {
        let prev_seq = prev_val
            .get("seq")
            .and_then(Value::as_f64)
            .unwrap_or(f64::NEG_INFINITY);
        if let Some(resp_seq) = response.get("seq").and_then(Value::as_f64)
            && prev_seq > resp_seq
        {
            return unchanged_outcome(prev_val);
        }
        if prev_val.get("seq") == response.get("seq")
            && prev_val.get("stateHash") == response.get("stateHash")
            && prev_val == response
        {
            return unchanged_outcome(prev_val);
        }
    }
    let cursor = snapshot_message_cursor(&response);
    let after_timeline = snapshot_timeline_cursor(&response);
    let after_board_post = snapshot_board_post_cursor(&response);
    SnapshotApplyOutcome {
        kind: SnapshotMergeKind::Updated,
        snapshot: Some(response),
        messages_changed: true,
        can_track_delta: false,
        updated: Vec::new(),
        attachments_changed: Vec::new(),
        cursor,
        timeline_changed: true,
        after_timeline,
        board_posts_changed: true,
        after_board_post,
    }
}

fn ignored_outcome(prev: Option<Value>) -> SnapshotApplyOutcome {
    let cursor = prev.as_ref().and_then(snapshot_message_cursor);
    let after_timeline = prev.as_ref().map_or(0, snapshot_timeline_cursor);
    let after_board_post = prev.as_ref().map_or(0, snapshot_board_post_cursor);
    SnapshotApplyOutcome {
        kind: SnapshotMergeKind::Ignored,
        snapshot: prev,
        messages_changed: false,
        can_track_delta: false,
        updated: Vec::new(),
        attachments_changed: Vec::new(),
        cursor,
        timeline_changed: false,
        after_timeline,
        board_posts_changed: false,
        after_board_post,
    }
}

fn unchanged_outcome(prev: Value) -> SnapshotApplyOutcome {
    let cursor = snapshot_message_cursor(&prev);
    let after_timeline = snapshot_timeline_cursor(&prev);
    let after_board_post = snapshot_board_post_cursor(&prev);
    SnapshotApplyOutcome {
        kind: SnapshotMergeKind::Unchanged,
        snapshot: Some(prev),
        messages_changed: false,
        can_track_delta: false,
        updated: Vec::new(),
        attachments_changed: Vec::new(),
        cursor,
        timeline_changed: false,
        after_timeline,
        board_posts_changed: false,
        after_board_post,
    }
}

fn merge_unchanged_snapshot(prev: Option<Value>, mut response: Value) -> SnapshotApplyOutcome {
    let Some(prev_val) = prev else {
        return ignored_outcome(None);
    };
    let Some(resp_seq) = response.get("seq").and_then(Value::as_f64) else {
        return ignored_outcome(Some(prev_val));
    };
    let prev_seq = prev_val
        .get("seq")
        .and_then(Value::as_f64)
        .unwrap_or(f64::NEG_INFINITY);
    if prev_seq > resp_seq {
        return unchanged_outcome(prev_val);
    }
    let resp_hash = response.get("stateHash");
    if prev_seq == resp_seq && (resp_hash.is_none() || prev_val.get("stateHash") == resp_hash) {
        return unchanged_outcome(prev_val);
    }
    let Value::Object(mut obj) = prev_val else {
        return ignored_outcome(Some(prev_val));
    };
    if let Some(resp_obj) = response.as_object_mut() {
        if let Some(seq) = resp_obj.remove("seq") {
            obj.insert("seq".to_owned(), seq);
        }
        if let Some(hash) = resp_obj.remove("stateHash") {
            obj.insert("stateHash".to_owned(), hash);
        }
    }
    let merged = Value::Object(obj);
    let cursor = snapshot_message_cursor(&merged);
    let after_timeline = snapshot_timeline_cursor(&merged);
    let after_board_post = snapshot_board_post_cursor(&merged);
    SnapshotApplyOutcome {
        kind: SnapshotMergeKind::Updated,
        snapshot: Some(merged),
        messages_changed: false,
        can_track_delta: false,
        updated: Vec::new(),
        attachments_changed: Vec::new(),
        cursor,
        timeline_changed: false,
        after_timeline,
        board_posts_changed: false,
        after_board_post,
    }
}

fn merge_delta_snapshot(prev: Option<Value>, response: Value) -> SnapshotApplyOutcome {
    let Some(prev_val) = prev else {
        return ignored_outcome(None);
    };
    if !prev_val.is_object() || !response.is_object() {
        return ignored_outcome(Some(prev_val));
    }
    let Some(resp_seq) = response.get("seq").and_then(Value::as_f64) else {
        return ignored_outcome(Some(prev_val));
    };
    let prev_seq = prev_val
        .get("seq")
        .and_then(Value::as_f64)
        .unwrap_or(f64::NEG_INFINITY);
    if prev_seq > resp_seq {
        return unchanged_outcome(prev_val);
    }
    let (Value::Object(mut prev_obj), Value::Object(mut resp_obj)) = (prev_val, response) else {
        unreachable!("checked is_object above");
    };

    let (requirements, live_reqs) = match resp_obj.remove("requirements") {
        Some(v) if !v.is_null() => {
            let live = extract_requirement_ids(&v);
            (v, live)
        }
        _ => (
            prev_obj
                .remove("requirements")
                .unwrap_or_else(|| Value::Array(Vec::new())),
            None,
        ),
    };

    let msg_merge = merge_delta_messages(
        prev_obj.remove("messages"),
        resp_obj.remove("messages"),
        live_reqs.as_ref(),
    );
    let timeline_merge = merge_delta_timeline(
        prev_obj.remove("timeline"),
        resp_obj.remove("timeline"),
        live_reqs.as_ref(),
    );
    let board_merge = merge_delta_board_posts(
        prev_obj.remove("boardPosts"),
        resp_obj.remove("boardPosts"),
        live_reqs.as_ref(),
    );

    let mut out = Map::new();
    if let Some(seq) = resp_obj.remove("seq") {
        out.insert("seq".to_owned(), seq);
    }
    for key in [
        "stateHash",
        "cached",
        "repo",
        "project",
        "spaces",
        "canvases",
        "boardPostsTruncated",
        "pendingMemoryCount",
        "activeMemoryCount",
    ] {
        if let Some(val) = coalesce_field(&mut resp_obj, &mut prev_obj, key) {
            out.insert(key.to_owned(), val);
        }
    }
    out.insert("requirements".to_owned(), requirements);
    if let Some(val) = coalesce_field(&mut resp_obj, &mut prev_obj, "tasks") {
        out.insert("tasks".to_owned(), val);
    }
    out.insert("messages".to_owned(), Value::Array(msg_merge.messages));
    out.insert("timeline".to_owned(), Value::Array(timeline_merge.timeline));
    out.insert(
        "boardPosts".to_owned(),
        Value::Array(board_merge.board_posts),
    );

    SnapshotApplyOutcome {
        kind: SnapshotMergeKind::Updated,
        snapshot: Some(Value::Object(out)),
        messages_changed: msg_merge.changed,
        can_track_delta: msg_merge.can_track_delta,
        updated: msg_merge.updated,
        attachments_changed: msg_merge.attachments_changed,
        cursor: msg_merge.cursor,
        timeline_changed: timeline_merge.changed,
        after_timeline: timeline_merge.after_timeline,
        board_posts_changed: board_merge.changed,
        after_board_post: board_merge.after_board_post,
    }
}

fn merge_delta_messages(
    prev: Option<Value>,
    incoming: Option<Value>,
    live_reqs: Option<&HashSet<String>>,
) -> MessageMergeOutput {
    let mut pruned = false;
    let mut messages = match prev {
        Some(Value::Array(mut arr)) => {
            if live_reqs.is_some() {
                let before = arr.len();
                arr.retain(|msg| requirement_is_live(msg, live_reqs));
                pruned = arr.len() < before;
            }
            arr
        }
        _ => Vec::new(),
    };

    let base_len = messages.len();
    let can_track_base = !pruned;
    let mut cursor = message_cursor(&messages);

    let Some(Value::Array(incoming_arr)) = incoming else {
        return MessageMergeOutput {
            messages,
            changed: pruned,
            can_track_delta: false,
            updated: Vec::new(),
            attachments_changed: Vec::new(),
            cursor,
        };
    };
    if incoming_arr.is_empty() {
        return MessageMergeOutput {
            messages,
            changed: pruned,
            can_track_delta: false,
            updated: Vec::new(),
            attachments_changed: Vec::new(),
            cursor,
        };
    }

    let mut indexes: Option<HashMap<IdKey, usize>> = None;
    let mut mutated = pruned;
    let mut updated = Vec::new();
    let mut updated_seen = HashSet::new();
    let mut attachments_changed = Vec::new();
    let mut attachments_seen = HashSet::new();

    for msg in incoming_arr {
        if !requirement_is_live(&msg, live_reqs) {
            continue;
        }
        let msg_id_num = msg.get("id").and_then(json_i64_id);
        let key = id_key(msg.get("id"));
        let skip_lookup = match (cursor, msg_id_num) {
            (Some(max), Some(id)) => id > max,
            _ => false,
        };

        let index = if skip_lookup {
            None
        } else if let Some(ref k) = key {
            if messages.last().and_then(|m| id_key(m.get("id"))).as_ref() == Some(k) {
                Some(messages.len() - 1)
            } else if messages.len() > 1
                && id_key(messages[messages.len() - 2].get("id")).as_ref() == Some(k)
            {
                Some(messages.len() - 2)
            } else {
                let map = indexes.get_or_insert_with(|| {
                    let mut map = HashMap::with_capacity(messages.len());
                    for (idx, existing) in messages.iter().enumerate() {
                        if let Some(existing_key) = id_key(existing.get("id")) {
                            map.insert(existing_key, idx);
                        }
                    }
                    map
                });
                map.get(k).copied()
            }
        } else {
            None
        };

        if let Some(idx) = index {
            let saved = &mut messages[idx];
            let has_parsed = msg
                .as_object()
                .is_some_and(|obj| obj.contains_key("parsedAttachments"));
            let attachments_diff = saved.get("attachments") != msg.get("attachments")
                || (has_parsed
                    && !same_parsed_attachments(
                        saved.get("parsedAttachments"),
                        msg.get("parsedAttachments"),
                    ));
            if !attachments_diff
                && same_task_delivery(saved, &msg)
                && saved.get("content") == msg.get("content")
                && saved.get("analysisState") == msg.get("analysisState")
                && saved.get("createdAt") == msg.get("createdAt")
                && saved.get("analysisDurationMs") == msg.get("analysisDurationMs")
                && same_analysis_steps(saved.get("analysisSteps"), msg.get("analysisSteps"))
                && saved.get("analysisGroups") == msg.get("analysisGroups")
                && same_discussion_for_delta(saved.get("discussion"), msg.get("discussion"))
            {
                continue;
            }
            match (saved, msg) {
                (Value::Object(saved_obj), Value::Object(mut msg_obj)) => {
                    if !attachments_diff
                        && has_parsed
                        && let Some(parsed) = saved_obj.remove("parsedAttachments")
                    {
                        msg_obj.insert("parsedAttachments".to_owned(), parsed);
                    }
                    *saved_obj = msg_obj;
                }
                (slot, replacement) => *slot = replacement,
            }
            mutated = true;
            if can_track_base && idx < base_len {
                if updated_seen.insert(idx) {
                    updated.push(idx);
                }
                if attachments_diff && attachments_seen.insert(idx) {
                    attachments_changed.push(idx);
                }
            }
        } else {
            if let (Some(map), Some(k)) = (indexes.as_mut(), key) {
                map.insert(k, messages.len());
            }
            cursor = match (cursor, msg_id_num) {
                (Some(max), Some(id)) => Some(max.max(id)),
                _ => None,
            };
            messages.push(msg);
            mutated = true;
        }
    }

    MessageMergeOutput {
        messages,
        changed: mutated,
        can_track_delta: can_track_base && mutated,
        updated,
        attachments_changed,
        cursor,
    }
}

fn merge_delta_timeline(
    prev: Option<Value>,
    incoming: Option<Value>,
    live_reqs: Option<&HashSet<String>>,
) -> TimelineMergeOutput {
    let mut changed = false;
    let mut timeline = match prev {
        Some(Value::Array(mut arr)) => {
            if live_reqs.is_some() {
                let before = arr.len();
                arr.retain(|item| requirement_is_live(item, live_reqs));
                changed = arr.len() < before;
            }
            arr
        }
        _ => Vec::new(),
    };

    if let Some(Value::Array(incoming_arr)) = incoming
        && !incoming_arr.is_empty()
    {
        let mut seen: HashSet<IdKey> = timeline
            .iter()
            .filter_map(|item| id_key(item.get("id")))
            .collect();
        for item in incoming_arr {
            if !requirement_is_live(&item, live_reqs) {
                continue;
            }
            if id_key(item.get("id")).is_none_or(|k| seen.insert(k)) {
                timeline.push(item);
                changed = true;
            }
        }
    }

    let after_timeline = timeline_cursor(&timeline);
    TimelineMergeOutput {
        timeline,
        changed,
        after_timeline,
    }
}

fn merge_delta_board_posts(
    prev: Option<Value>,
    incoming: Option<Value>,
    live_reqs: Option<&HashSet<String>>,
) -> BoardPostsMergeOutput {
    let mut changed = false;
    let mut board_posts = match prev {
        Some(Value::Array(mut arr)) => {
            if live_reqs.is_some() {
                let before = arr.len();
                arr.retain(|item| requirement_is_live(item, live_reqs));
                changed = arr.len() < before;
            }
            arr
        }
        _ => Vec::new(),
    };

    if let Some(Value::Array(incoming_arr)) = incoming
        && !incoming_arr.is_empty()
    {
        let mut indexes: HashMap<IdKey, usize> = HashMap::with_capacity(board_posts.len());
        for (idx, item) in board_posts.iter().enumerate() {
            if let Some(key) = id_key(item.get("id")) {
                indexes.insert(key, idx);
            }
        }
        for item in incoming_arr {
            if !requirement_is_live(&item, live_reqs) {
                continue;
            }
            if let Some(key) = id_key(item.get("id")) {
                if let Some(&idx) = indexes.get(&key) {
                    if board_posts[idx] != item {
                        board_posts[idx] = item;
                        changed = true;
                    }
                } else {
                    indexes.insert(key, board_posts.len());
                    board_posts.push(item);
                    changed = true;
                }
            } else {
                board_posts.push(item);
                changed = true;
            }
        }
    }

    let after_board_post = board_post_cursor(&board_posts);
    BoardPostsMergeOutput {
        board_posts,
        changed,
        after_board_post,
    }
}

/// Stateful multi-PC repository snapshot store maintaining full snapshots per `(pc_id, root)`.
///
/// Provides incremental delta ingestion, cross-PC attention inbox aggregation, offline cross-PC
/// search reusing [`crate::search`], lightweight repository list summaries, and active-session slicing.
#[derive(Debug, Default)]
pub struct FederationSnapshotStore {
    machines: BTreeMap<String, BTreeMap<String, StoredRepoSnapshot>>,
}

impl FederationSnapshotStore {
    /// Creates an empty federation snapshot store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of machines currently holding at least one stored snapshot.
    #[must_use]
    pub fn machine_count(&self) -> usize {
        self.machines.len()
    }

    /// Returns the total number of stored `(pc_id, root)` snapshots across all machines.
    #[must_use]
    pub fn repo_count(&self) -> usize {
        self.machines.values().map(BTreeMap::len).sum()
    }

    /// Merges an incoming `RepoSnapshotResponse` into `(pc_id, root)` and returns incremental metadata.
    pub fn ingest_response(
        &mut self,
        pc_id: &str,
        root: &str,
        response: Value,
    ) -> FederationIngestOutcome {
        let prev_entry = self
            .machines
            .get_mut(pc_id)
            .and_then(|repos| repos.remove(root));
        let (prev_value, prev_attention) = match prev_entry {
            Some(entry) => (Some(entry.snapshot), Some(entry.attention)),
            None => (None, None),
        };
        let prev_msg_len = prev_value
            .as_ref()
            .and_then(|snap| snap.get("messages"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len);

        let outcome = apply_repo_snapshot_response(prev_value, response);
        let seq = outcome
            .snapshot
            .as_ref()
            .and_then(|s| s.get("seq"))
            .and_then(json_i64_id);
        let state_hash = outcome
            .snapshot
            .as_ref()
            .and_then(|s| s.get("stateHash"))
            .and_then(Value::as_str)
            .map(str::to_owned);

        let (updated_messages, appended_messages) =
            if outcome.kind == SnapshotMergeKind::Updated && outcome.can_track_delta {
                if let Some(msgs) = outcome
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.get("messages"))
                    .and_then(Value::as_array)
                {
                    let updated_msgs = outcome
                        .updated
                        .iter()
                        .filter_map(|&idx| msgs.get(idx).cloned())
                        .collect();
                    let appended_msgs = msgs
                        .get(prev_msg_len..)
                        .map(<[Value]>::to_vec)
                        .unwrap_or_default();
                    (updated_msgs, appended_msgs)
                } else {
                    (Vec::new(), Vec::new())
                }
            } else {
                (Vec::new(), Vec::new())
            };

        if let Some(snapshot) = outcome.snapshot {
            let attention = if outcome.kind == SnapshotMergeKind::Updated {
                OnceLock::new()
            } else {
                prev_attention.unwrap_or_default()
            };
            self.machines.entry(pc_id.to_owned()).or_default().insert(
                root.to_owned(),
                StoredRepoSnapshot {
                    snapshot,
                    cursor: outcome.cursor,
                    after_timeline: outcome.after_timeline,
                    after_board_post: outcome.after_board_post,
                    attention,
                },
            );
        } else if self
            .machines
            .get(pc_id)
            .is_some_and(BTreeMap::is_empty)
        {
            self.machines.remove(pc_id);
        }

        FederationIngestOutcome {
            kind: outcome.kind,
            seq,
            state_hash,
            messages_changed: outcome.messages_changed,
            can_track_delta: outcome.can_track_delta,
            updated: outcome.updated,
            attachments_changed: outcome.attachments_changed,
            cursor: outcome.cursor,
            timeline_changed: outcome.timeline_changed,
            after_timeline: outcome.after_timeline,
            board_posts_changed: outcome.board_posts_changed,
            after_board_post: outcome.after_board_post,
            updated_messages,
            appended_messages,
        }
    }

    /// Removes all stored repository snapshots for `pc_id`.
    pub fn remove_machine(&mut self, pc_id: &str) -> bool {
        self.machines.remove(pc_id).is_some()
    }

    /// Removes a single stored repository snapshot for `(pc_id, root)`.
    pub fn remove_repo(&mut self, pc_id: &str, root: &str) -> bool {
        let Some(repos) = self.machines.get_mut(pc_id) else {
            return false;
        };
        let removed = repos.remove(root).is_some();
        if repos.is_empty() {
            self.machines.remove(pc_id);
        }
        removed
    }

    /// Clears all stored snapshots across all machines.
    pub fn clear(&mut self) {
        self.machines.clear();
    }

    /// Returns the full stored `RepoSnapshot` for `(pc_id, root)`, if present.
    #[must_use]
    pub fn snapshot(&self, pc_id: &str, root: &str) -> Option<Value> {
        self.stored(pc_id, root).map(|entry| entry.snapshot.clone())
    }

    /// Returns a lightweight `RepoSnapshot` projection for inactive PCs/repos, omitting `messages`,
    /// `timeline`, `spaces`, and heavy task definitions/views while keeping sidebar metadata intact.
    #[must_use]
    pub fn lightweight_snapshot(&self, pc_id: &str, root: &str) -> Option<Value> {
        let snap = &self.stored(pc_id, root)?.snapshot;
        let obj = snap.as_object()?;
        let mut out = Map::new();
        for key in [
            "seq",
            "stateHash",
            "cached",
            "repo",
            "project",
            "requirements",
            "canvases",
            "boardPostsTruncated",
            "pendingMemoryCount",
            "activeMemoryCount",
        ] {
            if let Some(val) = obj.get(key) {
                out.insert(key.to_owned(), val.clone());
            }
        }
        out.insert("spaces".to_owned(), Value::Array(Vec::new()));
        out.insert("messages".to_owned(), Value::Array(Vec::new()));
        out.insert("timeline".to_owned(), Value::Array(Vec::new()));
        out.insert("boardPosts".to_owned(), Value::Array(Vec::new()));
        let tasks = obj
            .get("tasks")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(lightweight_task_row).collect())
            .unwrap_or_default();
        out.insert("tasks".to_owned(), Value::Array(tasks));
        Some(Value::Object(out))
    }

    /// Projects the active session slice for `(pc_id, root, requirement_id)`.
    #[must_use]
    pub fn active_session_slice(
        &self,
        pc_id: &str,
        root: &str,
        requirement_id: &str,
    ) -> Option<ActiveSessionSlice> {
        let entry = self.stored(pc_id, root)?;
        let snap = &entry.snapshot;
        let seq = snap.get("seq").and_then(json_i64_id).unwrap_or(0);
        let state_hash = snap
            .get("stateHash")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let repo = snap.get("repo").cloned().unwrap_or(Value::Null);
        let project = snap.get("project").cloned().unwrap_or(Value::Null);
        let spaces = snap
            .get("spaces")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let requirement = if requirement_id.is_empty() {
            None
        } else {
            snap.get("requirements")
                .and_then(Value::as_array)
                .and_then(|reqs| {
                    reqs.iter()
                        .find(|req| req.get("id").and_then(Value::as_str) == Some(requirement_id))
                        .cloned()
                })
        };
        let tasks = filter_by_requirement(snap.get("tasks"), requirement_id);
        let messages = filter_by_requirement(snap.get("messages"), requirement_id);
        let timeline = filter_by_requirement(snap.get("timeline"), requirement_id);
        let board_posts = filter_by_requirement(snap.get("boardPosts"), requirement_id);
        Some(ActiveSessionSlice {
            seq,
            state_hash,
            repo,
            project,
            spaces,
            requirement,
            tasks,
            messages,
            timeline,
            board_posts,
            cursor: entry.cursor,
            after_timeline: entry.after_timeline,
            after_board_post: entry.after_board_post,
        })
    }

    /// Returns the authoritative incremental polling cursor for `(pc_id, root)`, if stored.
    #[must_use]
    pub fn cursor(&self, pc_id: &str, root: &str) -> Option<SnapshotCursor> {
        let entry = self.stored(pc_id, root)?;
        let seq = entry.snapshot.get("seq").and_then(json_i64_id)?;
        let state_hash = entry
            .snapshot
            .get("stateHash")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Some(SnapshotCursor {
            seq,
            state_hash,
            after_message: entry.cursor,
            after_timeline: entry.after_timeline,
            after_board_post: entry.after_board_post,
        })
    }

    /// Returns the lightweight summary for one `(pc_id, root)` snapshot, if stored.
    #[must_use]
    pub fn repo_summary(&self, pc_id: &str, root: &str) -> Option<RepoSnapshotSummary> {
        let entry = self.stored(pc_id, root)?;
        Some(build_repo_summary(pc_id, root, &entry.snapshot))
    }

    /// Returns lightweight summaries across the listed `(machine, root)` scopes in input order.
    #[must_use]
    pub fn repo_summaries(&self, machines: &[FederationMachineScope]) -> Vec<RepoSnapshotSummary> {
        let mut out = Vec::new();
        for machine in machines {
            let Some(repos) = self.machines.get(&machine.pc_id) else {
                continue;
            };
            for root in &machine.roots {
                if let Some(entry) = repos.get(root) {
                    out.push(build_repo_summary(&machine.pc_id, root, &entry.snapshot));
                }
            }
        }
        out
    }

    /// Counts active/running requirements across the listed `roots` of `pc_id`.
    #[must_use]
    pub fn machine_running_count(&self, pc_id: &str, roots: &[String]) -> usize {
        let Some(repos) = self.machines.get(pc_id) else {
            return 0;
        };
        let mut running = 0usize;
        for root in roots {
            let Some(entry) = repos.get(root) else {
                continue;
            };
            if let Some(reqs) = entry.snapshot.get("requirements").and_then(Value::as_array) {
                for req in reqs {
                    let state = req.get("state").and_then(Value::as_str).unwrap_or("");
                    let exec = req
                        .get("executionState")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if is_requirement_active(state) || is_requirement_active(exec) {
                        running += 1;
                    }
                }
            }
        }
        running
    }

    /// Aggregates and priority-sorts cross-PC attention items across `machines`.
    ///
    /// Priority order: `"需处理"` / `"Watchdog 暂停"` (0) -> `"待回答"` / `"公告板 @你"` / `"等待你回应"` (1)
    /// -> `"待确认计划"` (2) -> `"待审查合并"` (3), preserving machine/repo/requirement order within
    /// each priority tier.
    #[must_use]
    pub fn attention_inbox(&self, machines: &[FederationMachineScope]) -> Vec<CrossPcAttentionItem> {
        let mut ranked: Vec<(u8, CrossPcAttentionItem)> = Vec::new();
        for machine in machines {
            let Some(repos) = self.machines.get(&machine.pc_id) else {
                continue;
            };
            for root in &machine.roots {
                let Some(entry) = repos.get(root) else {
                    continue;
                };
                let items = entry
                    .attention
                    .get_or_init(|| compute_repo_attention(&entry.snapshot));
                if items.is_empty() {
                    continue;
                }
                let repo_name = repo_basename(root);
                for item in items {
                    ranked.push((
                        item.rank,
                        CrossPcAttentionItem {
                            key: format!("{}\0{}\0{}", machine.pc_id, root, item.requirement_id),
                            pc_id: machine.pc_id.clone(),
                            pc_name: machine.pc_name.clone(),
                            is_local: machine.is_local,
                            root: root.clone(),
                            repo_name: repo_name.to_owned(),
                            requirement_id: item.requirement_id.clone(),
                            title: item.title.clone(),
                            badge: item.badge.to_owned(),
                            tone: item.tone.to_owned(),
                            detail: item.detail.clone(),
                            updated_at: item.updated_at,
                        },
                    ));
                }
            }
        }
        ranked.sort_by_key(|(rank, _)| *rank);
        ranked.into_iter().map(|(_, item)| item).collect()
    }

    /// Runs offline session search on one machine using [`crate::search::search_sessions`].
    #[must_use]
    pub fn search_machine(&self, pc_id: &str, query: &SearchQuery) -> Vec<SearchHit> {
        let Some(repos) = self.machines.get(pc_id) else {
            return Vec::new();
        };
        let resolved_roots: Vec<SearchRoot> = query
            .roots
            .iter()
            .map(|r| {
                let branch = if !r.branch.is_empty() {
                    r.branch.clone()
                } else {
                    repos
                        .get(&r.root)
                        .and_then(|stored| {
                            stored
                                .snapshot
                                .get("repo")
                                .and_then(|repo| repo.get("branch"))
                                .and_then(Value::as_str)
                        })
                        .unwrap_or("")
                        .to_owned()
                };
                let mut out = SearchRoot::default();
                out.root = r.root.clone();
                out.branch = branch;
                out
            })
            .collect();
        let mut resolved = SearchQuery::default();
        resolved.roots = resolved_roots;
        resolved.pc_name = query.pc_name.clone();
        resolved.tokens = query.tokens.clone();
        resolved.limit = query.limit;

        let mut source = StoredMachineSearchSource { repos };
        let Ok(hits) = search::search_sessions(&resolved, &mut source);
        hits
    }

    /// Runs cross-PC offline session search across `machines`, reusing [`crate::search::search_sessions`].
    ///
    /// Orders hits by `(score, rank, machine_index, order)` and truncates to `limit.clamp(1, MAX_SEARCH_LIMIT)`.
    #[must_use]
    pub fn search_sessions(
        &self,
        machines: &[FederationSearchMachine],
        tokens: &[String],
        limit: usize,
    ) -> Vec<FederatedSessionSearchHit> {
        if machines.is_empty() {
            return Vec::new();
        }
        let clamped_limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        let mut combined: Vec<(usize, FederatedSessionSearchHit)> = Vec::new();
        for (machine_idx, machine) in machines.iter().enumerate() {
            if machine.roots.is_empty() {
                continue;
            }
            let mut query = SearchQuery::default();
            query.roots = machine.roots.clone();
            query.pc_name = machine.pc_name.clone();
            query.tokens = tokens.to_vec();
            query.limit = clamped_limit;
            for hit in self.search_machine(&machine.pc_id, &query) {
                combined.push((
                    machine_idx,
                    FederatedSessionSearchHit {
                        pc_id: machine.pc_id.clone(),
                        pc_name: machine.pc_name.clone(),
                        root: hit.root,
                        id: hit.id,
                        state: hit.state,
                        title: hit.title,
                        subtitle: hit.subtitle,
                        score: hit.score,
                        rank: hit.rank,
                        order: hit.order,
                    },
                ));
            }
        }
        combined.sort_by_key(|(machine_idx, hit)| (hit.score, hit.rank, *machine_idx, hit.order));
        combined.truncate(clamped_limit);
        combined.into_iter().map(|(_, hit)| hit).collect()
    }

    fn stored(&self, pc_id: &str, root: &str) -> Option<&StoredRepoSnapshot> {
        self.machines.get(pc_id)?.get(root)
    }
}

struct StoredSliceMessages<'a> {
    items: &'a [&'a str],
}

impl MessageCursor<Infallible> for StoredSliceMessages<'_> {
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

struct StoredMachineSearchSource<'a> {
    repos: &'a BTreeMap<String, StoredRepoSnapshot>,
}

impl SessionSearchSource for StoredMachineSearchSource<'_> {
    type Error = Infallible;

    fn for_each_session(
        &mut self,
        root: &str,
        visit: &mut SessionVisitor<'_, Self::Error>,
    ) -> std::result::Result<(), Self::Error> {
        let Some(stored) = self.repos.get(root) else {
            return Ok(());
        };
        let requirements = stored
            .snapshot
            .get("requirements")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let messages = stored
            .snapshot
            .get("messages")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);

        let mut by_req: HashMap<&str, Vec<&str>> = HashMap::new();
        for msg in messages {
            if let Some(req_id) = msg.get("requirement").and_then(Value::as_str) {
                let content = msg.get("content").and_then(Value::as_str).unwrap_or("");
                by_req.entry(req_id).or_default().push(content);
            }
        }

        for req in requirements.iter().rev() {
            let id = req.get("id").and_then(Value::as_str).unwrap_or("");
            let goal = req.get("goal").and_then(Value::as_str).unwrap_or("");
            let state = req.get("state").and_then(Value::as_str).unwrap_or("");
            let review = req
                .get("candidateReview")
                .and_then(|cr| cr.get("status"))
                .and_then(Value::as_str)
                .map_or(CandidateReviewState::Idle, CandidateReviewState::from_status);
            let items = by_req.get(id).map_or(&[][..], Vec::as_slice);
            let mut cursor = StoredSliceMessages { items };
            let mut record = SessionRecord::default();
            record.id = id;
            record.goal = goal;
            record.state = state;
            record.review = review;
            visit(record, &mut cursor)?;
        }
        Ok(())
    }
}

fn is_requirement_active(state: &str) -> bool {
    matches!(state, "planning" | "running" | "building")
}

fn is_requirement_handed_off(req: &Value) -> bool {
    let state = req.get("state").and_then(Value::as_str).unwrap_or("");
    matches!(state, "handed_off" | "handing_off") || is_js_truthy(req.get("handoffToPc"))
}

const ATTENTION_DETAIL_MAX_CHARS: usize = 96;
const MAX_JS_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const INTERNAL_CONFLICT_LINE_PREFIXES: [&str; 2] =
    ["[ERR_DELIVERY_CONFLICT]", "[ERR_DIRECT_ROLLBACK_CONFLICT]"];
const DEFAULT_WATCHDOG_PAUSE_MESSAGE: &str = "团队协作已由 Watchdog 暂停，请人工介入处理。";

struct BoardAttention {
    rank: u8,
    badge: &'static str,
    tone: &'static str,
    detail: Option<String>,
    updated_at: Option<i64>,
}

struct SessionAttentionSlices<'a> {
    tasks: &'a [(usize, &'a Value)],
    posts: &'a [&'a Value],
    timeline: &'a [&'a Value],
    messages: &'a [&'a Value],
}

fn is_terminal_attention_state(state: &str) -> bool {
    matches!(
        state,
        "merged" | "applied" | "completed" | "stopped" | "deleting"
    )
}

fn single_line_excerpt(text: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let mut out = String::new();
    let mut char_count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;

    for ch in text.chars() {
        if is_js_whitespace(ch) {
            if char_count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if char_count == max_chars {
                truncated = true;
                break;
            }
            out.push(' ');
            char_count += 1;
            pending_space = false;
        }
        if char_count == max_chars {
            truncated = true;
            break;
        }
        out.push(ch);
        char_count += 1;
    }

    if char_count == 0 {
        return None;
    }
    if truncated {
        let keep = max_chars.saturating_sub(1);
        let cut_byte = out
            .char_indices()
            .nth(keep)
            .map_or(out.len(), |(idx, _)| idx);
        out.truncate(cut_byte);
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('…');
    }
    Some(out)
}

fn first_valid_error_line(raw: &str) -> Option<String> {
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = line.trim_matches(is_js_whitespace);
        if trimmed.is_empty() {
            continue;
        }
        if INTERNAL_CONFLICT_LINE_PREFIXES
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
        {
            continue;
        }
        if let Some(excerpt) = single_line_excerpt(trimmed, ATTENTION_DETAIL_MAX_CHARS) {
            return Some(excerpt);
        }
    }
    None
}

fn json_number_or_zero(value: Option<&Value>) -> f64 {
    match value.and_then(Value::as_f64).filter(|v| v.is_finite()) {
        Some(v) if v != 0.0 => v,
        _ => 0.0,
    }
}

fn json_safe_integer(value: &Value) -> Option<i64> {
    let id = json_i64_id(value)?;
    ((-MAX_JS_SAFE_INTEGER)..=MAX_JS_SAFE_INTEGER)
        .contains(&id)
        .then_some(id)
}

fn json_timestamp_ms(value: Option<&Value>) -> Option<i64> {
    let ts = value.and_then(json_safe_integer)?;
    (ts > 0).then_some(ts)
}

fn max_opt(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn task_latest_timestamp_ms(task: &Value) -> Option<i64> {
    let view = task.get("view")?;
    max_opt(
        json_timestamp_ms(view.get("endedAt")),
        json_timestamp_ms(view.get("startedAt")),
    )
}

fn max_timestamp_in_messages(messages: &[&Value]) -> Option<i64> {
    messages
        .iter()
        .filter_map(|msg| json_timestamp_ms(msg.get("createdAt")))
        .max()
}

fn max_timestamp_in_posts(posts: &[&Value]) -> Option<i64> {
    posts
        .iter()
        .filter_map(|post| json_timestamp_ms(post.get("createdAt")))
        .max()
}

fn max_timestamp_in_timeline(timeline: &[&Value]) -> Option<i64> {
    timeline
        .iter()
        .filter_map(|row| json_timestamp_ms(row.get("at")))
        .max()
}

fn max_timestamp_in_tasks(tasks: &[(usize, &Value)]) -> Option<i64> {
    tasks
        .iter()
        .filter_map(|&(_, task)| task_latest_timestamp_ms(task))
        .max()
}

fn session_fallback_timestamp_ms(slices: &SessionAttentionSlices<'_>) -> i64 {
    [
        max_timestamp_in_messages(slices.messages),
        max_timestamp_in_posts(slices.posts),
        max_timestamp_in_timeline(slices.timeline),
        max_timestamp_in_tasks(slices.tasks),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(0)
}

fn extract_question_detail(req: &Value) -> Option<String> {
    req.get("question")
        .and_then(|q| q.get("prompt"))
        .and_then(Value::as_str)
        .and_then(|prompt| single_line_excerpt(prompt, ATTENTION_DETAIL_MAX_CHARS))
}

fn extract_error_attention_timestamp(slices: &SessionAttentionSlices<'_>) -> Option<i64> {
    let error_timeline_ts = slices
        .timeline
        .iter()
        .filter(|row| {
            row.get("event")
                .and_then(|ev| ev.get("kind"))
                .and_then(Value::as_str)
                == Some("error")
        })
        .filter_map(|row| json_timestamp_ms(row.get("at")))
        .max();
    let failed_task_ts = slices
        .tasks
        .iter()
        .filter(|&&(_, task)| {
            is_js_truthy(task.get("enabled"))
                && matches!(
                    task.get("state").and_then(Value::as_str),
                    Some("failed" | "resume_failed")
                )
        })
        .filter_map(|&(_, task)| task_latest_timestamp_ms(task))
        .max();
    max_opt(error_timeline_ts, failed_task_ts)
}

fn extract_artifact_ready_timestamp(
    req: &Value,
    slices: &SessionAttentionSlices<'_>,
) -> Option<i64> {
    let review_ts = req.get("candidateReview").and_then(|cr| {
        json_timestamp_ms(cr.get("finishedAt")).or_else(|| json_timestamp_ms(cr.get("startedAt")))
    });
    review_ts.or_else(|| {
        max_opt(
            max_timestamp_in_timeline(slices.timeline),
            max_timestamp_in_tasks(slices.tasks),
        )
    })
}

fn extract_question_or_plan_timestamp(slices: &SessionAttentionSlices<'_>) -> Option<i64> {
    max_opt(
        max_timestamp_in_messages(slices.messages),
        max_timestamp_in_timeline(slices.timeline),
    )
}

fn is_sleeping_for_user_task(task: &Value) -> bool {
    is_js_truthy(task.get("enabled"))
        && task.get("state").and_then(Value::as_str) == Some("sleeping")
        && task
            .get("view")
            .and_then(|v| v.get("sleep"))
            .and_then(|s| s.get("waitFor"))
            .and_then(Value::as_array)
            .is_some_and(|wait_for| {
                wait_for
                    .iter()
                    .any(|key| key.as_str().is_some_and(|s| s.eq_ignore_ascii_case("user")))
            })
}

fn extract_sleeping_attention_timestamp(
    sleeping_tasks: &[&Value],
    slices: &SessionAttentionSlices<'_>,
) -> Option<i64> {
    let mut task_ts: Option<i64> = None;
    let mut sleep_task_ids: HashSet<&str> = HashSet::new();
    let mut since_post_ids: HashSet<i64> = HashSet::new();

    for &task in sleeping_tasks {
        task_ts = max_opt(task_ts, task_latest_timestamp_ms(task));
        if let Some(id) = task
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            sleep_task_ids.insert(id);
        }
        if let Some(since_id) = task
            .get("view")
            .and_then(|v| v.get("sleep"))
            .and_then(|s| s.get("sincePostId"))
            .and_then(json_safe_integer)
            .filter(|&id| id > 0)
        {
            since_post_ids.insert(since_id);
        }
    }

    if !sleep_task_ids.is_empty() {
        for &row in slices.timeline {
            if row
                .get("task")
                .and_then(Value::as_str)
                .is_some_and(|tid| sleep_task_ids.contains(tid))
            {
                task_ts = max_opt(task_ts, json_timestamp_ms(row.get("at")));
            }
        }
    }

    let mut sleep_post_ts: Option<i64> = None;
    if !sleep_task_ids.is_empty() || !since_post_ids.is_empty() {
        for &post in slices.posts {
            let matches_task = post
                .get("authorTaskId")
                .and_then(Value::as_str)
                .is_some_and(|tid| sleep_task_ids.contains(tid));
            let matches_since = post
                .get("id")
                .and_then(json_safe_integer)
                .is_some_and(|pid| since_post_ids.contains(&pid));
            if matches_task || matches_since {
                sleep_post_ts = max_opt(sleep_post_ts, json_timestamp_ms(post.get("createdAt")));
            }
        }
    }

    max_opt(task_ts, sleep_post_ts).or_else(|| {
        max_opt(
            max_timestamp_in_timeline(slices.timeline),
            max_timestamp_in_posts(slices.posts),
        )
    })
}

fn starts_with_ascii_ci<'a>(s: &'a str, needle: &str) -> Option<&'a str> {
    if s.len() < needle.len() || !s.is_char_boundary(needle.len()) {
        return None;
    }
    let (head, tail) = s.split_at(needle.len());
    head.eq_ignore_ascii_case(needle).then_some(tail)
}

fn matches_watchdog_pause(text: &str) -> bool {
    if text.len() < "watchdog".len() {
        return false;
    }
    for (idx, ch) in text.char_indices() {
        if !ch.eq_ignore_ascii_case(&'w') {
            continue;
        }
        let Some(after_wd) = starts_with_ascii_ci(&text[idx..], "watchdog") else {
            continue;
        };
        let rest_ws = after_wd.trim_start_matches(is_js_whitespace);
        let had_ws = rest_ws.len() < after_wd.len();
        if rest_ws.starts_with("已暂停") || rest_ws.starts_with("暂停通知") {
            return true;
        }
        if had_ws && let Some(after_l3) = starts_with_ascii_ci(rest_ws, "l3") {
            let after_l3_ws = after_l3.trim_start_matches(is_js_whitespace);
            if after_l3_ws.starts_with("已暂停") || after_l3_ws.starts_with("暂停通知") {
                return true;
            }
        }
    }
    false
}

fn strip_watchdog_prefix(body: &str) -> &str {
    let stripped = body
        .strip_prefix('[')
        .and_then(|after_bracket| starts_with_ascii_ci(after_bracket, "watchdog"))
        .and_then(|after_wd| after_wd.find(']').map(|end| &after_wd[end + 1..]))
        .map_or(body, |after_close| {
            after_close.trim_start_matches(is_js_whitespace)
        });
    stripped.trim_matches(is_js_whitespace)
}

fn is_watchdog_pause_post(post: &Value) -> bool {
    post.get("authorKind").and_then(Value::as_str) == Some("system")
        && post
            .get("body")
            .and_then(Value::as_str)
            .is_some_and(matches_watchdog_pause)
}

fn is_watchdog_paused_requirement(req: &Value, req_posts: &[&Value]) -> bool {
    if is_requirement_handed_off(req) {
        return false;
    }
    if req.get("state").and_then(Value::as_str) != Some("paused") {
        return false;
    }
    if req
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(matches_watchdog_pause)
    {
        return true;
    }
    req_posts
        .iter()
        .rev()
        .find(|post| post.get("authorKind").and_then(Value::as_str) == Some("system"))
        .and_then(|post| post.get("body").and_then(Value::as_str))
        .is_some_and(matches_watchdog_pause)
}

fn compute_watchdog_attention(req: &Value, req_posts: &[&Value]) -> Option<BoardAttention> {
    if !is_watchdog_paused_requirement(req, req_posts) {
        return None;
    }
    let watchdog_post = req_posts
        .iter()
        .rev()
        .copied()
        .find(|post| is_watchdog_pause_post(post));
    let message = req
        .get("error")
        .and_then(Value::as_str)
        .map(|s| s.trim_matches(is_js_whitespace))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            watchdog_post
                .and_then(|post| post.get("body").and_then(Value::as_str))
                .map(strip_watchdog_prefix)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(DEFAULT_WATCHDOG_PAUSE_MESSAGE);
    let updated_at = watchdog_post.and_then(|post| json_timestamp_ms(post.get("createdAt")));
    Some(BoardAttention {
        rank: 0,
        badge: "Watchdog 暂停",
        tone: "danger",
        detail: single_line_excerpt(message, ATTENTION_DETAIL_MAX_CHARS),
        updated_at,
    })
}

fn collect_quoted_board_post_ids(content: &str, out: &mut HashSet<i64>) {
    let mut rest = content;
    while let Some(pos) = rest.find("公告板") {
        let before = &rest[..pos];
        let after_label = &rest[pos + "公告板".len()..];
        if before.ends_with("引用") || before.ends_with("请基于") {
            let after_ws = after_label.trim_start_matches(is_js_whitespace);
            if let Some(after_hash) = after_ws.strip_prefix('#') {
                let digit_len = after_hash.bytes().take_while(u8::is_ascii_digit).count();
                if digit_len > 0 {
                    if let Ok(id) = after_hash[..digit_len].parse::<i64>()
                        && id > 0
                        && id <= MAX_JS_SAFE_INTEGER
                    {
                        out.insert(id);
                    }
                    rest = &after_hash[digit_len..];
                    continue;
                }
            }
        }
        rest = after_label;
    }
}

fn task_title(task: &Value) -> String {
    if let Some(title) = task
        .get("spec")
        .and_then(|spec| spec.get("title"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return title.to_owned();
    }
    if let Some(def_raw) = task.get("definition").and_then(Value::as_str)
        && let Ok(parsed) = serde_json::from_str::<Value>(def_raw)
        && let Some(title) = parsed
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return title.to_owned();
    }
    "未命名任务".to_owned()
}

fn compute_board_attention(
    req: &Value,
    slices: &SessionAttentionSlices<'_>,
) -> Option<BoardAttention> {
    let state = req.get("state").and_then(Value::as_str).unwrap_or("");
    if is_requirement_handed_off(req) || is_terminal_attention_state(state) {
        return None;
    }
    if let Some(wd) = compute_watchdog_attention(req, slices.posts) {
        return Some(wd);
    }

    if !slices.posts.is_empty() {
        let mut superseded = HashSet::new();
        let mut coordinator_replied_ids = HashSet::new();
        let mut last_user_post_id = 0i64;
        for &post in slices.posts {
            if let Some(sup) = post.get("supersedes").and_then(json_i64_id) {
                superseded.insert(sup);
            }
            let post_id = post.get("id").and_then(json_i64_id);
            match post.get("authorKind").and_then(Value::as_str) {
                Some("user") => {
                    if let Some(id) = post_id
                        && id > last_user_post_id
                    {
                        last_user_post_id = id;
                    }
                }
                Some("coordinator") => {
                    if let (Some(id), Some(reply_to)) =
                        (post_id, post.get("replyTo").and_then(json_i64_id))
                        && id > reply_to
                    {
                        coordinator_replied_ids.insert(reply_to);
                    }
                }
                _ => {}
            }
        }

        let mention_candidates: Vec<(i64, &Value)> = slices
            .posts
            .iter()
            .filter_map(|&post| {
                if post.get("authorKind").and_then(Value::as_str) == Some("user") {
                    return None;
                }
                let post_id = post.get("id").and_then(json_i64_id)?;
                if post_id <= last_user_post_id
                    || superseded.contains(&post_id)
                    || coordinator_replied_ids.contains(&post_id)
                    || is_watchdog_pause_post(post)
                {
                    return None;
                }
                let mentions_user =
                    post.get("mentions")
                        .and_then(Value::as_array)
                        .is_some_and(|arr| {
                            arr.iter()
                                .any(|m| m.as_str().is_some_and(|s| s.eq_ignore_ascii_case("user")))
                        });
                mentions_user.then_some((post_id, post))
            })
            .collect();

        if !mention_candidates.is_empty() {
            let mut last_user_message_at = 0i64;
            let mut quoted_post_ids = HashSet::new();
            for &msg in slices.messages {
                if msg.get("role").and_then(Value::as_str) != Some("user") {
                    continue;
                }
                if let Some(created_at) = msg.get("createdAt").and_then(json_safe_integer)
                    && created_at > last_user_message_at
                {
                    last_user_message_at = created_at;
                }
                if let Some(content) = msg.get("content").and_then(Value::as_str) {
                    collect_quoted_board_post_ids(content, &mut quoted_post_ids);
                }
            }
            if let Some((_, latest_mention)) =
                mention_candidates.iter().rev().find(|&&(post_id, post)| {
                    if quoted_post_ids.contains(&post_id) {
                        return false;
                    }
                    let answered_by_msg = post
                        .get("createdAt")
                        .and_then(Value::as_f64)
                        .is_some_and(|created_at| {
                            created_at.is_finite()
                                && created_at > 0.0
                                && (last_user_message_at as f64) > created_at
                        });
                    !answered_by_msg
                })
            {
                let detail = latest_mention
                    .get("body")
                    .and_then(Value::as_str)
                    .and_then(|body| single_line_excerpt(body, ATTENTION_DETAIL_MAX_CHARS));
                let updated_at = json_timestamp_ms(latest_mention.get("createdAt"));
                return Some(BoardAttention {
                    rank: 1,
                    badge: "公告板 @你",
                    tone: "warning",
                    detail,
                    updated_at,
                });
            }
        }
    }

    let sleeping_tasks: Vec<&Value> = slices
        .tasks
        .iter()
        .filter_map(|&(_, task)| is_sleeping_for_user_task(task).then_some(task))
        .collect();
    if let Some(&sleeping) = sleeping_tasks.first() {
        let reason = sleeping
            .get("view")
            .and_then(|v| v.get("sleep"))
            .and_then(|s| s.get("reason"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let detail = match reason {
            Some(text) => single_line_excerpt(text, ATTENTION_DETAIL_MAX_CHARS),
            None => {
                let title = task_title(sleeping);
                single_line_excerpt(&title, ATTENTION_DETAIL_MAX_CHARS)
            }
        };
        let updated_at = extract_sleeping_attention_timestamp(&sleeping_tasks, slices);
        return Some(BoardAttention {
            rank: 1,
            badge: "等待你回应",
            tone: "warning",
            detail,
            updated_at,
        });
    }

    None
}

fn extract_attention_error_summary(
    req: &Value,
    req_tasks: &[(usize, &Value)],
    req_timeline: &[&Value],
) -> Option<String> {
    if let Some(err) = req
        .get("error")
        .and_then(Value::as_str)
        .and_then(first_valid_error_line)
    {
        return Some(err);
    }

    struct FailedTask<'a> {
        time: f64,
        ordinal: f64,
        index: usize,
        task: &'a Value,
    }

    let mut failed_tasks: Vec<FailedTask<'_>> = req_tasks
        .iter()
        .filter_map(|&(index, task)| {
            if !is_js_truthy(task.get("enabled")) {
                return None;
            }
            if !matches!(
                task.get("state").and_then(Value::as_str),
                Some("failed" | "resume_failed")
            ) {
                return None;
            }
            let view = task.get("view");
            let ended_at = json_number_or_zero(view.and_then(|v| v.get("endedAt")));
            let started_at = json_number_or_zero(view.and_then(|v| v.get("startedAt")));
            let time = ended_at.max(started_at);
            let ordinal = json_number_or_zero(task.get("ordinal"));
            Some(FailedTask {
                time,
                ordinal,
                index,
                task,
            })
        })
        .collect();

    if !failed_tasks.is_empty() {
        failed_tasks.sort_by(|a, b| {
            b.time
                .total_cmp(&a.time)
                .then_with(|| b.ordinal.total_cmp(&a.ordinal))
                .then_with(|| b.index.cmp(&a.index))
        });
        for item in &failed_tasks {
            if let Some(err) = item
                .task
                .get("error")
                .and_then(Value::as_str)
                .and_then(first_valid_error_line)
            {
                return Some(err);
            }
        }
    }

    for &row in req_timeline.iter().rev() {
        let Some(event) = row.get("event") else {
            continue;
        };
        if event.get("kind").and_then(Value::as_str) != Some("error") {
            continue;
        }
        if let Some(err) = event
            .get("error")
            .and_then(Value::as_str)
            .and_then(first_valid_error_line)
        {
            return Some(err);
        }
    }

    if !failed_tasks.is_empty() {
        return Some(format!("{} 项任务失败", failed_tasks.len()));
    }
    None
}

fn compute_repo_attention(snap: &Value) -> Vec<StoredAttentionEntry> {
    let Some(reqs) = snap.get("requirements").and_then(Value::as_array) else {
        return Vec::new();
    };
    if reqs.is_empty() {
        return Vec::new();
    }
    let tasks = snap
        .get("tasks")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let board_posts = snap
        .get("boardPosts")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let timeline = snap
        .get("timeline")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let messages = snap
        .get("messages")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);

    let mut tasks_by_req: HashMap<&str, Vec<(usize, &Value)>> = HashMap::new();
    for (index, task) in tasks.iter().enumerate() {
        if let Some(rid) = task.get("requirement").and_then(Value::as_str) {
            tasks_by_req.entry(rid).or_default().push((index, task));
        }
    }
    let mut posts_by_req: HashMap<&str, Vec<&Value>> = HashMap::new();
    for post in board_posts {
        if let Some(rid) = post.get("requirement").and_then(Value::as_str) {
            posts_by_req.entry(rid).or_default().push(post);
        }
    }
    let mut timeline_by_req: HashMap<&str, Vec<&Value>> = HashMap::new();
    for row in timeline {
        if let Some(rid) = row.get("requirement").and_then(Value::as_str) {
            timeline_by_req.entry(rid).or_default().push(row);
        }
    }
    let mut messages_by_req: HashMap<&str, Vec<&Value>> = HashMap::new();
    for msg in messages {
        if let Some(rid) = msg.get("requirement").and_then(Value::as_str) {
            messages_by_req.entry(rid).or_default().push(msg);
        }
    }

    let mut out = Vec::new();
    for req in reqs {
        let req_id = req.get("id").and_then(Value::as_str).unwrap_or("");
        let slices = SessionAttentionSlices {
            tasks: tasks_by_req.get(req_id).map_or(&[][..], Vec::as_slice),
            posts: posts_by_req.get(req_id).map_or(&[][..], Vec::as_slice),
            timeline: timeline_by_req.get(req_id).map_or(&[][..], Vec::as_slice),
            messages: messages_by_req.get(req_id).map_or(&[][..], Vec::as_slice),
        };
        let base = classify_attention(req);

        let chosen = match base {
            Some((0, badge, tone)) => {
                let detail = extract_attention_error_summary(req, slices.tasks, slices.timeline);
                let primary_ts = extract_error_attention_timestamp(&slices);
                Some((0u8, badge, tone, detail, primary_ts))
            }
            Some((1, badge, tone)) => {
                if let Some(wd) = compute_watchdog_attention(req, slices.posts) {
                    Some((wd.rank, wd.badge, wd.tone, wd.detail, wd.updated_at))
                } else {
                    let detail = extract_question_detail(req);
                    let primary_ts = extract_question_or_plan_timestamp(&slices);
                    Some((1u8, badge, tone, detail, primary_ts))
                }
            }
            other => {
                if let Some(board) = compute_board_attention(req, &slices) {
                    Some((
                        board.rank,
                        board.badge,
                        board.tone,
                        board.detail,
                        board.updated_at,
                    ))
                } else {
                    other.map(|(rank, badge, tone)| {
                        let primary_ts = match rank {
                            2 => extract_question_or_plan_timestamp(&slices),
                            3 => extract_artifact_ready_timestamp(req, &slices),
                            _ => None,
                        };
                        (rank, badge, tone, None, primary_ts)
                    })
                }
            }
        };

        if let Some((rank, badge, tone, detail, primary_ts)) = chosen {
            let updated_at = primary_ts.unwrap_or_else(|| session_fallback_timestamp_ms(&slices));
            let title = req
                .get("goal")
                .and_then(Value::as_str)
                .map(|s| s.trim_matches(is_js_whitespace))
                .filter(|s| !s.is_empty())
                .unwrap_or("未命名会话");
            out.push(StoredAttentionEntry {
                rank,
                requirement_id: req_id.to_owned(),
                title: title.to_owned(),
                badge,
                tone,
                detail,
                updated_at,
            });
        }
    }
    out
}

fn classify_attention(req: &Value) -> Option<(u8, &'static str, &'static str)> {
    if is_requirement_handed_off(req) {
        return None;
    }
    if let Some(q) = req.get("question")
        && q.is_object()
        && !is_js_truthy(q.get("mergeCandidate"))
    {
        return Some((1, "待回答", "warning"));
    }
    let state = req.get("state").and_then(Value::as_str).unwrap_or("");
    if state == "ready" {
        return Some((2, "待确认计划", "warning"));
    }
    if state == "artifact_ready" {
        return Some((3, "待审查合并", "success"));
    }
    if matches!(
        state,
        "failed" | "inspect" | "integration_conflict" | "delivery_interrupted"
    ) {
        return Some((0, "需处理", "danger"));
    }
    None
}

fn build_repo_summary(pc_id: &str, root: &str, snap: &Value) -> RepoSnapshotSummary {
    let seq = snap.get("seq").and_then(json_i64_id).unwrap_or(0);
    let state_hash = snap
        .get("stateHash")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let branch = snap
        .get("repo")
        .and_then(|repo| repo.get("branch"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let reqs = snap
        .get("requirements")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let mut active_count = 0usize;
    let mut running_count = 0usize;
    let mut summaries = Vec::with_capacity(reqs.len());
    for req in reqs {
        let id = req
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let goal = req
            .get("goal")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let state = req
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let execution_state = req
            .get("executionState")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if is_requirement_active(&state) {
            active_count += 1;
            running_count += 1;
        } else if execution_state
            .as_deref()
            .is_some_and(is_requirement_active)
        {
            running_count += 1;
        }
        let handed_off = is_requirement_handed_off(req);
        let has_question = req
            .get("question")
            .is_some_and(|q| q.is_object() && !is_js_truthy(q.get("mergeCandidate")));
        let candidate = req
            .get("candidate")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let review_status = req
            .get("candidateReview")
            .and_then(|cr| cr.get("status"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        summaries.push(RequirementSummary {
            id,
            goal,
            state,
            execution_state,
            handed_off,
            has_question,
            candidate,
            review_status,
        });
    }
    let latest_requirement_id = summaries.last().map(|r| r.id.clone());
    RepoSnapshotSummary {
        pc_id: pc_id.to_owned(),
        root: root.to_owned(),
        repo_name: repo_basename(root).to_owned(),
        branch,
        seq,
        state_hash,
        requirement_count: summaries.len(),
        active_count,
        running_count,
        latest_requirement_id,
        requirements: summaries,
    }
}

fn lightweight_task_row(task: &Value) -> Value {
    let mut out = Map::new();
    for key in [
        "id",
        "requirement",
        "plan_key",
        "enabled",
        "ordinal",
        "state",
        "artifact",
        "dir",
    ] {
        if let Some(val) = task.get(key) {
            out.insert(key.to_owned(), val.clone());
        }
    }
    out.entry("definition".to_owned())
        .or_insert_with(|| json!("{}"));
    out.entry("stage".to_owned())
        .or_insert_with(|| Value::String(String::new()));
    out.entry("current_attempt".to_owned())
        .or_insert(Value::Null);
    out.entry("error".to_owned()).or_insert(Value::Null);
    Value::Object(out)
}

fn filter_by_requirement(list: Option<&Value>, requirement_id: &str) -> Vec<Value> {
    if requirement_id.is_empty() {
        return Vec::new();
    }
    list.and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("requirement").and_then(Value::as_str) == Some(requirement_id)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn snapshot_message_cursor(snapshot: &Value) -> Option<i64> {
    let messages = snapshot
        .get("messages")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    message_cursor(messages)
}

fn snapshot_numeric_cursor(snapshot: &Value, field: &str) -> i64 {
    let items = snapshot
        .get(field)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    max_numeric_id(items)
}

fn snapshot_timeline_cursor(snapshot: &Value) -> i64 {
    snapshot_numeric_cursor(snapshot, "timeline")
}

fn snapshot_board_post_cursor(snapshot: &Value) -> i64 {
    snapshot_numeric_cursor(snapshot, "boardPosts")
}

fn coalesce_field(
    resp: &mut Map<String, Value>,
    prev: &mut Map<String, Value>,
    key: &str,
) -> Option<Value> {
    match resp.remove(key) {
        Some(v) if !v.is_null() => Some(v),
        _ => prev.remove(key),
    }
}

fn extract_requirement_ids(reqs: &Value) -> Option<HashSet<String>> {
    let arr = reqs.as_array()?;
    Some(
        arr.iter()
            .filter_map(|req| req.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect(),
    )
}

fn requirement_is_live(item: &Value, live_reqs: Option<&HashSet<String>>) -> bool {
    let Some(live) = live_reqs else {
        return true;
    };
    item.get("requirement")
        .and_then(Value::as_str)
        .is_some_and(|req| live.contains(req))
}

fn json_i64_id(value: &Value) -> Option<i64> {
    let Value::Number(num) = value else {
        return None;
    };
    if let Some(i) = num.as_i64() {
        return Some(i);
    }
    if let Some(u) = num.as_u64() {
        return i64::try_from(u).ok();
    }
    let f = num.as_f64()?;
    if f.is_finite() && f.fract() == 0.0 && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&f) {
        return Some(f as i64);
    }
    None
}

fn id_key(value: Option<&Value>) -> Option<IdKey> {
    match value? {
        Value::Null => None,
        Value::Number(num) => {
            if let Some(i) = json_i64_id(value?) {
                Some(IdKey::Int(i))
            } else if let Some(u) = num.as_u64() {
                Some(IdKey::Uint(u))
            } else {
                num.as_f64().map(|f| IdKey::FloatBits(f.to_bits()))
            }
        }
        Value::String(s) => Some(IdKey::Str(s.clone())),
        _ => None,
    }
}

fn same_task_delivery(a: &Value, b: &Value) -> bool {
    a.get("targetTaskId") == b.get("targetTaskId")
        && a.get("deliveryStatus") == b.get("deliveryStatus")
        && a.get("correction") == b.get("correction")
}

fn same_analysis_steps(a: Option<&Value>, b: Option<&Value>) -> bool {
    if a == b {
        return true;
    }
    let (Some(Value::Array(xs)), Some(Value::Array(ys))) = (a, b) else {
        return false;
    };
    xs.len() == ys.len()
        && xs.iter().zip(ys).all(|(x, y)| {
            x == y
                || (x.get("kind") == y.get("kind")
                    && x.get("label") == y.get("label")
                    && x.get("command") == y.get("command")
                    && x.get("running") == y.get("running")
                    && x.get("error") == y.get("error"))
        })
}

fn same_parsed_attachments(a: Option<&Value>, b: Option<&Value>) -> bool {
    if a == b {
        return true;
    }
    let (Some(Value::Array(xs)), Some(Value::Array(ys))) = (a, b) else {
        return false;
    };
    xs.len() == ys.len()
        && xs.iter().zip(ys).all(|(x, y)| {
            x == y
                || (x.get("name") == y.get("name")
                    && x.get("path") == y.get("path")
                    && x.get("mime") == y.get("mime")
                    && x.get("bytes") == y.get("bytes"))
        })
}

fn same_discussion_for_delta(a: Option<&Value>, b: Option<&Value>) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (None | Some(Value::Null), None | Some(Value::Null)) => true,
        (Some(Value::Object(oa)), Some(Value::Object(ob))) => {
            oa.get("status") == ob.get("status")
                && oa.get("summary") == ob.get("summary")
                && oa.get("confirmedItems") == ob.get("confirmedItems")
                && oa.get("question") == ob.get("question")
                && is_js_truthy(oa.get("started")) == is_js_truthy(ob.get("started"))
        }
        _ => false,
    }
}

fn is_js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn make_req(id: &str, goal: &str, state: &str) -> Value {
        json!({
            "id": id,
            "rev": 1,
            "goal": goal,
            "state": state,
            "plan": null,
            "error": null,
            "question": null,
            "base": "base",
            "branch": "main",
            "candidate": null,
            "dir": null
        })
    }

    fn make_snapshot(root: &str, seq: i64, reqs: Value, msgs: Value, timeline: Value) -> Value {
        json!({
            "seq": seq,
            "stateHash": format!("h{seq}"),
            "repo": { "root": root, "branch": "main", "head": "base", "changes": [] },
            "project": { "root": root },
            "spaces": [],
            "requirements": reqs,
            "tasks": [],
            "messages": msgs,
            "timeline": timeline
        })
    }

    #[test]
    fn apply_snapshot_handles_unchanged_delta_inplace_updates_attachments_and_pruning() {
        let root = "D:/repo";
        let base = make_snapshot(
            root,
            1,
            json!([
                make_req("r1", "需求一", "planning"),
                make_req("r2", "需求二", "ready")
            ]),
            json!([
                {
                    "id": 1,
                    "requirement": "r1",
                    "role": "user",
                    "content": "问题一",
                    "attachments": "[]",
                    "parsedAttachments": [],
                    "createdAt": 1000,
                    "analysisState": "queued",
                    "analysisDurationMs": null
                },
                {
                    "id": 2,
                    "requirement": "r2",
                    "role": "lead",
                    "content": "旧需求回复",
                    "attachments": "[]"
                }
            ]),
            json!([
                {"id": 10, "requirement": "r1", "task": null, "attempt": null, "at": 1, "event": {"kind": "step"}},
                {"id": 11, "requirement": "r2", "task": null, "attempt": null, "at": 2, "event": {"kind": "step"}}
            ]),
        );

        // Delta/unchanged without a base is ignored.
        assert_eq!(
            apply_repo_snapshot_response(None, json!({"seq": 1, "unchanged": true})).kind,
            SnapshotMergeKind::Ignored
        );
        assert_eq!(
            apply_repo_snapshot_response(None, json!({"seq": 1, "delta": true})).kind,
            SnapshotMergeKind::Ignored
        );

        // Exact unchanged response keeps snapshot untouched.
        let unchanged = apply_repo_snapshot_response(
            Some(base.clone()),
            json!({"seq": 1, "unchanged": true, "stateHash": "h1"}),
        );
        assert_eq!(unchanged.kind, SnapshotMergeKind::Unchanged);
        assert!(!unchanged.messages_changed);
        assert_eq!(unchanged.cursor, Some(2));
        assert_eq!(unchanged.after_timeline, 11);

        // Newer seq on unchanged advances seq and stateHash without changing messages.
        let bumped = apply_repo_snapshot_response(
            Some(base.clone()),
            json!({"seq": 2, "unchanged": true, "stateHash": "h2"}),
        );
        assert_eq!(bumped.kind, SnapshotMergeKind::Updated);
        assert!(!bumped.messages_changed);
        assert_eq!(bumped.snapshot.as_ref().unwrap()["seq"], 2);
        assert_eq!(bumped.snapshot.as_ref().unwrap()["stateHash"], "h2");

        // Identical delta message produces no message mutation.
        let noop_delta = apply_repo_snapshot_response(
            bumped.snapshot.clone(),
            json!({
                "delta": true,
                "seq": 3,
                "messages": [base["messages"][0].clone()]
            }),
        );
        assert_eq!(noop_delta.kind, SnapshotMergeKind::Updated);
        assert!(!noop_delta.messages_changed);
        assert!(!noop_delta.can_track_delta);
        assert!(noop_delta.updated.is_empty());

        // In-place message updates + attachment change + out-of-order appends + intra-delta update.
        let mixed = apply_repo_snapshot_response(
            noop_delta.snapshot.clone(),
            json!({
                "delta": true,
                "seq": 4,
                "messages": [
                    {"id": 5, "requirement": "r1", "role": "lead", "content": "五", "attachments": "[]"},
                    {"id": 4, "requirement": "r1", "role": "lead", "content": "四", "attachments": "[]"},
                    {"id": 5, "requirement": "r1", "role": "lead", "content": "五", "attachments": "[]", "analysisDurationMs": 100},
                    {
                        "id": 1,
                        "requirement": "r1",
                        "role": "user",
                        "content": "问题一",
                        "attachments": "[{\"name\":\"a.txt\",\"path\":\"a.txt\"}]",
                        "parsedAttachments": [{"name": "a.txt", "path": "a.txt"}],
                        "createdAt": 1500,
                        "analysisState": "running"
                    }
                ],
                "timeline": [
                    {"id": 10, "requirement": "r1", "task": null, "attempt": null, "at": 1, "event": {"kind": "step"}},
                    {"id": 12, "requirement": "r1", "task": null, "attempt": null, "at": 3, "event": {"kind": "step"}},
                    {"id": 12, "requirement": "r1", "task": null, "attempt": null, "at": 3, "event": {"kind": "step"}}
                ]
            }),
        );
        assert_eq!(mixed.kind, SnapshotMergeKind::Updated);
        assert!(mixed.messages_changed);
        assert!(mixed.can_track_delta);
        assert_eq!(mixed.updated, vec![0]);
        assert_eq!(mixed.attachments_changed, vec![0]);
        assert_eq!(mixed.cursor, Some(5));
        assert!(mixed.timeline_changed);
        assert_eq!(mixed.after_timeline, 12);
        let snap4 = mixed.snapshot.unwrap();
        let msg_ids: Vec<i64> = snap4["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_i64().unwrap())
            .collect();
        assert_eq!(msg_ids, vec![1, 2, 5, 4]);
        assert_eq!(snap4["messages"][0]["analysisState"], "running");
        assert_eq!(snap4["messages"][2]["analysisDurationMs"], 100);
        let tl_ids: Vec<i64> = snap4["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_i64().unwrap())
            .collect();
        assert_eq!(tl_ids, vec![10, 11, 12]);

        // Stale seq delta is ignored as Unchanged.
        let stale = apply_repo_snapshot_response(
            Some(snap4.clone()),
            json!({"delta": true, "seq": 2, "requirements": []}),
        );
        assert_eq!(stale.kind, SnapshotMergeKind::Unchanged);

        // Pruning removed requirement drops its messages and timeline and disables delta tracking.
        let pruned = apply_repo_snapshot_response(
            Some(snap4),
            json!({
                "delta": true,
                "seq": 5,
                "requirements": [make_req("r1", "需求一", "artifact_ready")],
                "messages": [
                    {"id": 6, "requirement": "r2", "role": "lead", "content": "已删需求", "attachments": "[]"},
                    {"id": 7, "requirement": "r1", "role": "lead", "content": "完成", "attachments": "[]"}
                ],
                "timeline": [
                    {"id": 13, "requirement": "r2", "task": null, "attempt": null, "at": 4, "event": {"kind": "step"}},
                    {"id": 14, "requirement": "r1", "task": null, "attempt": null, "at": 5, "event": {"kind": "step"}}
                ]
            }),
        );
        assert_eq!(pruned.kind, SnapshotMergeKind::Updated);
        assert!(pruned.messages_changed);
        assert!(!pruned.can_track_delta);
        assert_eq!(pruned.cursor, Some(7));
        assert_eq!(pruned.after_timeline, 14);
        let snap5 = pruned.snapshot.unwrap();
        let kept_msgs: Vec<i64> = snap5["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_i64().unwrap())
            .collect();
        assert_eq!(kept_msgs, vec![1, 5, 4, 7]);
        let kept_tl: Vec<i64> = snap5["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_i64().unwrap())
            .collect();
        assert_eq!(kept_tl, vec![10, 12, 14]);
    }

    fn make_board_post(id: i64, req: &str, kind: &str, body: &str, pinned: bool) -> Value {
        json!({
            "id": id,
            "requirement": req,
            "rev": 1,
            "authorKind": "coordinator",
            "authorTaskId": null,
            "authorKey": "coordinator",
            "kind": kind,
            "body": body,
            "mentions": [],
            "replyTo": null,
            "supersedes": null,
            "pinned": pinned,
            "createdAt": 1_700_000_000_000_i64 + id
        })
    }

    #[test]
    fn board_posts_delta_merge_pruning_compact_and_federation_store() {
        assert_eq!(board_post_cursor(&[]), 0);
        assert_eq!(
            board_post_cursor(&[
                json!({"id": 7}),
                json!({"id": "non-numeric"}),
                json!({"id": 15}),
                json!({"id": 11}),
            ]),
            15
        );

        let root = "D:/repo-board";
        let mut base = make_snapshot(
            root,
            1,
            json!([
                make_req("r1", "会话一", "running"),
                make_req("r2", "会话二", "running")
            ]),
            json!([]),
            json!([]),
        );
        base["boardPosts"] = json!([
            make_board_post(10, "r1", "contract", "契约 v1", false),
            make_board_post(11, "r2", "handoff", "旧会话交接", false)
        ]);

        // Full snapshot computes after_board_post and marks board_posts_changed.
        let initial = apply_repo_snapshot_response(None, base.clone());
        assert_eq!(initial.kind, SnapshotMergeKind::Updated);
        assert!(initial.board_posts_changed);
        assert_eq!(initial.after_board_post, 11);

        // Unchanged response preserves boardPosts and after_board_post.
        let unchanged = apply_repo_snapshot_response(
            initial.snapshot.clone(),
            json!({"seq": 1, "unchanged": true, "stateHash": "h1"}),
        );
        assert_eq!(unchanged.kind, SnapshotMergeKind::Unchanged);
        assert!(!unchanged.board_posts_changed);
        assert_eq!(unchanged.after_board_post, 11);

        // Compact delta without boardPosts field preserves prior boardPosts without marking changed.
        let compact_noop = apply_repo_snapshot_response(
            initial.snapshot.clone(),
            json!({"delta": true, "seq": 2, "messages": [], "timeline": []}),
        );
        assert_eq!(compact_noop.kind, SnapshotMergeKind::Updated);
        assert!(!compact_noop.board_posts_changed);
        assert_eq!(compact_noop.after_board_post, 11);
        assert_eq!(
            compact_noop.snapshot.as_ref().unwrap()["boardPosts"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Identical duplicate post in delta is a no-op; updated field updates in place; new ID appends.
        let dup_only = apply_repo_snapshot_response(
            compact_noop.snapshot.clone(),
            json!({
                "delta": true,
                "seq": 3,
                "boardPosts": [make_board_post(10, "r1", "contract", "契约 v1", false)]
            }),
        );
        assert!(!dup_only.board_posts_changed);
        assert_eq!(dup_only.after_board_post, 11);

        let updated_and_appended = apply_repo_snapshot_response(
            dup_only.snapshot.clone(),
            json!({
                "delta": true,
                "seq": 4,
                "boardPosts": [
                    make_board_post(10, "r1", "contract", "契约 v1", true),
                    make_board_post(12, "r1", "decision", "接口定稿", false)
                ]
            }),
        );
        assert!(updated_and_appended.board_posts_changed);
        assert_eq!(updated_and_appended.after_board_post, 12);
        let snap4 = updated_and_appended.snapshot.unwrap();
        assert_eq!(snap4["boardPosts"][0]["pinned"], json!(true));
        let ids4: Vec<i64> = snap4["boardPosts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids4, vec![10, 11, 12]);

        // Pruning removed requirement drops its existing and incoming boardPosts.
        let pruned = apply_repo_snapshot_response(
            Some(snap4),
            json!({
                "delta": true,
                "seq": 5,
                "requirements": [make_req("r1", "会话一", "running")],
                "boardPosts": [
                    make_board_post(13, "r2", "status", "已删会话帖", false),
                    make_board_post(14, "r1", "handoff", "r1 交接", false)
                ]
            }),
        );
        assert!(pruned.board_posts_changed);
        assert_eq!(pruned.after_board_post, 14);
        let snap5 = pruned.snapshot.unwrap();
        let ids5: Vec<i64> = snap5["boardPosts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids5, vec![10, 12, 14]);

        // Compact base snapshot lacking boardPosts initializes cleanly on delta.
        let compact_base = make_snapshot(
            root,
            1,
            json!([make_req("r1", "紧凑基线", "running")]),
            json!([]),
            json!([]),
        );
        let compact_delta = apply_repo_snapshot_response(
            Some(compact_base),
            json!({
                "delta": true,
                "seq": 2,
                "boardPosts": [make_board_post(20, "r1", "contract", "首次增量", true)]
            }),
        );
        assert!(compact_delta.board_posts_changed);
        assert_eq!(compact_delta.after_board_post, 20);
        assert_eq!(
            compact_delta.snapshot.as_ref().unwrap()["boardPosts"][0]["id"],
            20
        );

        // FederationSnapshotStore tracks afterBoardPost, filters active_session_slice, and strips lightweight_snapshot.
        let mut store = FederationSnapshotStore::new();
        let ing1 = store.ingest_response("local", root, base);
        assert_eq!(ing1.kind, SnapshotMergeKind::Updated);
        assert!(ing1.board_posts_changed);
        assert_eq!(ing1.after_board_post, 11);
        assert_eq!(store.cursor("local", root).unwrap().after_board_post, 11);

        let ing2 = store.ingest_response(
            "local",
            root,
            json!({
                "delta": true,
                "seq": 2,
                "boardPosts": [make_board_post(15, "r1", "handoff", "增量交接", false)]
            }),
        );
        assert!(ing2.board_posts_changed);
        assert_eq!(ing2.after_board_post, 15);
        assert_eq!(store.cursor("local", root).unwrap().after_board_post, 15);

        let slice_r1 = store.active_session_slice("local", root, "r1").unwrap();
        assert_eq!(slice_r1.after_board_post, 15);
        let slice_r1_ids: Vec<i64> = slice_r1
            .board_posts
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        assert_eq!(slice_r1_ids, vec![10, 15]);

        let slice_r2 = store.active_session_slice("local", root, "r2").unwrap();
        assert_eq!(slice_r2.after_board_post, 15);
        assert_eq!(slice_r2.board_posts.len(), 1);
        assert_eq!(slice_r2.board_posts[0]["id"], 11);

        let light = store.lightweight_snapshot("local", root).unwrap();
        assert_eq!(light["boardPosts"], json!([]));
        assert_eq!(
            store.snapshot("local", root).unwrap()["boardPosts"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }
}
