use crate::{
    AgentConfig,
    process::{
        AgentSession, Cancellation, CodexBaseline, CodexUsageCounters, Invocation,
        apply_codex_usage_delta, has_usage_counts, is_activity_event,
    },
    prompts::context::{compatible_usage, prefer_window},
    repo::log,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

const METER_COUNTERS: [&str; 6] = ["input", "cached", "output", "total", "thought", "cachedWrite"];
const METER_OPTIONAL_META: [&str; 8] = [
    "rawUsage",
    "cacheInclusion",
    "inputIncludesCache",
    "thoughtInOutput",
    "cachedWriteInInput",
    "totalSource",
    "threadTotal",
    "usageSnapshot",
];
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
    has_activity: bool,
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
        let initial_thread = match session {
            AgentSession::Resume { thread, .. } if !thread.is_empty() => Some(thread),
            _ => None,
        };
        let model = lead
            .model
            .as_deref()
            .filter(|m| !m.is_empty() && *m != "default");
        Self {
            call: json!({
                "kind":"coordinator_call", "provider":lead.provider, "sessionMode":mode,
                "model":model, "modelSource":model.map(|_| "configured"),
                "thread":initial_thread, "turnId":null, "contextUsage":null,
                "input":null, "cached":null, "output":null,
                "total":null, "thought":null, "cachedWrite":null, "tokenSource":null,
                "promptBytes":{"system":args.system_prompt.map_or(0, str::len),
                    "prompt":args.prompt.len(), "schema":args.schema.map_or(0, str::len)}
            }),
            started: Instant::now(),
            tools: HashSet::new(),
            has_activity: false,
        }
    }

    pub(super) fn with_thread(mut self, thread: Option<&str>) -> Self {
        if let Some(thread) = thread.filter(|s| !s.is_empty()) {
            self.call["thread"] = json!(thread);
        }
        self
    }

    fn observe_turn_identity(&mut self, event: &Value) {
        if !compatible_usage(&self.call["contextUsage"], event) {
            self.call["contextUsage"] = Value::Null;
            self.call["threadTotal"] = Value::Null;
        }
        for key in ["thread", "turnId"] {
            if event[key].as_str().is_some_and(|s| !s.is_empty()) {
                self.call[key] = event[key].clone();
            }
        }
    }

    pub(super) fn observe(&mut self, event: &Value, emit: &mut impl FnMut(&Value)) {
        if is_activity_event(event) {
            self.has_activity = true;
        }
        match event["kind"].as_str() {
            Some("usage_request") if event["correctionBytes"].is_u64() => {
                emit(&self.finish("invalid_reply"));
                self.started = Instant::now();
                self.tools.clear();
                self.has_activity = false;
                self.call["promptBytes"] = json!({"correction":event["correctionBytes"]});
                for key in METER_COUNTERS {
                    self.call[key] = Value::Null;
                }
                for key in ["contextUsage", "tokenSource", "turnId"] {
                    self.call[key] = Value::Null;
                }
                if let Some(obj) = self.call.as_object_mut() {
                    for key in METER_OPTIONAL_META {
                        obj.remove(key);
                    }
                    obj.remove("noUsage");
                    obj.remove("outcome");
                }
                return;
            }
            Some("usage_request" | "session_config") => {
                if !compatible_usage(&self.call["contextUsage"], event) {
                    self.call["contextUsage"] = Value::Null;
                }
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
                self.observe_turn_identity(event);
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
                if !compatible_usage(&self.call, event) {
                    return;
                }
                let is_codex = self.call["provider"] == "codex";
                let mut ctx = json!({
                    "provider": self.call["provider"],
                    "used": event["used"],
                    "size": event["size"],
                    "source": event["source"],
                });
                for key in ["thread", "turnId", "model", "origin", "sampledAt"] {
                    if !event[key].is_null() {
                        ctx[key] = event[key].clone();
                    }
                }
                if ctx["model"].is_null() {
                    ctx["model"] = self.call["model"].clone();
                }
                let previous = &self.call["contextUsage"];
                if prefer_window(&ctx, previous) {
                    self.observe_turn_identity(event);
                    self.call["contextUsage"] = ctx;
                } else if self.call["threadTotal"].is_object()
                    && event["sampledAt"].as_i64() < previous["sampledAt"].as_i64()
                {
                    return;
                }
                if is_codex {
                    if let Some(observed) = event
                        .get("threadTotal")
                        .and_then(CodexUsageCounters::from_json_value)
                    {
                        let merged = self
                            .call
                            .get("threadTotal")
                            .and_then(CodexUsageCounters::from_json_value)
                            .map_or(observed, |prev| prev.merge_baseline(observed));
                        self.call["threadTotal"] = merged.to_json();
                    }
                } else if event["threadTotal"].is_object() {
                    self.call["threadTotal"] = event["threadTotal"].clone();
                }
            }
            Some("usage" | "usage_partial") => {
                self.observe_turn_identity(event);
                let is_codex = self.call["provider"] == "codex";
                self.call["tokenSource"] = if event["tokenSource"].is_string() {
                    event["tokenSource"].clone()
                } else if is_codex {
                    json!("thread_delta")
                } else {
                    json!("response")
                };
                self.call["input"] = json!(event["input"].as_u64());
                self.call["cached"] = json!(event["cached"].as_u64());
                self.call["output"] = json!(event["output"].as_u64());
                self.call["total"] = json!(event["total"].as_u64());
                self.call["thought"] = json!(
                    event["thought"]
                        .as_u64()
                        .or_else(|| event["reasoning"].as_u64())
                );
                self.call["cachedWrite"] = json!(event["cachedWrite"].as_u64());
                if let Some(obj) = self.call.as_object_mut() {
                    obj.remove("usageSnapshot");
                    if event["rawUsage"].is_object() {
                        obj.insert("rawUsage".into(), event["rawUsage"].clone());
                    } else {
                        obj.remove("rawUsage");
                    }
                    for key in ["cacheInclusion", "totalSource"] {
                        if let Some(val) = event[key].as_str() {
                            obj.insert(key.into(), json!(val));
                        } else {
                            obj.remove(key);
                        }
                    }
                    if !is_codex && event["total"].is_u64() && !obj.contains_key("totalSource") {
                        obj.insert("totalSource".into(), json!("reported"));
                    }
                    for key in ["inputIncludesCache", "thoughtInOutput", "cachedWriteInInput"] {
                        if let Some(flag) = event[key].as_bool() {
                            obj.insert(key.into(), json!(flag));
                        } else {
                            obj.remove(key);
                        }
                    }
                    if is_codex {
                        let observed = event
                            .get("threadTotal")
                            .and_then(CodexUsageCounters::from_json_value)
                            .unwrap_or_else(|| CodexUsageCounters::from_event(event));
                        if observed.has_any() {
                            obj.insert("threadTotal".into(), observed.to_json());
                        }
                    } else if event["threadTotal"].is_object() {
                        obj.insert("threadTotal".into(), event["threadTotal"].clone());
                    }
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
        if call["provider"] == "codex"
            && !has_usage_counts(&call)
            && let Some(totals) = call
                .get("threadTotal")
                .and_then(CodexUsageCounters::from_json_value)
        {
            totals.write_codex_fields(&mut call);
            call["tokenSource"] = json!("thread_delta_snapshot");
            call["usageSnapshot"] = json!(true);
            call["rawUsage"] = totals.to_raw_codex_json();
        }
        if matches!(call["outcome"].as_str(), Some("cancelled" | "interrupted"))
            && !has_usage_counts(&call)
            && (call["contextUsage"].is_null() || call["contextUsage"]["source"] == "unknown")
            && !self.has_activity
        {
            call["noUsage"] = json!(true);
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
        let thread = call["thread"].as_str().filter(|s| !s.is_empty());
        let turn = call["turnId"].as_str().filter(|s| !s.is_empty());
        let has_observed_usage = has_usage_counts(&call)
            || call
                .get("threadTotal")
                .and_then(CodexUsageCounters::from_json_value)
                .is_some();
        let mut prev_baseline = CodexUsageCounters::default();
        if let Some(thread) = thread
            && (turn.is_some() || has_observed_usage)
        {
            let mut stmt = db.prepare_cached(
                "SELECT event->>'$.turnId',
                        CASE WHEN json_type(event, '$.threadTotal')='object'
                             THEN event->>'$.threadTotal' END
                 FROM timeline
                 WHERE requirement=?1 AND task IS NULL
                   AND event->>'$.kind'='coordinator_call'
                   AND event->>'$.provider'='codex'
                   AND event->>'$.thread'=?2
                 ORDER BY id DESC",
            )?;
            let mut rows = stmt.query(params![session, thread])?;
            while let Some(row) = rows.next()? {
                if let Some(turn) = turn
                    && row.get::<_, Option<String>>(0)?.as_deref() == Some(turn)
                {
                    return Ok(());
                }
                if has_observed_usage && !prev_baseline.has_all() {
                    if let Some(raw) = row.get::<_, Option<String>>(1)?
                        && let Some(counters) = CodexUsageCounters::from_json_str(&raw)
                    {
                        prev_baseline = prev_baseline.merge_older(counters);
                    }
                    if turn.is_none() && prev_baseline.has_all() {
                        break;
                    }
                }
            }
        }
        if has_observed_usage {
            let prev = prev_baseline.has_any().then_some(prev_baseline);
            let baseline = if matches!(call["sessionMode"].as_str(), Some("new" | "ephemeral")) {
                CodexBaseline::fresh(prev)
            } else {
                CodexBaseline::inherited(prev)
            };
            let _ = apply_codex_usage_delta(&mut call, baseline);
        } else if let Some(obj) = call.as_object_mut() {
            obj.remove("threadTotal");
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
    let ended_with_rollover = db
        .query_row(
            "SELECT event->>'$.kind'='coordinator_context_rollover'
             FROM timeline WHERE requirement=? AND task IS NULL AND attempt=?
               AND event->>'$.kind' IN ('coordinator_call','coordinator_context_rollover')
             ORDER BY id DESC LIMIT 1",
            params![session, token],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    let last = calls.last().filter(|_| !ended_with_rollover);
    let mut summary = json!({
        "kind":"coordinator_analysis", "sourceMessage":source, "calls":calls.len(),
        "durationMs":duration_ms, "outcome":outcome, "promptBytes":{},
        "contextUsage":last.map(|c| &c["contextUsage"]),
        "thread":last.map(|c| &c["thread"]),
        "turnId":last.map(|c| &c["turnId"]),
        "threadTotal":last.map(|c| &c["threadTotal"])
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
    if !calls.is_empty() {
        if calls
            .iter()
            .all(|c| c["inputIncludesCache"].as_bool() == Some(true))
        {
            summary["inputIncludesCache"] = json!(true);
        }
        for key in ["cacheInclusion", "totalSource"] {
            if let Some(first) = calls[0][key].as_str()
                && calls.iter().all(|c| c[key].as_str() == Some(first))
            {
                summary[key] = json!(first);
            }
        }
        for key in ["thoughtInOutput", "cachedWriteInInput"] {
            if let Some(first) = calls[0][key].as_bool()
                && calls.iter().all(|c| c[key].as_bool() == Some(first))
            {
                summary[key] = json!(first);
            }
        }
    }
    for key in [
        "input",
        "cached",
        "output",
        "total",
        "thought",
        "cachedWrite",
        "toolCalls",
    ] {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::State;
    use std::path::Path;

    fn sample_invocation() -> Invocation<'static> {
        Invocation {
            dir: Path::new("."),
            system_prompt: Some("sys"),
            prompt: "hello",
            schema: None,
            images: &[],
        }
    }

    fn antigravity_config() -> AgentConfig {
        AgentConfig {
            provider: "antigravity".into(),
            model: Some("gemini-3-pro".into()),
            effort: None,
        }
    }

    fn seed_session(db: &Connection, session: &str) -> Result<()> {
        db.execute("INSERT OR IGNORE INTO projects(root) VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, branch, base)
             VALUES(?, '/repo', 'usage test', 'running', 'main', 'base')",
            [session],
        )?;
        Ok(())
    }

    #[test]
    fn repair_without_window_clears_decision_and_preserves_business_usage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        let config = antigravity_config();
        let inv = sample_invocation();
        st.write_silent(|db| {
            seed_session(db, "repair")?;
            let mut meter = Meter::new(&config, AgentSession::New, &inv);
            for ev in [
                json!({"kind":"thread","thread":"t"}),
                json!({"kind":"context_usage","thread":"t","origin":"usage_update",
                    "source":"reported","sampledAt":20,"used":0,"size":100}),
                json!({"kind":"context_usage","thread":"t","origin":"usage_command","source":"reported",
                    "sampledAt":25,"used":88,"size":100,"threadTotal":{"total":400}}),
                json!({"kind":"context_usage","thread":"t","source":"unknown","sampledAt":10}),
                json!({"kind":"context_usage","thread":"other","source":"unknown","sampledAt":30}),
                json!({"kind":"usage","total":4})
            ] {
                meter.observe(&ev, &mut |_| {});
            }
            let decision = meter.finish("completed");
            assert_eq!(decision["contextUsage"]["used"], 0);
            assert_eq!(decision["contextUsage"]["sampledAt"], 20);
            assert_eq!(decision["threadTotal"]["total"], 400);
            let meta = CallMeta::Decision { modules: json!({}), sync_mode: "full" };
            record_call(db, "repair", "a", &decision, &meta)?;
            record_call(db, "repair", "b", &decision, &meta)?;
            log(db, "repair", None, Some("b"), &json!({"kind":"coordinator_context_rollover"}))?;
            record_analysis(db, "repair", "b", 1, 10, "failed")?;
            let rolled = analysis(db, "repair", "b")?.expect("analysis");
            assert!(rolled["contextUsage"].is_null());
            assert!(rolled["threadTotal"].is_null());
            assert_eq!(rolled["total"], 4);
            let mut repair = Meter::new(&config, AgentSession::New, &inv).with_thread(Some("t"));
            repair.observe(&json!({"kind":"usage","total":5}), &mut |_| {});
            let meta = CallMeta::Repair { sync_mode: None };
            record_call(db, "repair", "a", &repair.finish("completed"), &meta)?;
            record_analysis(db, "repair", "a", 1, 10, "completed")?;
            let summary = analysis(db, "repair", "a")?.expect("analysis");
            assert!(summary["contextUsage"].is_null());
            assert_eq!(summary["total"], 9);
            meter.observe(&json!({"kind":"usage_request","correctionBytes":20}), &mut |_| {});
            assert!(meter.finish("completed")["contextUsage"].is_null());
            Ok(())
        })
    }

    #[test]
    fn record_analysis_sets_input_includes_cache_only_when_all_non_empty_calls_are_true()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        let meta = CallMeta::Decision {
            modules: json!({"prompt": 10}),
            sync_mode: "full",
        };
        let inv = sample_invocation();

        st.write_silent(|db| {
            seed_session(db, "s-usage")?;

            // 1. All calls have inputIncludesCache == true -> analysis sets inputIncludesCache: true.
            for (input, cached, output) in
                [(862_051_u64, 775_969_u64, 8_633_u64), (1_200, 200, 100)]
            {
                let mut meter = Meter::new(&antigravity_config(), AgentSession::New, &inv);
                meter.observe(
                    &json!({
                        "kind": "usage",
                        "input": input,
                        "cached": cached,
                        "output": output,
                        "inputIncludesCache": true
                    }),
                    &mut |_| {},
                );
                record_call(
                    db,
                    "s-usage",
                    "tok-all-true",
                    &meter.finish("completed"),
                    &meta,
                )?;
            }
            record_analysis(db, "s-usage", "tok-all-true", 1, 50, "completed")?;
            let all_true = analysis(db, "s-usage", "tok-all-true")?.expect("analysis exists");
            assert_eq!(all_true["inputIncludesCache"], json!(true));
            assert_eq!(all_true["input"], json!(863_251));
            assert_eq!(all_true["cached"], json!(776_169));

            // 2. Mixed calls (one true, one missing) -> analysis must omit inputIncludesCache.
            let mut m1 = Meter::new(&antigravity_config(), AgentSession::New, &inv);
            m1.observe(
                &json!({
                    "kind": "usage",
                    "input": 1_200,
                    "cached": 200,
                    "output": 100,
                    "inputIncludesCache": true
                }),
                &mut |_| {},
            );
            record_call(db, "s-usage", "tok-mixed", &m1.finish("completed"), &meta)?;

            let mut m2 = Meter::new(&antigravity_config(), AgentSession::New, &inv);
            m2.observe(
                &json!({
                    "kind": "usage",
                    "input": 500,
                    "cached": null,
                    "output": 50
                }),
                &mut |_| {},
            );
            record_call(db, "s-usage", "tok-mixed", &m2.finish("completed"), &meta)?;
            record_analysis(db, "s-usage", "tok-mixed", 2, 50, "completed")?;
            let mixed = analysis(db, "s-usage", "tok-mixed")?.expect("mixed analysis exists");
            assert!(mixed.get("inputIncludesCache").is_none());

            // 3. Codex call -> analysis propagates Codex inclusive metadata.
            let codex = AgentConfig {
                provider: "codex".into(),
                model: Some("gpt-5".into()),
                effort: None,
            };
            let mut mc = Meter::new(&codex, AgentSession::New, &inv);
            mc.observe(&json!({"kind": "thread", "thread": "th-1"}), &mut |_| {});
            mc.observe(
                &json!({"kind": "turn_received", "thread": "th-1", "turnId": "turn-1"}),
                &mut |_| {},
            );
            mc.observe(
                &json!({"kind": "usage", "input": 1_000, "cached": 400, "output": 200}),
                &mut |_| {},
            );
            record_call(db, "s-usage", "tok-codex", &mc.finish("completed"), &meta)?;
            record_analysis(db, "s-usage", "tok-codex", 3, 50, "completed")?;
            let codex_summary =
                analysis(db, "s-usage", "tok-codex")?.expect("codex analysis exists");
            assert_eq!(codex_summary["inputIncludesCache"], json!(true));
            assert_eq!(codex_summary["cacheInclusion"], json!("included"));
            assert_eq!(codex_summary["thoughtInOutput"], json!(true));

            // 4. Empty calls -> analysis must omit inputIncludesCache.
            record_analysis(db, "s-usage", "tok-empty", 4, 10, "failed")?;
            let empty_summary =
                analysis(db, "s-usage", "tok-empty")?.expect("empty analysis exists");
            assert!(empty_summary.get("inputIncludesCache").is_none());
            Ok(())
        })
    }
}
