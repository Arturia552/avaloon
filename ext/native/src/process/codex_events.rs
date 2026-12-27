use super::{
    command_error_tail,
    command_event::{CommandEvent, CommandOutcome, CommandOutputBuffer},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

const VALIDATOR_CACHE_CAPACITY: usize = 64;

struct ValidatorCache {
    capacity: usize,
    tick: u64,
    entries: HashMap<String, (u64, Arc<jsonschema::Validator>)>,
}

impl ValidatorCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<Arc<jsonschema::Validator>> {
        let entry = self.entries.get_mut(key)?;
        self.tick += 1;
        entry.0 = self.tick;
        Some(Arc::clone(&entry.1))
    }

    fn insert(
        &mut self,
        key: String,
        validator: Arc<jsonschema::Validator>,
    ) -> Arc<jsonschema::Validator> {
        if let Some(existing) = self.entries.get_mut(&key) {
            self.tick += 1;
            existing.0 = self.tick;
            return Arc::clone(&existing.1);
        }
        if self.entries.len() >= self.capacity
            && let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest_key);
        }
        self.tick += 1;
        self.entries.insert(key, (self.tick, Arc::clone(&validator)));
        validator
    }
}

fn schema_cache() -> &'static Mutex<ValidatorCache> {
    static CACHE: LazyLock<Mutex<ValidatorCache>> =
        LazyLock::new(|| Mutex::new(ValidatorCache::new(VALIDATOR_CACHE_CAPACITY)));
    &CACHE
}

fn schema_key(schema: &Value) -> Result<String> {
    serde_json::to_string(schema).context("Codex 输出 Schema 序列化失败")
}

fn compile_validator(schema: &Value) -> Result<jsonschema::Validator> {
    jsonschema::validator_for(schema).context("Codex JSON Schema 无效")
}

pub(super) async fn resolve_validator(schema: Value) -> Result<Arc<jsonschema::Validator>> {
    let key = schema_key(&schema)?;
    if let Some(validator) = schema_cache()
        .lock()
        .expect("schema validator cache poisoned")
        .get(&key)
    {
        return Ok(validator);
    }
    let validator = tokio::task::spawn_blocking(move || compile_validator(&schema))
        .await
        .map_err(|err| anyhow::anyhow!("Codex Schema 编译任务异常终止: {err}"))??;
    Ok(schema_cache()
        .lock()
        .expect("schema validator cache poisoned")
        .insert(key, Arc::new(validator)))
}

pub(super) fn turn_failure(error: &Value) -> anyhow::Error {
    let message = error["message"].as_str().unwrap_or("Codex 轮次未成功完成");
    match error["codexErrorInfo"].as_str() {
        Some(code) => anyhow::anyhow!("{message} ({code})"),
        None => anyhow::anyhow!("{message}"),
    }
}

pub(super) fn consistent_ids(p: &Value, thread: &str, turn: &str) -> bool {
    p.get("threadId").is_none_or(|id| id == thread)
        && p["thread"].get("id").is_none_or(|id| id == thread)
        && p["turn"].get("threadId").is_none_or(|id| id == thread)
        && p.get("turnId").is_none_or(|id| id == turn)
        && p["turn"].get("id").is_none_or(|id| id == turn)
}

#[derive(Default)]
struct Stream {
    phase: Option<String>,
    command: Option<String>,
    text: String,
    command_output: CommandOutputBuffer,
    last_sent: Option<(Instant, usize)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ContextUsageSnapshot {
    used: u64,
    size: u64,
    thread_total: Option<[Option<u64>; 3]>,
}

pub(crate) struct CodexTurn<'a> {
    thread: &'a str,
    turn: &'a str,
    validator: Option<Arc<jsonschema::Validator>>,
    streams: HashMap<String, Stream>,
    starts: HashMap<String, Instant>,
    completed: HashSet<String>,
    warnings: HashSet<String>,
    plan: String,
    answer: Option<(String, String)>,
    unphased: Option<(String, String)>,
    usage: Option<[Option<u64>; 3]>,
    context_usage: Option<ContextUsageSnapshot>,
    received: bool,
    terminal: bool,
}

