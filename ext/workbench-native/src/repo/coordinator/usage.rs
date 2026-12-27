use crate::{
    AgentConfig,
    process::{AgentSession, Cancellation, Invocation, has_usage_counts, is_activity_event},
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
            has_activity: false,
        }
    }

    pub(super) fn with_thread(mut self, thread: Option<&str>) -> Self {
        if let Some(thread) = thread {
            self.call["thread"] = json!(thread);
        }
        self
    }

    fn observe_turn_identity(&mut self, event: &Value) {
        for key in ["thread", "turnId"] {
            if event[key].is_string() {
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
                for key in ["input", "cached", "output", "contextUsage", "tokenSource"] {
                    self.call[key] = Value::Null;
                }
                if let Some(obj) = self.call.as_object_mut() {
                    obj.remove("inputIncludesCache");
                    obj.remove("threadTotal");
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
                self.observe_turn_identity(event);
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
                self.observe_turn_identity(event);
                self.call["tokenSource"] = if self.call["provider"] == "codex" {
                    json!("thread_delta")
                } else {
                    json!("response")
                };
                for key in COUNTERS {
                    self.call[key] = json!(event[key].as_u64());
                }
                if let Some(obj) = self.call.as_object_mut() {
                    if let Some(flag) = event["inputIncludesCache"].as_bool() {
                        obj.insert("inputIncludesCache".into(), json!(flag));
                    } else {
                        obj.remove("inputIncludesCache");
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
            && let Some(counts) = call
                .get("threadTotal")
                .filter(|v| v.is_object())
                .map(|thread_total| COUNTERS.map(|key| thread_total[key].as_u64()))
                .filter(|counts| counts.iter().any(Option::is_some))
        {
            for (key, value) in COUNTERS.into_iter().zip(counts) {
                call[key] = json!(value);
            }
            call["tokenSource"] = json!("thread_delta_snapshot");
            call["usageSnapshot"] = json!(true);
        }
        if matches!(call["outcome"].as_str(), Some("cancelled" | "interrupted"))
            && !has_usage_counts(&call)
            && call["contextUsage"].is_null()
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
    if !calls.is_empty()
        && calls
            .iter()
            .all(|c| c["inputIncludesCache"].as_bool() == Some(true))
    {
        summary["inputIncludesCache"] = json!(true);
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
    fn meter_propagates_clears_and_resets_input_includes_cache() {
        let lead = antigravity_config();
        let inv = sample_invocation();
        let mut meter = Meter::new(&lead, AgentSession::New, &inv);
        let mut emitted = Vec::new();

        // Initial call has no inputIncludesCache field.
        assert!(meter.finish("completed").get("inputIncludesCache").is_none());

        // usage_partial forwards boolean true.
        meter.observe(
            &json!({
                "kind": "usage_partial",
                "input": 1200,
                "cached": 200,
                "output": 50,
                "inputIncludesCache": true
            }),
            &mut |e| emitted.push(e.clone()),
        );
        assert!(emitted.is_empty());
        assert_eq!(meter.finish("completed")["inputIncludesCache"], json!(true));

        // Subsequent usage without inputIncludesCache removes the stale value.
        meter.observe(
            &json!({
                "kind": "usage",
                "input": 1000,
                "cached": null,
                "output": 80
            }),
            &mut |e| emitted.push(e.clone()),
        );
        assert!(meter.finish("completed").get("inputIncludesCache").is_none());

        // Explicit boolean false is forwarded, then true is forwarded before correction reset.
        meter.observe(
            &json!({
                "kind": "usage",
                "input": 1000,
                "cached": 200,
                "output": 80,
                "inputIncludesCache": false
            }),
            &mut |e| emitted.push(e.clone()),
        );
        assert_eq!(
            meter.finish("completed")["inputIncludesCache"],
            json!(false)
        );

        meter.observe(
            &json!({
                "kind": "usage",
                "input": 1200,
                "cached": 200,
                "output": 80,
                "inputIncludesCache": true
            }),
            &mut |e| emitted.push(e.clone()),
        );
        assert_eq!(meter.finish("completed")["inputIncludesCache"], json!(true));

        // correctionBytes flushes invalid_reply with the flag, then clears it on the reset meter.
        meter.observe(
            &json!({"kind": "usage_request", "correctionBytes": 64}),
            &mut |e| emitted.push(e.clone()),
        );
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0]["outcome"], "invalid_reply");
        assert_eq!(emitted[0]["inputIncludesCache"], json!(true));

        let reset_call = meter.finish("failed");
        assert!(reset_call.get("inputIncludesCache").is_none());
        assert!(reset_call["input"].is_null());
        assert!(reset_call["cached"].is_null());
        assert!(reset_call["output"].is_null());
        assert!(reset_call["tokenSource"].is_null());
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

            // 3. Codex call -> analysis must omit inputIncludesCache.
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
            assert!(codex_summary.get("inputIncludesCache").is_none());

            // 4. Empty calls -> analysis must omit inputIncludesCache.
            record_analysis(db, "s-usage", "tok-empty", 4, 10, "failed")?;
            let empty_summary =
                analysis(db, "s-usage", "tok-empty")?.expect("empty analysis exists");
            assert!(empty_summary.get("inputIncludesCache").is_none());
            Ok(())
        })
    }

    #[test]
    fn coordinator_usage_sql_normalizes_legacy_antigravity_without_double_counting_new_or_codex()
    -> Result<()> {
        const SQL: &str = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/coordinator-usage.sql"
        ));
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;

        st.write_silent(|db| {
            seed_session(db, "s-sql")?;
            db.execute(
                "INSERT INTO messages(id, requirement, role, content)
                 VALUES(10, 's-sql', 'user', '正常请求')",
                [],
            )?;

            let cases = [
                // Legacy Antigravity cached > input (no inputIncludesCache).
                (
                    "a-legacy-high",
                    json!({
                        "kind": "coordinator_analysis",
                        "sourceMessage": 10,
                        "provider": "antigravity",
                        "model": "m-legacy-high",
                        "protocolVersion": "decision-v6",
                        "syncMode": "full",
                        "outcome": "completed",
                        "calls": 1,
                        "input": 86_082,
                        "cached": 775_969,
                        "toolCalls": 2,
                        "durationMs": 100
                    }),
                ),
                // Legacy Antigravity cached <= input (explicit false).
                (
                    "a-legacy-low",
                    json!({
                        "kind": "coordinator_analysis",
                        "sourceMessage": 10,
                        "provider": "antigravity",
                        "model": "m-legacy-low",
                        "protocolVersion": "decision-v6",
                        "syncMode": "full",
                        "outcome": "completed",
                        "calls": 1,
                        "input": 1_000,
                        "cached": 200,
                        "inputIncludesCache": false,
                        "toolCalls": 1,
                        "durationMs": 50
                    }),
                ),
                // Legacy Antigravity missing cached stays unknown for uncached, keeps input.
                (
                    "a-legacy-missing-cached",
                    json!({
                        "kind": "coordinator_analysis",
                        "sourceMessage": 10,
                        "provider": "antigravity",
                        "model": "m-legacy-missing",
                        "protocolVersion": "decision-v6",
                        "syncMode": "full",
                        "outcome": "completed",
                        "calls": 1,
                        "input": 1_000,
                        "cached": null,
                        "toolCalls": 0,
                        "durationMs": 30
                    }),
                ),
                // New Antigravity with inputIncludesCache: true (must not add cached again).
                (
                    "a-new",
                    json!({
                        "kind": "coordinator_analysis",
                        "sourceMessage": 10,
                        "provider": "antigravity",
                        "model": "m-new",
                        "protocolVersion": "decision-v6",
                        "syncMode": "full",
                        "outcome": "completed",
                        "calls": 1,
                        "input": 862_051,
                        "cached": 775_969,
                        "inputIncludesCache": true,
                        "toolCalls": 2,
                        "durationMs": 100
                    }),
                ),
                // Same-model group mixing a legacy row and a normalized row.
                (
                    "a-mixed-legacy",
                    json!({
                        "kind": "coordinator_analysis",
                        "sourceMessage": 10,
                        "provider": "antigravity",
                        "model": "m-mixed",
                        "protocolVersion": "decision-v6",
                        "syncMode": "full",
                        "outcome": "completed",
                        "calls": 1,
                        "input": 86_082,
                        "cached": 775_969,
                        "toolCalls": 1,
                        "durationMs": 40
                    }),
                ),
                (
                    "a-mixed-new",
                    json!({
                        "kind": "coordinator_analysis",
                        "sourceMessage": 10,
                        "provider": "antigravity",
                        "model": "m-mixed",
                        "protocolVersion": "decision-v6",
                        "syncMode": "full",
                        "outcome": "completed",
                        "calls": 1,
                        "input": 862_051,
                        "cached": 775_969,
                        "inputIncludesCache": true,
                        "toolCalls": 1,
                        "durationMs": 60
                    }),
                ),
                // Codex keeps input - cached.
                (
                    "a-codex",
                    json!({
                        "kind": "coordinator_analysis",
                        "sourceMessage": 10,
                        "provider": "codex",
                        "model": "gpt-5",
                        "protocolVersion": "decision-v6",
                        "syncMode": "full",
                        "outcome": "completed",
                        "calls": 1,
                        "input": 1_000,
                        "cached": 400,
                        "toolCalls": 3,
                        "durationMs": 80
                    }),
                ),
            ];
            for (attempt, event) in cases {
                log(db, "s-sql", None, Some(attempt), &event)?;
            }

            let mut stmt = db.prepare(SQL)?;
            let mut rows = std::collections::HashMap::new();
            let iter = stmt.query_map([], |row| {
                let provider: String = row.get("provider")?;
                let model: String = row.get("model")?;
                let uncached_n: i64 = row.get("uncached_n")?;
                let uncached_tokens: Option<i64> = row.get("uncached_tokens")?;
                let input_n: i64 = row.get("input_n")?;
                let input_tokens: Option<i64> = row.get("input_tokens")?;
                Ok((
                    (provider, model),
                    (uncached_n, uncached_tokens, input_n, input_tokens),
                ))
            })?;
            for entry in iter {
                let (k, v) = entry?;
                rows.insert(k, v);
            }

            assert_eq!(
                rows.get(&("antigravity".into(), "m-legacy-high".into())),
                Some(&(1, Some(86_082), 1, Some(862_051)))
            );
            assert_eq!(
                rows.get(&("antigravity".into(), "m-legacy-low".into())),
                Some(&(1, Some(1_000), 1, Some(1_200)))
            );
            assert_eq!(
                rows.get(&("antigravity".into(), "m-legacy-missing".into())),
                Some(&(0, None, 1, Some(1_000)))
            );
            assert_eq!(
                rows.get(&("antigravity".into(), "m-new".into())),
                Some(&(1, Some(86_082), 1, Some(862_051)))
            );
            assert_eq!(
                rows.get(&("antigravity".into(), "m-mixed".into())),
                Some(&(2, Some(172_164), 2, Some(1_724_102)))
            );
            assert_eq!(
                rows.get(&("codex".into(), "gpt-5".into())),
                Some(&(1, Some(600), 1, Some(1_000)))
            );
            Ok(())
        })
    }
}
