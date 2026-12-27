use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordKind {
    Final,
    Snapshot,
}

#[derive(Clone, Copy)]
struct TokenSample {
    input: Option<u64>,
    cached: Option<u64>,
    output: Option<u64>,
    kind: RecordKind,
}

impl TokenSample {
    fn has_any(self) -> bool {
        self.input.is_some() || self.cached.is_some() || self.output.is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordSource {
    CoordinatorCall { snapshot: bool },
    CoordinatorAnalysis,
    Usage,
    ContextSnapshot,
    Missing,
    CancelledNoUsage,
}

impl RecordSource {
    fn timeline_source(self) -> &'static str {
        match self {
            Self::CoordinatorCall { snapshot: true } | Self::ContextSnapshot => "usage_snapshot",
            Self::CoordinatorCall { snapshot: false } => "coordinator_call",
            Self::CoordinatorAnalysis => "coordinator_analysis",
            Self::Usage => "usage",
            Self::Missing => "missing",
            Self::CancelledNoUsage => unreachable!("cancelled_no_usage is skipped before emission"),
        }
    }

    fn is_snapshot(self) -> bool {
        matches!(
            self,
            Self::CoordinatorCall { snapshot: true } | Self::ContextSnapshot
        )
    }
}

#[derive(Default)]
struct Counter {
    present: usize,
    sum: u64,
    overflow: bool,
}

impl Counter {
    fn add(&mut self, value: Option<u64>) {
        if let Some(n) = value {
            self.present += 1;
            if let Some(next) = self.sum.checked_add(n) {
                self.sum = next;
            } else {
                self.overflow = true;
            }
        }
    }

    fn complete(&self, records: usize, has_snapshot: bool) -> Option<u64> {
        (records != 0 && !has_snapshot && self.present == records && !self.overflow)
            .then_some(self.sum)
    }

    fn known(&self) -> Option<u64> {
        (self.present != 0 && !self.overflow).then_some(self.sum)
    }
}

#[derive(Default)]
struct PairedCache {
    input: u64,
    cached: u64,
    overflow: bool,
}

impl PairedCache {
    fn add(&mut self, input: Option<u64>, cached: Option<u64>) {
        if let (Some(i), Some(c)) = (input, cached) {
            match (self.input.checked_add(i), self.cached.checked_add(c)) {
                (Some(next_i), Some(next_c)) => {
                    self.input = next_i;
                    self.cached = next_c;
                }
                _ => self.overflow = true,
            }
        }
    }

    fn hit_rate(&self) -> Option<f64> {
        (!self.overflow)
            .then(|| hit_rate(self.cached, self.input))
            .flatten()
    }
}

#[derive(Default)]
struct Totals {
    records: usize,
    recorded_records: usize,
    snapshot_records: usize,
    input: Counter,
    cached: Counter,
    output: Counter,
    paired: PairedCache,
}

fn hit_rate(cached: u64, input: u64) -> Option<f64> {
    (input > 0).then(|| (cached as f64 / input as f64 * 1000.0).round() / 1000.0)
}

pub(super) fn auxiliary_role(attempt: &str) -> Option<&'static str> {
    if attempt.starts_with("review:") {
        Some("review")
    } else if attempt.starts_with("predict:") {
        Some("predict")
    } else if attempt.starts_with("pet:") {
        Some("pet")
    } else if attempt.starts_with("router:") {
        Some("router")
    } else {
        None
    }
}

pub(super) fn system_attempt_role(
    attempt: Option<&str>,
    builds: &HashSet<String>,
) -> &'static str {
    let Some(attempt) = attempt else {
        return "lead";
    };
    if let Some(role) = auxiliary_role(attempt) {
        role
    } else if builds.contains(attempt) {
        "build"
    } else {
        "lead"
    }
}

impl Totals {
    fn recorded(&self) -> bool {
        self.recorded_records > 0
    }

    fn add(&mut self, sample: TokenSample) {
        self.records += 1;
        if sample.has_any() {
            self.recorded_records += 1;
            if sample.kind == RecordKind::Snapshot {
                self.snapshot_records += 1;
            }
        }
        self.input.add(sample.input);
        self.cached.add(sample.cached);
        self.output.add(sample.output);
        self.paired.add(sample.input, sample.cached);
    }

    fn known_total(&self) -> Option<u64> {
        if self.input.overflow || self.output.overflow {
            return None;
        }
        match (self.input.known(), self.output.known()) {
            (Some(i), Some(o)) => i.checked_add(o),
            (Some(i), None) => Some(i),
            (None, Some(o)) => Some(o),
            (None, None) => None,
        }
    }

    fn fields(&self, mut row: Value) -> Value {
        let has_snapshot = self.snapshot_records > 0;
        let input = self.input.complete(self.records, has_snapshot);
        let cached = self.cached.complete(self.records, has_snapshot);
        let output = self.output.complete(self.records, has_snapshot);
        row["records"] = json!(self.records);
        row["recorded"] = json!(self.recorded());
        row["recordedRecords"] = json!(self.recorded_records);
        row["missingRecords"] = json!(self.records - self.recorded_records);
        row["snapshotRecords"] = json!(self.snapshot_records);
        row["input"] = json!(input);
        row["cached"] = json!(cached);
        row["output"] = json!(output);
        row["total"] = json!(input.zip(output).and_then(|(i, o)| i.checked_add(o)));
        row["uncached"] = json!(input.zip(cached).and_then(|(i, c)| i.checked_sub(c)));
        row["cacheHitRate"] = json!(input.zip(cached).and_then(|(i, c)| hit_rate(c, i)));
        row["pairedCacheHitRate"] = json!(self.paired.hit_rate());
        row["knownInput"] = json!(self.input.known());
        row["knownCached"] = json!(self.cached.known());
        row["knownOutput"] = json!(self.output.known());
        row["knownTotal"] = json!(self.known_total());
        row["inputRecords"] = json!(self.input.present);
        row["cachedRecords"] = json!(self.cached.present);
        row["outputRecords"] = json!(self.output.present);
        row
    }
}

