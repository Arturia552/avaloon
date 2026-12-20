use super::{
    COORDINATOR_VERIFICATION_ITEM_MAX_CHARS, CoordinatorMode, CoordinatorPrompt,
    HISTORY_MESSAGE_MAX_CHARS, PLAN_TASKS_TOTAL_CHARS, VERIFICATION_LOG_MAX_CHARS,
    budget_discussion, budget_history, budget_plan, budget_question, budget_task, budget_tasks,
    cap_field, truncate_head_tail_counted, truncate_verification_log, truncate_verification_logs,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

type Fields = BTreeMap<String, String>;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContextSnapshot {
    session: Fields,
    tasks: BTreeMap<String, Fields>,
    target: Option<String>,
    messages: BTreeMap<i64, usize>,
    verification: BTreeMap<i64, String>,
    discussion: String,
    handoff: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ContextWindow {
    pub size: u64,
    pub used: u64,
}

#[derive(Debug)]
pub(crate) struct ModelContext {
    pub payload: Value,
    pub handoff: String,
    pub snapshot: ContextSnapshot,
    pub rebuild: bool,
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
    handoff: usize,
}

impl Budget {
    fn new(input: &CoordinatorPrompt<'_>, available: usize) -> Self {
        let targeted = input.context["targetTask"].is_object();
        let review = input.mode == CoordinatorMode::ReviewFindings;
        let planning = input.mode == CoordinatorMode::PlanFromDiscussion || input.grill_active;
        let share = |percent: usize| available * percent / 100;
        Self {
            history: if review {
                0
            } else {
                share(if targeted { 12 } else { 20 })
            },
            tasks: share(if planning {
                18
            } else if targeted {
                24
            } else {
                34
            }),
            target: share(6).clamp(256, 3_000),
            plan: share(if planning { 18 } else { 10 }).clamp(256, PLAN_TASKS_TOTAL_CHARS),
            discussion: share(if planning { 32 } else { 12 }).max(700),
            verification: share(if review { 22 } else { 8 }),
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

fn retain_latest(items: &mut Vec<Value>, mut remaining: usize) {
    items.reverse();
    items.retain(|item| {
        let cost = chars(item) + 1;
        if cost > remaining {
            return false;
        }
        remaining -= cost;
        true
    });
    items.reverse();
}

fn project_history(model: &mut Value, next: &mut ContextSnapshot, budget: &Budget) {
    if let Some(Value::Array(messages)) = model.get_mut("messages")
        && let Some(current) = messages.pop()
    {
        // Messages are immutable. Temporary attachment paths can change on every invocation.
        let content_len = |m: &Value| m["content"].as_str().map_or(0, |s| s.chars().count());
        let per_item = HISTORY_MESSAGE_MAX_CHARS.min(budget.history / 2);
        messages.retain(|m| {
            m["id"]
                .as_i64()
                .and_then(|id| next.messages.get(&id))
                .is_none_or(|sent| *sent < content_len(m).min(per_item))
        });
        let index = messages.len();
        messages.push(current);
        budget_history(messages, Some(index), per_item, budget.history);
        let current = messages.pop().expect("the current message is retained");
        retain_latest(messages, budget.history);
        messages.push(current);
        for message in messages {
            if let Some(id) = message["id"].as_i64() {
                next.messages.insert(id, content_len(message));
            }
        }
    }
    if let Some(Value::Array(events)) = model.get_mut("verification") {
        let per_item = COORDINATOR_VERIFICATION_ITEM_MAX_CHARS.min(budget.verification / 2);
        *events = truncate_verification_logs(events, per_item, usize::MAX);
        events.retain_mut(|event| {
            for key in ["command", "firstFailedCase", "lastObservedState"] {
                cap_field(event, key, per_item / 4);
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

pub(crate) fn coordinator_model_context(
    input: &CoordinatorPrompt<'_>,
    confirmed: Option<ContextSnapshot>,
    window: ContextWindow,
) -> ModelContext {
    let mut payload = input.context.clone();
    let current = payload["messages"]
        .as_array()
        .and_then(|items| items.last())
        .map_or(0, chars) as u64;
    // Reserve a quarter for rules, tools and output. Estimate one token per character.
    let size = if window.size == 0 {
        32_000
    } else {
        window.size
    };
    let ceiling = size - size / 4;
    let rebuild = confirmed.is_some() && window.used.saturating_add(current) >= ceiling;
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
    if let Some(plan) = payload.pointer_mut("/session/plan") {
        budget_plan(
            plan,
            &input.context["previousDiscussion"],
            budget.discussion,
        );
        budget_tasks(plan, &Value::Null, budget.plan, |_| true);
    }
    project_session(&mut payload, &mut snapshot, &budget);
    project_history(&mut payload, &mut snapshot, &budget);
    project_tasks(
        &mut payload,
        &input.context["targetTask"],
        &mut snapshot,
        &budget,
        incremental,
    );

    let summary = input
        .handoff_section
        .split("\n既有子任务进展：\n")
        .next()
        .unwrap_or_default()
        .trim();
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
                "messages" | "tasks" | "verification" => !v.as_array().is_some_and(Vec::is_empty),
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

    ModelContext {
        payload,
        handoff,
        snapshot,
        rebuild,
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
}
