use super::STOP_CONFIRM_TIMEOUT;
use crate::process::{
    ExecutionTimeouts, SessionPurpose, TaskControl, TaskRunError, TimeoutKind,
    codex_events::{CodexTurn, consistent_ids},
    command_event::{CommandEvent, CommandOutcome, CommandOutputBuffer},
};
use anyhow::{Context, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::time::Instant;

#[derive(Clone, Copy, Debug)]
pub(super) struct TurnWatchdog {
    pub(super) timeouts: ExecutionTimeouts,
    pub(super) stop_confirm: Duration,
}

impl TurnWatchdog {
    pub(super) fn for_session(purpose: SessionPurpose) -> Self {
        Self::for_session_with_timeouts(purpose, ExecutionTimeouts::agent())
    }

    pub(super) fn for_session_with_timeouts(
        purpose: SessionPurpose,
        mut timeouts: ExecutionTimeouts,
    ) -> Self {
        if matches!(purpose, SessionPurpose::Simplify) {
            timeouts.silence = None;
        }
        Self {
            timeouts,
            stop_confirm: STOP_CONFIRM_TIMEOUT,
        }
    }
}

pub(super) enum TurnStopReason<'a> {
    Cancelled,
    Intervened(&'a mut TaskControl),
    TimedOut(TimeoutKind),
}

pub(super) fn decline_approval_request(method: &str) -> Option<Value> {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            Some(json!({"decision":"decline"}))
        }
        "item/permissions/requestApproval" => Some(json!({"permissions":{},"scope":"turn"})),
        _ => None,
    }
}

struct NativeMessageSlot {
    hidden: bool,
    text: String,
}

struct NativeOpenCommand {
    command: String,
    output: CommandOutputBuffer,
    started: Instant,
}

struct NativeOpenTool {
    kind: &'static str,
    text: Value,
    started: Instant,
}

#[derive(Default)]
pub(super) struct NativeCodexPartial {
    order: Vec<String>,
    messages: HashMap<String, NativeMessageSlot>,
    open_commands: HashMap<String, NativeOpenCommand>,
    open_tools: HashMap<String, NativeOpenTool>,
}

