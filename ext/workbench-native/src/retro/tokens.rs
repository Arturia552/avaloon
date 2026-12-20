use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Default)]
struct Counter {
    sum: u64,
    missing: bool,
}

impl Counter {
    fn add(&mut self, value: Option<u64>) {
        if let Some(n) = value.and_then(|n| self.sum.checked_add(n)) {
            self.sum = n;
        } else {
            self.missing = true;
        }
    }
}

#[derive(Default)]
struct Totals {
    records: usize,
    recorded: bool,
    input: Counter,
    cached: Counter,
    output: Counter,
}

fn hit_rate(cached: u64, input: u64) -> Option<f64> {
    (input > 0).then(|| (cached as f64 / input as f64 * 1000.0).round() / 1000.0)
}

impl Totals {
    fn add(&mut self, input: Option<u64>, cached: Option<u64>, output: Option<u64>) {
        self.records += 1;
        self.recorded |= input.is_some() || cached.is_some() || output.is_some();
        self.input.add(input);
        self.cached.add(cached);
        self.output.add(output);
    }

    fn fields(&self, mut row: Value) -> Value {
        let complete = |c: &Counter| (self.records != 0 && !c.missing).then_some(c.sum);
        let input = complete(&self.input);
        let cached = complete(&self.cached);
        let output = complete(&self.output);
        row["records"] = json!(self.records);
        row["recorded"] = json!(self.recorded);
        row["input"] = json!(input);
        row["cached"] = json!(cached);
        row["output"] = json!(output);
        row["total"] = json!(input.zip(output).and_then(|(i, o)| i.checked_add(o)));
        row["uncached"] = json!(input.zip(cached).and_then(|(i, c)| i.checked_sub(c)));
        row["cacheHitRate"] = json!(input.zip(cached).and_then(|(i, c)| hit_rate(c, i)));
        row
    }
}

#[derive(Default)]
struct Attempt<'a> {
    call: Option<&'a Value>,
    usage: Option<&'a Value>,
    analysis: Option<&'a Value>,
    context: Option<&'a Value>,
    turn: Option<&'a Value>,
    worker: Option<&'a Value>,
}

impl<'a> Attempt<'a> {
    fn observe(&mut self, row: &'a Value) {
        if row["provider"].is_string() {
            self.worker = Some(row);
        }
        match row["event"]["kind"].as_str() {
            Some("coordinator_call") if row["task"].is_null() => self.call = Some(row),
            Some("coordinator_analysis") if row["task"].is_null() => self.analysis = Some(row),
            Some("usage") => self.usage = Some(row),
            Some("context_usage") => self.context = Some(row),
            Some("turn_status") => self.turn = Some(row),
            _ => {}
        }
    }

    fn source(&self, row: &Value) -> Option<&'static str> {
        let kind = row["event"]["kind"].as_str()?;
        if self.call.is_some() {
            return (kind == "coordinator_call").then_some("coordinator_call");
        }
        if self.usage.is_some() {
            return (kind == "usage").then_some("usage");
        }
        if let Some(summary) = self.analysis {
            return (summary["id"] == row["id"]).then_some("coordinator_analysis");
        }
        (self.context.or(self.turn).or(self.worker)?["id"] == row["id"]).then_some("missing")
    }
}

fn context_usage(event: &Value, provider: Option<&str>) -> Option<Value> {
    let used = event["used"].as_u64()?;
    let size = event["size"].as_u64().filter(|n| *n > 0)?;
    let source = event["source"].as_str().or(match provider {
        Some("codex") => Some("estimated"),
        Some("antigravity") => Some("reported"),
        _ => None,
    });
    Some(json!({"used":used,"size":size,"source":source}))
}

fn groups<K>(map: BTreeMap<K, Totals>, key: impl Fn(K) -> Value) -> Vec<Value> {
    map.into_iter().map(|(k, v)| v.fields(key(k))).collect()
}

fn key(row: &Value) -> (Option<&str>, Option<&str>) {
    (row["task"].as_str(), row["attempt"].as_str())
}