#[derive(Default)]
struct ModelBucket<'a> {
    totals: Totals,
    by_model: BTreeMap<(Option<&'a str>, Option<&'a str>), Totals>,
}

impl<'a> ModelBucket<'a> {
    fn add(&mut self, provider: Option<&'a str>, model: Option<&'a str>, sample: TokenSample) {
        self.totals.add(sample);
        self.by_model
            .entry((provider, model))
            .or_default()
            .add(sample);
    }

    fn to_value(&self) -> Value {
        let mut out = self.totals.fields(json!({}));
        out["byModel"] = Value::Array(
            self.by_model
                .iter()
                .map(|((provider, model), totals)| {
                    totals.fields(json!({"provider": provider, "model": model}))
                })
                .collect(),
        );
        out
    }
}

#[derive(Default)]
struct RolloverBuckets<'a> {
    total: ModelBucket<'a>,
    proactive: ModelBucket<'a>,
    compact_recovery: ModelBucket<'a>,
}

impl<'a> RolloverBuckets<'a> {
    fn add(
        &mut self,
        trigger: RolloverTrigger,
        provider: Option<&'a str>,
        model: Option<&'a str>,
        sample: TokenSample,
    ) {
        self.total.add(provider, model, sample);
        match trigger {
            RolloverTrigger::Proactive => {
                self.proactive.add(provider, model, sample);
            }
            RolloverTrigger::CompactRecovery => {
                self.compact_recovery.add(provider, model, sample);
            }
        }
    }
}

pub(super) fn empty_bucket() -> Value {
    ModelBucket::default().to_value()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RolloverTrigger {
    Proactive,
    CompactRecovery,
}

fn context_usage_snapshot(event: &Value) -> Option<&Value> {
    event
        .get("usageSnapshot")
        .filter(|v| v.is_object() && crate::process::has_usage_counts(v))
}

fn is_auxiliary_usage(row: &Value) -> bool {
    matches!(
        row["event"]["purpose"].as_str(),
        Some("merge" | "merge_resolve" | "merge_review" | "commit_correction")
    )
}

fn row_turn_key(row: &Value) -> Option<(&str, &str)> {
    let ev = &row["event"];
    Some((ev["thread"].as_str()?, ev["turnId"].as_str()?))
}

fn is_non_antigravity_usage(row: &Value) -> bool {
    let ev = &row["event"];
    let explicit_provider = ev["provider"].as_str().or(row["provider"].as_str());
    let explicit_token_source = ev["tokenSource"].as_str();
    explicit_provider != Some("antigravity") && explicit_token_source != Some("response")
}

fn usage_covers_context(usage: &Value, ctx: &Value) -> bool {
    let after_or_same = usage["id"]
        .as_i64()
        .zip(ctx["id"].as_i64())
        .is_some_and(|(u_id, c_id)| u_id >= c_id);
    if let Some(ctx_turn) = row_turn_key(ctx) {
        row_turn_key(usage) == Some(ctx_turn)
            || (usage["event"]["turnId"].is_null()
                && is_non_antigravity_usage(usage)
                && after_or_same)
    } else {
        after_or_same
    }
}

#[derive(Default)]
struct Attempt<'a> {
    call: Option<&'a Value>,
    call_count: usize,
    non_aux_usages: Vec<&'a Value>,
    analysis: Option<&'a Value>,
    context: Option<&'a Value>,
    context_covering_usage: Option<&'a Value>,
    turn: Option<&'a Value>,
    worker_anchor: Option<&'a Value>,
    has_activity: bool,
}

impl<'a> Attempt<'a> {
    fn observe(&mut self, row: &'a Value) {
        let ev = &row["event"];
        let kind = ev["kind"].as_str();
        if row["provider"].is_string() && !(kind == Some("usage") && is_auxiliary_usage(row)) {
            self.worker_anchor = Some(row);
        }
        if crate::process::is_activity_event(ev) {
            self.has_activity = true;
        }
        match kind {
            Some("coordinator_call") if row["task"].is_null() => {
                self.call = Some(row);
                self.call_count += 1;
            }
            Some("coordinator_analysis") if row["task"].is_null() => self.analysis = Some(row),
            Some("usage") if !is_auxiliary_usage(row) => self.non_aux_usages.push(row),
            Some("context_usage") => self.context = Some(row),
            Some("turn_status") => self.turn = Some(row),
            _ => {}
        }
    }

    fn finalize_context_coverage(&mut self) {
        if self.call.is_none()
            && let Some(ctx) = self.context
        {
            self.context_covering_usage = self
                .non_aux_usages
                .iter()
                .rev()
                .copied()
                .find(|u| usage_covers_context(u, ctx));
        }
    }

    fn has_main_usage(&self) -> bool {
        !self.non_aux_usages.is_empty()
    }

    fn has_main_recorded_source(&self) -> bool {
        self.call.is_some()
            || self.has_main_usage()
            || self.analysis.is_some()
            || self
                .context
                .is_some_and(|r| context_usage_snapshot(&r["event"]).is_some())
    }

