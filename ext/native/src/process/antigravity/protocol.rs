//! ACP protocol helpers: version/capability detection, MCP injection, structured replies,
//! prompt preparation, quota/usage parsing, and RPC error mapping.

use super::server::{Error, InFlight};
use super::super::{BoardMcpEndpoint, Invocation, encode_image};
use crate::prompts;
use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::{borrow::Cow, path::Path};

/// Maximum JSON Schema validation errors forwarded in one ACP correction turn.
const MAX_SCHEMA_ERRORS: usize = 4;
const MAX_SCHEMA_ERROR_CHARS: usize = 200;

#[derive(Debug)]
pub(super) enum StructuredReplyError {
    Json(serde_json::Error),
    NotObject(&'static str),
    Schema(Vec<String>),
}

impl StructuredReplyError {
    pub(super) fn correction_detail(&self) -> String {
        match self {
            Self::Json(error) => format!("JSON 语法错误: {error}。检查字符串转义和括号。"),
            Self::NotObject(actual) => format!("根节点必须是 JSON 对象，实际为 {actual}"),
            Self::Schema(errors) => format!("JSON Schema 校验失败: {}", errors.join("; ")),
        }
    }

    pub(super) fn into_error(self) -> anyhow::Error {
        match self {
            Self::Json(error) => anyhow!("Antigravity 结构化答复不是有效 JSON: {error}"),
            Self::NotObject(_) => anyhow!("Antigravity 没有返回结构化对象"),
            Self::Schema(errors) => anyhow!(
                "Antigravity 结构化答复不符合 JSON Schema: {}",
                errors.join("; ")
            ),
        }
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn strip_single_outer_fence(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let (open_line, rest) = trimmed.split_once('\n')?;
    let open_line = open_line.strip_suffix('\r').unwrap_or(open_line);
    let lang = open_line.strip_prefix("```")?.trim_matches([' ', '\t']);
    if !lang
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
    {
        return None;
    }
    let (body, close_line) = rest.rsplit_once('\n')?;
    if close_line.trim_start_matches([' ', '\t']) != "```" {
        return None;
    }
    let body = body.strip_suffix('\r').unwrap_or(body);
    if body
        .lines()
        .any(|line| line.trim_start().starts_with("```"))
    {
        return None;
    }
    Some(body)
}

pub(super) fn parse_structured_reply(
    reply: &str,
    validator: &jsonschema::Validator,
) -> std::result::Result<Value, StructuredReplyError> {
    let candidate = strip_single_outer_fence(reply).unwrap_or(reply);
    let object: Value = serde_json::from_str(candidate).map_err(StructuredReplyError::Json)?;
    if !object.is_object() {
        return Err(StructuredReplyError::NotObject(json_type_name(&object)));
    }
    let schema_errors: Vec<String> = validator
        .iter_errors(&object)
        .take(MAX_SCHEMA_ERRORS)
        .map(|error| {
            let path = error.instance_path().as_str();
            let path = if path.is_empty() { "/" } else { path };
            let detail = format!("{path}: {}", error.masked());
            prompts::truncate_chars_counted(&detail, MAX_SCHEMA_ERROR_CHARS)
                .0
                .into_owned()
        })
        .collect();
    if !schema_errors.is_empty() {
        return Err(StructuredReplyError::Schema(schema_errors));
    }
    Ok(object)
}

pub(super) struct Prompt {
    pub(super) session_prefix: Option<&'static str>,
    pub(super) system_prompt: Option<String>,
    pub(super) schema_instruction: Option<String>,
    pub(super) user_blocks: Vec<Value>,
    pub(super) validator: Option<jsonschema::Validator>,
}

impl Prompt {
    pub(super) fn session_new_system_prompt(&self) -> Option<Cow<'_, str>> {
        if let Some(prefix) = self.session_prefix {
            return Some(Cow::Borrowed(prefix));
        }
        match (
            self.system_prompt.as_deref(),
            self.schema_instruction.as_deref(),
        ) {
            (Some(sys), Some(schema)) => Some(Cow::Owned(format!("{sys}\n\n{schema}"))),
            (Some(sys), None) => Some(Cow::Borrowed(sys)),
            (None, Some(schema)) => Some(Cow::Borrowed(schema)),
            (None, None) => None,
        }
    }

    pub(super) fn into_parts(
        self,
        injected_in_session_new: bool,
    ) -> (Vec<Value>, Option<jsonschema::Validator>) {
        if (injected_in_session_new && self.session_prefix.is_none())
            || (self.system_prompt.is_none() && self.schema_instruction.is_none())
        {
            return (self.user_blocks, self.validator);
        }
        let mut blocks = Vec::with_capacity(
            self.user_blocks.len()
                + usize::from(self.system_prompt.is_some())
                + usize::from(self.schema_instruction.is_some()),
        );
        if let Some(sys) = self.system_prompt {
            let sys = self
                .session_prefix
                .filter(|_| injected_in_session_new)
                .and_then(|prefix| sys.strip_prefix(prefix))
                .unwrap_or(&sys);
            blocks.push(json!({"type": "text", "text": sys}));
        }
        blocks.extend(self.user_blocks);
        if let Some(schema) = self.schema_instruction {
            blocks.push(json!({"type": "text", "text": schema}));
        }
        (blocks, self.validator)
    }
}

/// Recommended minimum Antigravity CLI version baseline.
pub(crate) const MIN_CLI_VERSION: &str = "1.6.2";
const MIN_STEER_VERSION: (u32, u32, u32) = (1, 5, 0);

#[must_use]
pub(crate) fn parse_cli_version(raw: &str) -> Option<(u32, u32, u32)> {
    raw.split_whitespace().find_map(parse_version_token)
}

fn parse_version_token(token: &str) -> Option<(u32, u32, u32)> {
    let token = token.trim_matches(|c| matches!(c, '(' | ')' | '[' | ']' | ',' | ';'));
    let candidate = token.strip_prefix(['v', 'V']).unwrap_or(token);
    let (core, suffix) = match candidate.find(['-', '+']) {
        Some(idx) => (&candidate[..idx], Some(&candidate[idx + 1..])),
        None => (candidate, None),
    };
    if let Some(suffix) = suffix
        && (suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_')))
    {
        return None;
    }
    let mut parts = core.split('.');
    let major = parse_version_part(parts.next()?)?;
    let minor = parse_version_part(parts.next()?)?;
    let patch = parse_version_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_version_part(part: &str) -> Option<u32> {
    (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        .then(|| part.parse::<u32>().ok())
        .flatten()
}

#[must_use]
pub(crate) fn is_version_supported(raw: &str) -> Option<bool> {
    let min = parse_cli_version(MIN_CLI_VERSION)?;
    parse_cli_version(raw).map(|version| version >= min)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AntigravityCapabilities {
    pub system_prompt_append: bool,
    pub steer: bool,
    pub image: bool,
    pub auto_review: bool,
    pub mcp_http: bool,
}

impl AntigravityCapabilities {
    pub fn from_initialize(hello: &Value) -> Self {
        let meta = antigravity_meta(hello);
        let system_prompt_append = meta
            .and_then(|ag| ag.get("systemPrompt"))
            .and_then(|sp| sp.get("append"))
            .and_then(Value::as_bool)
            == Some(true);
        let auto_review = meta
            .and_then(|ag| ag.get("autoReview"))
            .is_some_and(|v| v.as_bool() == Some(true) || v.is_object());
        // agy 1.5.0 introduced steering via a second session/prompt without a capability flag.
        let info = &hello["agentInfo"];
        let steer = info["name"] == "Antigravity ACP Server"
            && info["version"]
                .as_str()
                .and_then(parse_cli_version)
                .is_some_and(|version| version >= MIN_STEER_VERSION);
        let image = agent_capabilities(hello)
            .and_then(|caps| {
                caps.get("promptCapabilities")
                    .or_else(|| caps.get("prompt_capabilities"))
            })
            .and_then(|caps| caps.get("image"))
            .and_then(Value::as_bool)
            == Some(true);
        let mcp_http = agent_capabilities(hello)
            .and_then(|caps| {
                caps.get("mcpCapabilities")
                    .or_else(|| caps.get("mcp_capabilities"))
            })
            .and_then(|caps| caps.get("http"))
            .and_then(Value::as_bool)
            == Some(true);
        Self {
            system_prompt_append,
            steer,
            image,
            auto_review,
            mcp_http,
        }
    }
}

fn acp_mcp_servers(board_mcp: Option<&BoardMcpEndpoint>) -> Value {
    match board_mcp {
        Some(endpoint) => json!([{
            "type": "http",
            "name": endpoint.server_name(),
            "url": endpoint.url(),
            "headers": [{
                "name": "Authorization",
                "value": endpoint.bearer_header_value(),
            }],
        }]),
        None => json!([]),
    }
}

pub(super) fn merge_eager_mcp_meta(params: &mut Value, board_mcp: Option<&BoardMcpEndpoint>) {
    let Some(endpoint) = board_mcp else {
        return;
    };
    let Some(params_obj) = params.as_object_mut() else {
        return;
    };
    let meta = params_obj
        .entry("_meta")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !meta.is_object() {
        *meta = Value::Object(serde_json::Map::new());
    }
    let ag = meta
        .as_object_mut()
        .expect("_meta is object")
        .entry("antigravity")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !ag.is_object() {
        *ag = Value::Object(serde_json::Map::new());
    }
    let server_name = endpoint.server_name();
    let eager = ag
        .as_object_mut()
        .expect("_meta.antigravity is object")
        .entry("eagerMcpServers")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = eager.as_array_mut() {
        if !list.iter().any(|item| item.as_str() == Some(server_name)) {
            list.push(Value::String(server_name.to_owned()));
        }
    } else {
        *eager = json!([server_name]);
    }
}

pub(super) fn attach_board_mcp(params: &mut Value, board_mcp: Option<&BoardMcpEndpoint>) {
    params["mcpServers"] = acp_mcp_servers(board_mcp);
    merge_eager_mcp_meta(params, board_mcp);
}


pub(super) fn parse_context_usage(update: &Value) -> Option<(u64, u64)> {
    let used = update["used"].as_u64()?;
    let size = update["size"].as_u64().filter(|&size| size > 0)?;
    Some((used, size))
}

fn quota_reset_time(raw: &str) -> Option<jiff::Timestamp> {
    let (local, zone) = raw.strip_suffix(')')?.rsplit_once(' ')?;
    let time = jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", local).ok()?;
    // agy formats reset times on this PC. Abbreviations such as CST are ambiguous.
    let zone = if zone == "UTC" {
        jiff::tz::TimeZone::UTC
    } else {
        jiff::tz::TimeZone::try_system().ok()?
    };
    Some(time.to_zoned_datetime(zone).ok()?.timestamp())
}

fn parse_remaining_count(amount: &str) -> Option<u64> {
    let (before, suffix) = amount.trim().rsplit_once(char::is_whitespace)?;
    if !suffix.eq_ignore_ascii_case("remaining") {
        return None;
    }
    let cleaned: String = before.trim().chars().filter(|&c| c != ',').collect();
    if cleaned.is_empty() || !cleaned.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    cleaned.parse().ok()
}

fn quota_window_key(name: &str) -> &str {
    match name {
        "Five Hour Limit Remaining" => "5h",
        "Weekly Limit Remaining" => "weekly",
        _ => name,
    }
}

fn split_quota_amount(value: &str) -> (&str, Option<jiff::Timestamp>) {
    value
        .split_once(" (resets ")
        .map_or((value, None), |(amount, time)| {
            (amount.trim(), quota_reset_time(time))
        })
}

fn push_quota_note(groups: &[Value], notes: &mut Vec<String>, text: &str) {
    let group = groups
        .last()
        .and_then(|g| g["name"].as_str())
        .filter(|s| !s.is_empty());
    notes.push(match group {
        Some(group) => format!("{group}: {text}"),
        None => text.to_owned(),
    });
}

fn push_remaining_count_or_note(
    groups: &mut [Value],
    notes: &mut Vec<String>,
    bucket_name: &str,
    window: &str,
    amount: &str,
    reset: Option<jiff::Timestamp>,
    note_text: &str,
) {
    if let Some(count) = parse_remaining_count(amount)
        && let Some(group) = groups.last_mut()
    {
        group["buckets"]
            .as_array_mut()
            .expect("quota buckets")
            .push(json!({
                "name": bucket_name,
                "window": window,
                "remaining_count": count,
                "reset_time": reset.map(|ts| ts.to_string()),
            }));
    }
    push_quota_note(groups, notes, note_text);
}

fn push_quota_value(
    groups: &mut Vec<Value>,
    notes: &mut Vec<String>,
    bucket_name: &str,
    value: &str,
    note_text: &str,
) -> Result<()> {
    let (amount, reset) = split_quota_amount(value.trim());
    if let Some(raw_percent) = amount.strip_suffix('%') {
        let trimmed_percent = raw_percent.trim();
        let percent = trimmed_percent
            .parse::<f64>()
            .context("Antigravity 额度百分比无效")?;
        ensure!(
            !trimmed_percent.starts_with('-')
                && percent.is_finite()
                && (0.0..=100.0).contains(&percent),
            "Antigravity 额度百分比无效"
        );
        let group = match groups.last_mut() {
            Some(group) => group,
            None => {
                groups.push(json!({"name": "", "buckets": []}));
                groups.last_mut().expect("pushed group")
            }
        };
        let window = quota_window_key(bucket_name);
        group["buckets"]
            .as_array_mut()
            .expect("quota buckets")
            .push(json!({
                "name": bucket_name,
                "window": window,
                "remaining_fraction": percent / 100.0,
                "reset_time": reset.map(|ts| ts.to_string()),
            }));
        return Ok(());
    }
    push_remaining_count_or_note(
        groups,
        notes,
        bucket_name,
        quota_window_key(bucket_name),
        amount,
        reset,
        note_text,
    );
    Ok(())
}

pub(super) fn parse_usage_report(text: &str) -> Result<Value> {
    #[derive(Clone, Copy)]
    enum Section {
        Session,
        Quota,
        Other,
    }

    let mut current = Section::Other;
    let mut session_lines: Option<Vec<&str>> = None;
    let mut quota_lines: Option<Vec<&str>> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(heading) = line
            .strip_prefix("###")
            .and_then(|rest| rest.strip_prefix(|c: char| c.is_whitespace()))
        {
            let heading = heading.trim();
            if heading.eq_ignore_ascii_case("session") && session_lines.is_none() {
                current = Section::Session;
                session_lines = Some(Vec::new());
            } else if heading.eq_ignore_ascii_case("quota") && quota_lines.is_none() {
                current = Section::Quota;
                quota_lines = Some(Vec::new());
            } else {
                current = Section::Other;
            }
            continue;
        }
        if line.starts_with("## ") || line.starts_with("# ") {
            current = Section::Other;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        match current {
            Section::Session => {
                if let Some(lines) = session_lines.as_mut() {
                    lines.push(line);
                }
            }
            Section::Quota => {
                if let Some(lines) = quota_lines.as_mut() {
                    lines.push(line);
                }
            }
            Section::Other => {}
        }
    }

    let quota_lines = quota_lines.context("Antigravity /usage 响应无效")?;
    ensure!(!quota_lines.is_empty(), "Antigravity 账号额度不可用");

    let mut data = json!({});
    for line in session_lines.into_iter().flatten() {
        if let Some(context) = line.strip_prefix("- Context: ")
            && let Some((used, size)) = context.split_once(" / ")
            && let Ok(used) = used.parse::<u64>()
            && let Some(size) = size
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
        {
            data["context"] = json!({"used": used, "size": size});
        }
        if let Some(tokens) = line.strip_prefix("- Total tokens: ")
            && let Some(total) = tokens
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<u64>().ok())
        {
            data["threadTotal"] = json!({"total": total});
        }
    }

    let mut groups = Vec::new();
    let mut notes = Vec::new();
    for line in quota_lines {
        if let Some(rest) = line.strip_prefix("- **")
            && let Some((name, after)) = rest.split_once("**")
        {
            let name = name.trim();
            let after = after.trim();
            if !name.is_empty() {
                groups.push(json!({"name": name, "buckets": []}));
                if let Some(inline_val) = after
                    .strip_prefix(':')
                    .or_else(|| after.strip_prefix('-'))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    push_quota_value(&mut groups, &mut notes, name, inline_val, inline_val)?;
                }
                continue;
            }
        }
        if let Some(item) = line.strip_prefix("- ").map(str::trim) {
            if item.is_empty() {
                continue;
            }
            if let Some((name, value)) = item.split_once(": ") {
                push_quota_value(&mut groups, &mut notes, name.trim(), value, item)?;
                continue;
            }
            let (amount, reset) = split_quota_amount(item);
            push_remaining_count_or_note(
                &mut groups,
                &mut notes,
                "Remaining",
                "remaining",
                amount,
                reset,
                item,
            );
            continue;
        }
        push_quota_note(&groups, &mut notes, line);
    }

    ensure!(
        !groups.is_empty() || !notes.is_empty(),
        "Antigravity 账号额度不可用"
    );
    data["groups"] = Value::Array(groups);
    if !notes.is_empty() {
        data["description"] = Value::String(notes.join("; "));
    }
    Ok(data)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheInclusion {
    Included,
    Excluded,
    Unknown,
}

impl CacheInclusion {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Included => "included",
            Self::Excluded => "excluded",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EquationMatch {
    thought_in_output: Option<bool>,
    cached_write_in_input: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedPromptUsage {
    input: Option<u64>,
    cache_inclusion: CacheInclusion,
    thought_in_output: Option<bool>,
    cached_write_in_input: Option<bool>,
}

fn optional_extra_choices(
    value: Option<u64>,
    can_be_included: bool,
) -> [Option<(u64, Option<bool>)>; 2] {
    match value {
        Some(v) if v > 0 && can_be_included => [Some((0, Some(true))), Some((v, Some(false)))],
        Some(v) if v > 0 => [Some((v, Some(false))), None],
        _ => [Some((0, None)), None],
    }
}

fn match_total_equations(
    effective_input: u64,
    cached: u64,
    output: u64,
    thought: Option<u64>,
    cached_write: Option<u64>,
    total: u64,
) -> Vec<EquationMatch> {
    let thought_choices = optional_extra_choices(
        thought,
        thought.is_some_and(|t| t <= output),
    );
    let cw_can_be_in_input = cached_write
        .and_then(|cw| cached.checked_add(cw))
        .is_some_and(|sum| sum <= effective_input);
    let cw_choices = optional_extra_choices(cached_write, cw_can_be_in_input);
    let mut matches = Vec::new();
    for (thought_add, thought_in_output) in thought_choices.into_iter().flatten() {
        for (cw_add, cached_write_in_input) in cw_choices.into_iter().flatten() {
            let sum = effective_input
                .checked_add(output)
                .and_then(|n| n.checked_add(thought_add))
                .and_then(|n| n.checked_add(cw_add));
            if sum == Some(total) {
                matches.push(EquationMatch {
                    thought_in_output,
                    cached_write_in_input,
                });
            }
        }
    }
    matches
}

fn consensus_inclusion(
    matches: &[EquationMatch],
    pick: impl Fn(EquationMatch) -> Option<bool>,
) -> Option<bool> {
    let first = pick(*matches.first()?)?;
    matches
        .iter()
        .all(|&m| pick(m) == Some(first))
        .then_some(first)
}

fn resolve_antigravity_inclusions(
    raw_input: Option<u64>,
    cached: Option<u64>,
    output: Option<u64>,
    thought: Option<u64>,
    cached_write: Option<u64>,
    total: Option<u64>,
) -> ResolvedPromptUsage {
    let unknown = |input| ResolvedPromptUsage {
        input,
        cache_inclusion: CacheInclusion::Unknown,
        thought_in_output: None,
        cached_write_in_input: None,
    };
    let (Some(raw_input), Some(cached)) = (raw_input, cached) else {
        return unknown(raw_input);
    };
    let equations_for = |eff_input: Option<u64>| match (eff_input, output, total) {
        (Some(eff), Some(output), Some(total)) => {
            match_total_equations(eff, cached, output, thought, cached_write, total)
        }
        _ => Vec::new(),
    };
    let resolved = |input, cache_inclusion, matches: &[EquationMatch]| ResolvedPromptUsage {
        input,
        cache_inclusion,
        thought_in_output: consensus_inclusion(matches, |m| m.thought_in_output),
        cached_write_in_input: consensus_inclusion(matches, |m| m.cached_write_in_input),
    };
    if cached == 0 {
        let matches = equations_for(Some(raw_input));
        return resolved(Some(raw_input), CacheInclusion::Included, &matches);
    }
    if cached > raw_input {
        let input = raw_input.checked_add(cached);
        let matches = equations_for(input);
        return resolved(input, CacheInclusion::Excluded, &matches);
    }
    if output.is_none() || total.is_none() {
        return unknown(None);
    }
    let incl_matches = equations_for(Some(raw_input));
    let excl_input = raw_input.checked_add(cached);
    let excl_matches = equations_for(excl_input);
    match (!incl_matches.is_empty(), !excl_matches.is_empty()) {
        (true, false) => resolved(Some(raw_input), CacheInclusion::Included, &incl_matches),
        (false, true) => resolved(excl_input, CacheInclusion::Excluded, &excl_matches),
        _ => unknown(None),
    }
}

pub(super) fn emit_prompt_usage(result: &Value, emit: &mut impl FnMut(Value)) {
    let usage = &result["usage"];
    if !usage.is_object() {
        return;
    }
    let raw_input = usage["inputTokens"].as_u64();
    let cached = usage["cachedReadTokens"].as_u64();
    let output = usage["outputTokens"].as_u64();
    let total = usage["totalTokens"].as_u64();
    let thought = usage["thoughtTokens"].as_u64();
    let cached_write = usage["cachedWriteTokens"].as_u64();
    if [raw_input, cached, output, total, thought, cached_write]
        .iter()
        .all(Option::is_none)
    {
        return;
    }

    let mut raw_usage = serde_json::Map::new();
    for (key, value) in [
        ("inputTokens", raw_input),
        ("cachedReadTokens", cached),
        ("cachedWriteTokens", cached_write),
        ("outputTokens", output),
        ("thoughtTokens", thought),
        ("totalTokens", total),
    ] {
        if let Some(v) = value {
            raw_usage.insert(key.into(), json!(v));
        }
    }

    let resolved =
        resolve_antigravity_inclusions(raw_input, cached, output, thought, cached_write, total);

    let mut event = json!({
        "kind": "usage",
        "input": resolved.input,
        "cached": cached,
        "output": output,
        "total": total,
        "thought": thought,
        "cachedWrite": cached_write,
        "tokenSource": "response",
        "cacheInclusion": resolved.cache_inclusion.as_str(),
        "rawUsage": Value::Object(raw_usage),
    });
    if resolved.cache_inclusion != CacheInclusion::Unknown && resolved.input.is_some() {
        event["inputIncludesCache"] = json!(true);
    }
    if total.is_some() {
        event["totalSource"] = json!("reported");
    }
    if let Some(flag) = resolved.thought_in_output {
        event["thoughtInOutput"] = json!(flag);
    }
    if let Some(flag) = resolved.cached_write_in_input {
        event["cachedWriteInInput"] = json!(flag);
    }
    emit(event);
}


pub(super) fn prompt_stopped(result: &Value) -> bool {
    matches!(
        result["stopReason"].as_str(),
        Some("cancelled" | "end_turn")
    )
}

pub(super) fn append_stopped(result: &Result<Value, Error>) -> bool {
    matches!(result, Err(Error::BoardAppendInactive)) || result.as_ref().is_ok_and(prompt_stopped)
}

pub(super) async fn appends_stopped(outstanding: &mut Vec<InFlight>) -> bool {
    for mut append in outstanding.drain(..) {
        if !append_stopped(&append.recv().await) {
            return false;
        }
    }
    true
}

pub(super) fn map_request_error(method: &str, err: Error) -> anyhow::Error {
    match err {
        Error::Rpc(rpc) => {
            let detail = serde_json::to_value(&rpc)
                .map(|value| value.to_string())
                .unwrap_or_else(|_| format!("{}: {}", rpc.code, rpc.message));
            anyhow::Error::new(Error::Rpc(rpc))
                .context(format!("Antigravity {method} 失败: {detail}"))
        }
        Error::Timeout => {
            anyhow::Error::new(Error::Timeout).context(format!("Antigravity {method} 请求超时"))
        }
        other => anyhow::Error::new(other),
    }
}

pub(super) fn is_rpc_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| matches!(cause.downcast_ref::<Error>(), Some(Error::Rpc(_))))
}

pub(super) fn agent_capabilities(hello: &Value) -> Option<&Value> {
    hello
        .get("agentCapabilities")
        .or_else(|| hello.get("agent_capabilities"))
}

fn session_capability<'a>(hello: &'a Value, name: &str) -> Option<&'a Value> {
    let agent = agent_capabilities(hello)?;
    agent
        .get("sessionCapabilities")
        .and_then(|session| session.get(name))
        .or_else(|| {
            agent
                .get("session_capabilities")
                .and_then(|session| session.get(name))
        })
}

fn antigravity_meta(hello: &Value) -> Option<&Value> {
    agent_capabilities(hello)?
        .get("_meta")
        .and_then(|meta| meta.get("antigravity"))
}

pub(super) fn supports_session_capability(hello: &Value, name: &str) -> bool {
    session_capability(hello, name)
        .is_some_and(|cap| cap.is_object() || cap.as_bool() == Some(true))
}

pub(super) fn parse_usage_command_available(update: &Value) -> bool {
    update["availableCommands"]
        .as_array()
        .is_some_and(|commands| commands.iter().any(|cmd| cmd["name"] == "usage"))
}

pub(super) const SESSION_TITLE_MAX_CHARS: usize = 80;

pub(super) fn sanitize_session_title(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = 0usize;
    let mut pending_space = false;
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t') || (!ch.is_control() && ch.is_whitespace()) {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        if pending_space {
            if chars + 1 >= SESSION_TITLE_MAX_CHARS {
                break;
            }
            out.push(' ');
            chars += 1;
            pending_space = false;
        }
        if chars >= SESSION_TITLE_MAX_CHARS {
            break;
        }
        out.push(ch);
        chars += 1;
    }
    (!out.is_empty()).then_some(out)
}

pub(super) fn parse_session_title(update: &Value) -> Option<String> {
    sanitize_session_title(update["title"].as_str()?)
}

pub(super) fn emit_context_usage(
    emit: &mut impl FnMut(Value),
    last_usage: &mut Option<(u64, u64)>,
    used: u64,
    size: u64,
) {
    if size == 0 || *last_usage == Some((used, size)) {
        return;
    }
    *last_usage = Some((used, size));
    emit(json!({
        "kind": "context_usage",
        "used": used,
        "size": size,
        "source": "reported",
        "origin": "usage_update",
    }));
}

pub(super) fn emit_session_title(
    emit: &mut impl FnMut(Value),
    last_title: &mut Option<String>,
    title: String,
) {
    if last_title.as_deref() == Some(title.as_str()) {
        return;
    }
    emit(json!({
        "kind": "session_title",
        "title": &title,
    }));
    *last_title = Some(title);
}


pub(super) fn user_blocks(dir: &Path, text: &str, images: &[String]) -> Result<Vec<Value>> {
    let mut user_blocks = vec![json!({"type":"text","text":text})];
    for image in images {
        let (mime, data) = encode_image(&dir.join(image), "Antigravity")?;
        let mut image = json!({"type":"image","mimeType":mime});
        image["data"] = data.into();
        user_blocks.push(image);
    }
    Ok(user_blocks)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SchemaInstructionMode {
    Inline,
    OmitOnUnchangedResume,
}

pub(super) fn prepare_prompt(
    args: &Invocation<'_>,
    schema_mode: SchemaInstructionMode,
) -> Result<Prompt> {
    let user_blocks = user_blocks(args.dir, args.prompt, args.images)?;
    let system_prompt = args
        .system_prompt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (schema_instruction, validator) = if let Some(schema) = args.schema {
        let document: Value =
            serde_json::from_str(schema).context("Antigravity JSON Schema 无效")?;
        let validator =
            jsonschema::validator_for(&document).context("Antigravity JSON Schema 无效")?;
        let instruction = match schema_mode {
            SchemaInstructionMode::Inline => Some(prompts::acp_schema_instruction(schema)),
            SchemaInstructionMode::OmitOnUnchangedResume => None,
        };
        (instruction, Some(validator))
    } else {
        (None, None)
    };
    Ok(Prompt {
        session_prefix: None,
        system_prompt,
        schema_instruction,
        user_blocks,
        validator,
    })
}
