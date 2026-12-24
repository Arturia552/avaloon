use crate::{
    AgentConfig,
    process::{AgentSession, Cancellation, Invocation},
    repo::log,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

const COUNTERS: [&str; 3] = ["input", "cached", "output"];
pub(super) const NATIVE_DIRECT_USAGE_PROTOCOL: &str = "native-v1";

#[derive(Clone)]
pub(super) enum CallMeta {
    Decision {
        modules: Value,
        sync_mode: &'static str,
    },
    Repair {
        sync_mode: Option<&'static str>,
    },
    NativeDirect {
        sync_mode: &'static str,
    },
    Capsule {
        native: bool,
    },
}

pub(super) fn outcome<T>(result: &Result<T>, cancel: &Cancellation) -> &'static str {
    if result.is_ok() {
        "completed"
    } else if cancel.is_cancelled() {
        "cancelled"
    } else {
        "failed"
    }
}

pub(super) struct Meter {
    call: Value,
    started: Instant,
    tools: HashSet<String>,
}

impl Meter {
    pub(super) fn new(
        lead: &AgentConfig,
        session: AgentSession<'_>,
        args: &Invocation<'_>,
    ) -> Self {
        let mode = match session {
            AgentSession::Ephemeral => "ephemeral",
            AgentSession::New => "new",
            AgentSession::Resume { .. } => "resume",
            AgentSession::Fork { .. } => "fork",
        };
        let model = lead
            .model
            .as_deref()
            .filter(|m| !m.is_empty() && *m != "default");
        Self {
            call: json!({
                "kind":"coordinator_call", "provider":lead.provider, "sessionMode":mode,
                "model":model, "modelSource":model.map(|_| "configured"),
                "thread":null, "turnId":null, "contextUsage":null,
                "input":null, "cached":null, "output":null, "tokenSource":null,
                "promptBytes":{"system":args.system_prompt.map_or(0, str::len),
                    "prompt":args.prompt.len(), "schema":args.schema.map_or(0, str::len)}
            }),
            started: Instant::now(),
            tools: HashSet::new(),
        }
    }

    pub(super) fn observe(&mut self, event: &Value, emit: &mut impl FnMut(&Value)) {
        match event["kind"].as_str() {
            Some("usage_request") if event["correctionBytes"].is_u64() => {
                emit(&self.finish("invalid_reply"));
                self.started = Instant::now();
                self.tools.clear();
                self.call["promptBytes"] = json!({"correction":event["correctionBytes"]});
                for key in ["input", "cached", "output", "contextUsage", "tokenSource"] {
                    self.call[key] = Value::Null;
                }
                return;
            }
            Some("usage_request" | "session_config") => {
                if let Some(model) = event["model"]
                    .as_str()
                    .filter(|m| !m.is_empty() && *m != "default")
                {
                    self.call["model"] = json!(model);
                    self.call["modelSource"] = json!("session");
                }
                if event["kind"] == "usage_request" {
                    self.call["promptBytes"]["schema"] = event["schemaBytes"].clone();
                    return;
                }
            }
            Some("thread" | "turn_received" | "turn_status") => {
                for key in ["thread", "turnId"] {
                    if event[key].is_string() {
                        self.call[key] = event[key].clone();
                    }
                }
                if event["status"] == "interrupted" {
                    self.call["outcome"] = json!("interrupted");
                }
            }
            Some("command" | "search" | "tool" | "subagent_call") => {
                if let Some(op) = event["op"].as_str() {
                    self.tools.insert(op.to_owned());
                }
            }
            Some("context_usage") => {
                let source = if self.call["provider"] == "codex" {
                    "estimated"
                } else {
                    "reported"
                };
                self.call["contextUsage"] = json!({
                    "used":event["used"], "size":event["size"], "source":source
                });
                if event["threadTotal"].is_object() {
                    self.call["threadTotal"] = event["threadTotal"].clone();
                }
            }
            Some("usage" | "usage_partial") => {
                self.call["tokenSource"] = if self.call["provider"] == "codex" {
                    json!("thread_delta")
                } else {
                    json!("response")
                };
                for key in COUNTERS {
                    self.call[key] = json!(event[key].as_u64());
                }
                return;
            }
            _ => {}
        }
        emit(event);
    }

    pub(super) fn finish(&self, outcome: &str) -> Value {
        let mut call = self.call.clone();
        call["durationMs"] = json!(self.started.elapsed().as_millis());
        call["toolCalls"] =
            if self.tools.is_empty() && outcome != "completed" && outcome != "invalid_reply" {
                Value::Null
            } else {
                json!(self.tools.len())
            };
        if call["outcome"].is_null() || outcome == "cancelled" {
            call["outcome"] = json!(outcome);
        }
        call
    }
}

