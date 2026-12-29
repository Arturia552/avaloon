use crate::prompts::context::{compatible_usage, prefer_window, window_status};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordKind {
    Final,
    Snapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TotalSource {
    Reported,
    LegacyDerived,
}

#[derive(Default, Clone, Copy)]
struct TotalSourceTracker {
    reported: usize,
    legacy_derived: usize,
}

impl TotalSourceTracker {
    fn add(&mut self, source: Option<TotalSource>) {
        match source {
            Some(TotalSource::Reported) => self.reported += 1,
            Some(TotalSource::LegacyDerived) => self.legacy_derived += 1,
            None => {}
        }
    }

    fn summary(self, total_overflow: bool) -> Option<&'static str> {
        if total_overflow {
            return None;
        }
        match (self.reported > 0, self.legacy_derived > 0) {
            (true, false) => Some("reported"),
            (false, true) => Some("legacy_derived"),
            (true, true) => Some("mixed"),
            (false, false) => None,
        }
    }
}

#[derive(Clone, Copy)]
struct TokenSample {
    input: Option<u64>,
    cached: Option<u64>,
    uncached: Option<u64>,
    output: Option<u64>,
    total: Option<u64>,
    thought: Option<u64>,
    cached_write: Option<u64>,
    unincluded_thought: Option<u64>,
    total_source: Option<TotalSource>,
    kind: RecordKind,
    legacy_compat: bool,
    unrecoverable_raw: bool,
    ambiguous_cache: bool,
}

impl TokenSample {
    fn has_any(self) -> bool {
        self.input.is_some()
            || self.cached.is_some()
            || self.output.is_some()
            || self.total.is_some()
            || self.thought.is_some()
            || self.cached_write.is_some()
    }
}

struct NormalizedSample {
    sample: TokenSample,
    cache_inclusion: Option<&'static str>,
    thought_in_output: Option<bool>,
    cached_write_in_input: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecordSource {
    CoordinatorCall { snapshot: bool },
    CoordinatorAnalysis,
    Usage { snapshot: bool },
    ContextSnapshot,
    Missing,
    CancelledNoUsage,
}

impl RecordSource {
    fn timeline_source(self) -> &'static str {
        match self {
            Self::CoordinatorCall { snapshot: true }
            | Self::Usage { snapshot: true }
            | Self::ContextSnapshot => "usage_snapshot",
            Self::CoordinatorCall { snapshot: false } => "coordinator_call",
            Self::CoordinatorAnalysis => "coordinator_analysis",
            Self::Usage { snapshot: false } => "usage",
            Self::Missing => "missing",
            Self::CancelledNoUsage => unreachable!("cancelled_no_usage is skipped before emission"),
        }
    }