impl<'a> CodexTurn<'a> {
    pub(crate) fn new(
        thread: &'a str,
        turn: &'a str,
        validator: Option<Arc<jsonschema::Validator>>,
    ) -> Self {
        Self {
            thread,
            turn,
            validator,
            streams: HashMap::new(),
            starts: HashMap::new(),
            completed: HashSet::new(),
            warnings: HashSet::new(),
            plan: String::new(),
            answer: None,
            unphased: None,
            usage: None,
            context_usage: None,
            received: false,
            terminal: false,
        }
    }

    pub(super) fn received(&mut self, emit: &mut impl FnMut(Value)) {
        if !self.received {
            self.received = true;
            emit(
                json!({"kind":"turn_received","thread":self.thread,"turnId":self.turn,"status":"inProgress"}),
            );
        }
    }

    // Only a terminal notification returns a result. Token totals are cumulative per thread.
    pub(crate) fn notify(
        &mut self,
        method: &str,
        p: &Value,
        emit: &mut impl FnMut(Value),
    ) -> Option<Result<String>> {
        if self.terminal || !consistent_ids(p, self.thread, self.turn) {
            return None;
        }
        let global = matches!(
            method,
            "warning" | "guardianWarning" | "configWarning" | "deprecationNotice"
        );
        if method == "thread/closed" && p["threadId"] == self.thread {
            self.finish("failed", emit);
            return Some(Err(anyhow::anyhow!("Codex 会话提前关闭")));
        }
        if !global
            && (p["threadId"] != self.thread
                || (p["turnId"] != self.turn && p["turn"]["id"] != self.turn))
        {
            return None;
        }
        match method {
            "turn/started" => self.received(emit),
            "item/started" | "item/completed" => {
                self.item(&p["item"], method == "item/completed", emit);
            }
            "item/agentMessage/delta"
            | "item/plan/delta"
            | "item/reasoning/summaryTextDelta"
            | "item/commandExecution/outputDelta" => self.delta(method, p, emit),
            "item/mcpToolCall/progress" => {
                let id = p["itemId"].as_str()?;
                let text = p["message"].as_str()?.trim();
                if self.completed.contains(id) {
                    return None;
                }
                let stream = self.streams.entry(id.into()).or_default();
                if !text.is_empty() && stream.text != text {
                    stream.text = text.into();
                    emit(
                        json!({"kind":"reasoning","op":format!("codex:{}:progress:{id}",self.turn),"text":text}),
                    );
                }
            }
            "turn/plan/updated" => {
                let mut lines = Vec::new();
                if let Some(text) = p["explanation"].as_str().filter(|s| !s.trim().is_empty()) {
                    lines.push(text.to_owned());
                }
                for step in p["plan"].as_array()? {
                    let status = match step["status"].as_str() {
                        Some("completed") => "已完成",
                        Some("inProgress") => "进行中",
                        _ => "待处理",
                    };
                    lines.push(format!("{status} {}", step["step"].as_str()?));
                }
                let text = lines.join("\n");
                if !text.is_empty() && text != self.plan {
                    self.plan = text;
                    emit(
                        json!({"kind":"plan","op":format!("codex:{}:plan",self.turn),"text":self.plan}),
                    );
                }
            }
            "thread/tokenUsage/updated" => {
                let usage = &p["tokenUsage"];
                let total = &usage["total"];
                let counts = [
                    total["inputTokens"].as_u64(),
                    total["cachedInputTokens"].as_u64(),
                    total["outputTokens"].as_u64(),
                ];
                self.usage = Some(counts);
                let thread_total = counts.iter().any(Option::is_some).then_some(counts);
                if let (Some(used), Some(size)) = (
                    usage["last"]["totalTokens"].as_u64(),
                    usage["modelContextWindow"].as_u64().filter(|n| *n > 0),
                ) {
                    let snapshot = ContextUsageSnapshot {
                        used,
                        size,
                        thread_total,
                    };
                    if self.context_usage != Some(snapshot) {
                        self.context_usage = Some(snapshot);
                        let mut event = json!({"kind":"context_usage","used":used,"size":size});
                        if let Some([input, cached, output]) = thread_total {
                            event["thread"] = json!(self.thread);
                            event["turnId"] = json!(self.turn);
                            event["threadTotal"] = json!({
                                "input": input,
                                "cached": cached,
                                "output": output,
                            });
                        }
                        emit(event);
                    }
                }
            }
            "error" if p["willRetry"] != true => {
                self.finish("failed", emit);
                return Some(Err(turn_failure(&p["error"])));
            }
            "warning" | "guardianWarning" | "configWarning" | "deprecationNotice" | "error" => {
                let text = p["message"]
                    .as_str()
                    .or_else(|| p["summary"].as_str())
                    .or_else(|| p["error"]["message"].as_str())?
                    .trim();
                if !text.is_empty() && self.warnings.insert(text.to_owned()) {
                    emit(json!({"kind":"warning","text":text}));
                }
            }
            "turn/completed" => {
                let reply = self.reply(&p["turn"], emit);
                let status = match p["turn"]["status"].as_str() {
                    Some("interrupted") => "interrupted",
                    Some("completed") if reply.is_ok() => "completed",
                    _ => "failed",
                };
                self.finish(status, emit);
                return Some(reply);
            }
            _ => {}
        }
        None
    }