fn codex_tool_event_meta(kind: &str, item: &Value) -> (&'static str, Value) {
    if kind == "webSearch" {
        return ("search", item["query"].clone());
    }
    let tool = item["tool"].as_str().unwrap_or_default();
    if kind == "collabAgentToolCall" {
        let targets = item["receiverThreadIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|id| match item["agentsStates"][id]["status"].as_str() {
                Some(status) => format!("{id} ({status})"),
                None => id.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let label = format!("子代理 {tool} {targets}").trim_end().to_owned();
        return ("subagent_call", json!(label));
    }
    let label = if let Some(server) = item["server"]
        .as_str()
        .or_else(|| item["namespace"].as_str())
        .filter(|s| !s.is_empty())
    {
        format!("{server}.{tool}")
    } else {
        tool.to_owned()
    };
    ("tool", json!(label))
}

impl NativeCodexPartial {
    fn ensure_message_slot(&mut self, id: &str) -> &mut NativeMessageSlot {
        if !self.messages.contains_key(id) {
            self.order.push(id.to_owned());
        }
        self.messages
            .entry(id.to_owned())
            .or_insert_with(|| NativeMessageSlot {
                hidden: false,
                text: String::new(),
            })
    }

    fn observe_item(&mut self, item: &Value, done: bool) {
        let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let kind = item["type"].as_str().unwrap_or_default();
        let done = done && !(kind == "commandExecution" && item["status"] == "inProgress");
        match kind {
            "agentMessage" => {
                let slot = self.ensure_message_slot(id);
                let moderated = matches!(
                    item["moderation"]["display"]["mode"].as_str(),
                    Some("hide" | "block")
                );
                let hidden_phase = item["phase"].as_str().is_some_and(|phase| {
                    !matches!(phase, "partial_answer" | "commentary" | "final_answer")
                        && item["delivery"] != "async"
                });
                if moderated || hidden_phase {
                    slot.hidden = true;
                }
                if done && let Some(text) = item["text"].as_str().filter(|s| !s.is_empty()) {
                    slot.text = text.to_owned();
                }
            }
            "commandExecution" => {
                if !done {
                    let command = item["command"].as_str().unwrap_or_default().to_owned();
                    self.open_commands
                        .entry(id.to_owned())
                        .or_insert_with(|| NativeOpenCommand {
                            command,
                            output: CommandOutputBuffer::default(),
                            started: Instant::now(),
                        });
                } else {
                    self.open_commands.remove(id);
                }
            }
            "webSearch" | "mcpToolCall" | "dynamicToolCall" | "collabAgentToolCall" => {
                if !done {
                    let (event_kind, label) = codex_tool_event_meta(kind, item);
                    self.open_tools
                        .entry(id.to_owned())
                        .or_insert_with(|| NativeOpenTool {
                            kind: event_kind,
                            text: label,
                            started: Instant::now(),
                        });
                } else {
                    self.open_tools.remove(id);
                }
            }
            _ => {}
        }
    }

    pub(super) fn observe(&mut self, method: &str, params: &Value) {
        match method {
            "item/started" => self.observe_item(&params["item"], false),
            "item/completed" => self.observe_item(&params["item"], true),
            "item/agentMessage/delta" => {
                if let (Some(id), Some(delta)) = (
                    params["itemId"].as_str().filter(|s| !s.is_empty()),
                    params["delta"].as_str().filter(|s| !s.is_empty()),
                ) {
                    self.ensure_message_slot(id).text.push_str(delta);
                }
            }
            "item/commandExecution/outputDelta" => {
                if let (Some(id), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                    && let Some(cmd) = self.open_commands.get_mut(id)
                {
                    cmd.output.push_str(delta);
                }
            }
            _ => {}
        }
    }

    pub(super) fn observe_turn_completed(
        &mut self,
        thread: &str,
        turn_id: &str,
        turn_value: &Value,
        turn: &mut CodexTurn<'_>,
        emit: &mut impl FnMut(Value),
    ) {
        let Some(items) = turn_value["items"].as_array() else {
            return;
        };
        for item in items {
            let kind = item["type"].as_str().unwrap_or_default();
            if kind == "agentMessage" {
                self.observe_item(item, true);
            } else if matches!(
                kind,
                "commandExecution"
                    | "webSearch"
                    | "mcpToolCall"
                    | "dynamicToolCall"
                    | "collabAgentToolCall"
            ) && item["status"] != "inProgress"
            {
                self.observe_item(item, true);
                turn.notify(
                    "item/completed",
                    &json!({"threadId": thread, "turnId": turn_id, "item": item}),
                    emit,
                );
            }
        }
    }

    pub(super) fn partial_reply(&self) -> String {
        let mut parts = Vec::new();
        for id in &self.order {
            if let Some(slot) = self.messages.get(id)
                && !slot.hidden
            {
                let trimmed = slot.text.trim();
                if !trimmed.is_empty() {
                    parts.push(trimmed);
                }
            }
        }
        parts.join("\n\n")
    }

    pub(super) fn cancel_open_tools(&mut self, turn_id: &str, emit: &mut impl FnMut(Value)) {
        for (id, tool) in self.open_tools.drain() {
            let duration = tool.started.elapsed().as_millis() as u64;
            emit(json!({
                "kind": tool.kind,
                "op": format!("codex:{turn_id}:item:{id}"),
                "text": tool.text,
                "exit": CommandOutcome::Cancelled.exit(None),
                "outcome": "cancelled",
                "duration": duration,
                "error": "已停止",
            }));
        }
    }

    pub(super) fn cancel_open_commands(&mut self, turn_id: &str, emit: &mut impl FnMut(Value)) {
        for (id, cmd) in self.open_commands.drain() {
            let output = cmd.output.render();
            let event = CommandEvent {
                command: &cmd.command,
                status: None,
                code: None,
                error: None,
                output: Some(output.as_str()),
                full_output: None,
            };
            let op = format!("codex:{turn_id}:item:{id}");
            let duration = cmd.started.elapsed().as_millis() as u64;
            emit(event.progress(&op, Some(duration), Some(CommandOutcome::Cancelled)));
        }
    }
}

pub(super) fn not_started(task: bool, error: impl Into<anyhow::Error>) -> anyhow::Error {
    let error = error.into();
    if task {
        error.context(TaskRunError::NotStarted)
    } else {
        error
    }
}

pub(super) fn is_turn_activity(params: &Value, thread: &str, turn: &str) -> bool {
    consistent_ids(params, thread, turn)
        && params["threadId"] == thread
        && (params["turnId"] == turn || params["turn"]["id"] == turn)
}

pub(super) fn terminal_status(turn: &Value, thread: &str, id: &str) -> Option<&'static str> {
    if turn["id"] != id || !consistent_ids(turn, thread, id) {
        return None;
    }
    match turn["status"].as_str()? {
        "interrupted" => Some("interrupted"),
        "completed" => Some("completed"),
        "failed" => Some("failed"),
        _ => None,
    }
}

pub(super) fn read_terminal_status(
    reply: &Value,
    thread: &str,
    id: &str,
) -> Option<(&'static str, Value)> {
    let snapshot = &reply["thread"];
    if snapshot["id"] != thread
        || !consistent_ids(reply, thread, id)
        || snapshot["status"]["type"] == "active"
    {
        return None;
    }
    let mut matches = snapshot["turns"]
        .as_array()?
        .iter()
        .filter(|turn| turn["id"] == id);
    let turn = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some((terminal_status(turn, thread, id)?, turn["error"].clone()))
}

pub(super) fn confirmed_thread<'a>(
    result: &'a Value,
    method: &str,
    expected: Option<uuid::Uuid>,
) -> anyhow::Result<&'a str> {
    let thread = result["thread"]["id"].as_str().unwrap_or_default();
    let id = uuid::Uuid::parse_str(thread).context("Codex 未返回有效的会话标识")?;
    if let Some(expected) = expected {
        if method == "thread/resume" {
            ensure!(id == expected, "Codex 未确认原任务会话");
        } else {
            ensure!(
                id != expected
                    && result["thread"]["forkedFromId"]
                        .as_str()
                        .and_then(|parent| uuid::Uuid::parse_str(parent).ok())
                        == Some(expected),
                "Codex 未从预期会话派生新的任务会话"
            );
        }
    }
    Ok(thread)
}