    fn is_turn_covered(&self, turn: &Value) -> bool {
        let turn_key = row_turn_key(turn);
        if let Some(ctx) = self.context
            && self.context_covering_usage.is_none()
            && (ctx["event"]["turnId"].is_null()
                || (turn_key.is_some() && row_turn_key(ctx) == turn_key))
        {
            return true;
        }
        if let Some(key) = turn_key {
            self.non_aux_usages.iter().any(|u| {
                row_turn_key(u) == Some(key)
                    || (u["event"]["turnId"].is_null() && is_non_antigravity_usage(u))
            })
        } else {
            !self.non_aux_usages.is_empty()
        }
    }

    fn source(
        &self,
        row: &Value,
        attempt_has_main_record: bool,
        attempt_has_call: bool,
    ) -> Option<RecordSource> {
        let kind = row["event"]["kind"].as_str()?;
        if self.call.is_some() {
            return (kind == "coordinator_call").then(|| RecordSource::CoordinatorCall {
                snapshot: row["event"]["usageSnapshot"] == true
                    && crate::process::has_usage_counts(&row["event"]),
            });
        }
        if kind == "usage" {
            return Some(RecordSource::Usage);
        }
        if let Some(summary) = self.analysis {
            return (!self.has_main_usage() && !attempt_has_call && summary["id"] == row["id"])
                .then_some(RecordSource::CoordinatorAnalysis);
        }
        if let Some(ctx) = self.context
            && ctx["id"] == row["id"]
            && self.context_covering_usage.is_none()
        {
            return Some(if context_usage_snapshot(&ctx["event"]).is_some() {
                RecordSource::ContextSnapshot
            } else {
                RecordSource::Missing
            });
        }
        if let Some(turn) = self.turn
            && turn["id"] == row["id"]
            && !self.is_turn_covered(turn)
        {
            let cancelled = matches!(
                turn["event"]["status"].as_str(),
                Some("interrupted" | "cancelled")
            );
            return Some(if cancelled && !self.has_activity {
                RecordSource::CancelledNoUsage
            } else {
                RecordSource::Missing
            });
        }
        if self.context.is_none() && self.turn.is_none() && !attempt_has_main_record {
            return (self.worker_anchor?["id"] == row["id"]).then_some(RecordSource::Missing);
        }
        None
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

fn normalize_counts(
    usage: &Value,
    source: &str,
    provider: Option<&str>,
    token_source: Option<&str>,
) -> (Option<u64>, Option<u64>, Option<u64>) {
    let raw_input = usage["input"].as_u64();
    let raw_cached = usage["cached"].as_u64();
    let output = usage["output"].as_u64();
    let legacy_antigravity = source != "missing"
        && source != "usage_snapshot"
        && (provider == Some("antigravity")
            || (provider.is_none() && token_source == Some("response")))
        && usage["inputIncludesCache"].as_bool() != Some(true);
    let (input, cached) = if legacy_antigravity {
        match (raw_input, raw_cached) {
            (Some(raw_input), Some(raw_cached)) => {
                (raw_input.checked_add(raw_cached), Some(raw_cached))
            }
            (raw_input, raw_cached) => (raw_input, raw_cached),
        }
    } else {
        (
            raw_input,
            raw_cached.filter(|&n| raw_input.is_none_or(|i| n <= i)),
        )
    };
    (input, cached, output)
}

fn key(row: &Value) -> (Option<&str>, Option<&str>) {
    (row["task"].as_str(), row["attempt"].as_str())
}

fn is_coordinator_capsule_call(event: &Value) -> bool {
    event["kind"] == "coordinator_call"
        && (event["syncMode"] == "capsule" || event["purpose"] == "capsule")
}

fn inline_rollover_tokens(event: &Value) -> Option<&Value> {
    let inline = event.get("tokens").filter(|v| v.is_object()).unwrap_or(event);
    (inline["input"].is_u64() || inline["output"].is_u64()).then_some(inline)
}

#[derive(Clone, Copy)]
struct RowSegment {
    seg: usize,
    rollover_trigger: Option<RolloverTrigger>,
    fork_active: bool,
}

pub(super) struct TokenCollection {
    pub(super) tokens: Value,
    pub(super) by_workspace: HashMap<&'static str, Value>,
    pub(super) rollover_tokens: Value,
    pub(super) proactive_tokens: Value,
    pub(super) compact_recovery_tokens: Value,
    pub(super) fork_tokens: Value,
    pub(super) legacy_coordinator_capsule_count: usize,
    pub(super) fork_count: usize,
}

pub(super) fn collect(
    rows: &[Value],
    titles: &HashMap<String, String>,
    task_workspaces: &HashMap<String, &'static str>,
    builds: &HashSet<String>,
    origin: i64,
) -> TokenCollection {
    let mut attempt_segments: HashMap<(Option<&str>, Option<&str>), (usize, Option<RolloverTrigger>)> =
        HashMap::new();
    let mut fork_active_by_attempt: HashMap<(Option<&str>, Option<&str>), bool> = HashMap::new();
    let mut attempts_with_coord_rollover: HashSet<(Option<&str>, Option<&str>)> = HashSet::new();
    let mut attempts_with_inline_records: HashSet<(Option<&str>, Option<&str>)> = HashSet::new();
    let mut row_segments: Vec<RowSegment> = Vec::with_capacity(rows.len());
    let mut attempts = HashMap::<(Option<&str>, Option<&str>, usize), Attempt>::new();
    let mut fork_count = 0_usize;

    for row in rows {
        let k = key(row);
        let ev = &row["event"];
        let kind = ev["kind"].as_str();
        if matches!(
            kind,
            Some("worker_context_rollover" | "coordinator_context_rollover")
        ) {
            let trigger = match ev["trigger"].as_str() {
                Some("compact_recovery") => RolloverTrigger::CompactRecovery,
                _ => RolloverTrigger::Proactive,
            };
            let state = attempt_segments.entry(k).or_insert((0, None));
            state.0 += 1;
            state.1 = Some(trigger);
            fork_active_by_attempt.insert(k, false);
            if kind == Some("coordinator_context_rollover") {
                attempts_with_coord_rollover.insert(k);
            } else if inline_rollover_tokens(ev).is_some() {
                attempts_with_inline_records.insert(k);
            }
            row_segments.push(RowSegment {
                seg: state.0,
                rollover_trigger: state.1,
                fork_active: false,
            });
            continue;
        }
        if kind == Some("codex_fork") || (kind == Some("acp") && ev["forkFrom"].is_string()) {
            fork_count += 1;
            fork_active_by_attempt.insert(k, true);
        } else if kind == Some("cross_task_fork_fallback") {
            fork_active_by_attempt.insert(k, false);
        }
        let seg = attempt_segments.get(&k).copied().unwrap_or((0, None));
        let fork_active = fork_active_by_attempt.get(&k).copied().unwrap_or(false);
        row_segments.push(RowSegment {
            seg: seg.0,
            rollover_trigger: seg.1,
            fork_active,
        });
        attempts
            .entry((k.0, k.1, seg.0))
            .or_default()
            .observe(row);
    }

    let mut attempts_with_main_records = attempts_with_inline_records;
    let mut attempts_with_call: HashSet<(Option<&str>, Option<&str>)> = HashSet::new();
    for (&(task, attempt, _), state) in &mut attempts {
        state.finalize_context_coverage();
        if state.has_main_recorded_source() {
            attempts_with_main_records.insert((task, attempt));
        }
        if state.call.is_some() {
            attempts_with_call.insert((task, attempt));
        }
    }

    let mut summary = Totals::default();
    let mut paired_input = 0_u64;
    let mut paired_cached = 0_u64;
    let mut roles = BTreeMap::<_, Totals>::new();
    let mut tasks = BTreeMap::<_, Totals>::new();
    let mut runs = BTreeMap::<_, (Totals, Option<Value>)>::new();
    let mut models = BTreeMap::<_, Totals>::new();
    let mut workspace_buckets = BTreeMap::<&'static str, ModelBucket<'_>>::new();
    let mut rollover_buckets = RolloverBuckets::default();
    let mut fork_bucket = ModelBucket::default();
    let mut legacy_coordinator_capsule_count = 0_usize;
    let mut cancelled_no_usage_records = 0_usize;
    let mut timeline = Vec::new();
    let mut turns = HashSet::new();

    for (row, &row_seg) in rows.iter().zip(row_segments.iter()) {
        let (task, attempt) = key(row);
        let e = &row["event"];

        // Optional inline token fields directly attached to a worker_context_rollover event
        // (never treat context window `used`/`size` fields as token spend).
        if e["kind"] == "worker_context_rollover" {
            if let Some(inline) = inline_rollover_tokens(e) {
                let role = if task.is_some() {
                    "worker"
                } else {
                    system_attempt_role(attempt, builds)
                };
                let provider = e["provider"]
                    .as_str()
                    .or_else(|| inline["provider"].as_str())
                    .or(row["provider"].as_str());
                let token_source = inline["tokenSource"]
                    .as_str()
                    .or_else(|| e["tokenSource"].as_str())
                    .or(match provider {
                        Some("codex") => Some("thread_delta"),
                        Some("antigravity") => Some("response"),
                        _ => None,
                    });
                let model = e["model"]
                    .as_str()
                    .or_else(|| inline["model"].as_str())
                    .or(row["model"].as_str())
                    .filter(|m| !m.is_empty() && *m != "default");
                let (input, cached, output) =
                    normalize_counts(inline, "worker_context_rollover", provider, token_source);
                let sample = TokenSample {
                    input,
                    cached,
                    output,
                    kind: RecordKind::Final,
                };
                if let (Some(i), Some(c)) = (input, cached) {
                    paired_input = paired_input.saturating_add(i);
                    paired_cached = paired_cached.saturating_add(c);
                }
                let (run_totals, _) = runs.entry((role, task, attempt)).or_default();
                let mut point = Totals::default();
                for totals in [
                    &mut summary,
                    roles.entry(role).or_default(),
                    run_totals,
                    models.entry((provider, model)).or_default(),
                    &mut point,
                ] {
                    totals.add(sample);
                }
                let workspace = task.map(|id| task_workspaces.get(id).copied().unwrap_or("worktree"));
                if let Some(task) = task {
                    tasks.entry(task).or_default().add(sample);
                }
                if let Some(ws) = workspace {
                    workspace_buckets
                        .entry(ws)
                        .or_default()
                        .add(provider, model, sample);
                }
                rollover_buckets.add(
                    row_seg.rollover_trigger.unwrap_or(RolloverTrigger::Proactive),
                    provider,
                    model,
                    sample,
                );
                timeline.push(point.fields(json!({
                    "at":row["at"], "offsetMs":row["at"].as_i64().map(|at| (at-origin).max(0)),
                    "role":role, "taskId":task, "attempt":attempt, "provider":provider, "model":model,
                    "source":"worker_context_rollover", "tokenSource":token_source, "contextUsage":Value::Null
                })));
            }
            continue;
        }
        if e["kind"] == "coordinator_context_rollover" {
            continue;
        }

        let Some(run) = attempts.get(&(task, attempt, row_seg.seg)) else {
            continue;
        };
        let Some(classified) = run.source(
            row,
            attempts_with_main_records.contains(&(task, attempt)),
            attempts_with_call.contains(&(task, attempt)),
        ) else {
            continue;
        };
        if classified == RecordSource::CancelledNoUsage {
            cancelled_no_usage_records += 1;
            continue;
        }
        let source = classified.timeline_source();
        let role = if task.is_some() {
            "worker"
        } else {
            system_attempt_role(attempt, builds)
        };

        let run_provider = row["provider"].as_str();
        let explicit_provider = e["provider"].as_str().or(run_provider);
        let explicit_token_source = e["tokenSource"].as_str();

        // Local Codex emits one final usage before turn_status. ACP responses can have equal counts.
        // Do not borrow a sibling Codex turn_status for Antigravity/response or auxiliary usage.
        let turn = if classified == RecordSource::Usage
            && attempt.is_some()
            && !is_auxiliary_usage(row)
            && e["turnId"].is_null()
            && is_non_antigravity_usage(row)
        {
            run.turn.map_or(e, |r| &r["event"])
        } else {
            e
        };

        let provider = explicit_provider.or_else(|| turn["turnId"].is_string().then_some("codex"));
        let context = if e["kind"] == "context_usage" {
            context_usage(e, provider)
        } else {
            context_usage(&e["contextUsage"], provider).or_else(|| {
                if classified == RecordSource::Usage {
                    let ctx = run.context?;
                    return (run.context_covering_usage?["id"] == row["id"])
                        .then(|| context_usage(&ctx["event"], provider))
                        .flatten();
                }
                if e["kind"] == "turn_status" {
                    return None;
                }
                if matches!(classified, RecordSource::CoordinatorCall { .. })
                    && e.get("contextUsage").is_some()
                {
                    return None;
                }
                if run.turn.is_none() && run.call.is_some_and(|r| r["id"] != row["id"]) {
                    return None;
                }
                context_usage(&run.context?["event"], provider)
            })
        };

        let is_cancelled_no_usage = !crate::process::has_usage_counts(e)
            && context.is_none()
            && e["toolCalls"].as_u64().unwrap_or(0) == 0
            && (e["noUsage"] == true
                || (matches!(
                    classified,
                    RecordSource::CoordinatorCall { .. } | RecordSource::CoordinatorAnalysis
                ) && matches!(e["outcome"].as_str(), Some("cancelled" | "interrupted"))
                    && (run.call_count > 1 || run.context.is_none())
                    && !run.has_activity));
        if is_cancelled_no_usage {
            cancelled_no_usage_records += 1;
            continue;
        }

        if classified != RecordSource::Missing
            && let (Some(thread), Some(id)) = (turn["thread"].as_str(), turn["turnId"].as_str())
            && !turns.insert((thread, id))
        {
            continue;
        }

        let usage = match classified {
            RecordSource::Missing => &Value::Null,
            RecordSource::ContextSnapshot => context_usage_snapshot(e).unwrap_or(&Value::Null),
            _ => e,
        };
        let token_source = if classified.is_snapshot() {
            Some("thread_delta_snapshot")
        } else {
            explicit_token_source.or(match (classified, run_provider) {
                (RecordSource::Usage, Some("codex")) => Some("thread_delta"),
                (RecordSource::Usage, Some("antigravity")) => Some("response"),
                _ => None,
            })
        };
        let model = e["model"]
            .as_str()
            .or(row["model"].as_str())
            .filter(|m| !m.is_empty() && *m != "default");
        let record_kind = if classified.is_snapshot() {
            RecordKind::Snapshot
        } else {
            RecordKind::Final
        };
        let (run_totals, latest_context) = runs.entry((role, task, attempt)).or_default();
        let (input, cached, output) = normalize_counts(usage, source, provider, token_source);
        let sample = TokenSample {
            input,
            cached,
            output,
            kind: record_kind,
        };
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
            totals.add(sample);
        }
        let workspace = task.map(|id| task_workspaces.get(id).copied().unwrap_or("worktree"));
        if let Some(task) = task {
            tasks.entry(task).or_default().add(sample);
        }
        if let Some(ws) = workspace {
            workspace_buckets
                .entry(ws)
                .or_default()
                .add(provider, model, sample);
        }
        if is_coordinator_capsule_call(e) {
            let has_coord_rollover = attempts_with_coord_rollover.contains(&(task, attempt));
            if !has_coord_rollover {
                legacy_coordinator_capsule_count += 1;
            }
            if !has_coord_rollover || sample.has_any() {
                rollover_buckets.add(RolloverTrigger::Proactive, provider, model, sample);
            }
        } else if let Some(trigger) = row_seg.rollover_trigger {
            if task.is_some() || sample.has_any() {
                rollover_buckets.add(trigger, provider, model, sample);
            }
        } else if row_seg.fork_active && task.is_some() {
            fork_bucket.add(provider, model, sample);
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

    let by_workspace_rows: Vec<Value> = workspace_buckets
        .iter()
        .map(|(&ws, bucket)| bucket.totals.fields(json!({"workspace": ws})))
        .collect();
    let by_workspace: HashMap<&'static str, Value> = workspace_buckets
        .into_iter()
        .map(|(ws, bucket)| (ws, bucket.to_value()))
        .collect();

    let mut summary_fields = summary.fields(json!({}));
    summary_fields["cancelledNoUsageRecords"] = json!(cancelled_no_usage_records);

    let mut tokens = json!({
        "recorded":summary.recorded(), "input":summary.input.sum, "cached":summary.cached.sum,
        "output":summary.output.sum, "cacheHitRate":hit_rate(paired_cached, paired_input).unwrap_or_default(),
        "breakdown":{
            "summary":summary_fields,
            "byRole":groups(roles, |role| json!({"role":role})),
            "byTask":groups(tasks, |id| json!({"taskId":id,"taskTitle":titles.get(id),"workspace":task_workspaces.get(id).copied()})),
            "byAttempt":runs.into_iter().map(|((role, task, attempt), (totals, context))| {
                totals.fields(json!({"role":role,"taskId":task,"attempt":attempt,"contextUsage":context}))
            }).collect::<Vec<_>>(),
            "byModel":groups(models, |(provider,model)| json!({"provider":provider,"model":model})),
            "byWorkspace":by_workspace_rows
        }
    });
    tokens["breakdown"]["timeline"] = Value::Array(timeline);

    TokenCollection {
        tokens,
        by_workspace,
        rollover_tokens: rollover_buckets.total.to_value(),
        proactive_tokens: rollover_buckets.proactive.to_value(),
        compact_recovery_tokens: rollover_buckets.compact_recovery.to_value(),
        fork_tokens: fork_bucket.to_value(),
        legacy_coordinator_capsule_count,
        fork_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(
        rows: &[Value],
        titles: &HashMap<String, String>,
        builds: &HashSet<String>,
        origin: i64,
    ) -> Value {
        super::collect(rows, titles, &HashMap::new(), builds, origin).tokens
    }

    fn row(
        id: i64,
        task: Option<&str>,
        attempt: Option<&str>,
        at: i64,
        provider: Option<&str>,
        model: Option<&str>,
        event: Value,
    ) -> Value {
        json!({
            "id": id,
            "task": task,
            "attempt": attempt,
            "at": at,
            "provider": provider,
            "model": model,
            "event": event
        })
    }

    #[test]
    fn legacy_antigravity_cached_gt_and_le_input_are_normalized_across_all_views() {
        let rows = vec![
            row(
                1,
                None,
                Some("lead-1"),
                1_000,
                None,
                None,
                json!({
                    "kind": "coordinator_call",
                    "provider": "antigravity",
                    "model": "gemini-3-pro",
                    "tokenSource": "response",
                    "input": 86_082,
                    "cached": 775_969,
                    "output": 8_633
                }),
            ),
            row(
                2,
                Some("t1"),
                Some("a1"),
                2_000,
                Some("antigravity"),
                Some("gemini-3-pro"),
                json!({
                    "kind": "usage",
                    "input": 1_000,
                    "cached": 200,
                    "output": 100
                }),
            ),
            // Legacy record with provider=null but tokenSource="response".
            row(
                3,
                None,
                Some("lead-2"),
                3_000,
                None,
                None,
                json!({
                    "kind": "coordinator_analysis",
                    "provider": null,
                    "model": "gemini-3-pro",
                    "tokenSource": "response",
                    "input": 400,
                    "cached": 600,
                    "output": 50
                }),
            ),
        ];
        let titles = HashMap::from([("t1".to_owned(), "Task 1".to_owned())]);
        let tokens = collect(&rows, &titles, &HashSet::new(), 1_000);

        // Totals:
        // lead-1: input=862_051, cached=775_969, output=8_633
        // t1/a1:  input=1_200,   cached=200,     output=100
        // lead-2: input=1_000,   cached=600,     output=50
        // sum:    input=864_251, cached=776_769, output=8_783, total=873_034, uncached=87_482
        let expected_rate = (776_769_f64 / 864_251_f64 * 1000.0).round() / 1000.0;
        assert_eq!(tokens["recorded"], true);
        assert_eq!(tokens["input"], 864_251);
        assert_eq!(tokens["cached"], 776_769);
        assert_eq!(tokens["output"], 8_783);
        assert_eq!(tokens["cacheHitRate"], expected_rate);

        let summary = &tokens["breakdown"]["summary"];
        assert_eq!(summary["input"], 864_251);
        assert_eq!(summary["cached"], 776_769);
        assert_eq!(summary["output"], 8_783);
        assert_eq!(summary["total"], 873_034);
        assert_eq!(summary["uncached"], 87_482);
        assert_eq!(summary["cacheHitRate"], expected_rate);

        let by_role = tokens["breakdown"]["byRole"].as_array().expect("byRole");
        assert_eq!(by_role.len(), 2);
        assert_eq!(by_role[0]["role"], "lead");
        assert_eq!(by_role[0]["input"], 863_051);
        assert_eq!(by_role[0]["cached"], 776_569);
        assert_eq!(by_role[0]["uncached"], 86_482);
        assert_eq!(by_role[1]["role"], "worker");
        assert_eq!(by_role[1]["input"], 1_200);
        assert_eq!(by_role[1]["cached"], 200);
        assert_eq!(by_role[1]["uncached"], 1_000);

        let by_task = tokens["breakdown"]["byTask"].as_array().expect("byTask");
        assert_eq!(by_task.len(), 1);
        assert_eq!(by_task[0]["taskId"], "t1");
        assert_eq!(by_task[0]["input"], 1_200);
        assert_eq!(by_task[0]["cached"], 200);
        assert_eq!(by_task[0]["uncached"], 1_000);
        assert_eq!(by_task[0]["total"], 1_300);

        let by_attempt = tokens["breakdown"]["byAttempt"]
            .as_array()
            .expect("byAttempt");
        assert_eq!(by_attempt.len(), 3);
        assert_eq!(by_attempt[0]["attempt"], "lead-1");
        assert_eq!(by_attempt[0]["input"], 862_051);
        assert_eq!(by_attempt[0]["cached"], 775_969);
        assert_eq!(by_attempt[0]["uncached"], 86_082);
        assert_eq!(by_attempt[1]["attempt"], "lead-2");
        assert_eq!(by_attempt[1]["input"], 1_000);
        assert_eq!(by_attempt[1]["cached"], 600);
        assert_eq!(by_attempt[1]["uncached"], 400);
        assert_eq!(by_attempt[2]["attempt"], "a1");
        assert_eq!(by_attempt[2]["input"], 1_200);

        let by_model = tokens["breakdown"]["byModel"].as_array().expect("byModel");
        assert_eq!(by_model.len(), 2);
        assert_eq!(by_model[0]["provider"], Value::Null);
        assert_eq!(by_model[0]["input"], 1_000);
        assert_eq!(by_model[1]["provider"], "antigravity");
        assert_eq!(by_model[1]["input"], 863_251);
        assert_eq!(by_model[1]["cached"], 776_169);
        assert_eq!(by_model[1]["uncached"], 87_082);

        let timeline = tokens["breakdown"]["timeline"]
            .as_array()
            .expect("timeline");
        assert_eq!(timeline.len(), 3);
        assert_eq!(timeline[0]["input"], 862_051);
        assert_eq!(timeline[0]["cached"], 775_969);
        assert_eq!(timeline[0]["uncached"], 86_082);
        assert_eq!(timeline[1]["input"], 1_200);
        assert_eq!(timeline[1]["cached"], 200);
        assert_eq!(timeline[2]["input"], 1_000);
        assert_eq!(timeline[2]["cached"], 600);
    }

    #[test]
    fn normalized_antigravity_does_not_double_count_and_keeps_inclusive_validation() {
        let rows = vec![
            row(
                1,
                Some("t1"),
                Some("a1"),
                1_000,
                Some("antigravity"),
                Some("gemini-3-pro"),
                json!({
                    "kind": "usage",
                    "input": 862_051,
                    "cached": 775_969,
                    "output": 8_633,
                    "inputIncludesCache": true
                }),
            ),
            // Corrupted inclusive record (cached > input) still drops cached.
            row(
                2,
                Some("t2"),
                Some("a2"),
                2_000,
                Some("antigravity"),
                Some("gemini-3-pro"),
                json!({
                    "kind": "usage",
                    "input": 100,
                    "cached": 200,
                    "output": 20,
                    "inputIncludesCache": true
                }),
            ),
        ];
        let tokens = collect(&rows, &HashMap::new(), &HashSet::new(), 1_000);
        let timeline = tokens["breakdown"]["timeline"]
            .as_array()
            .expect("timeline");
        assert_eq!(timeline[0]["input"], 862_051);
        assert_eq!(timeline[0]["cached"], 775_969);
        assert_eq!(timeline[0]["uncached"], 86_082);
        assert_eq!(timeline[0]["total"], 870_684);

        assert_eq!(timeline[1]["input"], 100);
        assert!(timeline[1]["cached"].is_null());
        assert!(timeline[1]["uncached"].is_null());
        assert_eq!(timeline[1]["total"], 120);
    }

    #[test]
    fn legacy_antigravity_missing_cached_stays_unknown_and_overflow_clears_input() {
        let rows = vec![
            row(
                1,
                Some("t1"),
                Some("a1"),
                1_000,
                Some("antigravity"),
                Some("gemini-3-pro"),
                json!({
                    "kind": "usage",
                    "input": 1_000,
                    "cached": null,
                    "output": 100
                }),
            ),
            row(
                2,
                Some("t2"),
                Some("a2"),
                2_000,
                Some("antigravity"),
                Some("gemini-3-pro"),
                json!({
                    "kind": "usage",
                    "input": u64::MAX,
                    "cached": 1,
                    "output": 50
                }),
            ),
        ];
        let tokens = collect(&rows, &HashMap::new(), &HashSet::new(), 1_000);
        let timeline = tokens["breakdown"]["timeline"]
            .as_array()
            .expect("timeline");

        assert_eq!(timeline[0]["input"], 1_000);
        assert!(timeline[0]["cached"].is_null());
        assert!(timeline[0]["uncached"].is_null());
        assert!(timeline[0]["cacheHitRate"].is_null());
        assert_eq!(timeline[0]["total"], 1_100);

        assert!(timeline[1]["input"].is_null());
        assert_eq!(timeline[1]["cached"], 1);
        assert!(timeline[1]["uncached"].is_null());
        assert!(timeline[1]["total"].is_null());
        assert!(timeline[1]["cacheHitRate"].is_null());
        assert_eq!(tokens["cacheHitRate"], 0.0);
    }

    #[test]
    fn mixed_codex_and_antigravity_session_applies_provider_specific_rules() {
        let rows = vec![
            // Codex coordinator: inclusive input, never adds cached.
            row(
                1,
                None,
                Some("lead-1"),
                1_000,
                None,
                None,
                json!({
                    "kind": "coordinator_call",
                    "provider": "codex",
                    "model": "gpt-5",
                    "tokenSource": "thread_delta",
                    "input": 2_000,
                    "cached": 800,
                    "output": 300
                }),
            ),
            // Legacy Antigravity worker: non-inclusive input, cached > input.
            row(
                2,
                Some("t1"),
                Some("a1"),
                2_000,
                Some("antigravity"),
                Some("gemini-3-pro"),
                json!({
                    "kind": "usage",
                    "input": 86_082,
                    "cached": 775_969,
                    "output": 8_633
                }),
            ),
            // New Antigravity worker: inputIncludesCache: true, no double add.
            row(
                3,
                Some("t2"),
                Some("a2"),
                3_000,
                Some("antigravity"),
                Some("gemini-3-pro"),
                json!({
                    "kind": "usage",
                    "input": 10_000,
                    "cached": 7_500,
                    "output": 500,
                    "inputIncludesCache": true
                }),
            ),
        ];
        let tokens = collect(&rows, &HashMap::new(), &HashSet::new(), 1_000);
        let summary = &tokens["breakdown"]["summary"];
        assert_eq!(summary["input"], 874_051);
        assert_eq!(summary["cached"], 784_269);
        assert_eq!(summary["output"], 9_433);
        assert_eq!(summary["uncached"], 89_782);
        assert_eq!(summary["total"], 883_484);

        let by_model = tokens["breakdown"]["byModel"].as_array().expect("byModel");
        assert_eq!(by_model.len(), 2);
        assert_eq!(by_model[0]["provider"], "antigravity");
        assert_eq!(by_model[0]["input"], 872_051);
        assert_eq!(by_model[0]["cached"], 783_469);
        assert_eq!(by_model[0]["uncached"], 88_582);
        assert_eq!(by_model[1]["provider"], "codex");
        assert_eq!(by_model[1]["input"], 2_000);
        assert_eq!(by_model[1]["cached"], 800);
        assert_eq!(by_model[1]["uncached"], 1_200);
    }

    #[test]
    fn review_and_predict_roles_and_paired_cache_fields_keep_strict_completeness() {
        let rows = vec![
            // Cold-start lead call missing cached.
            row(
                1,
                None,
                Some("lead-1"),
                1_000,
                None,
                None,
                json!({
                    "kind": "coordinator_call",
                    "provider": "codex",
                    "model": "gpt-5",
                    "tokenSource": "thread_delta",
                    "input": 2_000,
                    "cached": null,
                    "output": 200
                }),
            ),
            // Candidate review call with warm cache.
            row(
                2,
                None,
                Some("review:v1"),
                2_000,
                None,
                None,
                json!({
                    "kind": "usage",
                    "provider": "codex",
                    "model": "gpt-5",
                    "tokenSource": "thread_delta",
                    "input": 4_000,
                    "cached": 3_000,
                    "output": 300
                }),
            ),
            // Composer predict call with Antigravity inclusive usage.
            row(
                3,
                None,
                Some("predict:req-9"),
                3_000,
                None,
                None,
                json!({
                    "kind": "usage",
                    "provider": "antigravity",
                    "model": "gemini-3-flash",
                    "tokenSource": "response",
                    "input": 1_000,
                    "cached": 500,
                    "output": 40,
                    "inputIncludesCache": true
                }),
            ),
        ];

        let tokens = collect(&rows, &HashMap::new(), &HashSet::new(), 1_000);
        let summary = &tokens["breakdown"]["summary"];
        assert_eq!(summary["records"], 3);
        assert_eq!(summary["input"], 7_000);
        assert_eq!(summary["output"], 540);
        assert_eq!(summary["total"], 7_540);
        // Strict completeness preserved when lead-1 lacks cached.
        assert!(summary["cached"].is_null());
        assert!(summary["uncached"].is_null());
        assert!(summary["cacheHitRate"].is_null());
        // Paired subset fields expose known cached sum and hit rate (3500 / 5000 = 0.7).
        assert_eq!(summary["knownCached"], 3_500);
        assert_eq!(summary["cachedRecords"], 2);
        assert_eq!(summary["pairedCacheHitRate"], 0.7);

        let by_role = tokens["breakdown"]["byRole"].as_array().expect("byRole");
        assert_eq!(by_role.len(), 3);
        assert_eq!(by_role[0]["role"], "lead");
        assert!(by_role[0]["cached"].is_null());
        assert!(by_role[0]["pairedCacheHitRate"].is_null());
        assert!(by_role[0]["knownCached"].is_null());
        assert_eq!(by_role[0]["cachedRecords"], 0);

        assert_eq!(by_role[1]["role"], "predict");
        assert_eq!(by_role[1]["input"], 1_000);
        assert_eq!(by_role[1]["cached"], 500);
        assert_eq!(by_role[1]["cacheHitRate"], 0.5);
        assert_eq!(by_role[1]["pairedCacheHitRate"], 0.5);
        assert_eq!(by_role[1]["knownCached"], 500);
        assert_eq!(by_role[1]["cachedRecords"], 1);

        assert_eq!(by_role[2]["role"], "review");
        assert_eq!(by_role[2]["input"], 4_000);
        assert_eq!(by_role[2]["cached"], 3_000);
        assert_eq!(by_role[2]["cacheHitRate"], 0.75);
        assert_eq!(by_role[2]["pairedCacheHitRate"], 0.75);
        assert_eq!(by_role[2]["knownCached"], 3_000);
        assert_eq!(by_role[2]["cachedRecords"], 1);

        assert!(tokens["breakdown"]["byTask"].as_array().unwrap().is_empty());
        let by_attempt = tokens["breakdown"]["byAttempt"]
            .as_array()
            .expect("byAttempt");
        assert_eq!(by_attempt.len(), 3);
        assert!(
            by_attempt
                .iter()
                .any(|a| a["role"] == "review" && a["attempt"] == "review:v1")
        );
        assert!(
            by_attempt
                .iter()
                .any(|a| a["role"] == "predict" && a["attempt"] == "predict:req-9")
        );
    }
}