    pub(super) fn finish(&mut self, status: &str, emit: &mut impl FnMut(Value)) {
        self.terminal = true;
        if status == "interrupted" {
            for (id, stream) in &self.streams {
                let Some(command) = stream.command.as_deref() else {
                    continue;
                };
                let output = stream.command_output.render();
                let event = CommandEvent {
                    command,
                    status: None,
                    code: None,
                    error: None,
                    output: Some(output.as_str()),
                    full_output: None,
                };
                let op = format!("codex:{}:item:{id}", self.turn);
                let duration = self
                    .starts
                    .get(id)
                    .map(|at| at.elapsed().as_millis() as u64);
                emit(event.progress(&op, duration, Some(CommandOutcome::Cancelled)));
            }
        }
        if let Some([input, cached, output]) = self.usage.take() {
            // Partial thread snapshots need a per-counter baseline before they can be logged.
            let kind = if input.is_some() && cached.is_some() && output.is_some() {
                "usage"
            } else {
                "usage_partial"
            };
            emit(json!({
                "kind": kind,
                "thread": self.thread,
                "turnId": self.turn,
                "input": input,
                "cached": cached,
                "output": output,
            }));
        }
        emit(json!({"kind":"turn_status","thread":self.thread,"turnId":self.turn,"status":status}));
    }

    fn reply(&mut self, turn: &Value, emit: &mut impl FnMut(Value)) -> Result<String> {
        ensure!(turn["id"] == self.turn, "Codex 轮次终态标识无效");
        match turn["status"].as_str() {
            Some("completed") if turn["error"].is_null() => {}
            Some("interrupted") => bail!("Codex 轮次已中断"),
            _ => return Err(turn_failure(&turn["error"])),
        }
        if let Some(items) = turn["items"].as_array() {
            for item in items {
                self.item(item, true, emit);
            }
        }
        let (op, text) = self
            .answer
            .take()
            .or_else(|| self.unphased.take())
            .context("Codex 没有返回最终答复")?;
        ensure!(!text.trim().is_empty(), "Codex 最终答复为空");
        if let Some(validator) = &self.validator {
            let value: Value = serde_json::from_str(&text).context("Codex 结构化答复格式无效")?;
            ensure!(validator.is_valid(&value), "Codex 结构化答复不符合约定");
        } else {
            emit(json!({"kind":"final_answer","op":op,"text":text}));
        }
        Ok(text)
    }