    fn is_snapshot(self) -> bool {
        matches!(
            self,
            Self::CoordinatorCall { snapshot: true }
                | Self::Usage { snapshot: true }
                | Self::ContextSnapshot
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
    legacy_records: usize,
    unrecoverable_raw_records: usize,
    ambiguous_cache_records: usize,
    input: Counter,
    cached: Counter,
    uncached: Counter,
    output: Counter,
    total: Counter,
    thought: Counter,
    cached_write: Counter,
    unincluded_thought: Counter,
    total_source: TotalSourceTracker,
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
        if sample.legacy_compat {
            self.legacy_records += 1;
        }
        if sample.unrecoverable_raw {
            self.unrecoverable_raw_records += 1;
        }
        if sample.ambiguous_cache {
            self.ambiguous_cache_records += 1;
        }
        self.input.add(sample.input);
        self.cached.add(sample.cached);
        self.uncached.add(sample.uncached);
        self.output.add(sample.output);
        self.total.add(sample.total);
        self.thought.add(sample.thought);
        self.cached_write.add(sample.cached_write);
        self.unincluded_thought.add(sample.unincluded_thought);
        self.total_source.add(sample.total_source);
        if sample.uncached.is_some() {
            self.paired.add(sample.input, sample.cached);
        }
    }

    fn fields(&self, mut row: Value) -> Value {
        let has_snapshot = self.snapshot_records > 0;
        let input = self.input.complete(self.records, has_snapshot);
        let cached = self.cached.complete(self.records, has_snapshot);
        let uncached = self.uncached.complete(self.records, has_snapshot);
        let output = self.output.complete(self.records, has_snapshot);
        let total = self.total.complete(self.records, has_snapshot);
        let thought = self.thought.complete(self.records, has_snapshot);
        let cached_write = self.cached_write.complete(self.records, has_snapshot);
        let unincluded_thought = self.unincluded_thought.complete(self.records, has_snapshot);
        let total_source = self.total_source.summary(self.total.overflow);
        let cache_hit_rate = uncached
            .and(input.zip(cached))
            .and_then(|(i, c)| hit_rate(c, i));

        row["records"] = json!(self.records);
        row["recorded"] = json!(self.recorded());
        row["recordedRecords"] = json!(self.recorded_records);
        row["missingRecords"] = json!(self.records - self.recorded_records);
        row["snapshotRecords"] = json!(self.snapshot_records);
        row["legacyRecords"] = json!(self.legacy_records);
        row["unrecoverableRawRecords"] = json!(self.unrecoverable_raw_records);
        row["ambiguousCacheRecords"] = json!(self.ambiguous_cache_records);
        row["input"] = json!(input);
        row["cached"] = json!(cached);
        row["uncached"] = json!(uncached);
        row["output"] = json!(output);
        row["total"] = json!(total);
        row["thought"] = json!(thought);
        row["cachedWrite"] = json!(cached_write);
        row["unincludedThought"] = json!(unincluded_thought);
        row["cacheHitRate"] = json!(cache_hit_rate);
        row["totalSource"] = json!(total_source);
        row["pairedCacheHitRate"] = json!(self.paired.hit_rate());
        row["knownInput"] = json!(self.input.known());
        row["knownCached"] = json!(self.cached.known());
        row["knownUncached"] = json!(self.uncached.known());
        row["knownOutput"] = json!(self.output.known());
        row["knownTotal"] = json!(self.total.known());
        row["knownThought"] = json!(self.thought.known());
        row["knownCachedWrite"] = json!(self.cached_write.known());
        row["knownUnincludedThought"] = json!(self.unincluded_thought.known());
        row["inputRecords"] = json!(self.input.present);
        row["cachedRecords"] = json!(self.cached.present);
        row["uncachedRecords"] = json!(self.uncached.present);
        row["outputRecords"] = json!(self.output.present);
        row["totalRecords"] = json!(self.total.present);
        row["thoughtRecords"] = json!(self.thought.present);
        row["cachedWriteRecords"] = json!(self.cached_write.present);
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

fn is_usage_command_context(row: &Value) -> bool {
    let ev = &row["event"];
    if ev["kind"] != "context_usage" {
        return false;
    }
    if ev["origin"].as_str() == Some("usage_command") {
        return true;
    }
    let provider = ev["provider"].as_str().or(row["provider"].as_str());
    ev["origin"].is_null()
        && provider != Some("codex")
        && ev["turnId"].is_null()
        && context_usage_snapshot(ev).is_none()
        && ev["threadTotal"].is_object()
        && ev["threadTotal"]["total"].is_u64()
        && ev["threadTotal"]["input"].is_null()
        && ev["threadTotal"]["output"].is_null()
}

const THREAD_TOTAL_FIELDS: [(&str, &str); 6] = [
    ("input", "input"),
    ("cached", "cached"),
    ("output", "output"),
    ("thought", "thought"),
    ("reasoning", "thought"),
    ("total", "total"),
];

fn has_thread_total(event: &Value) -> bool {
    event
        .get("threadTotal")
        .filter(|v| v.is_object())
        .is_some_and(|raw| THREAD_TOTAL_FIELDS.iter().any(|(src, _)| raw[src].is_u64()))
}

fn thread_total_snapshot(event: &Value) -> Option<Value> {
    let raw = event.get("threadTotal").filter(|v| v.is_object())?;
    let mut out = serde_json::Map::new();
    for (src, dst) in THREAD_TOTAL_FIELDS {
        if !out.contains_key(dst)
            && let Some(n) = raw[src].as_u64()
        {
            out.insert(dst.into(), json!(n));
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn is_auxiliary_usage(row: &Value) -> bool {
    matches!(
        row["event"]["purpose"].as_str(),
        Some("merge" | "merge_resolve" | "merge_review" | "commit_correction")
    )
}

fn event_turn_key(ev: &Value) -> Option<(&str, &str)> {
    Some((
        ev["thread"].as_str().filter(|s| !s.is_empty())?,
        ev["turnId"].as_str().filter(|s| !s.is_empty())?,
    ))
}

fn row_turn_key(row: &Value) -> Option<(&str, &str)> {
    event_turn_key(&row["event"])
}

fn is_non_antigravity_usage(row: &Value) -> bool {
    let ev = &row["event"];
    let explicit_provider = ev["provider"].as_str().or(row["provider"].as_str());
    let explicit_token_source = ev["tokenSource"].as_str();
    explicit_provider != Some("antigravity") && explicit_token_source != Some("response")
}

fn usage_covers_context(usage: &Value, ctx: &Value) -> bool {
    if !compatible_usage(&usage["event"], &ctx["event"]) {
        return false;
    }
    let after_or_same = usage["id"]
        .as_i64()
        .zip(ctx["id"].as_i64())
        .is_some_and(|(u_id, c_id)| u_id >= c_id);
    if let Some(ctx_turn) = row_turn_key(ctx) {
        row_turn_key(usage) == Some(ctx_turn)
            || (usage["event"]["turnId"].is_null()
                && if is_non_antigravity_usage(usage) {
                    after_or_same
                } else {
                    usage["event"]["thread"] == ctx_turn.0
                })
    } else {
        after_or_same
            || (ctx["event"]["thread"].is_string()
                && ctx["event"]["thread"] == usage["event"]["thread"])
    }
}

#[derive(Default)]
struct Attempt<'a> {
    call: Option<&'a Value>,
    call_count: usize,
    non_aux_usages: Vec<&'a Value>,
    aux_usages: Vec<&'a Value>,
    analysis: Option<&'a Value>,
    /// Turn-scoped `context_usage` (excludes `/usage` refreshes).
    context: Option<&'a Value>,
    contexts: Vec<&'a Value>,
    /// Latest snapshot `context_usage` per distinct `(thread, turnId)` so earlier interrupted turns are not lost.
    snapshot_by_turn: HashMap<(&'a str, &'a str), &'a Value>,
    uncovered_snapshot_ids: HashSet<i64>,
    context_covering_usage: Option<&'a Value>,
    turn: Option<&'a Value>,
    worker_anchor: Option<&'a Value>,
    has_activity: bool,
}

impl<'a> Attempt<'a> {
    fn observe(&mut self, row: &'a Value) {
        let ev = &row["event"];
        let kind = ev["kind"].as_str();
        if row["provider"].is_string()
            && !(kind == Some("usage") && is_auxiliary_usage(row))
            && !is_usage_command_context(row)
        {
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
            Some("usage") => {
                if is_auxiliary_usage(row) {
                    self.aux_usages.push(row);
                } else {
                    self.non_aux_usages.push(row);
                }
            }
            Some("context_usage") => {
                self.contexts.push(row);
                if !is_usage_command_context(row) {
                    if self
                        .context
                        .is_none_or(|prev| prefer_window(ev, &prev["event"]))
                    {
                        self.context = Some(row);
                    }
                    if context_usage_snapshot(ev).is_some()
                        && let Some(turn_key) = row_turn_key(row)
                    {
                        let prev = self.snapshot_by_turn.entry(turn_key).or_insert(row);
                        if prefer_window(ev, &prev["event"]) {
                            *prev = row;
                        }
                    }
                }
            }
            Some("turn_status") => self.turn = Some(row),
            _ => {}
        }
    }

    fn finalize_context_coverage(&mut self) {
        if self.call.is_none() {
            if let Some(ctx) = self.context {
                self.context_covering_usage = self
                    .non_aux_usages
                    .iter()
                    .rev()
                    .copied()
                    .find(|u| usage_covers_context(u, ctx));
            }
            if !self.snapshot_by_turn.is_empty() {
                let mut covered_turns = HashSet::new();
                let mut max_unkeyed_non_agy_id: Option<i64> = None;
                for &u in self.non_aux_usages.iter().chain(self.aux_usages.iter()) {
                    if let Some(key) = row_turn_key(u) {
                        covered_turns.insert(key);
                    }
                    if u["event"]["turnId"].is_null()
                        && is_non_antigravity_usage(u)
                        && let Some(u_id) = u["id"].as_i64()
                    {
                        max_unkeyed_non_agy_id =
                            Some(max_unkeyed_non_agy_id.map_or(u_id, |m| m.max(u_id)));
                    }
                }
                for (&turn_key, &ctx) in &self.snapshot_by_turn {
                    let covered = covered_turns.contains(&turn_key)
                        || max_unkeyed_non_agy_id
                            .zip(ctx["id"].as_i64())
                            .is_some_and(|(u_id, c_id)| u_id >= c_id);
                    if !covered
                        && let Some(id) = ctx["id"].as_i64()
                    {
                        self.uncovered_snapshot_ids.insert(id);
                    }
                }
            }
        }
    }

    fn has_main_usage(&self) -> bool {
        !self.non_aux_usages.is_empty()
    }

    fn has_main_recorded_source(&self) -> bool {
        self.call.is_some()
            || self.has_main_usage()
            || self.analysis.is_some()
            || !self.uncovered_snapshot_ids.is_empty()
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
            return Some(RecordSource::Usage {
                snapshot: row["event"]["usageSnapshot"] == true
                    && crate::process::has_usage_counts(&row["event"]),
            });
        }
        if let Some(summary) = self.analysis {
            return (!self.has_main_usage() && !attempt_has_call && summary["id"] == row["id"])
                .then_some(RecordSource::CoordinatorAnalysis);
        }
        if let Some(ctx) = self.context
            && ctx["id"] == row["id"]
            && self.context_covering_usage.is_none()
        {
            if context_usage_snapshot(&ctx["event"]).is_none()
                && row_turn_key(ctx).is_some_and(|key| self.snapshot_by_turn.contains_key(&key))
            {
                return None;
            }
            return Some(if context_usage_snapshot(&ctx["event"]).is_some() {
                RecordSource::ContextSnapshot
            } else {
                RecordSource::Missing
            });
        }
        if kind == "context_usage"
            && row["id"]
                .as_i64()
                .is_some_and(|id| self.uncovered_snapshot_ids.contains(&id))
        {
            return Some(RecordSource::ContextSnapshot);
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

    fn effective_turn_event<'b>(&self, row: &'b Value, classified: RecordSource) -> &'b Value
    where
        'a: 'b,
    {
        let e = &row["event"];
        // Only borrow a single sibling Codex turn_status when the attempt segment has one main usage.
        if matches!(classified, RecordSource::Usage { .. })
            && row["attempt"].is_string()
            && !is_auxiliary_usage(row)
            && self.non_aux_usages.len() == 1
            && e["turnId"].is_null()
            && is_non_antigravity_usage(row)
        {
            self.turn.map_or(e, |r| &r["event"])
        } else {
            e
        }
    }

    fn context_for(&self, anchor: &Value, commands: bool) -> Option<&'a Value> {
        let mut selected = None;
        for &row in &self.contexts {
            let event = &row["event"];
            if !compatible_usage(anchor, event)
                || (!commands && is_usage_command_context(row) && event["source"] != "unknown")
            {
                continue;
            }
            if selected.is_none_or(|prev: &Value| prefer_window(event, &prev["event"])) {
                selected = Some(row);
            }
        }
        selected
    }

    fn total_for(&self, anchor: &Value) -> Option<Value> {
        self.contexts
            .iter()
            .map(|row| &row["event"])
            .filter(|ev| has_thread_total(ev) && compatible_usage(anchor, ev))
            .max_by_key(|ev| ev["sampledAt"].as_i64())
            .and_then(thread_total_snapshot)
    }

    fn final_usage(&self) -> (Option<Value>, Option<Value>) {
        if let Some(row) = self.call.or(self.analysis) {
            let ev = &row["event"];
            let ctx = ev
                .get("contextUsage")
                .or_else(|| self.context_for(ev, true).map(|r| &r["event"]));
            return (
                ctx.and_then(|sample| context_usage(sample, ev["provider"].as_str())),
                thread_total_snapshot(ev).or_else(|| {
                    ctx.filter(|c| c.is_object())
                        .and_then(thread_total_snapshot)
                }),
            );
        }
        let usage = self.non_aux_usages.last().map(|r| &r["event"]);
        let turn = self.turn.map(|r| &r["event"]);
        let anchor = usage
            .filter(|u| {
                turn.is_none_or(|t| {
                    compatible_usage(u, t) && (!t["turnId"].is_string() || u["turnId"].is_string())
                })
            })
            .or(turn)
            .unwrap_or(&Value::Null);
        let selected = self.context_for(anchor, true);
        let context = selected.and_then(|r| context_usage(&r["event"], r["provider"].as_str()));
        let total = usage
            .filter(|u| compatible_usage(u, anchor))
            .and_then(thread_total_snapshot)
            .or_else(|| selected.and_then(|row| self.total_for(&row["event"])));
        (context, total)
    }

    fn fallback_context_row(
        &self,
        row: &Value,
        classified: RecordSource,
        include_usage_command: bool,
    ) -> Option<&'a Value> {
        let e = &row["event"];
        if matches!(classified, RecordSource::Usage { .. }) {
            if is_auxiliary_usage(row) {
                return None;
            }
            let ctx = self.context_for(e, include_usage_command)?;
            return (row_turn_key(row).is_some() && row_turn_key(row) == row_turn_key(ctx)
                || self
                    .context_covering_usage
                    .is_some_and(|u| u["id"] == row["id"])
                || (include_usage_command
                    && is_usage_command_context(ctx)
                    && self
                        .non_aux_usages
                        .last()
                        .is_some_and(|u| u["id"] == row["id"])))
            .then_some(ctx);
        }
        if (include_usage_command && classified == RecordSource::Missing)
            || e["kind"] == "turn_status"
            || (matches!(classified, RecordSource::CoordinatorCall { .. })
                && e.get("contextUsage").is_some())
            || (self.turn.is_none() && self.call.is_some_and(|r| r["id"] != row["id"]))
        {
            return None;
        }
        self.context_for(e, include_usage_command)
    }
}

fn context_usage(event: &Value, provider: Option<&str>) -> Option<Value> {
    if event["source"] == "unknown" {
        return None;
    }
    let used = event["used"].as_u64()?;
    let size = event["size"].as_u64().filter(|n| *n > 0)?;
    let provider = event["provider"].as_str().or(provider);
    let source = event["source"].as_str().or(match provider {
        Some("codex") => Some("estimated"),
        Some("antigravity") => Some("reported"),
        _ => None,
    });
    let mut out = json!({"used":used,"size":size,"source":source,"provider":provider,
        "status":window_status(event, crate::state::now())});
    for key in ["origin", "thread", "turnId", "model", "sampledAt"] {
        if !event[key].is_null() {
            out[key] = event[key].clone();
        }
    }
    Some(out)
}

fn groups<K>(map: BTreeMap<K, Totals>, key: impl Fn(K) -> Value) -> Vec<Value> {
    map.into_iter().map(|(k, v)| v.fields(key(k))).collect()
}

fn normalize_sample(
    usage: &Value,
    source: &str,
    provider: Option<&str>,
    token_source: Option<&str>,
    kind: RecordKind,
) -> NormalizedSample {
    if source == "missing" || usage.is_null() {
        return NormalizedSample {
            sample: TokenSample {
                input: None,
                cached: None,
                uncached: None,
                output: None,
                total: None,
                thought: None,
                cached_write: None,
                unincluded_thought: None,
                total_source: None,
                kind,
                legacy_compat: false,
                unrecoverable_raw: false,
                ambiguous_cache: false,
            },
            cache_inclusion: None,
            thought_in_output: None,
            cached_write_in_input: None,
        };
    }

    let raw_input = usage["input"].as_u64();
    let raw_cached = usage["cached"].as_u64();
    let output = usage["output"].as_u64();
    let reported_total = usage["total"].as_u64();
    let thought = usage["thought"]
        .as_u64()
        .or_else(|| usage["reasoning"].as_u64());
    let cached_write = usage["cachedWrite"].as_u64();
    let explicit_cache_inclusion = match usage["cacheInclusion"].as_str() {
        Some("included") => Some("included"),
        Some("excluded") => Some("excluded"),
        Some("unknown") => Some("unknown"),
        _ => None,
    };
    let explicit_input_includes_cache = usage["inputIncludesCache"].as_bool();
    let has_raw_usage = usage.get("rawUsage").is_some_and(Value::is_object);

    let is_codex = provider == Some("codex")
        || matches!(token_source, Some("thread_delta" | "thread_delta_snapshot"));
    let is_antigravity = provider == Some("antigravity")
        || (provider.is_none() && token_source == Some("response"));

    let legacy_antigravity = source != "usage_snapshot"
        && is_antigravity
        && explicit_cache_inclusion.is_none()
        && explicit_input_includes_cache != Some(true);

    let raw_input_present_in_raw = usage
        .get("rawUsage")
        .is_some_and(|raw| raw["inputTokens"].is_u64());
    let ambiguous_cache = explicit_cache_inclusion == Some("unknown")
        && raw_cached.is_some()
        && (raw_input.is_some() || raw_input_present_in_raw);

    let (input, cached, uncached, cache_inclusion) = if explicit_cache_inclusion == Some("unknown") {
        if ambiguous_cache {
            (None, raw_cached, None, Some("unknown"))
        } else {
            (raw_input, raw_cached, None, Some("unknown"))
        }
    } else if legacy_antigravity {
        match (raw_input, raw_cached) {
            (Some(ri), Some(rc)) => {
                let norm_input = ri.checked_add(rc);
                (
                    norm_input,
                    Some(rc),
                    norm_input.and(Some(ri)),
                    Some("excluded"),
                )
            }
            (ri, rc) => (ri, rc, None, Some("unknown")),
        }
    } else {
        let valid_cached = raw_cached.filter(|&c| raw_input.is_none_or(|i| c <= i));
        let uncached = raw_input.zip(valid_cached).and_then(|(i, c)| i.checked_sub(c));
        let inclusion = explicit_cache_inclusion.or_else(|| {
            if is_codex || explicit_input_includes_cache == Some(true) {
                Some("included")
            } else {
                None
            }
        });
        (raw_input, valid_cached, uncached, inclusion)
    };

    let thought_in_output = usage["thoughtInOutput"]
        .as_bool()
        .or_else(|| (is_codex && thought.is_some()).then_some(true));
    let cached_write_in_input = usage["cachedWriteInInput"].as_bool();

    let has_modern_total_field = has_raw_usage
        || usage
            .get("threadTotal")
            .is_some_and(|tt| tt["total"].is_u64());
    let can_legacy_derive_total = !has_modern_total_field
        && !ambiguous_cache
        && explicit_cache_inclusion != Some("unknown")
        && !(source == "coordinator_analysis" && explicit_cache_inclusion.is_some());

    let (total, total_source) = if let Some(t) = reported_total {
        let ts = match usage["totalSource"].as_str() {
            Some("legacy_derived") => TotalSource::LegacyDerived,
            _ => TotalSource::Reported,
        };
        (Some(t), Some(ts))
    } else if can_legacy_derive_total {
        let blocks_derivation = (thought.is_some_and(|t| t > 0) && thought_in_output != Some(true))
            || (cached_write.is_some_and(|c| c > 0) && cached_write_in_input != Some(true));
        if blocks_derivation {
            (None, None)
        } else {
            let derived = input.zip(output).and_then(|(i, o)| i.checked_add(o));
            (derived, derived.map(|_| TotalSource::LegacyDerived))
        }
    } else {
        (None, None)
    };

    let has_any = input.is_some()
        || cached.is_some()
        || output.is_some()
        || total.is_some()
        || thought.is_some()
        || cached_write.is_some();

    let unincluded_thought = if !has_any {
        None
    } else {
        match thought {
            Some(0) => Some(0),
            Some(t) => match thought_in_output {
                Some(true) => Some(0),
                Some(false) => Some(t),
                None => None,
            },
            None => {
                let exact_io_total = reported_total.is_some()
                    && input.zip(output).and_then(|(i, o)| i.checked_add(o)) == reported_total;
                if is_codex || thought_in_output == Some(true) || has_raw_usage || exact_io_total {
                    Some(0)
                } else {
                    None
                }
            }
        }
    };

    let legacy_compat = has_any
        && (total_source == Some(TotalSource::LegacyDerived)
            || legacy_antigravity
            || (reported_total.is_none()
                && !has_raw_usage
                && explicit_cache_inclusion.is_none()));
    let unrecoverable_raw =
        has_any && (legacy_compat || ambiguous_cache || reported_total.is_none());

    NormalizedSample {
        sample: TokenSample {
            input,
            cached,
            uncached,
            output,
            total,
            thought,
            cached_write,
            unincluded_thought,
            total_source,
            kind,
            legacy_compat,
            unrecoverable_raw,
            ambiguous_cache,
        },
        cache_inclusion,
        thought_in_output,
        cached_write_in_input,
    }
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
    crate::process::has_usage_counts(inline).then_some(inline)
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

struct TimelineEntry<'a> {
    at: &'a Value,
    role: &'static str,
    task: Option<&'a str>,
    attempt: Option<&'a str>,
    provider: Option<&'a str>,
    model: Option<&'a str>,
    source: &'static str,
    token_source: Option<&'a str>,
    normalized: NormalizedSample,
    context: Option<Value>,
    thread_total: Option<Value>,
}

struct SampleCollector<'a> {
    task_workspaces: &'a HashMap<String, &'static str>,
    origin: i64,
    summary: Totals,
    roles: BTreeMap<&'static str, Totals>,
    tasks: BTreeMap<&'a str, Totals>,
    runs: BTreeMap<(&'static str, Option<&'a str>, Option<&'a str>), Totals>,
    models: BTreeMap<(Option<&'a str>, Option<&'a str>), Totals>,
    workspace_buckets: BTreeMap<&'static str, ModelBucket<'a>>,
    timeline: Vec<Value>,
}

impl<'a> SampleCollector<'a> {
    fn new(task_workspaces: &'a HashMap<String, &'static str>, origin: i64) -> Self {
        Self {
            task_workspaces,
            origin,
            summary: Totals::default(),
            roles: BTreeMap::new(),
            tasks: BTreeMap::new(),
            runs: BTreeMap::new(),
            models: BTreeMap::new(),
            workspace_buckets: BTreeMap::new(),
            timeline: Vec::new(),
        }
    }

    fn record(&mut self, entry: TimelineEntry<'a>) {
        let sample = entry.normalized.sample;
        let run_totals = self
            .runs
            .entry((entry.role, entry.task, entry.attempt))
            .or_default();
        let mut point = Totals::default();
        for totals in [
            &mut self.summary,
            self.roles.entry(entry.role).or_default(),
            run_totals,
            self.models
                .entry((entry.provider, entry.model))
                .or_default(),
            &mut point,
        ] {
            totals.add(sample);
        }
        if let Some(task) = entry.task {
            self.tasks.entry(task).or_default().add(sample);
            let ws = self.task_workspaces.get(task).copied().unwrap_or("worktree");
            self.workspace_buckets
                .entry(ws)
                .or_default()
                .add(entry.provider, entry.model, sample);
        }
        self.timeline.push(point.fields(json!({
            "at": entry.at,
            "offsetMs": entry.at.as_i64().map(|at| (at - self.origin).max(0)),
            "role": entry.role,
            "taskId": entry.task,
            "attempt": entry.attempt,
            "provider": entry.provider,
            "model": entry.model,
            "source": entry.source,
            "tokenSource": entry.token_source,
            "cacheInclusion": entry.normalized.cache_inclusion,
            "thoughtInOutput": entry.normalized.thought_in_output,
            "cachedWriteInInput": entry.normalized.cached_write_in_input,
            "legacyCompat": sample.legacy_compat,
            "unrecoverableRaw": sample.unrecoverable_raw,
            "contextUsage": entry.context,
            "threadTotal": entry.thread_total
        })));
    }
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
            let state = attempt_segments.entry(k).or_default();
            state.0 += 1;
            state.1 = None;
            row_segments.push(RowSegment {
                seg: state.0,
                rollover_trigger: None,
                fork_active: false,
            });
            continue;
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

    // Pre-collect final Codex `(thread, turnId)` keys so final records always take priority over snapshots.
    let mut final_turns: HashSet<(&str, &str)> = HashSet::new();
    for (row, &row_seg) in rows.iter().zip(row_segments.iter()) {
        if !matches!(
            row["event"]["kind"].as_str(),
            Some("coordinator_call" | "usage" | "coordinator_analysis")
        ) {
            continue;
        }
        let (task, attempt) = key(row);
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
        if classified.is_snapshot()
            || matches!(
                classified,
                RecordSource::Missing | RecordSource::CancelledNoUsage
            )
            || !crate::process::has_usage_counts(&row["event"])
        {
            continue;
        }
        let turn = run.effective_turn_event(row, classified);
        if let Some(turn_key) = event_turn_key(turn) {
            final_turns.insert(turn_key);
        }
    }

    let mut collector = SampleCollector::new(task_workspaces, origin);
    let mut rollover_buckets = RolloverBuckets::default();
    let mut fork_bucket = ModelBucket::default();
    let mut legacy_coordinator_capsule_count = 0_usize;
    let mut cancelled_no_usage_records = 0_usize;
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
                let inline_snapshot = inline["usageSnapshot"] == true || e["usageSnapshot"] == true;
                let inline_source = if inline_snapshot {
                    "usage_snapshot"
                } else {
                    "worker_context_rollover"
                };
                let token_source = if inline_snapshot {
                    Some("thread_delta_snapshot")
                } else {
                    token_source
                };
                let normalized = normalize_sample(
                    inline,
                    inline_source,
                    provider,
                    token_source,
                    if inline_snapshot {
                        RecordKind::Snapshot
                    } else {
                        RecordKind::Final
                    },
                );
                let sample = normalized.sample;
                let thread_total =
                    thread_total_snapshot(inline).or_else(|| thread_total_snapshot(e));
                rollover_buckets.add(
                    row_seg.rollover_trigger.unwrap_or(RolloverTrigger::Proactive),
                    provider,
                    model,
                    sample,
                );
                collector.record(TimelineEntry {
                    at: &row["at"],
                    role,
                    task,
                    attempt,
                    provider,
                    model,
                    source: inline_source,
                    token_source,
                    normalized,
                    context: None,
                    thread_total,
                });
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
        let turn = run.effective_turn_event(row, classified);

        let provider = explicit_provider.or_else(|| turn["turnId"].is_string().then_some("codex"));
        let usage = match classified {
            RecordSource::Missing => &Value::Null,
            RecordSource::ContextSnapshot => context_usage_snapshot(e).unwrap_or(&Value::Null),
            _ => e,
        };
        let event_context = if e["kind"] == "context_usage" {
            run.context_for(e, false)
                .and_then(|ctx| context_usage(&ctx["event"], provider))
        } else {
            context_usage(&e["contextUsage"], provider)
        };
        let event_context_is_usage_cmd = if e["kind"] == "context_usage" {
            is_usage_command_context(row)
        } else {
            e["contextUsage"]["origin"].as_str() == Some("usage_command")
        };
        let (turn_event_context, usage_cmd_context) = if event_context_is_usage_cmd {
            (None, event_context)
        } else {
            (event_context, None)
        };
        let turn_context = turn_event_context.or_else(|| {
            run.fallback_context_row(row, classified, false)
                .and_then(|ctx| context_usage(&ctx["event"], provider))
        });

        let is_cancelled_no_usage = !crate::process::has_usage_counts(usage)
            && turn_context.is_none()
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
            && let Some(turn_key) = event_turn_key(turn)
        {
            if (classified.is_snapshot() || !crate::process::has_usage_counts(usage))
                && final_turns.contains(&turn_key)
            {
                continue;
            }
            if !turns.insert(turn_key) {
                continue;
            }
        }

        let associated_ctx_row = run.fallback_context_row(row, classified, true);
        let context = turn_context
            .or(usage_cmd_context)
            .or_else(|| associated_ctx_row.and_then(|ctx| context_usage(&ctx["event"], provider)));
        let thread_total = thread_total_snapshot(e)
            .or_else(|| associated_ctx_row.and_then(|ctx| run.total_for(&ctx["event"])));
        let token_source = if classified.is_snapshot() {
            Some("thread_delta_snapshot")
        } else {
            explicit_token_source.or(match (classified, run_provider) {
                (RecordSource::Usage { .. }, Some("codex")) => Some("thread_delta"),
                (RecordSource::Usage { .. }, Some("antigravity")) => Some("response"),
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
        let normalized = normalize_sample(usage, source, provider, token_source, record_kind);
        let sample = normalized.sample;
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
        collector.record(TimelineEntry {
            at: &row["at"],
            role,
            task,
            attempt,
            provider,
            model,
            source,
            token_source,
            normalized,
            context,
            thread_total,
        });
    }

    let by_workspace_rows: Vec<Value> = collector
        .workspace_buckets
        .iter()
        .map(|(&ws, bucket)| bucket.totals.fields(json!({"workspace": ws})))
        .collect();
    let by_workspace: HashMap<&'static str, Value> = collector
        .workspace_buckets
        .into_iter()
        .map(|(ws, bucket)| (ws, bucket.to_value()))
        .collect();

    let mut summary_fields = collector.summary.fields(json!({}));
    summary_fields["cancelledNoUsageRecords"] = json!(cancelled_no_usage_records);

    let mut tokens = json!({
        "recorded":collector.summary.recorded(),
        "input":collector.summary.input.sum,
        "cached":collector.summary.cached.sum,
        "output":collector.summary.output.sum,
        "total":collector.summary.total.known(),
        "cacheHitRate":collector.summary.paired.hit_rate().unwrap_or_default(),
        "breakdown":{
            "summary":summary_fields,
            "byRole":groups(collector.roles, |role| json!({"role":role})),
            "byTask":groups(collector.tasks, |id| json!({"taskId":id,"taskTitle":titles.get(id),"workspace":task_workspaces.get(id).copied()})),
            "byAttempt":collector.runs.into_iter().map(|((role, task, attempt), totals)| {
                let seg = attempt_segments.get(&(task, attempt)).map_or(0, |s| s.0);
                let (final_context, final_thread_total) = attempts.get(&(task, attempt, seg))
                    .filter(|state| state.call.is_some() || !attempts_with_call.contains(&(task, attempt)))
                    .map(Attempt::final_usage).unwrap_or_default();
                totals.fields(json!({
                    "role":role,
                    "taskId":task,
                    "attempt":attempt,
                    "contextUsage":final_context,
                    "threadTotal":final_thread_total
                }))
            }).collect::<Vec<_>>(),
            "byModel":groups(collector.models, |(provider,model)| json!({"provider":provider,"model":model})),
            "byWorkspace":by_workspace_rows
        }
    });
    tokens["breakdown"]["timeline"] = Value::Array(collector.timeline);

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
    fn by_attempt_uses_final_segment_and_keeps_spend_across_boundaries() {
        let worker = |id, event| {
            row(
                id,
                Some("task"),
                Some("a"),
                id,
                Some("antigravity"),
                None,
                event,
            )
        };
        for kind in ["cross_task_fork_fallback", "worker_context_rollover"] {
            let mut rows = vec![
                worker(
                    1,
                    json!({"kind":"context_usage","used":90,"size":100,
                    "threadTotal":{"total":800},"origin":"usage_update"}),
                ),
                worker(2, json!({"kind":"usage","total":4})),
                worker(3, json!({"kind":kind})),
                worker(4, json!({"kind":"usage","thread":"new","total":5})),
            ];
            let read = |rows: &[Value]| collect(rows, &HashMap::new(), &HashSet::new(), 1);
            let tokens = read(&rows);
            let current = &tokens["breakdown"]["byAttempt"][0];
            assert_eq!(current["total"], 9);
            assert!(current["contextUsage"].is_null());
            assert!(current["threadTotal"].is_null());
            assert!(tokens["breakdown"]["timeline"][1]["contextUsage"].is_null());
            rows.push(worker(5,json!({"kind":"context_usage","provider":"antigravity",
                "origin":"usage_update","source":"reported","thread":"new","sampledAt":20,"used":0,"size":100})));
            rows.push(worker(6,json!({"kind":"context_usage","provider":"antigravity",
                "origin":"usage_command","source":"reported","thread":"new","sampledAt":30,"used":60,
                "size":100,"threadTotal":{"total":1000}})));
            rows.push(worker(
                7,
                json!({"kind":"context_usage","provider":"antigravity","thread":"new",
                "source":"unknown","sampledAt":10}),
            ));
            let tokens = read(&rows);
            for item in [
                &tokens["breakdown"]["byAttempt"][0],
                &tokens["breakdown"]["timeline"][1],
            ] {
                assert_eq!(item["contextUsage"]["used"], 0);
                assert_eq!(item["contextUsage"]["origin"], "usage_update");
                assert_eq!(item["contextUsage"]["status"], "expired");
                assert_eq!(item["threadTotal"]["total"], 1000);
            }
            assert_eq!(tokens["total"], 9);
        }
    }

    #[test]
    fn invalidation_retains_only_the_interrupted_turn_spend_and_total() {
        let worker = |id, event| row(id, Some("task"), Some("a"), id, Some("codex"), None, event);
        let rows = [
            worker(
                1,
                json!({"kind":"context_usage","provider":"codex","thread":"t","turnId":"u",
                "source":"estimated","origin":"thread_token_usage","sampledAt":1,"used":90,"size":100,
                "threadTotal":{"total":900},"usageSnapshot":{"total":8,"input":7,"output":1}}),
            ),
            worker(
                2,
                json!({"kind":"context_usage","provider":"codex","thread":"t","turnId":"u",
                "source":"unknown","origin":"thread_token_usage","sampledAt":2}),
            ),
        ];
        let tokens = collect(&rows, &HashMap::new(), &HashSet::new(), 1);
        let breakdown = &tokens["breakdown"];
        assert_eq!(breakdown["timeline"].as_array().unwrap().len(), 1);
        for item in [&breakdown["timeline"][0], &breakdown["byAttempt"][0]] {
            assert!(item["contextUsage"].is_null());
            assert_eq!(item["threadTotal"]["total"], 900);
            assert_eq!(item["total"], 8);
        }
    }

    #[test]
    fn repair_missing_window_does_not_reuse_legacy_decision() {
        let rows = [
            row(
                1,
                None,
                Some("a"),
                1,
                None,
                None,
                json!({"kind":"coordinator_call","purpose":"decision",
                "provider":"antigravity","contextUsage":{"used":33,"size":100},"total":5}),
            ),
            row(
                2,
                None,
                Some("a"),
                2,
                None,
                None,
                json!({"kind":"coordinator_call","purpose":"repair",
                "provider":"antigravity","contextUsage":null,"total":2}),
            ),
        ];
        let tokens = collect(&rows, &HashMap::new(), &HashSet::new(), 1);
        let breakdown = &tokens["breakdown"];
        assert_eq!(breakdown["timeline"][0]["contextUsage"]["used"], 33);
        assert_eq!(
            breakdown["timeline"][0]["contextUsage"]["status"],
            "unknown"
        );
        assert!(breakdown["timeline"][1]["contextUsage"].is_null());
        assert!(breakdown["byAttempt"][0]["contextUsage"].is_null());
        assert_eq!(tokens["total"], 7);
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
}