pub(super) fn collect(
    rows: &[Value],
    titles: &HashMap<String, String>,
    builds: &HashSet<String>,
    origin: i64,
) -> Value {
    let mut attempts = HashMap::<_, Attempt>::new();
    for row in rows {
        attempts.entry(key(row)).or_default().observe(row);
    }

    let mut summary = Totals::default();
    let mut paired_input = 0_u64;
    let mut paired_cached = 0_u64;
    let mut roles = BTreeMap::<_, Totals>::new();
    let mut tasks = BTreeMap::<_, Totals>::new();
    let mut runs = BTreeMap::<_, (Totals, Option<Value>)>::new();
    let mut models = BTreeMap::<_, Totals>::new();
    let mut timeline = Vec::new();
    let mut turns = HashSet::new();
    for row in rows {
        let (task, attempt) = key(row);
        let run = &attempts[&(task, attempt)];
        let Some(source) = run.source(row) else {
            continue;
        };
        let e = &row["event"];
        let role = if task.is_some() {
            "worker"
        } else if attempt.is_some_and(|a| builds.contains(a)) {
            "build"
        } else {
            "lead"
        };

        // Local Codex emits one final usage before turn_status. ACP responses can have equal counts.
        let turn = if source == "usage" && attempt.is_some() && e["turnId"].is_null() {
            run.turn.map_or(e, |r| &r["event"])
        } else {
            e
        };
        if source != "missing"
            && let (Some(thread), Some(id)) = (turn["thread"].as_str(), turn["turnId"].as_str())
            && !turns.insert((thread, id))
        {
            continue;
        }

        let run_provider = row["provider"].as_str();
        let provider = e["provider"]
            .as_str()
            .or(run_provider)
            .or_else(|| turn["turnId"].is_string().then_some("codex"));
        let token_source = e["tokenSource"].as_str().or(match (source, run_provider) {
            ("usage", Some("codex")) => Some("thread_delta"),
            ("usage", Some("antigravity")) => Some("response"),
            _ => None,
        });
        let model = e["model"]
            .as_str()
            .or(row["model"].as_str())
            .filter(|m| !m.is_empty() && *m != "default");
        let context = context_usage(&e["contextUsage"], provider).or_else(|| {
            if source == "coordinator_call" && e.get("contextUsage").is_some() {
                return None;
            }
            if run.turn.is_none()
                && run.call.or(run.usage).is_some_and(|r| r["id"] != row["id"])
            {
                return None;
            }
            context_usage(&run.context?["event"], provider)
        });
        let (run_totals, latest_context) = runs.entry((role, task, attempt)).or_default();
        let usage = if source == "missing" { &Value::Null } else { e };
        let input = usage["input"].as_u64();
        let cached = usage["cached"]
            .as_u64()
            .filter(|&n| input.is_none_or(|i| n <= i));
        let output = usage["output"].as_u64();
        if let (Some(i), Some(c)) = (input, cached) {
            paired_input = paired_input.saturating_add(i);
            paired_cached = paired_cached.saturating_add(c);
        }
        let mut point = Totals::default();
        for totals in [
            &mut summary,
            roles.entry(role).or_default(),
            run_totals,
            models.entry((provider, model)).or_default(),
            &mut point,
        ] {
            totals.add(input, cached, output);
        }
        if let Some(task) = task {
            tasks.entry(task).or_default().add(input, cached, output);
        }
        timeline.push(point.fields(json!({
            "at":row["at"], "offsetMs":row["at"].as_i64().map(|at| (at-origin).max(0)),
            "role":role, "taskId":task, "attempt":attempt, "provider":provider, "model":model,
            "source":source, "tokenSource":token_source, "contextUsage":context
        })));
        if context.is_some() {
            *latest_context = context;
        }
    }

    let mut tokens = json!({
        "recorded":summary.recorded, "input":summary.input.sum, "cached":summary.cached.sum,
        "output":summary.output.sum, "cacheHitRate":hit_rate(paired_cached, paired_input).unwrap_or_default(),
        "breakdown":{
            "summary":summary.fields(json!({})),
            "byRole":groups(roles, |role| json!({"role":role})),
            "byTask":groups(tasks, |id| json!({"taskId":id,"taskTitle":titles.get(id)})),
            "byAttempt":runs.into_iter().map(|((role, task, attempt), (totals, context))| {
                totals.fields(json!({"role":role,"taskId":task,"attempt":attempt,"contextUsage":context}))
            }).collect::<Vec<_>>(),
            "byModel":groups(models, |(provider,model)| json!({"provider":provider,"model":model}))
        }
    });
    tokens["breakdown"]["timeline"] = Value::Array(timeline);
    tokens
}