    fn delta(&mut self, method: &str, p: &Value, emit: &mut impl FnMut(Value)) {
        let (Some(id), Some(delta)) = (p["itemId"].as_str(), p["delta"].as_str()) else {
            return;
        };
        if self.completed.contains(id) || delta.is_empty() {
            return;
        }
        let stream = self.streams.entry(id.to_owned()).or_default();
        if method == "item/commandExecution/outputDelta" {
            stream.command_output.push_str(delta);
            return;
        }
        stream.text.push_str(delta);
        let kind = match method {
            "item/plan/delta" => "plan",
            "item/reasoning/summaryTextDelta" => "reasoning",
            // Agent message visibility is only known at item completion.
            _ => return,
        };
        if stream
            .last_sent
            .is_none_or(|(at, _)| at.elapsed() >= Duration::from_millis(120))
        {
            stream.last_sent = Some((Instant::now(), stream.text.len()));
            emit(
                json!({"kind":kind,"op":format!("codex:{}:item:{id}",self.turn),"text":stream.text}),
            );
        }
    }

    fn item(&mut self, item: &Value, done: bool, emit: &mut impl FnMut(Value)) {
        let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
            return;
        };
        let kind = item["type"].as_str().unwrap_or_default();
        let done = done && !(kind == "commandExecution" && item["status"] == "inProgress");
        if self.completed.contains(id) || (!done && self.starts.contains_key(id)) {
            return;
        }
        let op = format!("codex:{}:item:{id}", self.turn);
        let mut stream = Stream::default();
        let mut duration = None;
        if done {
            self.completed.insert(id.into());
            stream = self.streams.remove(id).unwrap_or_default();
            let start = self.starts.remove(id);
            duration = item["durationMs"]
                .as_u64()
                .or_else(|| start.map(|at| at.elapsed().as_millis() as u64));
        } else {
            self.starts.insert(id.into(), Instant::now());
        }
        match kind {
            "agentMessage" | "plan" | "reasoning" => {
                if !done {
                    self.streams.entry(id.into()).or_default().phase =
                        item["phase"].as_str().map(str::to_owned);
                    return;
                }
                let snapshot = if kind == "reasoning" {
                    item["summary"].as_array().map(|parts| {
                        parts
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                } else {
                    item["text"].as_str().map(str::to_owned)
                }
                .filter(|s| !s.is_empty());
                let sent = stream
                    .last_sent
                    .is_some_and(|(_, len)| len == stream.text.len())
                    && snapshot.as_ref().is_none_or(|text| *text == stream.text);
                let text = snapshot.unwrap_or(stream.text);
                let phase = item["phase"].as_str().or(stream.phase.as_deref());
                let mut label = kind;
                if kind == "agentMessage" {
                    if matches!(
                        item["moderation"]["display"]["mode"].as_str(),
                        Some("hide" | "block")
                    ) {
                        return;
                    }
                    label = match phase {
                        Some(phase @ ("partial_answer" | "commentary")) => phase,
                        _ if item["delivery"] == "async" => "commentary",
                        Some("final_answer") => {
                            self.answer = Some((op, text));
                            return;
                        }
                        None => {
                            self.unphased = Some((op, text));
                            return;
                        }
                        _ => return,
                    };
                    if self.validator.is_some() && text.trim_start().starts_with(['{', '[']) {
                        return;
                    }
                }
                if !sent && !text.trim().is_empty() {
                    emit(json!({"kind":label,"op":op,"text":text}));
                }
            }
            "fileChange" if done && item["status"] != "completed" => {
                emit(json!({"kind":"warning","op":op,"text":"文件修改未成功应用"}));
            }
            "fileChange" if done => {
                let files: Vec<_> = item["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|change| {
                        let path = change["path"].as_str()?.replace('\\', "/");
                        let kind = change["kind"]["type"].as_str()?;
                        Some(json!({"path":path,"kind":kind}))
                    })
                    .collect();
                if !files.is_empty() {
                    emit(json!({"kind":"files","op":op,"files":files}));
                }
            }
            "subAgentActivity" if done => {
                let action = match item["kind"].as_str() {
                    Some("started") => "已启动",
                    Some("interrupted") => "已中断",
                    Some("completed") => "已完成",
                    _ => "已交互",
                };
                let name = item["agentPath"]
                    .as_str()
                    .or_else(|| item["agentThreadId"].as_str())
                    .unwrap_or_default();
                emit(json!({"kind":"subagent","op":op,"text":format!("{name} {action}")}));
            }
            "commandExecution" => {
                let command = item["command"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or(stream.command.as_deref())
                    .unwrap_or_default();
                if !done {
                    self.streams.entry(id.into()).or_default().command = Some(command.to_owned());
                }
                let status = item["status"].as_str();
                let outcome = done.then(|| {
                    let reported = status
                        .and_then(CommandOutcome::from_status)
                        .unwrap_or(CommandOutcome::Success);
                    if reported == CommandOutcome::Success && item["success"] == false {
                        CommandOutcome::Failed
                    } else {
                        reported
                    }
                });
                let streamed_output = stream.command_output.into_string();
                let event = CommandEvent {
                    command,
                    status,
                    code: item["exitCode"].as_i64(),
                    error: item["error"]["message"]
                        .as_str()
                        .or_else(|| item["error"].as_str()),
                    output: item["aggregatedOutput"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .or(Some(streamed_output.as_str())),
                    full_output: None,
                };
                emit(event.progress(&op, duration, outcome));
            }
            "webSearch" | "mcpToolCall" | "dynamicToolCall" | "collabAgentToolCall" => {
                let failed = matches!(item["status"].as_str(), Some("failed" | "declined"))
                    || item["success"] == false;
                let exit = done.then(|| {
                    item["exitCode"]
                        .as_i64()
                        .filter(|code| *code != 0)
                        .unwrap_or(i64::from(failed))
                });
                let mut event = json!({"op":op,"exit":exit,"duration":duration});
                if exit.is_some_and(|code| code != 0) {
                    let error = item["error"]["message"]
                        .as_str()
                        .or_else(|| item["aggregatedOutput"].as_str())
                        .unwrap_or_default();
                    if !error.is_empty() {
                        event["error"] = json!(command_error_tail(error));
                    }
                }
                if kind == "webSearch" {
                    event["kind"] = json!("search");
                    event["text"] = item["query"].clone();
                } else {
                    let tool = item["tool"].as_str().unwrap_or_default();
                    let label = if kind == "collabAgentToolCall" {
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
                        format!("子代理 {tool} {targets}").trim_end().to_owned()
                    } else if let Some(server) = item["server"]
                        .as_str()
                        .or_else(|| item["namespace"].as_str())
                        .filter(|s| !s.is_empty())
                    {
                        format!("{server}.{tool}")
                    } else {
                        tool.to_owned()
                    };
                    event["kind"] = json!(if kind == "collabAgentToolCall" {
                        "subagent_call"
                    } else {
                        "tool"
                    });
                    event["text"] = json!(label);
                }
                emit(event);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(
        turn: &mut CodexTurn<'_>,
        events: &mut Vec<Value>,
        method: &str,
        mut params: Value,
    ) -> Option<Result<String>> {
        params["threadId"] = json!("thread");
        params["turnId"] = json!("turn");
        turn.notify(method, &params, &mut |e| events.push(e))
    }

    #[test]
    fn structured_results_are_validated_and_never_displayed() {
        let schema = json!({"type":"object","required":["intent"]});
        let validator = Arc::new(compile_validator(&schema).unwrap());
        for (text, valid) in [
            (r#"{"intent":"reply"}"#, true),
            ("{}", false),
            ("bad", false),
        ] {
            let mut turn = CodexTurn::new("thread", "turn", Some(Arc::clone(&validator)));
            let mut events = Vec::new();
            let result = send(
                &mut turn,
                &mut events,
                "turn/completed",
                json!({"turn":{
                "id":"turn","status":"completed","items":[{"type":"agentMessage","id":"a","phase":"final_answer","text":text}]}}),
            );
            assert_eq!(result.unwrap().is_ok(), valid);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0]["kind"], "turn_status");
            assert_eq!(
                events[0]["status"],
                if valid { "completed" } else { "failed" }
            );
        }
    }

    #[test]
    fn command_execution_streaming_deltas_emit_tail_and_full_output() {
        let mut turn = CodexTurn::new("thread", "turn", None);
        let mut events = Vec::new();
        send(
            &mut turn,
            &mut events,
            "item/started",
            json!({"item": {"id": "cmd-1", "type": "commandExecution", "command": "cargo test", "status": "inProgress"}}),
        );
        let head = "HEADER_STACK_LINE\n";
        let middle = format!("MIDDLE_FAILURE_DETAIL_{}\n", "栈".repeat(400));
        let tail = format!("{}_END_MARKER", "t".repeat(350));
        let full = format!("{head}{middle}{tail}");
        assert!(full.chars().count() > super::super::COMMAND_ERROR_TAIL_CHARS);

        for chunk in [head, middle.as_str(), tail.as_str()] {
            send(
                &mut turn,
                &mut events,
                "item/commandExecution/outputDelta",
                json!({"itemId": "cmd-1", "delta": chunk}),
            );
        }
        send(
            &mut turn,
            &mut events,
            "item/completed",
            json!({"item": {"id": "cmd-1", "type": "commandExecution", "command": "cargo test", "status": "failed", "exitCode": 101}}),
        );

        let completed = events
            .iter()
            .find(|e| e["kind"] == "command" && e["exit"] == 101)
            .expect("completed command event");
        let inline = completed["output"].as_str().expect("inline tail output");
        assert_eq!(
            inline.chars().count(),
            super::super::COMMAND_ERROR_TAIL_CHARS
        );
        assert_eq!(inline, command_error_tail(&full));
        assert_eq!(completed["_fullOutput"].as_str(), Some(full.as_str()));
        assert_eq!(
            completed["fullOutputChars"].as_u64(),
            Some(full.chars().count() as u64)
        );
    }

    #[test]
    fn command_execution_aggregated_and_streaming_outputs_cap_at_max_chars() {
        let max_chars = super::super::MAX_CAPTURED_COMMAND_OUTPUT_CHARS;

        // 1. Large aggregatedOutput exceeding MAX_CAPTURED_COMMAND_OUTPUT_CHARS.
        let mut turn = CodexTurn::new("thread", "turn", None);
        let mut events = Vec::new();
        let huge = format!("AGG_HEAD_{}_AGG_TAIL", "x".repeat(max_chars + 4096));
        send(
            &mut turn,
            &mut events,
            "item/completed",
            json!({"item": {
                "id": "cmd-agg",
                "type": "commandExecution",
                "command": "cargo test --all",
                "status": "failed",
                "exitCode": 1,
                "aggregatedOutput": huge,
            }}),
        );
        let event = events
            .iter()
            .find(|e| e["kind"] == "command")
            .expect("aggregated command event");
        let inline = event["output"].as_str().expect("inline output");
        assert_eq!(
            inline.chars().count(),
            super::super::COMMAND_ERROR_TAIL_CHARS
        );
        assert!(inline.ends_with("_AGG_TAIL"));
        let captured = event["_fullOutput"].as_str().expect("captured _fullOutput");
        assert!(captured.starts_with("AGG_HEAD_"));
        assert!(captured.contains("\n...[已截断]...\n"));
        assert!(captured.ends_with("_AGG_TAIL"));
        assert_eq!(captured.chars().count(), max_chars);
        assert_eq!(event["fullOutputChars"].as_u64(), Some(max_chars as u64));

        // 2. Streaming outputDelta exceeding MAX_CAPTURED_COMMAND_OUTPUT_CHARS.
        let mut turn_stream = CodexTurn::new("thread", "turn", None);
        let mut stream_events = Vec::new();
        send(
            &mut turn_stream,
            &mut stream_events,
            "item/started",
            json!({"item": {"id": "cmd-stream", "type": "commandExecution", "command": "run", "status": "inProgress"}}),
        );
        send(
            &mut turn_stream,
            &mut stream_events,
            "item/commandExecution/outputDelta",
            json!({"itemId": "cmd-stream", "delta": "STREAM_HEAD_"}),
        );
        let chunk = "y".repeat(8192);
        for _ in 0..((max_chars / 8192) + 4) {
            send(
                &mut turn_stream,
                &mut stream_events,
                "item/commandExecution/outputDelta",
                json!({"itemId": "cmd-stream", "delta": chunk}),
            );
        }
        send(
            &mut turn_stream,
            &mut stream_events,
            "item/commandExecution/outputDelta",
            json!({"itemId": "cmd-stream", "delta": "_STREAM_TAIL"}),
        );
        send(
            &mut turn_stream,
            &mut stream_events,
            "item/completed",
            json!({"item": {"id": "cmd-stream", "type": "commandExecution", "command": "run", "status": "completed", "exitCode": 0}}),
        );
        let stream_done = stream_events
            .iter()
            .find(|e| e["kind"] == "command" && e["exit"] == 0)
            .expect("completed streamed command event");
        let stream_inline = stream_done["output"].as_str().expect("inline tail");
        assert_eq!(
            stream_inline.chars().count(),
            super::super::COMMAND_ERROR_TAIL_CHARS
        );
        assert!(stream_inline.ends_with("_STREAM_TAIL"));
        let stream_full = stream_done["_fullOutput"]
            .as_str()
            .expect("bounded streamed _fullOutput");
        assert!(stream_full.starts_with("STREAM_HEAD_"));
        assert!(stream_full.contains("\n...[已截断]...\n"));
        assert!(stream_full.ends_with("_STREAM_TAIL"));
        assert_eq!(stream_full.chars().count(), max_chars);
        assert_eq!(
            stream_done["fullOutputChars"].as_u64(),
            Some(max_chars as u64)
        );
    }

    #[test]
    fn command_execution_short_output_does_not_attach_full_output() {
        let mut turn = CodexTurn::new("thread", "turn", None);
        let mut events = Vec::new();
        let exact = "z".repeat(super::super::COMMAND_ERROR_TAIL_CHARS);
        send(
            &mut turn,
            &mut events,
            "item/completed",
            json!({"item": {
                "id": "cmd-short",
                "type": "commandExecution",
                "command": "echo ok",
                "status": "completed",
                "exitCode": 0,
                "aggregatedOutput": exact,
            }}),
        );
        let event = events
            .iter()
            .find(|e| e["kind"] == "command")
            .expect("short command event");
        assert_eq!(event["output"].as_str(), Some(exact.as_str()));
        assert!(event.get("_fullOutput").is_none());
        assert!(event.get("fullOutputChars").is_none());
    }

    #[test]
    fn interrupted_command_preserves_streamed_full_output() {
        let mut turn = CodexTurn::new("thread", "turn", None);
        let mut events = Vec::new();
        send(
            &mut turn,
            &mut events,
            "item/started",
            json!({"item": {"id": "cmd-int", "type": "commandExecution", "command": "long-run", "status": "inProgress"}}),
        );
        let full = format!("INT_HEAD_{}_INT_TAIL", "k".repeat(900));
        send(
            &mut turn,
            &mut events,
            "item/commandExecution/outputDelta",
            json!({"itemId": "cmd-int", "delta": full}),
        );
        let result = send(
            &mut turn,
            &mut events,
            "turn/completed",
            json!({"turn": {"id": "turn", "status": "interrupted"}}),
        );
        assert!(result.expect("terminal turn").is_err());
        let cancelled = events
            .iter()
            .find(|e| e["kind"] == "command" && e["outcome"] == "cancelled")
            .expect("cancelled command event");
        assert_eq!(
            cancelled["output"].as_str(),
            Some(command_error_tail(&full))
        );
        assert_eq!(cancelled["_fullOutput"].as_str(), Some(full.as_str()));
        assert_eq!(
            cancelled["fullOutputChars"].as_u64(),
            Some(full.chars().count() as u64)
        );
    }
}
