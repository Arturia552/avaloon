use super::{
    BOARD_POST_ITEM_MAX_CHARS, COORDINATOR_VERIFICATION_ITEM_MAX_CHARS, CoordinatorMode,
    CoordinatorPrompt, CoordinatorScene, HISTORY_MESSAGE_MAX_CHARS, LATEST_LEAD_MESSAGE_MAX_CHARS,
    PLAN_TASKS_TOTAL_CHARS, VERIFICATION_LOG_MAX_CHARS, budget_discussion, budget_history,
    budget_plan, budget_question, budget_task, budget_tasks, cap_field, coordinator_system_digest,
    is_non_user_message, truncate_head_tail_counted, truncate_verification_log,
    truncate_verification_logs,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

type Fields = BTreeMap<String, String>;

const BOARD_CONTEXT_MAX_CHARS: usize = 8_000;
const BOARD_ESCALATION_CONTEXT_MAX_CHARS: usize = 12_000;
const REPO_MEMORY_CONTEXT_MAX_CHARS: usize = crate::repo::memory::DEFAULT_CONTEXT_MAX_CHARS;
const REPO_MEMORY_REVIEW_CONTEXT_MAX_CHARS: usize = 3_000;
const REPO_MEMORY_ESCALATION_CONTEXT_MAX_CHARS: usize = 4_000;
const OBSERVATIONS_CONTEXT_MAX_CHARS: usize = 4_000;
const CANVASES_CONTEXT_MAX_ITEMS: usize = 16;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoardSnapshot {
    latest_post_id: i64,
    contracts: BTreeMap<i64, String>,
    blockers: BTreeMap<i64, String>,
    posts: BTreeMap<i64, String>,
    sleeping: BTreeMap<String, String>,
}

impl BoardSnapshot {
    fn is_empty(&self) -> bool {
        self.latest_post_id == 0
            && self.contracts.is_empty()
            && self.blockers.is_empty()
            && self.posts.is_empty()
            && self.sleeping.is_empty()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RepoMemorySnapshot {
    items: BTreeMap<String, String>,
    total_matching: usize,
    omitted_count: usize,
}

impl RepoMemorySnapshot {
    fn is_empty(&self) -> bool {
        self.items.is_empty() && self.total_matching == 0 && self.omitted_count == 0
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContextSnapshot {
    session: Fields,
    tasks: BTreeMap<String, Fields>,
    target: Option<String>,
    messages: BTreeMap<i64, usize>,
    verification: BTreeMap<i64, String>,
    board: BoardSnapshot,
    #[serde(default)]
    repo_memory: RepoMemorySnapshot,
    #[serde(default)]
    canvases: BTreeMap<String, String>,
    #[serde(default)]
    session_capsule: String,
    #[serde(default)]
    session_capsule_version: i64,
    #[serde(default)]
    observations: BTreeMap<i64, String>,
    #[serde(default)]
    pub(crate) system_digest: String,
    #[serde(default)]
    pub(crate) schema_digest: String,
    discussion: String,
    handoff: String,
}

impl ContextSnapshot {
    #[must_use]
    pub(crate) fn max_message_id(&self) -> i64 {
        self.messages.keys().next_back().copied().unwrap_or(0).max(0)
    }

    #[must_use]
    pub(crate) fn board_latest_post_id(&self) -> i64 {
        self.board.latest_post_id
    }

    #[must_use]
    pub(crate) fn max_verification_id(&self) -> i64 {
        self.verification.keys().next_back().copied().unwrap_or(0)
    }

    #[must_use]
    pub(crate) fn session_capsule_version(&self) -> i64 {
        self.session_capsule_version
    }

    #[must_use]
    pub(crate) fn seen_observation_ids(&self) -> Vec<i64> {
        self.observations.keys().copied().collect()
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ContextWindow {
    pub size: u64,
    pub used: u64,
}

impl ContextWindow {
    /// Returns whether adding `current_chars` reaches the 75% proactive thread rebuild threshold.
    #[must_use]
    pub(crate) fn should_rebuild(self, current_chars: u64) -> bool {
        if self.size == 0 {
            return false;
        }
        let threshold = ((u128::from(self.size) * 3) / 4) as u64;
        self.used.saturating_add(current_chars) >= threshold
    }

    /// Returns whether the live hot thread still has headroom (`used < 92%` of `size`) for a
    /// prefixed-handoff capsule extraction turn before rebuilding.
    #[must_use]
    pub(crate) fn allows_hot_capsule_extract(self) -> bool {
        if self.size == 0 {
            return false;
        }
        let ceiling = ((u128::from(self.size) * 92) / 100) as u64;
        self.used < ceiling
    }
}

#[derive(Debug)]
pub(crate) struct ModelContext {
    pub payload: Value,
    pub handoff: String,
    pub snapshot: ContextSnapshot,
    pub rebuild: bool,
    pub slim_resume: bool,
}

impl ModelContext {
    pub(crate) fn lengths(&self) -> BTreeMap<String, usize> {
        section_lengths(&self.payload, &self.handoff)
    }

    pub(crate) fn sync_mode(&self) -> &'static str {
        if self.payload["incremental"] == true {
            "incremental"
        } else {
            "full"
        }
    }
}

struct Budget {
    history: usize,
    tasks: usize,
    target: usize,
    plan: usize,
    discussion: usize,
    verification: usize,
    board: usize,
    repo_memory: usize,
    capsule: usize,
    observations: usize,
    handoff: usize,
}

impl Budget {
    fn new(input: &CoordinatorPrompt<'_>, available: usize) -> Self {
        let targeted = input.context["targetTask"].is_object();
        let review = input.mode == CoordinatorMode::ReviewFindings;
        let escalation = input.mode == CoordinatorMode::BoardEscalation;
        let planning = input.mode == CoordinatorMode::PlanFromDiscussion || input.grill_active;
        let share = |percent: usize| available * percent / 100;
        Self {
            history: if review {
                0
            } else if escalation {
                share(10)
            } else {
                share(if targeted { 12 } else { 20 })
            },
            tasks: share(if planning {
                18
            } else if targeted {
                24
            } else if escalation {
                26
            } else {
                32
            }),
            target: share(6).clamp(256, 3_000),
            plan: share(if planning { 18 } else { 10 }).clamp(256, PLAN_TASKS_TOTAL_CHARS),
            discussion: share(if planning { 32 } else { 12 }).max(700),
            verification: share(if review { 22 } else { 8 }),
            board: if escalation {
                share(32).clamp(1_000, BOARD_ESCALATION_CONTEXT_MAX_CHARS)
            } else if review {
                share(10).clamp(512, 4_000)
            } else {
                share(16).clamp(512, BOARD_CONTEXT_MAX_CHARS)
            },
            repo_memory: if review {
                share(8).clamp(512, REPO_MEMORY_REVIEW_CONTEXT_MAX_CHARS)
            } else if escalation {
                share(10).clamp(512, REPO_MEMORY_ESCALATION_CONTEXT_MAX_CHARS)
            } else {
                share(15).clamp(512, REPO_MEMORY_CONTEXT_MAX_CHARS)
            },
            capsule: if available <= 12_000 {
                crate::repo::capsule::COMPACT_CAPSULE_MAX_CHARS
            } else {
                share(25).clamp(
                    crate::repo::capsule::COMPACT_CAPSULE_MAX_CHARS,
                    crate::repo::capsule::NORMAL_CAPSULE_MAX_CHARS,
                )
            },
            observations: share(12).clamp(600, OBSERVATIONS_CONTEXT_MAX_CHARS),
            handoff: share(6).min(super::HANDOFF_MAX_CHARS),
        }
    }
}

fn chars(value: &Value) -> usize {
    value.to_string().chars().count()
}

fn digest(value: &Value) -> String {
    crate::state::json_hash(value).expect("JSON context is serializable")
}

fn project_fields(value: &mut Value, previous: &Fields, send_all: bool) {
    let Some(fields) = value.as_object_mut() else {
        return;
    };
    for key in previous.keys() {
        fields.entry(key).or_insert(Value::Null);
    }
    if !send_all {
        fields.retain(|key, value| previous.get(key).is_none_or(|old| *old != digest(value)));
    }
}

fn record_fields(value: &Value, sent: &mut Fields) {
    if let Some(fields) = value.as_object() {
        for (key, value) in fields {
            sent.insert(key.clone(), digest(value));
        }
    }
}

fn project_tasks(
    model: &mut Value,
    target: &Value,
    next: &mut ContextSnapshot,
    budget: &Budget,
    incremental: bool,
) {
    let target_id = target["id"].as_str().map(str::to_owned);
    let mut active = HashSet::new();
    if let Some(id) = &target_id {
        active.insert(id.clone());
        let target = &mut model["targetTask"];
        budget_task(target, budget.target);
        let sent = next.tasks.entry(id.clone()).or_default();
        project_fields(target, sent, next.target != target_id);
        target["id"] = json!(id);
        record_fields(target, sent);
    } else if next.target.is_some() {
        model["targetTask"] = Value::Null;
    } else if incremental && let Some(fields) = model.as_object_mut() {
        fields.remove("targetTask");
    }
    next.target = target_id;

    budget_tasks(model, target, budget.tasks, |task| {
        if task["enabled"] == 0 || task["enabled"] == false {
            return false;
        }
        let Some(id) = task["id"].as_str() else {
            return true;
        };
        if !active.insert(id.to_owned()) {
            return false;
        }
        if let Some((id, sent)) = next.tasks.get_key_value(id) {
            project_fields(task, sent, false);
            if task.as_object().is_some_and(serde_json::Map::is_empty) {
                return false;
            }
            task["id"] = json!(id);
        }
        true
    });
    let removed: Vec<_> = next
        .tasks
        .extract_if(.., |id, _| !active.contains(id))
        .map(|(id, _)| Value::String(id))
        .collect();
    if !removed.is_empty() {
        model["removedTaskIds"] = Value::Array(removed);
    }
    // Only the patches that survived ranking advance the confirmed field hashes.
    for task in model["tasks"].as_array().into_iter().flatten() {
        if let Some(id) = task["id"].as_str() {
            record_fields(task, next.tasks.entry(id.to_owned()).or_default());
        }
    }
}

fn retain_prioritized(items: &mut Vec<Value>, mut remaining: usize) -> usize {
    let mut used = 0usize;
    items.retain(|item| {
        let cost = chars(item) + 1;
        if cost > remaining {
            return false;
        }
        remaining -= cost;
        used = used.saturating_add(cost);
        true
    });
    used
}

fn retain_latest(items: &mut Vec<Value>, mut remaining: usize) -> usize {
    let mut used = 0usize;
    items.reverse();
    items.retain(|item| {
        let cost = chars(item) + 1;
        if cost > remaining {
            return false;
        }
        remaining -= cost;
        used = used.saturating_add(cost);
        true
    });
    items.reverse();
    used
}

fn capsule_watermarks(payload: &Value) -> crate::repo::capsule::CapsuleWatermarks {
    let Some(wm) = payload
        .get("sessionCapsule")
        .and_then(|capsule| capsule.get("watermarks"))
    else {
        return crate::repo::capsule::CapsuleWatermarks::default();
    };
    crate::repo::capsule::CapsuleWatermarks {
        message_id: wm["messageId"].as_i64().unwrap_or(0),
        post_id: wm["postId"].as_i64().unwrap_or(0),
        timeline_id: wm["timelineId"].as_i64().unwrap_or(0),
    }
    .clamped()
}

fn cap_capsule_list(capsule: &mut Value, field: &str, max_count: usize, max_item_chars: usize) {
    let Some(Value::Array(items)) = capsule.get_mut(field) else {
        return;
    };
    items.truncate(max_count);
    for item in items.iter_mut() {
        if let Value::String(text) = item {
            let (clipped, _) = super::truncate_chars_counted(text, max_item_chars);
            if let std::borrow::Cow::Owned(clipped) = clipped {
                *text = clipped;
            }
        }
    }
}

fn pop_capsule_list_item(capsule: &mut Value, min_keep: usize) -> bool {
    for field in ["progress", "decisions", "openItems", "pitfalls", "constraints"] {
        if let Some(Value::Array(items)) = capsule.get_mut(field)
            && items.len() > min_keep
        {
            items.pop();
            return true;
        }
    }
    false
}

fn budget_session_capsule(capsule: &mut Value, max_chars: usize) {
    if chars(capsule) <= max_chars {
        return;
    }
    let compact = max_chars <= crate::repo::capsule::COMPACT_CAPSULE_MAX_CHARS;
    let (t1_goal, t1_item, t1_std, t1_minor) = if compact {
        (180, 140, 6, 5)
    } else {
        (300, 240, 12, 10)
    };
    cap_field(capsule, "goal", t1_goal);
    for (field, cap) in [
        ("decisions", t1_std),
        ("constraints", t1_std),
        ("progress", t1_std),
        ("pitfalls", t1_minor),
        ("openItems", t1_minor),
    ] {
        cap_capsule_list(capsule, field, cap, t1_item);
    }
    if chars(capsule) <= max_chars {
        return;
    }

    let (t2_goal, t2_item) = if compact { (120, 90) } else { (200, 140) };
    cap_field(capsule, "goal", t2_goal);
    for field in ["decisions", "constraints", "progress", "pitfalls", "openItems"] {
        cap_capsule_list(capsule, field, usize::MAX, t2_item);
    }
    while chars(capsule) > max_chars && pop_capsule_list_item(capsule, 1) {}
    if chars(capsule) <= max_chars {
        return;
    }

    for (goal_cap, item_cap) in [(100, 72), (64, 44)] {
        cap_field(capsule, "goal", goal_cap);
        for field in ["decisions", "constraints", "progress", "pitfalls", "openItems"] {
            cap_capsule_list(capsule, field, usize::MAX, item_cap);
        }
        while chars(capsule) > max_chars && pop_capsule_list_item(capsule, 0) {}
        if chars(capsule) <= max_chars {
            return;
        }
    }
}

fn project_session_capsule(
    model: &mut Value,
    next: &mut ContextSnapshot,
    budget: &Budget,
    incremental: bool,
) {
    let has_capsule = model.get("sessionCapsule").is_some_and(Value::is_object);
    if !has_capsule {
        if !next.session_capsule.is_empty() {
            if incremental {
                model["sessionCapsule"] = Value::Null;
            }
            next.session_capsule.clear();
        } else if incremental && let Some(fields) = model.as_object_mut() {
            fields.remove("sessionCapsule");
        }
        next.session_capsule_version = 0;
        return;
    }
    let capsule = model
        .get_mut("sessionCapsule")
        .expect("sessionCapsule object checked");
    budget_session_capsule(capsule, budget.capsule);
    let version = capsule["version"].as_i64().unwrap_or(0).max(0);
    let current_digest = digest(capsule);
    if incremental && next.session_capsule == current_digest {
        if let Some(fields) = model.as_object_mut() {
            fields.remove("sessionCapsule");
        }
    }
    next.session_capsule = current_digest;
    next.session_capsule_version = version;
}

fn observation_priority_rank(item: &Value) -> u8 {
    match item["priority"].as_str() {
        Some("high") => 0,
        Some("low") => 2,
        _ => 1,
    }
}

pub(crate) const INLINED_BOARD_BUCKETS: [&str; 3] = ["activeContracts", "blockers", "posts"];

pub(crate) fn is_inlined_board_post_observation(
    source_type: &str,
    source_ref: Option<&str>,
    inlined_post_ids: &HashSet<i64>,
) -> bool {
    !inlined_post_ids.is_empty()
        && source_type == "board_post"
        && source_ref
            .and_then(|r| r.strip_prefix("post:"))
            .and_then(|s| s.parse::<i64>().ok())
            .is_some_and(|id| inlined_post_ids.contains(&id))
}

fn observation_duplicates_inlined_board_post(
    item: &Value,
    inlined_post_ids: &HashSet<i64>,
) -> bool {
    item["sourceType"]
        .as_str()
        .is_some_and(|st| is_inlined_board_post_observation(st, item["sourceRef"].as_str(), inlined_post_ids))
}

fn project_observations(
    model: &mut Value,
    next: &mut ContextSnapshot,
    budget: &Budget,
    incremental: bool,
    inlined_post_ids: &HashSet<i64>,
) {
    let mut present = HashSet::new();
    let per_item = crate::repo::capsule::MAX_OBSERVATION_CHARS.min((budget.observations / 3).max(160));
    if let Some(Value::Array(items)) = model.get_mut("observations") {
        items.retain(|item| !observation_duplicates_inlined_board_post(item, inlined_post_ids));
        for item in items.iter_mut() {
            if let Some(id) = item["id"].as_i64() {
                present.insert(id);
            }
            cap_field(item, "content", per_item);
        }
        items.retain(|item| {
            item["id"]
                .as_i64()
                .and_then(|id| next.observations.get(&id))
                .is_none_or(|old| *old != digest(item))
        });
        let mut ranked: Vec<(usize, Value)> = std::mem::take(items).into_iter().enumerate().collect();
        ranked.sort_by(|(_, a), (_, b)| {
            observation_priority_rank(a)
                .cmp(&observation_priority_rank(b))
                .then_with(|| b["id"].as_i64().cmp(&a["id"].as_i64()))
        });
        let mut remaining = budget.observations;
        ranked.retain(|(_, item)| {
            let cost = chars(item) + 1;
            if cost > remaining {
                return false;
            }
            remaining -= cost;
            true
        });
        ranked.sort_unstable_by_key(|(idx, _)| *idx);
        items.extend(ranked.into_iter().map(|(_, item)| item));
        for item in items.iter() {
            if let Some(id) = item["id"].as_i64() {
                next.observations.insert(id, digest(item));
            }
        }
    }
    let removed: Vec<Value> = next
        .observations
        .extract_if(.., |id, _| !present.contains(id))
        .map(|(id, _)| json!(id))
        .collect();
    if incremental && !removed.is_empty() {
        model["removedObservationIds"] = Value::Array(removed);
    }
    if model
        .get("observations")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
        && let Some(fields) = model.as_object_mut()
    {
        fields.remove("observations");
    }
}

fn project_history(
    model: &mut Value,
    next: &mut ContextSnapshot,
    budget: &Budget,
    watermarks: crate::repo::capsule::CapsuleWatermarks,
    has_current_message: bool,
) {
    if let Some(Value::Array(messages)) = model.get_mut("messages") {
        let current = has_current_message.then(|| messages.pop()).flatten();
        if !has_current_message || current.is_some() {
            if watermarks.message_id > 0 {
                messages.retain(|m| {
                    m["id"]
                        .as_i64()
                        .is_none_or(|id| id > watermarks.message_id)
                });
            }
            // Messages are immutable. Temporary attachment paths can change on every invocation.
            let content_len = |m: &Value| m["content"].as_str().map_or(0, |s| s.chars().count());
            let per_item = HISTORY_MESSAGE_MAX_CHARS.min(budget.history / 2);
            let latest_lead_budget = LATEST_LEAD_MESSAGE_MAX_CHARS
                .min(budget.history * 3 / 4)
                .max(per_item);
            let latest_lead_id = messages
                .iter()
                .rev()
                .find(|m| is_non_user_message(m))
                .and_then(|m| m["id"].as_i64());
            messages.retain(|m| {
                let cap = if latest_lead_id.is_some_and(|id| m["id"].as_i64() == Some(id)) {
                    latest_lead_budget
                } else {
                    per_item
                };
                m["id"]
                    .as_i64()
                    .and_then(|id| next.messages.get(&id))
                    .is_none_or(|sent| *sent < content_len(m).min(cap))
            });
            let latest_lead = latest_lead_id
                .and_then(|id| messages.iter().rposition(|m| m["id"].as_i64() == Some(id)));
            let current_index = current.as_ref().map(|_| messages.len());
            if let Some(current) = current {
                messages.push(current);
            }
            budget_history(
                messages,
                current_index,
                latest_lead,
                per_item,
                latest_lead_budget,
                budget.history,
            );
            let current =
                current_index.map(|_| messages.pop().expect("the current message is retained"));
            retain_latest(messages, budget.history);
            if let Some(current) = current {
                messages.push(current);
            }
            for message in messages {
                if let Some(id) = message["id"].as_i64() {
                    next.messages.insert(id, content_len(message));
                }
            }
        }
    }
    if let Some(Value::Array(events)) = model.get_mut("verification") {
        if watermarks.timeline_id > 0 {
            events.retain(|event| {
                event["id"]
                    .as_i64()
                    .is_none_or(|id| id > watermarks.timeline_id)
            });
        }
        let per_item = COORDINATOR_VERIFICATION_ITEM_MAX_CHARS.min(budget.verification / 2);
        *events = truncate_verification_logs(events, per_item, usize::MAX);
        let field_cap = per_item / 4;
        events.retain_mut(|event| {
            for key in [
                "command",
                "failedCommand",
                "failedPhase",
                "firstFailedCase",
                "lastObservedState",
            ] {
                cap_field(event, key, field_cap);
            }
            event["id"]
                .as_i64()
                .and_then(|id| next.verification.get(&id))
                .is_none_or(|sent| *sent != digest(event))
        });
        retain_latest(events, budget.verification);
        for event in events {
            if let Some(id) = event["id"].as_i64() {
                next.verification.insert(id, digest(event));
            }
        }
    }
}

fn project_session(model: &mut Value, next: &mut ContextSnapshot, budget: &Budget) {
    if let Some(session) = model.get_mut("session") {
        cap_field(session, "goal", 1_000);
        if let Some(Value::String(error)) = session.get_mut("error") {
            *error = truncate_verification_log(error, VERIFICATION_LOG_MAX_CHARS.min(budget.plan));
        }
        cap_field(session, "plan", budget.plan);
        if let Some(question) = session.get_mut("question") {
            budget_question(question);
        }
        project_fields(session, &next.session, false);
        record_fields(session, &mut next.session);
    }
    if let Some(previous) = model.get_mut("previousDiscussion") {
        budget_discussion(previous, budget.discussion);
    }
    if let Some(fields) = model.as_object_mut() {
        if !next.discussion.is_empty() {
            fields.entry("previousDiscussion").or_insert(Value::Null);
        }
        if let Some(previous) = fields.get("previousDiscussion") {
            let discussion = digest(previous);
            if next.discussion == discussion {
                fields.remove("previousDiscussion");
            }
            next.discussion = discussion;
        }
    }
}

fn project_board_bucket(
    board: &mut Value,
    field: &str,
    sent: &mut BTreeMap<i64, String>,
    budget: usize,
    per_post: usize,
    watermark_post_id: i64,
    keep_post_id: Option<i64>,
    removed: &mut Vec<i64>,
) -> usize {
    let mut present = HashSet::new();
    let mut used = 0usize;
    if let Some(Value::Array(items)) = board.get_mut(field) {
        for item in items.iter_mut() {
            if let Some(id) = item["id"].as_i64() {
                present.insert(id);
            }
            cap_field(item, "body", per_post);
        }
        if watermark_post_id > 0 {
            items.retain(|item| {
                item["id"]
                    .as_i64()
                    .is_none_or(|id| id > watermark_post_id || keep_post_id == Some(id))
            });
        }
        items.retain(|item| {
            item["id"]
                .as_i64()
                .and_then(|id| sent.get(&id))
                .is_none_or(|old| *old != digest(item))
        });
        used = retain_latest(items, budget);
        for item in items.iter() {
            if let Some(id) = item["id"].as_i64() {
                sent.insert(id, digest(item));
            }
        }
    }
    for (id, _) in sent.extract_if(.., |id, _| !present.contains(id)) {
        removed.push(id);
    }
    used
}

fn project_board(
    model: &mut Value,
    next: &mut ContextSnapshot,
    budget: &Budget,
    incremental: bool,
    watermark_post_id: i64,
    escalation_post_id: Option<i64>,
) {
    let has_board = model.get("board").is_some_and(Value::is_object);
    if !has_board {
        if !next.board.is_empty() {
            if incremental {
                model["board"] = Value::Null;
            }
            next.board = BoardSnapshot::default();
        } else if incremental && let Some(fields) = model.as_object_mut() {
            fields.remove("board");
        }
        return;
    }

    let board = model.get_mut("board").expect("board object checked");
    let latest_post_id = board["latestPostId"].as_i64().unwrap_or(0);
    let latest_changed = !incremental || latest_post_id != next.board.latest_post_id;
    next.board.latest_post_id = latest_post_id;

    let total = budget.board;
    let sleeping_base = total * 10 / 100;
    let mut present_sleeping = HashSet::new();
    let mut sleeping_used = 0usize;
    if let Some(Value::Array(sleeping)) = board.get_mut("sleepingTasks") {
        for item in sleeping.iter_mut() {
            if let Some(tid) = item["taskId"].as_str() {
                present_sleeping.insert(tid.to_owned());
            }
            cap_field(item, "sleepReason", 300);
        }
        sleeping.retain(|item| {
            item["taskId"]
                .as_str()
                .and_then(|tid| next.board.sleeping.get(tid))
                .is_none_or(|old| *old != digest(item))
        });
        sleeping_used = retain_latest(sleeping, sleeping_base);
        for item in sleeping.iter() {
            if let Some(tid) = item["taskId"].as_str() {
                next.board.sleeping.insert(tid.to_owned(), digest(item));
            }
        }
    }
    let woken: Vec<Value> = next
        .board
        .sleeping
        .extract_if(.., |tid, _| !present_sleeping.contains(tid))
        .map(|(tid, _)| Value::String(tid))
        .collect();
    if !woken.is_empty() {
        board["wokenTaskIds"] = Value::Array(woken);
    }

    let mut superseded = Vec::new();
    // Derive per-post body cap from the stable total board budget so unchanged posts
    // keep identical digests across incremental turns when sibling buckets are elided.
    let per_post = BOARD_POST_ITEM_MAX_CHARS.min((total / 3).max(256));
    let blockers_budget =
        (total * 25 / 100).saturating_add(sleeping_base.saturating_sub(sleeping_used));
    let blockers_used = project_board_bucket(
        board,
        "blockers",
        &mut next.board.blockers,
        blockers_budget,
        per_post,
        0,
        None,
        &mut superseded,
    );
    let contracts_budget =
        (total * 35 / 100).saturating_add(blockers_budget.saturating_sub(blockers_used));
    let contracts_used = project_board_bucket(
        board,
        "activeContracts",
        &mut next.board.contracts,
        contracts_budget,
        per_post,
        0,
        None,
        &mut superseded,
    );
    let posts_budget = total
        .saturating_sub(sleeping_used)
        .saturating_sub(blockers_used)
        .saturating_sub(contracts_used);
    project_board_bucket(
        board,
        "posts",
        &mut next.board.posts,
        posts_budget,
        per_post,
        watermark_post_id,
        escalation_post_id,
        &mut superseded,
    );

    if !superseded.is_empty() {
        superseded.sort_unstable();
        superseded.dedup();
        board["supersededPostIds"] = json!(superseded);
    }

    if let Some(fields) = board.as_object_mut() {
        if incremental && !latest_changed {
            fields.remove("latestPostId");
        }
        fields.retain(|key, value| match key.as_str() {
            "activeContracts" | "blockers" | "posts" | "sleepingTasks" | "supersededPostIds"
            | "wokenTaskIds" => !value.as_array().is_some_and(Vec::is_empty),
            _ => true,
        });
    }

    if incremental
        && model["board"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        && let Some(fields) = model.as_object_mut()
    {
        fields.remove("board");
    }
}

fn project_repo_memory(
    model: &mut Value,
    next: &mut ContextSnapshot,
    budget: &Budget,
    incremental: bool,
) {
    let has_memory = model.get("repoMemory").is_some_and(Value::is_object);
    if !has_memory {
        if !next.repo_memory.is_empty() {
            if incremental {
                model["repoMemory"] = Value::Null;
            }
            next.repo_memory = RepoMemorySnapshot::default();
        } else if incremental && let Some(fields) = model.as_object_mut() {
            fields.remove("repoMemory");
        }
        return;
    }

    let repo_memory = model
        .get_mut("repoMemory")
        .expect("repoMemory object checked");
    let total = budget.repo_memory;
    // Derive per-memory body cap from the stable total budget so unchanged entries
    // keep identical digests across incremental turns.
    let per_item = crate::repo::memory::MAX_MEMORY_ITEM_CHARS.min((total / 3).max(192));
    let mut present = HashSet::new();
    let mut input_count = 0usize;
    if let Some(Value::Array(items)) = repo_memory.get_mut("items") {
        input_count = items.len();
        for item in items.iter_mut() {
            if let Some(id) = item["id"].as_str() {
                present.insert(id.to_owned());
            }
            cap_field(item, "title", crate::repo::memory::MAX_TITLE_CHARS);
            let body_clipped = item
                .get("body")
                .and_then(Value::as_str)
                .is_some_and(|text| text.chars().nth(per_item).is_some());
            cap_field(item, "body", per_item);
            if body_clipped {
                item["truncated"] = Value::Bool(true);
            }
        }
        items.retain(|item| {
            item["id"]
                .as_str()
                .and_then(|id| next.repo_memory.items.get(id))
                .is_none_or(|old| *old != digest(item))
        });
        retain_prioritized(items, total);
        for item in items.iter() {
            if let Some(id) = item["id"].as_str() {
                next.repo_memory.items.insert(id.to_owned(), digest(item));
            }
        }
    }

    let removed: Vec<Value> = next
        .repo_memory
        .items
        .extract_if(.., |id, _| !present.contains(id))
        .map(|(id, _)| Value::String(id))
        .collect();
    if !removed.is_empty() {
        repo_memory["removedIds"] = Value::Array(removed);
    }

    let total_matching = repo_memory["totalMatching"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(input_count)
        .max(input_count);
    let omitted_count = total_matching.saturating_sub(next.repo_memory.items.len());
    let total_changed = !incremental || total_matching != next.repo_memory.total_matching;
    let omitted_changed = !incremental || omitted_count != next.repo_memory.omitted_count;
    next.repo_memory.total_matching = total_matching;
    next.repo_memory.omitted_count = omitted_count;

    if let Some(fields) = repo_memory.as_object_mut() {
        fields.remove("usedChars");
        if total_changed {
            fields.insert("totalMatching".into(), json!(total_matching));
        } else {
            fields.remove("totalMatching");
        }
        if omitted_changed && (omitted_count > 0 || incremental) {
            fields.insert("omittedCount".into(), json!(omitted_count));
        } else {
            fields.remove("omittedCount");
        }
        fields.retain(|key, value| match key.as_str() {
            "items" | "removedIds" => !value.as_array().is_some_and(Vec::is_empty),
            _ => true,
        });
    }

    if incremental
        && model["repoMemory"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        && let Some(fields) = model.as_object_mut()
    {
        fields.remove("repoMemory");
    }
}

fn project_canvases(model: &mut Value, next: &mut ContextSnapshot, incremental: bool) {
    let mut present = HashSet::new();
    if let Some(Value::Array(items)) = model.get_mut("canvases") {
        if items.len() > CANVASES_CONTEXT_MAX_ITEMS {
            items.truncate(CANVASES_CONTEXT_MAX_ITEMS);
        }
        for item in items.iter_mut() {
            cap_field(item, "title", 120);
            if let Some(id) = item["id"]
                .as_str()
                .or_else(|| item["slug"].as_str())
                .filter(|s| !s.is_empty())
            {
                present.insert(id.to_owned());
            }
        }
        items.retain(|item| {
            let key = item["id"]
                .as_str()
                .or_else(|| item["slug"].as_str())
                .filter(|s| !s.is_empty());
            key.and_then(|id| next.canvases.get(id))
                .is_none_or(|old| *old != digest(item))
        });
        for item in items.iter() {
            if let Some(id) = item["id"]
                .as_str()
                .or_else(|| item["slug"].as_str())
                .filter(|s| !s.is_empty())
            {
                next.canvases.insert(id.to_owned(), digest(item));
            }
        }
    }
    let removed: Vec<Value> = next
        .canvases
        .extract_if(.., |id, _| !present.contains(id))
        .map(|(id, _)| Value::String(id))
        .collect();
    if incremental && !removed.is_empty() {
        model["removedCanvasIds"] = Value::Array(removed);
    }
    if model
        .get("canvases")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
        && let Some(fields) = model.as_object_mut()
    {
        fields.remove("canvases");
    }
}

fn trim_handoff_section(handoff_section: &str, has_capsule: bool) -> &str {
    let mut summary = handoff_section
        .split("\n既有子任务进展：\n")
        .next()
        .unwrap_or_default();
    if has_capsule {
        summary = summary.split("\n会话交接胶囊（").next().unwrap_or_default();
    }
    summary.trim()
}

fn strip_board_post_id(board: &mut Value, post_id: i64) {
    for bucket in INLINED_BOARD_BUCKETS {
        if let Some(Value::Array(items)) = board.get_mut(bucket) {
            items.retain(|item| item["id"].as_i64() != Some(post_id));
        }
    }
}

pub(crate) fn coordinator_schema_digest(input: &CoordinatorPrompt<'_>) -> String {
    use CoordinatorScene::*;
    let scene = input.scene();
    let mut intents: Vec<&str> = match scene {
        Discussion => vec!["reply", "clarify"],
        TargetTask => vec!["reply", "clarify", "execute", "intervene"],
        CandidateDelivery => vec!["reply", "clarify", "merge"],
        Grill | PlanFromDiscussion => vec!["reply", "clarify", "plan"],
        ReviewFindings | Planning | BoardEscalation => {
            vec!["reply", "clarify", "plan", "execute"]
        }
        Full => vec!["reply", "clarify", "plan", "execute", "merge"],
    };
    let tasks = input.routable_tasks(scene);
    let target_task_ids = (!tasks.is_empty()).then(|| {
        intents.extend(["intervene", "supplement"]);
        if scene != BoardEscalation {
            intents.push("clarifyTarget");
        }
        let mut ids = vec![Value::Null];
        ids.extend(
            tasks
                .iter()
                .filter_map(|task| task["id"].as_str().map(Value::from)),
        );
        ids
    });
    let allows_tasks = scene.allows_tasks();
    digest(&json!({
        "protocolVersion": crate::repo::coordinator::PROTOCOL_VERSION,
        "intents": intents,
        "targetTaskIds": target_task_ids,
        "discussion": scene == Grill,
        "verification": scene.allows_verification(),
        "tasks": allows_tasks,
        "history": allows_tasks && input.has_history(),
        "taskSkills": allows_tasks && !input.task_skills(scene).is_empty(),
        "boardPosts": scene.allows_board_posts(),
    }))
}

pub(crate) fn coordinator_model_context(
    input: &CoordinatorPrompt<'_>,
    confirmed: Option<ContextSnapshot>,
    window: ContextWindow,
) -> ModelContext {
    let mut payload = input.context.clone();
    let has_current_message = input.mode != CoordinatorMode::BoardEscalation;
    let current = if has_current_message {
        payload["messages"]
            .as_array()
            .and_then(|items| items.last())
            .map_or(0, chars) as u64
    } else {
        0
    };
    // Reserve a quarter for rules, tools and output. Estimate one token per character.
    let size = if window.size == 0 {
        32_000
    } else {
        window.size
    };
    let ceiling = ((u128::from(size) * 3) / 4) as u64;
    let rebuild = confirmed.is_some() && window.should_rebuild(current);
    let used = if rebuild { 0 } else { window.used };
    let available = ceiling.saturating_sub(used).saturating_sub(current);
    // Stable tiers avoid re-sending long fields for small changes in usage.
    let available = available.min(if rebuild { 16_000 } else { 96_000 }) as usize;
    let tier = if available < 4_000 {
        available
    } else {
        available / 4_000 * 4_000
    };
    let budget = Budget::new(input, tier);
    let confirmed = confirmed.filter(|_| !rebuild);
    let incremental = confirmed.is_some();
    let mut snapshot = confirmed.unwrap_or_default();
    let watermarks = capsule_watermarks(&payload);
    let escalation_post_id = payload.pointer("/escalation/postId").and_then(Value::as_i64);
    let inline_escalation_post_id = (!has_current_message)
        .then(|| payload.pointer("/escalation/post"))
        .flatten()
        .filter(|post| {
            post.get("body")
                .and_then(Value::as_str)
                .is_some_and(|body| !body.trim().is_empty())
        })
        .and_then(|post| post.get("id").and_then(Value::as_i64).or(escalation_post_id));
    if let (Some(esc_pid), Some(board)) = (inline_escalation_post_id, payload.get_mut("board")) {
        strip_board_post_id(board, esc_pid);
    }
    if let Some(plan) = payload.pointer_mut("/session/plan") {
        budget_plan(
            plan,
            &input.context["previousDiscussion"],
            budget.discussion,
        );
        budget_tasks(plan, &Value::Null, budget.plan, |_| true);
    }
    project_session(&mut payload, &mut snapshot, &budget);
    project_session_capsule(&mut payload, &mut snapshot, &budget, incremental);
    project_board(
        &mut payload,
        &mut snapshot,
        &budget,
        incremental,
        watermarks.post_id,
        escalation_post_id.filter(|_| inline_escalation_post_id.is_none()),
    );
    let mut inlined_post_ids: HashSet<i64> = snapshot
        .board
        .contracts
        .keys()
        .chain(snapshot.board.blockers.keys())
        .chain(snapshot.board.posts.keys())
        .copied()
        .collect();
    if let Some(esc_pid) = inline_escalation_post_id {
        inlined_post_ids.insert(esc_pid);
    }
    project_observations(
        &mut payload,
        &mut snapshot,
        &budget,
        incremental,
        &inlined_post_ids,
    );
    project_history(
        &mut payload,
        &mut snapshot,
        &budget,
        watermarks,
        has_current_message,
    );
    project_tasks(
        &mut payload,
        &input.context["targetTask"],
        &mut snapshot,
        &budget,
        incremental,
    );
    project_repo_memory(&mut payload, &mut snapshot, &budget, incremental);
    project_canvases(&mut payload, &mut snapshot, incremental);
    if let Some(post) = payload.pointer_mut("/escalation/post") {
        cap_field(post, "body", BOARD_POST_ITEM_MAX_CHARS);
    }

    let has_capsule = input
        .context
        .get("sessionCapsule")
        .is_some_and(Value::is_object);
    let summary = trim_handoff_section(input.handoff_section, has_capsule);
    let mut handoff = truncate_head_tail_counted(summary, budget.handoff)
        .0
        .into_owned();
    if incremental {
        payload["incremental"] = Value::Bool(true);
        if !snapshot.handoff.is_empty() && summary.is_empty() {
            payload["handoff"] = Value::Null;
        }
        if let Some(fields) = payload.as_object_mut() {
            fields.retain(|key, v| match key.as_str() {
                "messages" | "tasks" | "verification" | "observations"
                | "removedObservationIds" | "canvases" | "removedCanvasIds" => {
                    !v.as_array().is_some_and(Vec::is_empty)
                }
                "session" => !v.as_object().is_some_and(serde_json::Map::is_empty),
                _ => true,
            });
        }
    }
    if !handoff.is_empty() {
        let hash = digest(&Value::String(handoff.clone()));
        if snapshot.handoff == hash {
            handoff.clear();
        }
        snapshot.handoff = hash;
    } else if summary.is_empty() {
        snapshot.handoff.clear();
    }

    let current_system_digest = coordinator_system_digest(input);
    let current_schema_digest = coordinator_schema_digest(input);
    let slim_resume = incremental
        && !snapshot.system_digest.is_empty()
        && !snapshot.schema_digest.is_empty()
        && snapshot.system_digest == current_system_digest
        && snapshot.schema_digest == current_schema_digest;
    snapshot.system_digest = current_system_digest;
    snapshot.schema_digest = current_schema_digest;

    ModelContext {
        payload,
        handoff,
        snapshot,
        rebuild,
        slim_resume,
    }
}

fn section_lengths(payload: &Value, handoff: &str) -> BTreeMap<String, usize> {
    let mut lengths = BTreeMap::new();
    if let Some(fields) = payload.as_object() {
        for (key, value) in fields {
            lengths.insert(key.clone(), chars(value));
        }
    }
    for key in ["plan", "candidate"] {
        if let Some(value) = payload["session"].get(key) {
            lengths.insert(key.to_owned(), chars(value));
        }
    }
    if let Some((current, history)) = payload["messages"].as_array().and_then(|m| m.split_last()) {
        lengths.insert("currentMessage".into(), chars(current));
        lengths.insert("history".into(), history.iter().map(chars).sum());
    }
    let mut definitions = 0;
    let mut states = 0;
    for task in payload["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(payload.get("targetTask"))
    {
        if let Some(fields) = task.as_object() {
            for (key, value) in fields {
                if key == "definition" {
                    definitions += chars(value);
                } else if key != "id" {
                    states += chars(value);
                }
            }
        }
    }
    lengths.insert("taskDefinitions".into(), definitions);
    lengths.insert("taskState".into(), states);
    let handoff_chars = handoff.chars().count();
    lengths.insert("handoff".into(), handoff_chars);
    lengths.insert(
        "total".into(),
        chars(payload) + handoff_chars + usize::from(!handoff.is_empty()),
    );
    lengths
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(context: &Value) -> CoordinatorPrompt<'_> {
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "迁移摘要\n既有子任务进展：\n重复进展",
            context,
        }
    }

    #[test]
    fn incremental_updates_are_independent_and_clears_are_explicit() {
        let mut context = json!({
            "session":{"id":"s","rev":1,"readOnly":false,"candidate":"a","plan":{"title":"计划"},"question":{"prompt":"选项"}},
            "previousDiscussion":{"summary":"共识"},
            "messages":[{"id":1,"content":"初始需求"}],
            "verification":[{"id":3,"reason":"失败"}],
            "tasks":[{"id":"a","definition":{"delivery":"需求"},"state":"failed","error":"失败"}],
            "targetTask":null
        });
        let full = coordinator_model_context(&input(&context), None, ContextWindow::default());
        assert_eq!(full.handoff, "迁移摘要");
        let saved = serde_json::to_string(&full.snapshot).unwrap();
        let confirmed = serde_json::from_str(&saved).unwrap();
        assert_eq!(full.snapshot, confirmed);
        context["tasks"][0]["state"] = json!("running");
        context["tasks"][0].as_object_mut().unwrap().remove("error");
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":2,"content":"修改需求","attachments":[{"path":"x"}]}));
        context["verification"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":4,"reason":"完成"}));
        let delta =
            coordinator_model_context(&input(&context), Some(confirmed), ContextWindow::default());
        assert_eq!(
            delta.payload,
            json!({
                "incremental":true, "messages":[context["messages"][1]],
                "tasks":[{"id":"a","state":"running","error":null}],
                "verification":[context["verification"][1]]
            })
        );
        let lengths = delta.lengths();
        assert_eq!(lengths["taskDefinitions"], 0);
        assert_eq!(lengths["total"], chars(&delta.payload));
        assert!(delta.handoff.is_empty());
        context["session"] = json!({"id":"s","rev":2,"readOnly":true,"candidate":null});
        context["previousDiscussion"] = Value::Null;
        context["tasks"][0]["definition"] = json!({"delivery":""});
        let mut request = input(&context);
        request.handoff_section = "";
        let cleared =
            coordinator_model_context(&request, Some(delta.snapshot), ContextWindow::default());
        assert_eq!(
            cleared.payload,
            json!({
                "incremental":true,"messages":[context["messages"][1]],
                "session":{"rev":2,"readOnly":true,"candidate":null,"plan":null,"question":null},
                "previousDiscussion":null,"handoff":null,
                "tasks":[{"id":"a","definition":{"delivery":""}}]
            })
        );
    }

    fn labeled(head: &str, fill: char, tail: &str, total_chars: usize) -> String {
        let used = head.chars().count() + tail.chars().count();
        let pad = total_chars.saturating_sub(used);
        let mut out = String::with_capacity(head.len() + tail.len() + pad * fill.len_utf8());
        out.push_str(head);
        for _ in 0..pad {
            out.push(fill);
        }
        out.push_str(tail);
        out
    }

    #[test]
    fn incremental_history_preserves_latest_lead_without_resending_or_promoting_older_lead() {
        let older_lead = labeled("OLD_LEAD:", 'a', ":OLD_END", 3_200);
        let mid_lead = labeled("MID_LEAD:", 'b', ":MID_RECOMMENDATION", 3_200);
        let mut context = json!({
            "session": {"id": "s", "rev": 1},
            "previousDiscussion": null,
            "messages": [
                {"id": 1, "role": "lead", "content": older_lead},
                {"id": 2, "role": "user", "content": "追问"},
                {"id": 3, "role": "lead", "content": mid_lead},
                {"id": 4, "role": "user", "content": "按推荐继续"}
            ],
            "verification": [],
            "tasks": [],
            "targetTask": null
        });
        let large_window = ContextWindow {
            size: 64_000,
            used: 0,
        };
        let full = coordinator_model_context(&input(&context), None, large_window);
        let full_msgs = full.payload["messages"].as_array().unwrap();
        assert_eq!(full_msgs.len(), 4);
        assert_eq!(full_msgs[2]["content"].as_str(), Some(mid_lead.as_str()));
        let older_sent = full_msgs[0]["content"].as_str().unwrap();
        assert_eq!(older_sent.chars().count(), HISTORY_MESSAGE_MAX_CHARS);
        assert!(older_sent.ends_with("...[已截断]"));
        assert!(!older_sent.contains(":OLD_END"));

        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 5, "role": "user", "content": "补充一句"}));
        let delta = coordinator_model_context(
            &input(&context),
            Some(full.snapshot),
            ContextWindow {
                size: 64_000,
                used: 2_000,
            },
        );
        assert_eq!(
            delta.payload["messages"],
            json!([{"id": 5, "role": "user", "content": "补充一句"}])
        );

        // Over-4000-char latest lead under default window keeps head+tail and is not re-sent.
        let long_lead = labeled("LONG_HEAD:", 'c', ":LONG_RECOMMENDATION", 5_200);
        let mut long_ctx = json!({
            "session": {"id": "s2", "rev": 1},
            "previousDiscussion": null,
            "messages": [
                {"id": 10, "role": "lead", "content": long_lead},
                {"id": 11, "role": "user", "content": "继续"}
            ],
            "verification": [],
            "tasks": [],
            "targetTask": null
        });
        let long_full =
            coordinator_model_context(&input(&long_ctx), None, ContextWindow::default());
        let long_sent = long_full.payload["messages"][0]["content"]
            .as_str()
            .unwrap();
        assert_eq!(long_sent.chars().count(), 3_000);
        assert!(long_sent.starts_with("LONG_HEAD:"));
        assert!(long_sent.contains("\n...[已截断]...\n"));
        assert!(long_sent.ends_with(":LONG_RECOMMENDATION"));
        long_ctx["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 12, "role": "user", "content": "再问一句"}));
        let long_delta = coordinator_model_context(
            &input(&long_ctx),
            Some(long_full.snapshot),
            ContextWindow::default(),
        );
        assert_eq!(
            long_delta.payload["messages"],
            json!([{"id": 12, "role": "user", "content": "再问一句"}])
        );

        // Filtering out an already-sent latest lead must not promote an older lead.
        let short_latest = labeled("LATEST_SHORT:", 'd', ":SHORT_END", 1_700);
        let mut promote_ctx = json!({
            "session": {"id": "s3", "rev": 1},
            "previousDiscussion": null,
            "messages": [
                {"id": 20, "role": "lead", "content": older_lead},
                {"id": 21, "role": "lead", "content": short_latest},
                {"id": 22, "role": "user", "content": "确认"}
            ],
            "verification": [],
            "tasks": [],
            "targetTask": null
        });
        let tight_full = coordinator_model_context(
            &input(&promote_ctx),
            None,
            ContextWindow {
                size: 20_000,
                used: 0,
            },
        );
        assert_eq!(tight_full.payload["messages"].as_array().unwrap().len(), 2);
        assert_eq!(tight_full.payload["messages"][0]["id"], 21);

        promote_ctx["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 23, "role": "user", "content": "继续"}));
        let expanded_delta = coordinator_model_context(
            &input(&promote_ctx),
            Some(tight_full.snapshot),
            large_window,
        );
        let expanded_msgs = expanded_delta.payload["messages"].as_array().unwrap();
        assert_eq!(expanded_msgs.len(), 2);
        assert_eq!(expanded_msgs[0]["id"], 20);
        let promoted_check = expanded_msgs[0]["content"].as_str().unwrap();
        assert_eq!(promoted_check.chars().count(), HISTORY_MESSAGE_MAX_CHARS);
        assert!(promoted_check.ends_with("...[已截断]"));
        assert!(!promoted_check.contains(":OLD_END"));
        assert_eq!(expanded_msgs[1]["id"], 23);
    }

    #[test]
    fn task_workspace_is_preserved_across_full_budgeted_and_incremental_contexts() {
        let long_delivery = "长".repeat(3_000);
        let mut context = json!({
            "session": {
                "id": "s",
                "rev": 1,
                "plan": {
                    "title": "混用计划",
                    "tasks": [
                        {"key": "p1", "title": "调研", "delivery": long_delivery, "workspace": "readonly"},
                        {"key": "p2", "title": "直改", "delivery": "原地修改", "workspace": "direct"}
                    ]
                }
            },
            "previousDiscussion": null,
            "messages": [{"id": 1, "role": "user", "content": "开始"}],
            "verification": [],
            "tasks": [
                {"id": "t1", "definition": {"key": "a", "delivery": long_delivery, "workspace": "readonly"}, "state": "artifact_ready"},
                {"id": "t2", "definition": {"key": "b", "delivery": "原地改代码", "workspace": "direct"}, "state": "running"}
            ],
            "targetTask": {
                "id": "t3",
                "definition": {"key": "c", "delivery": "隔离实现", "workspace": "worktree"},
                "state": "waiting"
            }
        });
        let full = coordinator_model_context(&input(&context), None, ContextWindow::default());
        assert_eq!(
            full.payload["session"]["plan"]["tasks"][0]["workspace"],
            "readonly"
        );
        assert_eq!(
            full.payload["session"]["plan"]["tasks"][1]["workspace"],
            "direct"
        );
        assert_eq!(
            full.payload["tasks"][0]["definition"]["workspace"],
            "readonly"
        );
        assert_eq!(
            full.payload["tasks"][1]["definition"]["workspace"],
            "direct"
        );
        assert_eq!(
            full.payload["targetTask"]["definition"]["workspace"],
            "worktree"
        );

        // Changing only definition.workspace emits an incremental patch preserving the new workspace.
        context["tasks"][1]["definition"]["workspace"] = json!("worktree");
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 2, "role": "user", "content": "改成隔离模式"}));
        let delta = coordinator_model_context(
            &input(&context),
            Some(full.snapshot),
            ContextWindow::default(),
        );
        assert_eq!(
            delta.payload["tasks"],
            json!([{"id": "t2", "definition": {"key": "b", "delivery": "原地改代码", "workspace": "worktree"}}])
        );
    }

    #[test]
    fn incremental_board_context_tracks_contracts_blockers_posts_supersedes_and_sleep_budget() {
        let long_body = labeled("BOARD_HEAD:", 'k', ":BOARD_TAIL", 3_000);
        let mut context = json!({
            "session": {"id": "s", "rev": 1},
            "previousDiscussion": null,
            "messages": [{"id": 1, "role": "user", "content": "开始"}],
            "verification": [],
            "tasks": [],
            "targetTask": null,
            "board": {
                "latestPostId": 3,
                "activeContracts": [
                    {"id": 1, "rev": 1, "authorKind": "coordinator", "authorKey": "coordinator", "kind": "contract", "body": long_body, "pinned": true}
                ],
                "blockers": [
                    {"id": 2, "rev": 1, "authorKind": "worker", "authorKey": "w1", "kind": "blocker", "body": "等待接口字段确认", "mentions": ["coordinator"]}
                ],
                "posts": [
                    {"id": 3, "rev": 1, "authorKind": "worker", "authorKey": "w1", "kind": "handoff", "body": "已输出初步协议"}
                ],
                "sleepingTasks": [
                    {"taskId": "t1", "taskKey": "w1", "sleepAfterPostId": 3, "sleepReason": "等待协调员裁决", "sleepWaitFor": ["coordinator"], "wakeCount": 0, "reworkWakeCount": 0, "pingPongCount": 0}
                ]
            }
        });

        let full = coordinator_model_context(&input(&context), None, ContextWindow::default());
        assert_eq!(full.payload["board"]["latestPostId"], 3);
        let contract_body = full.payload["board"]["activeContracts"][0]["body"]
            .as_str()
            .unwrap();
        assert!(contract_body.starts_with("BOARD_HEAD:"));
        assert!(contract_body.contains("\n...[已截断]...\n"));
        assert!(contract_body.ends_with(":BOARD_TAIL"));
        assert_eq!(full.payload["board"]["blockers"][0]["id"], 2);
        assert_eq!(full.payload["board"]["posts"][0]["id"], 3);
        assert_eq!(full.payload["board"]["sleepingTasks"][0]["taskId"], "t1");

        // Next turn with unchanged board omits "board" entirely from incremental payload.
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 2, "role": "user", "content": "继续"}));
        let unchanged = coordinator_model_context(
            &input(&context),
            Some(full.snapshot),
            ContextWindow::default(),
        );
        assert!(unchanged.payload.get("board").is_none());

        // Superseding contract #1 with #4, waking t1, and adding a new post #5 emits only deltas.
        context["board"] = json!({
            "latestPostId": 5,
            "activeContracts": [
                {"id": 4, "rev": 1, "authorKind": "coordinator", "authorKey": "coordinator", "kind": "contract", "body": "v2 契约", "supersedes": 1, "pinned": true}
            ],
            "blockers": [
                {"id": 2, "rev": 1, "authorKind": "worker", "authorKey": "w1", "kind": "blocker", "body": "等待接口字段确认", "mentions": ["coordinator"]}
            ],
            "posts": [
                {"id": 3, "rev": 1, "authorKind": "worker", "authorKey": "w1", "kind": "handoff", "body": "已输出初步协议"},
                {"id": 5, "rev": 1, "authorKind": "worker", "authorKey": "w2", "kind": "status", "body": "已按 v2 契约实现"}
            ],
            "sleepingTasks": []
        });
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 3, "role": "user", "content": "检查进展"}));
        let delta = coordinator_model_context(
            &input(&context),
            Some(unchanged.snapshot),
            ContextWindow::default(),
        );
        assert_eq!(
            delta.payload["board"],
            json!({
                "latestPostId": 5,
                "activeContracts": [
                    {"id": 4, "rev": 1, "authorKind": "coordinator", "authorKey": "coordinator", "kind": "contract", "body": "v2 契约", "supersedes": 1, "pinned": true}
                ],
                "posts": [
                    {"id": 5, "rev": 1, "authorKind": "worker", "authorKey": "w2", "kind": "status", "body": "已按 v2 契约实现"}
                ],
                "supersededPostIds": [1],
                "wokenTaskIds": ["t1"]
            })
        );

        // Removing board clears snapshot explicitly.
        context.as_object_mut().unwrap().remove("board");
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 4, "role": "user", "content": "收尾"}));
        let cleared = coordinator_model_context(
            &input(&context),
            Some(delta.snapshot),
            ContextWindow::default(),
        );
        assert_eq!(cleared.payload["board"], Value::Null);
    }

    #[test]
    fn incremental_repo_memory_has_independent_budget_priority_diff_clear_and_legacy_compat() {
        let long_body = labeled("MEM_HEAD:", 'm', ":MEM_TAIL", 2_400);
        let mut context = json!({
            "session": {"id": "s", "rev": 1},
            "previousDiscussion": null,
            "messages": [{"id": 1, "role": "user", "content": "规划方案"}],
            "verification": [],
            "tasks": [],
            "targetTask": null,
            "repoMemory": {
                "items": [
                    {"id": "m1", "kind": "architecture", "title": "核心表规范", "body": long_body, "tags": ["sqlite"], "pinned": true, "updatedAt": 30},
                    {"id": "m2", "kind": "convention", "title": "命名约定", "body": "接口字段统一使用 camelCase。", "pinned": false, "updatedAt": 20},
                    {"id": "m3", "kind": "pitfall", "title": "旧踩坑", "body": "不要修改自动生成文件。", "pinned": false, "updatedAt": 10}
                ],
                "totalMatching": 4,
                "omittedCount": 1,
                "usedChars": 2_500
            }
        });

        let full = coordinator_model_context(&input(&context), None, ContextWindow::default());
        assert_eq!(full.payload["repoMemory"]["totalMatching"], 4);
        assert_eq!(full.payload["repoMemory"]["omittedCount"], 1);
        assert!(full.payload["repoMemory"].get("usedChars").is_none());
        let items = full.payload["repoMemory"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["id"], "m1");
        assert_eq!(items[0]["truncated"], true);
        let m1_body = items[0]["body"].as_str().unwrap();
        assert!(m1_body.starts_with("MEM_HEAD:"));
        assert!(m1_body.contains("\n...[已截断]...\n"));
        assert!(m1_body.ends_with(":MEM_TAIL"));
        assert!(full.lengths()["repoMemory"] > 0);

        // Unchanged repoMemory is completely elided on incremental turns.
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 2, "role": "user", "content": "继续"}));
        let unchanged = coordinator_model_context(
            &input(&context),
            Some(full.snapshot),
            ContextWindow::default(),
        );
        assert!(unchanged.payload.get("repoMemory").is_none());

        // Updating m2, adding m4, and archiving m3 emits only deltas and removedIds.
        context["repoMemory"] = json!({
            "items": [
                {"id": "m1", "kind": "architecture", "title": "核心表规范", "body": long_body, "tags": ["sqlite"], "pinned": true, "updatedAt": 30},
                {"id": "m4", "kind": "decision", "title": "新裁决", "body": "统一通过 MCP 暴露记忆检索。", "pinned": true, "updatedAt": 40},
                {"id": "m2", "kind": "convention", "title": "命名约定", "body": "接口字段与事件均使用 camelCase。", "pinned": false, "updatedAt": 35}
            ],
            "totalMatching": 3
        });
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 3, "role": "user", "content": "同步记忆"}));
        let delta = coordinator_model_context(
            &input(&context),
            Some(unchanged.snapshot),
            ContextWindow::default(),
        );
        assert_eq!(
            delta.payload["repoMemory"],
            json!({
                "items": [
                    {"id": "m4", "kind": "decision", "title": "新裁决", "body": "统一通过 MCP 暴露记忆检索。", "pinned": true, "updatedAt": 40},
                    {"id": "m2", "kind": "convention", "title": "命名约定", "body": "接口字段与事件均使用 camelCase。", "pinned": false, "updatedAt": 35}
                ],
                "removedIds": ["m3"],
                "totalMatching": 3,
                "omittedCount": 0
            })
        );

        // Removing repoMemory emits explicit null and resets snapshot.
        context.as_object_mut().unwrap().remove("repoMemory");
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 4, "role": "user", "content": "清空后继续"}));
        let cleared = coordinator_model_context(
            &input(&context),
            Some(delta.snapshot),
            ContextWindow::default(),
        );
        assert_eq!(cleared.payload["repoMemory"], Value::Null);

        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 5, "role": "user", "content": "保持空"}));
        let stayed_empty = coordinator_model_context(
            &input(&context),
            Some(cleared.snapshot),
            ContextWindow::default(),
        );
        assert!(stayed_empty.payload.get("repoMemory").is_none());

        // Tight independent budget prioritizes leading (pinned) entries and reports omittedCount.
        let tight_ctx = json!({
            "session": {"id": "s_tight", "rev": 1},
            "previousDiscussion": null,
            "messages": [{"id": 1, "role": "user", "content": "紧预算"}],
            "verification": [],
            "tasks": [],
            "targetTask": null,
            "repoMemory": {
                "items": [
                    {"id": "pin1", "kind": "architecture", "title": "置顶核心", "body": "a".repeat(260), "pinned": true, "updatedAt": 20},
                    {"id": "norm1", "kind": "convention", "title": "普通记忆1", "body": "b".repeat(260), "pinned": false, "updatedAt": 15},
                    {"id": "norm2", "kind": "pitfall", "title": "普通记忆2", "body": "c".repeat(260), "pinned": false, "updatedAt": 10}
                ],
                "totalMatching": 3
            }
        });
        let tight = coordinator_model_context(
            &input(&tight_ctx),
            None,
            ContextWindow {
                size: 4_000,
                used: 0,
            },
        );
        let tight_items = tight.payload["repoMemory"]["items"].as_array().unwrap();
        assert_eq!(tight_items.len(), 1);
        assert_eq!(tight_items[0]["id"], "pin1");
        assert_eq!(tight.payload["repoMemory"]["omittedCount"], 2);

        // Legacy persisted snapshot without `repoMemory` deserializes cleanly and emits active items.
        let legacy_snapshot: ContextSnapshot = serde_json::from_value(json!({
            "session": {},
            "tasks": {},
            "target": null,
            "messages": {"1": 3},
            "verification": {},
            "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "discussion": "",
            "handoff": ""
        }))
        .unwrap();
        let migrated = coordinator_model_context(
            &input(&tight_ctx),
            Some(legacy_snapshot),
            ContextWindow::default(),
        );
        assert_eq!(
            migrated.payload["repoMemory"]["items"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn session_capsule_and_observations_incremental_watermark_trimming_and_legacy_compat() {
        // Verify unified 75% proactive rebuild and 92% hot-extract window thresholds.
        assert!(!ContextWindow::default().should_rebuild(100_000));
        assert!(!ContextWindow::default().allows_hot_capsule_extract());
        let under_75 = ContextWindow {
            size: 100_000,
            used: 74_900,
        };
        assert!(!under_75.should_rebuild(99));
        assert!(under_75.should_rebuild(100));
        assert!(under_75.allows_hot_capsule_extract());
        assert!(
            ContextWindow {
                size: 100_000,
                used: 91_999
            }
            .allows_hot_capsule_extract()
        );
        assert!(
            !ContextWindow {
                size: 100_000,
                used: 92_000
            }
            .allows_hot_capsule_extract()
        );

        let mut context = json!({
            "session": {"id": "s", "rev": 2},
            "previousDiscussion": null,
            "sessionCapsule": {
                "version": 1,
                "source": "prefixed_handoff",
                "watermarks": {"messageId": 2, "postId": 10, "timelineId": 20},
                "goal": "实现无损回查与胶囊重建",
                "decisions": ["保持 PROTOCOL_VERSION = 6"],
                "constraints": ["严禁跨会话泄露"],
                "progress": ["底座就绪"],
                "pitfalls": ["短词需回退"],
                "openItems": ["补齐单测"],
                "updatedAt": 1000
            },
            "observations": [
                {"id": 1, "kind": "decision", "priority": "high", "sourceType": "message", "sourceRef": "msg:3:plan", "content": "方案已提交"},
                {"id": 2, "kind": "progress", "sourceType": "task", "sourceRef": "task:t1:a1:summary", "content": "完成核心接口"}
            ],
            "messages": [
                {"id": 1, "role": "user", "content": "水印前旧需求"},
                {"id": 2, "role": "lead", "content": "水印前旧回复"},
                {"id": 3, "role": "lead", "content": "水印后尾部回复"},
                {"id": 4, "role": "user", "content": "当前新诉求"}
            ],
            "verification": [
                {"id": 19, "reason": "水印前旧失败"},
                {"id": 20, "reason": "水印边界旧记录"},
                {"id": 21, "reason": "水印后新验证"}
            ],
            "board": {
                "latestPostId": 11,
                "activeContracts": [
                    {"id": 5, "rev": 2, "authorKind": "coordinator", "authorKey": "coordinator", "kind": "contract", "body": "活跃置顶契约即使早于水印也保留", "pinned": true}
                ],
                "blockers": [
                    {"id": 8, "rev": 2, "authorKind": "worker", "authorKey": "w1", "kind": "blocker", "body": "未决阻塞即使早于水印也保留"}
                ],
                "posts": [
                    {"id": 9, "rev": 2, "authorKind": "worker", "authorKey": "w1", "kind": "status", "body": "水印前旧状态"},
                    {"id": 10, "rev": 2, "authorKind": "worker", "authorKey": "w1", "kind": "handoff", "body": "水印边界旧交接"},
                    {"id": 11, "rev": 2, "authorKind": "worker", "authorKey": "w2", "kind": "status", "body": "水印后新进展"}
                ],
                "sleepingTasks": []
            },
            "tasks": [],
            "targetTask": null
        });

        let mut req = input(&context);
        req.handoff_section = "[跨机接力上下文]\n基线提交：abc\n候选改动统计：\n 1 file changed\n\n会话交接胶囊（水印: msg#2 / post#10 / tl#20）：\n重复胶囊正文";
        let full = coordinator_model_context(&req, None, ContextWindow::default());
        assert!(!full.rebuild);
        assert_eq!(full.payload["sessionCapsule"]["version"], 1);
        assert_eq!(full.payload["observations"].as_array().unwrap().len(), 2);
        // Watermark-trimmed history keeps only tail + current message, post-watermark verification, and post-watermark board posts.
        let msg_ids: Vec<i64> = full.payload["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_i64())
            .collect();
        assert_eq!(msg_ids, vec![3, 4]);
        let ver_ids: Vec<i64> = full.payload["verification"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["id"].as_i64())
            .collect();
        assert_eq!(ver_ids, vec![21]);
        assert_eq!(full.payload["board"]["activeContracts"][0]["id"], 5);
        assert_eq!(full.payload["board"]["blockers"][0]["id"], 8);
        let post_ids: Vec<i64> = full.payload["board"]["posts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["id"].as_i64())
            .collect();
        assert_eq!(post_ids, vec![11]);
        assert!(full.payload["board"].get("supersededPostIds").is_none());
        // Cross-PC handoff prefix avoids duplicating capsule body already carried in payload.sessionCapsule.
        assert!(full.handoff.contains("候选改动统计"));
        assert!(!full.handoff.contains("重复胶囊正文"));
        assert_eq!(full.snapshot.max_message_id(), 4);
        assert_eq!(full.snapshot.board_latest_post_id(), 11);
        assert_eq!(full.snapshot.max_verification_id(), 21);
        assert_eq!(full.snapshot.session_capsule_version(), 1);
        assert_eq!(full.snapshot.seen_observation_ids(), vec![1, 2]);

        // Incremental turn elides unchanged capsule/observations and does not resend pre-watermark items.
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 5, "role": "user", "content": "继续推进"}));
        let unchanged = coordinator_model_context(
            &input(&context),
            Some(full.snapshot.clone()),
            ContextWindow {
                size: 100_000,
                used: 10_000,
            },
        );
        assert!(!unchanged.rebuild);
        assert_eq!(unchanged.payload["incremental"], true);
        assert!(unchanged.payload.get("sessionCapsule").is_none());
        assert!(unchanged.payload.get("observations").is_none());
        assert!(unchanged.payload.get("removedObservationIds").is_none());
        assert_eq!(
            unchanged.payload["messages"],
            json!([{"id": 5, "role": "user", "content": "继续推进"}])
        );
        assert!(unchanged.payload.get("verification").is_none());
        assert!(unchanged.payload.get("board").is_none());
        assert_eq!(unchanged.snapshot.session_capsule_version(), 1);
        assert_eq!(unchanged.snapshot.max_message_id(), 5);

        // Updating observations (remove #1, update #2, add #3) and advancing capsule emits exact deltas.
        context["sessionCapsule"]["version"] = json!(2);
        context["observations"] = json!([
            {"id": 2, "kind": "progress", "sourceType": "task", "sourceRef": "task:t1:a1:summary", "content": "完成核心接口并自检"},
            {"id": 3, "kind": "pitfall", "priority": "high", "sourceType": "verification", "content": "注意取消信号"}
        ]);
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 6, "role": "user", "content": "同步观察"}));
        let obs_delta = coordinator_model_context(
            &input(&context),
            Some(unchanged.snapshot),
            ContextWindow {
                size: 100_000,
                used: 20_000,
            },
        );
        assert_eq!(obs_delta.payload["sessionCapsule"]["version"], 2);
        assert_eq!(obs_delta.snapshot.session_capsule_version(), 2);
        assert_eq!(obs_delta.snapshot.seen_observation_ids(), vec![2, 3]);
        assert_eq!(obs_delta.payload["removedObservationIds"], json!([1]));
        let delta_obs_ids: Vec<i64> = obs_delta.payload["observations"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["id"].as_i64())
            .collect();
        assert_eq!(delta_obs_ids, vec![2, 3]);

        // Clearing capsule & superseding all remaining observations emits explicit null + removedObservationIds.
        context.as_object_mut().unwrap().remove("sessionCapsule");
        context.as_object_mut().unwrap().remove("observations");
        context["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 7, "role": "user", "content": "清空测试"}));
        let cleared = coordinator_model_context(
            &input(&context),
            Some(obs_delta.snapshot),
            ContextWindow {
                size: 100_000,
                used: 25_000,
            },
        );
        assert_eq!(cleared.payload["sessionCapsule"], Value::Null);
        assert_eq!(cleared.snapshot.session_capsule_version(), 0);
        assert!(cleared.snapshot.seen_observation_ids().is_empty());
        assert!(cleared.payload.get("observations").is_none());
        assert_eq!(cleared.payload["removedObservationIds"], json!([2, 3]));

        // Reaching 75% triggers rebuild with full fresh projection (not incremental).
        let rebuilt = coordinator_model_context(
            &input(&context),
            Some(cleared.snapshot),
            ContextWindow {
                size: 100_000,
                used: 75_000,
            },
        );
        assert!(rebuilt.rebuild);
        assert!(rebuilt.payload.get("incremental").is_none());

        // Oversized sessionCapsule converges strictly within Compact budget on compact recovery window.
        let huge_ctx = json!({
            "session": {"id": "s_big", "rev": 1},
            "previousDiscussion": null,
            "sessionCapsule": {
                "version": 3,
                "source": "deterministic",
                "watermarks": {"messageId": 10, "postId": 5, "timelineId": 8},
                "goal": "超长目标".repeat(120),
                "decisions": (0..25).map(|i| format!("决策 #{i}: {}", "详细内容".repeat(40))).collect::<Vec<_>>(),
                "constraints": (0..25).map(|i| format!("硬性约束 #{i}: {}", "不可违背".repeat(40))).collect::<Vec<_>>(),
                "progress": (0..25).map(|i| format!("进展 #{i}: {}", "已完成".repeat(40))).collect::<Vec<_>>(),
                "pitfalls": (0..25).map(|i| format!("踩坑 #{i}: {}", "注意避坑".repeat(40))).collect::<Vec<_>>(),
                "openItems": (0..25).map(|i| format!("待办 #{i}: {}", "待处理".repeat(40))).collect::<Vec<_>>(),
                "updatedAt": 2000
            },
            "messages": [{"id": 11, "role": "user", "content": "继续"}],
            "verification": [],
            "tasks": [],
            "targetTask": null
        });
        let compact = coordinator_model_context(
            &input(&huge_ctx),
            None,
            ContextWindow {
                size: 16_000,
                used: 0,
            },
        );
        assert!(
            chars(&compact.payload["sessionCapsule"])
                <= crate::repo::capsule::COMPACT_CAPSULE_MAX_CHARS
        );
        assert!(
            compact.payload["sessionCapsule"]["constraints"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        );

        // Legacy ContextSnapshot JSON without sessionCapsule / sessionCapsuleVersion / observations deserializes cleanly.
        let legacy_v6_with_mem: ContextSnapshot = serde_json::from_value(json!({
            "session": {},
            "tasks": {},
            "target": null,
            "messages": {"1": 3},
            "verification": {},
            "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "discussion": "",
            "handoff": ""
        }))
        .unwrap();
        assert!(legacy_v6_with_mem.session_capsule.is_empty());
        assert_eq!(legacy_v6_with_mem.session_capsule_version(), 0);
        assert!(legacy_v6_with_mem.observations.is_empty());
        assert!(legacy_v6_with_mem.system_digest.is_empty());
        assert!(legacy_v6_with_mem.schema_digest.is_empty());
        assert_eq!(legacy_v6_with_mem.max_message_id(), 1);
        let migrated = coordinator_model_context(
            &input(&huge_ctx),
            Some(legacy_v6_with_mem),
            ContextWindow {
                size: 100_000,
                used: 5_000,
            },
        );
        assert!(!migrated.slim_resume);
        assert!(!migrated.snapshot.system_digest.is_empty());
        assert!(!migrated.snapshot.schema_digest.is_empty());
        assert_eq!(migrated.payload["sessionCapsule"]["version"], 3);
        assert_eq!(migrated.snapshot.session_capsule_version(), 3);

        let mut follow_up_ctx = huge_ctx.clone();
        follow_up_ctx["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 12, "role": "user", "content": "再继续"}));
        let slimmed_after_migration = coordinator_model_context(
            &input(&follow_up_ctx),
            Some(migrated.snapshot),
            ContextWindow {
                size: 100_000,
                used: 8_000,
            },
        );
        assert!(slimmed_after_migration.slim_resume);

        // Pre-fix v6 snapshot that already persisted sessionCapsule/observations without sessionCapsuleVersion.
        let legacy_v6_no_version: ContextSnapshot = serde_json::from_value(json!({
            "session": {},
            "tasks": {},
            "target": null,
            "messages": {"1": 3, "4": 6},
            "verification": {},
            "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "sessionCapsule": "old-digest",
            "observations": {"2": "obs-digest"},
            "discussion": "",
            "handoff": ""
        }))
        .unwrap();
        assert_eq!(legacy_v6_no_version.session_capsule_version(), 0);
        assert_eq!(legacy_v6_no_version.max_message_id(), 4);
        assert_eq!(legacy_v6_no_version.seen_observation_ids(), vec![2]);
    }

    #[test]
    fn observations_budget_skip_tracks_exact_seen_ids_without_marking_lower_skipped_ids() {
        let context = json!({
            "session": {"id": "s_obs", "rev": 1},
            "previousDiscussion": null,
            "messages": [
                {"id": 10, "role": "user", "content": "初始消息"},
                {"id": 12, "role": "user", "content": "当前消息"}
            ],
            "observations": [
                {"id": 5, "kind": "progress", "priority": "low", "sourceType": "task", "content": "低优旧观察5：".to_owned() + &"旧".repeat(220)},
                {"id": 6, "kind": "fact", "sourceType": "manual", "content": "普通旧观察6：".to_owned() + &"中".repeat(220)},
                {"id": 19, "kind": "constraint", "priority": "high", "sourceType": "board_post", "content": "高优约束19：".to_owned() + &"约".repeat(220)},
                {"id": 20, "kind": "constraint", "priority": "high", "sourceType": "board_post", "content": "高优约束20：".to_owned() + &"束".repeat(220)}
            ],
            "verification": [],
            "tasks": [],
            "targetTask": null
        });
        // Tight window keeps budget.observations at the 600-char floor (per-item cap = 200 chars,
        // ~287 chars per high-priority JSON item), so id=19 and id=20 consume ~574 chars and
        // leave only ~26 chars, forcing lower-ID id=5 and id=6 to be skipped by budget.
        let full = coordinator_model_context(
            &input(&context),
            None,
            ContextWindow {
                size: 8_000,
                used: 0,
            },
        );
        let sent_ids: Vec<i64> = full.payload["observations"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["id"].as_i64())
            .collect();
        assert_eq!(sent_ids, vec![19, 20]);
        assert_eq!(full.snapshot.seen_observation_ids(), vec![19, 20]);
        assert_eq!(full.snapshot.max_message_id(), 12);
    }
}