pub(super) fn record_call(
    db: &Connection,
    session: &str,
    token: &str,
    event: &Value,
    meta: &CallMeta,
) -> Result<()> {
    let mut call = event.clone();
    match meta {
        CallMeta::Decision { modules, sync_mode } => {
            call["protocolVersion"] =
                Value::String(format!("decision-v{}", super::PROTOCOL_VERSION));
            call["syncMode"] = json!(sync_mode);
            if !call["promptBytes"]["correction"].is_null() {
                call["purpose"] = json!("correction");
            } else {
                call["purpose"] = json!("decision");
                let schema = call["promptBytes"]["schema"].clone();
                call["promptBytes"] = modules.clone();
                call["promptBytes"]["schema"] = schema;
            }
        }
        CallMeta::Repair { sync_mode } => {
            call["protocolVersion"] =
                Value::String(format!("decision-v{}", super::PROTOCOL_VERSION));
            call["syncMode"] = json!(sync_mode);
            if !call["promptBytes"]["correction"].is_null() {
                call["purpose"] = json!("correction");
            } else {
                call["purpose"] = json!("repair");
            }
        }
        CallMeta::NativeDirect { sync_mode } => {
            call["protocolVersion"] = json!(NATIVE_DIRECT_USAGE_PROTOCOL);
            call["syncMode"] = json!(sync_mode);
            call["purpose"] = json!("native");
        }
        CallMeta::Capsule { native } => {
            call["protocolVersion"] = if *native {
                json!(NATIVE_DIRECT_USAGE_PROTOCOL)
            } else {
                Value::String(format!("decision-v{}", super::PROTOCOL_VERSION))
            };
            call["syncMode"] = json!("capsule");
            if !call["promptBytes"]["correction"].is_null() {
                call["purpose"] = json!("correction");
            } else {
                call["purpose"] = json!("capsule");
            }
        }
    }
    if call["provider"] == "codex" {
        let thread = call["thread"].as_str();
        let turn = call["turnId"].as_str();
        // Prefer an already recorded turn on replay, otherwise use the latest baseline.
        let previous: Option<Value> = db
            .query_row(
                "SELECT event FROM timeline WHERE requirement=? AND task IS NULL
             AND event->>'$.kind'='coordinator_call' AND event->>'$.provider'='codex'
             AND event->>'$.thread'=? AND event->>'$.turnId' IS NOT NULL
             ORDER BY (event->>'$.turnId'=?) DESC, id DESC LIMIT 1",
                params![session, thread, turn],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(prev) = &previous
            && prev["turnId"] == call["turnId"]
        {
            return Ok(());
        }
        let fresh =
            previous.is_none() && matches!(call["sessionMode"].as_str(), Some("new" | "ephemeral"));
        for key in COUNTERS {
            let total = call[key].as_u64();
            call["threadTotal"][key] = json!(total);
            // A gap or rollback invalidates this delta only. Keep the new snapshot as the next baseline.
            if !fresh {
                let base = previous
                    .as_ref()
                    .and_then(|p| p["threadTotal"][key].as_u64());
                call[key] = json!(total.zip(base).and_then(|(n, b)| n.checked_sub(b)));
            }
        }
    }
    log(db, session, None, Some(token), &call)
}

pub(crate) fn calls(db: &Connection, session: &str, token: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare(
        "SELECT event FROM timeline WHERE requirement=? AND task IS NULL AND attempt=?
         AND event->>'$.kind'='coordinator_call' ORDER BY id",
    )?;
    Ok(stmt
        .query_map(params![session, token], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn analysis(db: &Connection, session: &str, token: &str) -> Result<Option<Value>> {
    Ok(db
        .query_row(
            "SELECT event FROM timeline WHERE requirement=? AND task IS NULL AND attempt=?
         AND event->>'$.kind'='coordinator_analysis' ORDER BY id DESC LIMIT 1",
            params![session, token],
            |row| row.get(0),
        )
        .optional()?)
}

pub(super) fn record_analysis(
    db: &Connection,
    session: &str,
    token: &str,
    source: i64,
    duration_ms: u128,
    outcome: &str,
) -> Result<()> {
    if analysis(db, session, token)?.is_some() {
        return Ok(());
    }
    let calls = calls(db, session, token)?;
    let mut summary = json!({
        "kind":"coordinator_analysis", "sourceMessage":source, "calls":calls.len(),
        "durationMs":duration_ms, "outcome":outcome, "promptBytes":{},
        "contextUsage":calls.last().map(|c| &c["contextUsage"])
    });
    for key in [
        "provider",
        "model",
        "modelSource",
        "protocolVersion",
        "syncMode",
        "tokenSource",
    ] {
        summary[key] = calls
            .first()
            .filter(|first| calls.iter().all(|c| c[key] == first[key]))
            .map_or(Value::Null, |c| c[key].clone());
    }
    for key in ["input", "cached", "output", "toolCalls"] {
        let total = calls
            .iter()
            .try_fold(0u64, |n, c| n.checked_add(c[key].as_u64()?));
        summary[key] = if calls.is_empty() {
            Value::Null
        } else {
            json!(total)
        };
    }
    for call in &calls {
        if let Some(modules) = call["promptBytes"].as_object() {
            for (key, bytes) in modules {
                let size = summary["promptBytes"]
                    .get(key)
                    .map_or(Some(0u64), Value::as_u64);
                summary["promptBytes"][key] =
                    json!(size.zip(bytes.as_u64()).and_then(|(a, b)| a.checked_add(b)));
            }
        }
    }
    log(db, session, None, Some(token), &summary)
}
