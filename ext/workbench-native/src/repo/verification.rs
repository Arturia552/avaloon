use super::{
    FailureAction, FailureDecision, VerificationOutcome, assess_verification_failure, capsule, log,
    project, rows, session, typecheck,
};
use crate::process::{self, Cancellation};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Condvar, LazyLock, Mutex},
    time::Instant,
};

/// Maximum number of independent quick verification checks allowed to run concurrently.
const MAX_PARALLEL_CHECKS: usize = 4;

/// 单轮 `run_verification` 允许的最多自动重试次数。
pub(super) const MAX_VERIFY_RETRIES: usize = 2;
/// 同一 `scope` 下允许的最多自动返修次数。
pub(super) const MAX_VERIFY_REPAIRS: usize = 3;

pub(crate) struct CandidateTests {
    pub(crate) command: Option<String>,
    pub(crate) complete: bool,
    pub(crate) full: bool,
    pub(crate) environment: String,
    pub(crate) configuration: Value,
    failed_cases: Vec<String>,
    focused_only: bool,
}

impl CandidateTests {
    pub(super) fn new(command: Option<String>, complete: bool, full: bool) -> Self {
        Self {
            command,
            complete,
            full,
            environment: String::new(),
            configuration: Value::Null,
            failed_cases: vec![],
            focused_only: false,
        }
    }

    pub(super) fn attach_verification_metadata(&self, event: &mut Value) {
        if self.command.as_deref().is_some_and(has_typecheck) {
            event["reportVersion"] = json!(1);
        }
    }

    pub(super) fn replay(event: &Value) -> Result<Self> {
        let mut tests = Self::new(
            event["command"].as_str().map(str::to_owned),
            event["complete"]
                .as_bool()
                .unwrap_or(event["status"] != "unverified"),
            event["full"].as_bool().unwrap_or(false),
        );
        let first = match event.get("firstFailedCase") {
            Some(name) => name.as_str().map(str::to_owned),
            None => event["error"]
                .as_str()
                .and_then(|error| failure_observations(error).0),
        };
        let previous = event["retryCases"]
            .as_array()
            .or_else(|| event["failedCases"].as_array());
        let mut seen = HashSet::new();
        tests.failed_cases = first
            .into_iter()
            .chain(
                previous
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            )
            .filter(|name| safe_filter(name) && seen.insert(name.clone()))
            .collect();
        tests.focused_only = event["focusedOnly"] == true;
        Ok(tests)
    }

    pub(super) fn passed(&self) -> bool {
        self.complete && self.command.is_some()
    }

    pub(super) fn focused(mut self) -> Option<Self> {
        let (_, suite) = command_parts(self.command.as_deref()?);
        if !self
            .failed_cases
            .iter()
            .any(|name| filter_command(suite, name).is_some())
        {
            return None;
        }
        self.focused_only = true;
        Some(self)
    }
}

fn safe_filter(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_control)
}

fn strip_ansi(line: &str) -> Cow<'_, str> {
    static ANSI: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap());
    if line.contains('\x1b') {
        ANSI.replace_all(line, "")
    } else {
        Cow::Borrowed(line)
    }
}

#[derive(Clone, Default)]
struct FailureEvidence {
    diagnostics: Vec<Value>,
    cases: Vec<String>,
    seen: HashSet<String>,
    last_state: Option<String>,
    observed_chars: usize,
}

impl FailureEvidence {
    fn record_case(&mut self, name: &str) {
        let name = name.trim();
        if !name.is_empty() && self.seen.insert(name.to_owned()) {
            self.cases.push(name.to_owned());
        }
    }

    fn observe_clean_state(&mut self, line: &str) {
        let message = line.strip_prefix("Error: ").unwrap_or(line);
        let state = message
            .strip_prefix("waiting for ")
            .and_then(|s| s.split_once(": actual "))
            .and_then(|(_, s)| s.split_once(", idle="))
            .map(|(s, _)| s)
            .or_else(|| message.strip_prefix("last observed state: "))
            .or_else(|| message.strip_prefix("last state: "));
        if let Some(value) = state.map(|s| s.trim().trim_matches('"')).filter(|s| {
            !s.is_empty()
                && s.len() <= 160
                && s.chars().all(|c| c.is_alphanumeric() || " _.-".contains(c))
        }) {
            self.last_state = Some(value.to_owned());
        }
    }

    fn observe_state(&mut self, line: &str) {
        let clean = strip_ansi(line);
        self.observe_clean_state(clean.trim());
    }

    fn observe(&mut self, line: &str) {
        self.observed_chars = self.observed_chars.saturating_add(line.chars().count());
        let clean = strip_ansi(line);
        let line = clean.trim();
        let case = line
            .strip_prefix("test ")
            .and_then(|s| s.strip_suffix(" ... FAILED"))
            .or_else(|| {
                line.strip_prefix('\u{2717}')?
                    .split_once('\u{203a}')
                    .map(|(_, name)| name)
            });
        if let Some(name) = case {
            self.record_case(name);
        }
        self.observe_clean_state(line);
    }
}

pub(crate) fn failure_observations(output: &str) -> (Option<String>, Option<String>) {
    let output = if output.contains("候选验证失败：") || output.starts_with("退出码 ") {
        static EXIT: LazyLock<regex::Regex> =
            LazyLock::new(|| regex::Regex::new(r"(?:^|: )退出码 -?[0-9]+: ").unwrap());
        let Some(boundary) = EXIT.find(output) else {
            return (None, None);
        };
        &output[boundary.end()..]
    } else {
        output
    };
    let mut evidence = FailureEvidence::default();
    let mut truncated = false;
    let mut first = None;
    for line in output.lines() {
        if line.trim() == "..." {
            truncated = true;
        }
        evidence.observe(line);
        if first.is_none() && !truncated {
            first = evidence.cases.first().cloned();
        }
    }
    (first, evidence.last_state)
}

fn runner(command: &str) -> Option<&str> {
    if command.contains(['\r', '\n']) {
        return None;
    }
    let args = split_plain_args(command)?;
    let program = *args.first()?;
    (matches!(program, "cargo" | "nsh" | "npm") && args.get(1).copied() == Some("test"))
        .then_some(program)
}

// A recognized install and a simple test invocation can run in separate processes. Preserve other shell expressions verbatim.
fn command_parts(command: &str) -> (Option<&str>, &str) {
    if command.contains(['\r', '\n']) {
        return (None, command);
    }
    if let Some((install, suite)) = command.split_once("&&") {
        let words = install.split_ascii_whitespace().collect::<Vec<_>>();
        let plain = match words.as_slice() {
            ["npm", "ci"] => true,
            ["npm", "ci", "--prefix", path] => path
                .chars()
                .all(|c| c.is_alphanumeric() || "/-._".contains(c)),
            _ => false,
        };
        if plain && runner(suite).is_some() {
            return (Some(install.trim()), suite.trim());
        }
    }
    (None, command)
}

fn is_cargo_check_command(cmd: &str) -> bool {
    static CHECK: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"^cargo[ \t]+check(?:[ \t]+(?:[\w./@:=-]+|"[\w ./@:=-]+"))*$"#)
            .expect("valid cargo check regex")
    });
    CHECK.is_match(cmd.trim_matches([' ', '\t']))
}

fn only_cargo_checks(command: &str) -> bool {
    !command.trim().is_empty() && command.split("&&").all(is_cargo_check_command)
}

fn is_plain_arg_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '@' | ':' | '=' | '-')
}

fn split_plain_args(cmd: &str) -> Option<Vec<&str>> {
    let mut args = Vec::new();
    let mut rest = cmd.trim_matches([' ', '\t']);
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        if let Some(after_quote) = rest.strip_prefix('"') {
            let end = after_quote.find('"')?;
            let token = &after_quote[..end];
            if token.is_empty() || !token.chars().all(|c| is_plain_arg_char(c) || c == ' ') {
                return None;
            }
            args.push(token);
            rest = &after_quote[end + 1..];
            if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
                return None;
            }
        } else {
            let end = rest
                .find(|c: char| matches!(c, ' ' | '\t'))
                .unwrap_or(rest.len());
            let token = &rest[..end];
            if token.is_empty() || !token.chars().all(is_plain_arg_char) {
                return None;
            }
            args.push(token);
            rest = &rest[end..];
        }
        rest = rest.trim_start_matches([' ', '\t']);
    }
    Some(args)
}

fn npm_typecheck_dir(cmd: &str) -> Option<&str> {
    let args = split_plain_args(cmd)?;
    match args.as_slice() {
        ["npm", "run", "typecheck"] => Some(""),
        ["npm", "--prefix", dir, "run", "typecheck"]
        | ["npm", "run", "typecheck", "--prefix", dir]
            if !dir.is_empty() && !dir.starts_with('-') =>
        {
            Some(*dir)
        }
        ["npm", prefix, "run", "typecheck"] | ["npm", "run", "typecheck", prefix] => prefix
            .strip_prefix("--prefix=")
            .filter(|dir| !dir.is_empty() && !dir.starts_with('-')),
        _ => None,
    }
}

fn normalize_rel_path(base: &str, rel: &str) -> String {
    let rel = rel.replace('\\', "/");
    if rel.starts_with('/') || rel.as_bytes().get(1) == Some(&b':') {
        return rel;
    }
    let base = base.replace('\\', "/");
    let mut parts = Vec::new();
    for part in base.split('/').chain(rel.split('/')) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

fn cargo_check_manifest(cmd: &str) -> Option<String> {
    if !is_cargo_check_command(cmd) {
        return None;
    }
    let args = split_plain_args(cmd)?;
    let mut iter = args.iter().skip(2);
    let mut manifest = None;
    while let Some(&arg) = iter.next() {
        if arg == "--manifest-path" {
            if let Some(&path) = iter.next() {
                manifest = Some(path);
            }
        } else if let Some(path) = arg.strip_prefix("--manifest-path=") {
            manifest = Some(path);
        }
    }
    let normalized = match manifest {
        Some(path) => normalize_rel_path("", path),
        None => "Cargo.toml".to_owned(),
    };
    Some(if normalized.is_empty() {
        "Cargo.toml".to_owned()
    } else {
        normalized
    })
}

pub(crate) struct StepOutput {
    pub code: i32,
    pub passed: bool,
    pub log: String,
    pub full_log_chars: Option<usize>,
    pub diagnostics: Vec<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step<'a> {
    Check(&'a str),
    NshTest(&'a str),
    Shell(&'a str),
    Focused(&'a str, &'a [String]),
}

const NSH_TEST_LOG_MAX_CHARS: usize = super::timeline::MAX_TIMELINE_OUTPUT_CHARS;
const NSH_TEST_MESSAGE_MAX_CHARS: usize = crate::prompts::VERIFICATION_DIAGNOSTIC_MESSAGE_MAX_CHARS;
const NSH_TEST_VALUE_MAX_CHARS: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JsonReporterMode {
    Disabled,
    Attach,
    Explicit,
}

struct ChangedArg {
    base: Option<String>,
    other_args: Vec<String>,
}

fn parse_nsh_test_args(cmd: &str) -> Option<Vec<String>> {
    let args = split_plain_args(cmd)?;
    if args.first().copied() != Some("nsh") || args.get(1).copied() != Some("test") {
        return None;
    }
    if args[2..]
        .iter()
        .any(|arg| matches!(*arg, "--help" | "-h" | "--version" | "-V" | "--"))
    {
        return None;
    }
    Some(args[1..].iter().map(|&arg| arg.to_owned()).collect())
}

fn json_reporter_mode(args: &[String]) -> JsonReporterMode {
    let mut saw_explicit_json = false;
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "--trace"
            || arg.starts_with("--trace=")
            || matches!(arg.as_str(), "--" | "--help" | "-h" | "--version" | "-V")
        {
            return JsonReporterMode::Disabled;
        }
        if arg == "--reporter" {
            match iter.next().map(String::as_str) {
                Some("json") => saw_explicit_json = true,
                _ => return JsonReporterMode::Disabled,
            }
        } else if let Some(value) = arg.strip_prefix("--reporter=") {
            if value == "json" {
                saw_explicit_json = true;
            } else {
                return JsonReporterMode::Disabled;
            }
        }
    }
    if saw_explicit_json {
        JsonReporterMode::Explicit
    } else {
        JsonReporterMode::Attach
    }
}

fn extract_changed_arg(args: &[String]) -> Option<ChangedArg> {
    let mut found = false;
    let mut base = None;
    let mut other_args = Vec::with_capacity(args.len().saturating_sub(1));
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--changed" {
            found = true;
            if let Some(next) = args.get(i + 1)
                && !next.starts_with('-')
            {
                base = Some(next.clone());
                i += 2;
                continue;
            }
        } else if let Some(val) = arg.strip_prefix("--changed=") {
            found = true;
            if !val.is_empty() {
                base = Some(val.to_owned());
            }
        } else {
            other_args.push(arg.clone());
        }
        i += 1;
    }
    found.then_some(ChangedArg { base, other_args })
}

fn is_controlled_nsh_test(cmd: &str) -> bool {
    let Some(args) = parse_nsh_test_args(cmd) else {
        return false;
    };
    json_reporter_mode(&args) != JsonReporterMode::Disabled || extract_changed_arg(&args).is_some()
}

fn nsh_command(args: &[String]) -> Command {
    let mut cmd =
        Command::new(crate::validation::executable("nsh").unwrap_or_else(|| "nsh".into()));
    cmd.args(args);
    cmd
}

fn is_unsupported_flag_error(stdout: &[u8], stderr: &str, flag: &str) -> bool {
    let stdout_text = String::from_utf8_lossy(stdout);
    let flag_lower = flag.to_ascii_lowercase();
    stderr.lines().chain(stdout_text.lines()).any(|raw| {
        let line = strip_ansi(raw).to_ascii_lowercase();
        let line = line.trim();
        if line.is_empty() || line.starts_with('\u{2717}') {
            return false;
        }
        if flag_lower == "--reporter"
            && (line.contains("unknown reporter")
                || line.contains("unsupported reporter")
                || line.contains("invalid reporter"))
        {
            return true;
        }
        if !line.contains(&flag_lower) {
            return false;
        }
        [
            "unexpected argument",
            "wasn't expected",
            "was not expected",
            "unknown option",
            "unknown argument",
            "unknown flag",
            "unrecognized option",
            "unrecognized argument",
            "unrecognized flag",
            "not recognized",
            "invalid option",
            "invalid value",
            "unsupported",
            "no such option",
            "no such flag",
        ]
        .iter()
        .any(|needle| line.contains(needle))
    })
}

fn count_or_nested_total(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.get("total").and_then(Value::as_u64))
}

#[derive(Default)]
struct NshTestSummary {
    total: Option<u64>,
    passed: Option<u64>,
    failed: Option<u64>,
    skipped: Option<u64>,
    files: Option<u64>,
    failed_files: Option<u64>,
}

impl NshTestSummary {
    fn from_object(summary: &Map<String, Value>) -> Self {
        Self {
            total: summary
                .get("total")
                .or_else(|| summary.get("tests"))
                .or_else(|| summary.get("testCount"))
                .and_then(count_or_nested_total),
            passed: summary.get("passed").and_then(Value::as_u64).or_else(|| {
                summary
                    .get("tests")
                    .and_then(|v| v.get("passed"))
                    .and_then(Value::as_u64)
            }),
            failed: summary.get("failed").and_then(Value::as_u64).or_else(|| {
                summary
                    .get("tests")
                    .and_then(|v| v.get("failed"))
                    .and_then(Value::as_u64)
            }),
            skipped: summary.get("skipped").and_then(Value::as_u64).or_else(|| {
                summary
                    .get("tests")
                    .and_then(|v| v.get("skipped"))
                    .and_then(Value::as_u64)
            }),
            files: summary
                .get("files")
                .and_then(count_or_nested_total)
                .or_else(|| summary.get("totalFiles").and_then(Value::as_u64))
                .or_else(|| summary.get("fileCount").and_then(Value::as_u64)),
            failed_files: summary
                .get("failedFiles")
                .or_else(|| summary.get("failed_files"))
                .and_then(Value::as_u64)
                .or_else(|| {
                    summary
                        .get("files")
                        .and_then(|v| v.get("failed"))
                        .and_then(Value::as_u64)
                }),
        }
    }

    fn format_header(&self, ok: bool) -> String {
        let mut parts = Vec::new();
        if let Some(failed) = self.failed {
            parts.push(format!("failed={failed}"));
        }
        if let Some(passed) = self.passed {
            parts.push(format!("passed={passed}"));
        }
        if let Some(skipped) = self.skipped
            && skipped > 0
        {
            parts.push(format!("skipped={skipped}"));
        }
        if let Some(total) = self.total {
            parts.push(format!("total={total}"));
        }
        if let Some(files) = self.files {
            parts.push(format!("files={files}"));
        }
        if let Some(failed_files) = self.failed_files
            && failed_files > 0
        {
            parts.push(format!("failedFiles={failed_files}"));
        }
        if parts.is_empty() {
            format!("nsh test 失败 (ok={ok})")
        } else {
            format!("nsh test 失败 (ok={ok}, {})", parts.join(", "))
        }
    }
}

struct ParsedLocation {
    raw: String,
    file: Option<String>,
    line: Option<usize>,
    column: Option<usize>,
}

fn parse_location(value: &Value) -> Option<ParsedLocation> {
    match value {
        Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let mut file = None;
            let mut line = None;
            let mut column = None;
            if let Some((before, last)) = trimmed.rsplit_once(':')
                && let Ok(last_num) = last.parse::<usize>()
                && last_num > 0
            {
                if let Some((file_part, line_part)) = before.rsplit_once(':')
                    && !file_part.is_empty()
                    && let Ok(line_num) = line_part.parse::<usize>()
                    && line_num > 0
                {
                    file = Some(normalize_rel_path("", file_part));
                    line = Some(line_num);
                    column = Some(last_num);
                } else if !before.is_empty() {
                    file = Some(normalize_rel_path("", before));
                    line = Some(last_num);
                }
            }
            Some(ParsedLocation {
                raw: trimmed.to_owned(),
                file,
                line,
                column,
            })
        }
        Value::Object(map) => {
            let file = map
                .get("file")
                .or_else(|| map.get("path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| normalize_rel_path("", s));
            let line = map
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n > 0);
            let column = map
                .get("column")
                .or_else(|| map.get("col"))
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n > 0);
            let mut raw = String::new();
            if let Some(path) = &file {
                raw.push_str(path);
                if let Some(l) = line {
                    let _ = write!(raw, ":{l}");
                    if let Some(c) = column {
                        let _ = write!(raw, ":{c}");
                    }
                }
            } else if let Some(l) = line {
                let _ = write!(raw, "L{l}");
                if let Some(c) = column {
                    let _ = write!(raw, ":{c}");
                }
            } else {
                return None;
            }
            Some(ParsedLocation {
                raw,
                file,
                line,
                column,
            })
        }
        _ => None,
    }
}

fn value_as_nonempty_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn format_json_snippet(value: &Value) -> String {
    let raw = match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    crate::prompts::truncate_verification_log(&raw, NSH_TEST_VALUE_MAX_CHARS)
}

fn is_failed_test_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "fail" | "error" | "timed_out" | "timeout" | "timedout" | "crashed" | "panicked"
    )
}

fn is_non_failure_test_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "passed" | "pass" | "ok" | "skipped" | "skip" | "todo" | "pending"
    )
}

struct NshTestFailure {
    file: Option<String>,
    line: Option<usize>,
    column: Option<usize>,
    name: Option<String>,
    status: String,
    message: Option<String>,
    location: Option<String>,
    code: Option<String>,
    matcher: Option<String>,
    expected: Option<String>,
    actual: Option<String>,
    path: Option<String>,
}

fn build_test_failure(
    file: Option<String>,
    name: Option<String>,
    status: &str,
    failure_val: Option<&Value>,
) -> NshTestFailure {
    let mut message = None;
    let mut parsed_loc = None;
    let mut code = None;
    let mut matcher = None;
    let mut expected = None;
    let mut actual = None;
    let mut path = None;
    match failure_val {
        Some(Value::Object(obj)) => {
            message = obj
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            parsed_loc = obj.get("location").and_then(parse_location);
            code = obj.get("code").and_then(value_as_nonempty_text);
            matcher = obj.get("matcher").and_then(value_as_nonempty_text);
            path = obj.get("path").and_then(value_as_nonempty_text);
            let raw_expected = obj.get("expected");
            let raw_actual = obj.get("actual");
            let has_comparison = raw_expected.is_some_and(|v| !v.is_null())
                || raw_actual.is_some_and(|v| !v.is_null());
            if has_comparison {
                expected = raw_expected.map(format_json_snippet);
                actual = raw_actual.map(format_json_snippet);
            }
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                message = Some(trimmed.to_owned());
            }
        }
        _ => {}
    }
    let resolved_file = parsed_loc
        .as_ref()
        .and_then(|loc| loc.file.clone())
        .or(file);
    let line = parsed_loc.as_ref().and_then(|loc| loc.line);
    let column = parsed_loc.as_ref().and_then(|loc| loc.column);
    let location = parsed_loc.map(|loc| loc.raw);
    let status = if status.trim().is_empty() {
        "failed".to_owned()
    } else {
        status.trim().to_owned()
    };
    NshTestFailure {
        file: resolved_file,
        line,
        column,
        name,
        status,
        message,
        location,
        code,
        matcher,
        expected,
        actual,
        path,
    }
}

fn collect_test_array_failures(
    items: &[Value],
    default_file: Option<&str>,
    failures: &mut Vec<NshTestFailure>,
) -> bool {
    let mut found_failure = false;
    for entry in items {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let status = obj.get("status").and_then(Value::as_str).unwrap_or("");
        let failure_val = obj
            .get("failure")
            .filter(|v| !v.is_null())
            .or_else(|| obj.get("error").filter(|v| !v.is_null()));
        if is_failed_test_status(status)
            || (failure_val.is_some() && !is_non_failure_test_status(status))
        {
            found_failure = true;
            let file = obj
                .get("file")
                .or_else(|| obj.get("path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| normalize_rel_path("", s))
                .or_else(|| default_file.map(str::to_owned));
            let name = obj
                .get("name")
                .or_else(|| obj.get("fullName"))
                .or_else(|| obj.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            failures.push(build_test_failure(file, name, status, failure_val));
        }
    }
    found_failure
}

fn collect_suite_failures(
    suites: &[Value],
    default_file: Option<&str>,
    failures: &mut Vec<NshTestFailure>,
) -> bool {
    let mut found_failure = false;
    for suite in suites {
        let Some(obj) = suite.as_object() else {
            continue;
        };
        if let Some(tests) = obj
            .get("tests")
            .or_else(|| obj.get("cases"))
            .or_else(|| obj.get("results"))
            .and_then(Value::as_array)
        {
            found_failure |= collect_test_array_failures(tests, default_file, failures);
        }
        if let Some(nested) = obj.get("suites").and_then(Value::as_array) {
            found_failure |= collect_suite_failures(nested, default_file, failures);
        }
    }
    found_failure
}

fn parse_nsh_test_json_report(
    stdout: &[u8],
    code: i32,
    stderr: &str,
    evidence: &mut FailureEvidence,
) -> Option<StepOutput> {
    let text = std::str::from_utf8(stdout).ok()?;
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let root: Value = serde_json::from_str(trimmed).ok()?;
    let obj = root.as_object()?;
    if obj.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let ok = obj.get("ok").and_then(Value::as_bool)?;
    let summary_obj = obj.get("summary").and_then(Value::as_object)?;
    let files = match obj.get("files") {
        Some(Value::Array(arr)) => Some(arr.as_slice()),
        Some(_) => return None,
        None => None,
    };
    let top_tests = match obj.get("tests") {
        Some(Value::Array(arr)) => Some(arr.as_slice()),
        Some(_) => return None,
        None => None,
    };
    if files.is_none() && top_tests.is_none() {
        return None;
    }

    let summary = NshTestSummary::from_object(summary_obj);
    let mut failures = Vec::new();
    if let Some(files) = files {
        for file_val in files {
            let Some(file_obj) = file_val.as_object() else {
                continue;
            };
            let file_path = file_obj
                .get("path")
                .or_else(|| file_obj.get("file"))
                .or_else(|| file_obj.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| normalize_rel_path("", s));
            let file_status = file_obj.get("status").and_then(Value::as_str).unwrap_or("");
            let mut file_had_test_failure = false;
            if let Some(tests) = file_obj
                .get("tests")
                .or_else(|| file_obj.get("cases"))
                .or_else(|| file_obj.get("results"))
                .and_then(Value::as_array)
            {
                file_had_test_failure |=
                    collect_test_array_failures(tests, file_path.as_deref(), &mut failures);
            }
            if let Some(suites) = file_obj.get("suites").and_then(Value::as_array) {
                file_had_test_failure |=
                    collect_suite_failures(suites, file_path.as_deref(), &mut failures);
            }
            let file_failure = file_obj
                .get("failure")
                .filter(|v| !v.is_null())
                .or_else(|| file_obj.get("error").filter(|v| !v.is_null()));
            if file_failure.is_some()
                || (!file_had_test_failure && is_failed_test_status(file_status))
            {
                failures.push(build_test_failure(
                    file_path,
                    None,
                    file_status,
                    file_failure,
                ));
            }
        }
    }
    if let Some(tests) = top_tests {
        collect_test_array_failures(tests, None, &mut failures);
    }
    if let Some(top_failure) = obj
        .get("failure")
        .filter(|v| !v.is_null())
        .or_else(|| obj.get("error").filter(|v| !v.is_null()))
    {
        failures.push(build_test_failure(None, None, "failed", Some(top_failure)));
    }

    let summary_failed = summary.failed.unwrap_or(0) > 0 || summary.failed_files.unwrap_or(0) > 0;
    let passed = code == 0 && ok && !summary_failed && failures.is_empty();
    if passed {
        return Some(StepOutput {
            code,
            passed: true,
            log: String::new(),
            full_log_chars: Some(0),
            diagnostics: vec![],
        });
    }

    for failure in &failures {
        if let Some(name) = &failure.name {
            evidence.record_case(name);
        }
        if let Some(msg) = &failure.message {
            for line in msg.lines() {
                evidence.observe_state(line);
            }
        }
    }
    for line in stderr.lines() {
        evidence.observe_state(line);
    }

    let mut diagnostics = Vec::new();
    let mut remaining = crate::prompts::VERIFICATION_DIAGNOSTICS_TOTAL_CHARS;
    let mut log = String::new();
    let _ = writeln!(log, "{}", summary.format_header(ok));
    for failure in &failures {
        let loc_display = failure.location.as_deref().or(failure.file.as_deref());
        let tag = failure.matcher.as_deref().or(failure.code.as_deref());
        let mut headline = String::from("error:");
        if let Some(loc) = loc_display {
            let _ = write!(headline, " {loc}");
        }
        if let Some(tag) = tag {
            let _ = write!(headline, " [{tag}]");
        }
        if let Some(name) = &failure.name {
            let _ = write!(headline, " {name}");
        }
        if let Some(msg) = failure.message.as_deref() {
            let mut lines = msg.lines();
            if let Some(first) = lines.next() {
                let _ = write!(headline, ": {first}");
            }
            let _ = writeln!(log, "{headline}");
            for extra in lines {
                let _ = writeln!(log, "  {extra}");
            }
        } else {
            let _ = writeln!(log, "{headline} ({})", failure.status);
        }
        if let Some(code_str) = &failure.code
            && failure.matcher.is_some()
        {
            let _ = writeln!(log, "  code: {code_str}");
        }
        if let Some(path) = &failure.path {
            let _ = writeln!(log, "  path: {path}");
        }
        if let Some(expected) = &failure.expected {
            let _ = writeln!(log, "  expected: {expected}");
        }
        if let Some(actual) = &failure.actual {
            let _ = writeln!(log, "  actual: {actual}");
        }

        if remaining > 0 && diagnostics.len() < crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS {
            let bounded_msg = failure
                .message
                .as_deref()
                .map(|m| crate::prompts::truncate_verification_log(m, NSH_TEST_MESSAGE_MAX_CHARS));
            let mut item = Map::new();
            item.insert("source".into(), json!("nsh-test"));
            item.insert("severity".into(), json!("error"));
            if let Some(file) = &failure.file {
                item.insert("file".into(), json!(file));
            }
            if let Some(line) = failure.line {
                item.insert("line".into(), json!(line));
            }
            if let Some(column) = failure.column {
                item.insert("column".into(), json!(column));
            }
            if let Some(name) = &failure.name {
                item.insert("name".into(), json!(name));
            }
            item.insert("status".into(), json!(failure.status));
            if let Some(code_str) = &failure.code {
                item.insert("code".into(), json!(code_str));
            }
            if let Some(matcher) = &failure.matcher {
                item.insert("matcher".into(), json!(matcher));
            }
            if let Some(location) = &failure.location {
                item.insert("location".into(), json!(location));
            }
            if let Some(path) = &failure.path {
                item.insert("path".into(), json!(path));
            }
            if let Some(msg) = &bounded_msg {
                item.insert("message".into(), json!(msg));
            }
            if let Some(expected) = &failure.expected {
                item.insert("expected".into(), json!(expected));
            }
            if let Some(actual) = &failure.actual {
                item.insert("actual".into(), json!(actual));
            }
            let value = Value::Object(item);
            let size = value.to_string().chars().count();
            if size <= remaining {
                diagnostics.push(value);
                remaining = remaining.saturating_sub(size);
            }
        }
    }

    let stderr_trimmed = stderr.trim();
    if !stderr_trimmed.is_empty() && (failures.is_empty() || (code != 0 && ok)) {
        let _ = writeln!(log, "{stderr_trimmed}");
    }
    if diagnostics.is_empty() {
        let fallback_msg = if !stderr_trimmed.is_empty() {
            crate::prompts::truncate_verification_log(stderr_trimmed, NSH_TEST_MESSAGE_MAX_CHARS)
        } else {
            summary.format_header(ok)
        };
        diagnostics.push(json!({
            "source": "nsh-test",
            "severity": "error",
            "status": "failed",
            "message": fallback_msg,
        }));
    }

    let trimmed = log.trim_end();
    let orig_chars = trimmed.chars().count();
    Some(StepOutput {
        code,
        passed: false,
        log: crate::prompts::truncate_verification_log(trimmed, NSH_TEST_LOG_MAX_CHARS),
        full_log_chars: Some(orig_chars),
        diagnostics,
    })
}

fn fallback_text_output(
    output: process::CapturedOutput,
    evidence: &mut FailureEvidence,
) -> StepOutput {
    let stdout_text = String::from_utf8_lossy(&output.stdout);
    for line in stdout_text.lines() {
        evidence.observe(line);
    }
    for line in output.stderr.lines() {
        evidence.observe(line);
    }
    let out_trimmed = stdout_text.trim();
    let err_trimmed = output.stderr.trim();
    let combined = match (out_trimmed.is_empty(), err_trimmed.is_empty()) {
        (false, true) => out_trimmed.to_owned(),
        (true, false) => err_trimmed.to_owned(),
        (false, false) => format!("{out_trimmed}\n{err_trimmed}"),
        (true, true) => String::new(),
    };
    let orig_chars = combined.chars().count();
    StepOutput {
        code: output.code,
        passed: output.code == 0,
        log: crate::prompts::truncate_verification_log(&combined, NSH_TEST_LOG_MAX_CHARS),
        full_log_chars: Some(orig_chars),
        diagnostics: vec![],
    }
}

enum NshTestAttempt {
    Done {
        output: StepOutput,
        reporter_supported: bool,
    },
    UnsupportedChanged {
        reporter_supported: bool,
    },
}

fn run_single_nsh_test(
    args: &[String],
    reporter_mode: JsonReporterMode,
    allow_changed_fallback: bool,
    configure: &mut impl FnMut(&mut Command),
    cancel: &Cancellation,
    timeouts: process::ExecutionTimeouts,
    evidence: &mut FailureEvidence,
) -> Result<NshTestAttempt> {
    let mut reporter_supported = reporter_mode != JsonReporterMode::Disabled;
    if reporter_mode != JsonReporterMode::Disabled {
        let mut cmd = nsh_command(args);
        if reporter_mode == JsonReporterMode::Attach {
            cmd.args(["--reporter", "json"]);
        }
        configure(&mut cmd);
        let output = process::run_separated_bounded(
            cmd,
            cancel,
            timeouts,
            process::FULL_VERIFICATION_LOG_MAX_BYTES,
        )?;
        if let Some(parsed) =
            parse_nsh_test_json_report(&output.stdout, output.code, &output.stderr, evidence)
        {
            return Ok(NshTestAttempt::Done {
                output: parsed,
                reporter_supported: true,
            });
        }
        if allow_changed_fallback
            && output.code != 0
            && is_unsupported_flag_error(&output.stdout, &output.stderr, "--changed")
        {
            let still_supports_reporter =
                !is_unsupported_flag_error(&output.stdout, &output.stderr, "--reporter");
            return Ok(NshTestAttempt::UnsupportedChanged {
                reporter_supported: still_supports_reporter,
            });
        }
        if reporter_mode == JsonReporterMode::Attach
            && output.code != 0
            && is_unsupported_flag_error(&output.stdout, &output.stderr, "--reporter")
        {
            reporter_supported = false;
        } else {
            return Ok(NshTestAttempt::Done {
                output: fallback_text_output(output, evidence),
                reporter_supported: true,
            });
        }
    }

    let mut cmd = nsh_command(args);
    configure(&mut cmd);
    let out = process::run_observing_bounded(
        cmd,
        None,
        cancel,
        None,
        Some(&mut |line| evidence.observe(line)),
        timeouts,
        process::FULL_VERIFICATION_LOG_MAX_BYTES,
    )?;
    if allow_changed_fallback
        && out.code != 0
        && is_unsupported_flag_error(out.log.as_bytes(), "", "--changed")
    {
        *evidence = FailureEvidence::default();
        return Ok(NshTestAttempt::UnsupportedChanged { reporter_supported });
    }
    let full_log_chars = out.log.chars().count().max(evidence.observed_chars);
    Ok(NshTestAttempt::Done {
        output: StepOutput {
            code: out.code,
            passed: out.code == 0,
            log: out.log,
            full_log_chars: Some(full_log_chars),
            diagnostics: vec![],
        },
        reporter_supported,
    })
}

fn run_nsh_test_step(
    args: &[String],
    dir: &Path,
    sha: &str,
    configure: &mut impl FnMut(&mut Command),
    cancel: &Cancellation,
    timeouts: process::ExecutionTimeouts,
    evidence: &mut FailureEvidence,
) -> Result<StepOutput> {
    let changed = extract_changed_arg(args);
    let initial_mode = json_reporter_mode(args);
    let attempt = run_single_nsh_test(
        args,
        initial_mode,
        changed.is_some(),
        configure,
        cancel,
        timeouts,
        evidence,
    )?;
    let reporter_supported = match attempt {
        NshTestAttempt::Done { output, .. } => return Ok(output),
        NshTestAttempt::UnsupportedChanged { reporter_supported } => reporter_supported,
    };

    let Some(changed) = changed else {
        unreachable!("changed fallback only triggers when --changed is present");
    };
    *evidence = FailureEvidence::default();
    let is_focused = changed
        .other_args
        .iter()
        .any(|arg| arg == "--filter" || arg.starts_with("--filter="));
    let legacy_targets = changed
        .base
        .as_deref()
        .filter(|base| super::safe_changed_base(base))
        .and_then(|base| super::legacy_nsh_test_targets(dir, base, sha, cancel).ok())
        .unwrap_or_default();

    let fallback_runs: Vec<Vec<String>> = if is_focused {
        let mut run = vec!["test".to_owned()];
        if legacy_targets.len() == 1 {
            run.push(legacy_targets[0].clone());
        }
        run.extend(changed.other_args);
        vec![run]
    } else if !legacy_targets.is_empty() {
        legacy_targets
            .into_iter()
            .map(|target| {
                let mut run = Vec::with_capacity(2 + changed.other_args.len());
                run.push("test".to_owned());
                run.push(target);
                run.extend(changed.other_args.iter().cloned());
                run
            })
            .collect()
    } else {
        let mut run = Vec::with_capacity(1 + changed.other_args.len());
        run.push("test".to_owned());
        run.extend(changed.other_args);
        vec![run]
    };

    let mut allow_json = reporter_supported;
    for fb_args in &fallback_runs {
        *evidence = FailureEvidence::default();
        let mode = if allow_json {
            json_reporter_mode(fb_args)
        } else {
            JsonReporterMode::Disabled
        };
        match run_single_nsh_test(fb_args, mode, false, configure, cancel, timeouts, evidence)? {
            NshTestAttempt::Done {
                output,
                reporter_supported,
            } => {
                allow_json &= reporter_supported;
                if !output.passed {
                    return Ok(output);
                }
            }
            NshTestAttempt::UnsupportedChanged { .. } => {
                unreachable!("fallback commands never include --changed");
            }
        }
    }
    *evidence = FailureEvidence::default();
    Ok(StepOutput {
        code: 0,
        passed: true,
        log: String::new(),
        full_log_chars: Some(0),
        diagnostics: vec![],
    })
}

fn run_shell_step(
    command: &str,
    mut configure: impl FnMut(&mut Command),
    cancel: &Cancellation,
    timeouts: process::ExecutionTimeouts,
    evidence: &mut FailureEvidence,
) -> Result<StepOutput> {
    let mut cmd = project::verification_shell(command);
    configure(&mut cmd);
    let out = process::run_observing_bounded(
        cmd,
        None,
        cancel,
        None,
        Some(&mut |line| evidence.observe(line)),
        timeouts,
        process::FULL_VERIFICATION_LOG_MAX_BYTES,
    )?;
    let full_log_chars = out.log.chars().count().max(evidence.observed_chars);
    Ok(StepOutput {
        code: out.code,
        passed: out.code == 0,
        log: out.log,
        full_log_chars: Some(full_log_chars),
        diagnostics: vec![],
    })
}

impl Step<'_> {
    fn run(
        &self,
        dir: &Path,
        sha: &str,
        mut configure: impl FnMut(&mut Command),
        cancel: &Cancellation,
        evidence: &mut FailureEvidence,
    ) -> Result<StepOutput> {
        let timeouts = process::ExecutionTimeouts::verification();
        match self {
            Self::Check(app) => {
                let mut cmd = typecheck::check_command(app);
                configure(&mut cmd);
                let output = process::run_separated_bounded(
                    cmd,
                    cancel,
                    timeouts,
                    process::FULL_VERIFICATION_LOG_MAX_BYTES,
                )?;
                Ok(typecheck::check_result(app, output))
            }
            Self::NshTest(command) => {
                let Some(args) = parse_nsh_test_args(command) else {
                    return run_shell_step(command, configure, cancel, timeouts, evidence);
                };
                run_nsh_test_step(&args, dir, sha, &mut configure, cancel, timeouts, evidence)
            }
            Self::Focused(program, args)
                if *program == "nsh" && args.first().map(String::as_str) == Some("test") =>
            {
                run_nsh_test_step(args, dir, sha, &mut configure, cancel, timeouts, evidence)
            }
            Self::Shell(command) => run_shell_step(command, configure, cancel, timeouts, evidence),
            Self::Focused(program, args) => {
                let mut cmd = Command::new(program);
                cmd.args(*args);
                configure(&mut cmd);
                let out = process::run_observing_bounded(
                    cmd,
                    None,
                    cancel,
                    None,
                    Some(&mut |line| evidence.observe(line)),
                    timeouts,
                    process::FULL_VERIFICATION_LOG_MAX_BYTES,
                )?;
                let full_log_chars = out.log.chars().count().max(evidence.observed_chars);
                Ok(StepOutput {
                    code: out.code,
                    passed: out.code == 0,
                    log: out.log,
                    full_log_chars: Some(full_log_chars),
                    diagnostics: vec![],
                })
            }
        }
    }
}

fn check_app(cmd: &str) -> Option<&str> {
    // Replay historical plain checks through the same structured runner.
    let args = cmd.strip_prefix("nsh check")?;
    let args = args
        .strip_prefix(" --format json")
        .or_else(|| args.strip_suffix(" --format json"))
        .unwrap_or(args);
    if args.is_empty() {
        return Some("");
    }
    let arg = args.strip_prefix(' ')?;
    let path = if let Some(quoted) = arg.strip_prefix('"') {
        quoted.strip_suffix('"')?
    } else if !arg.contains(' ') {
        arg
    } else {
        return None;
    };
    if matches!(path, "." | "./") {
        return Some("");
    }
    let app = path.strip_prefix("./").unwrap_or(path);
    (!path.starts_with('-')
        && !app.is_empty()
        && super::safe_test_path(app)
        && Path::new(app)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_))))
    .then_some(app)
}

pub(crate) fn suite_steps(suite: &str) -> Vec<(&str, Step<'_>)> {
    let mut steps = Vec::new();
    for cmd in suite.split(" && ") {
        if let Some(app) = check_app(cmd) {
            steps.push((cmd, Step::Check(app)));
        } else if is_controlled_nsh_test(cmd) {
            steps.push((cmd, Step::NshTest(cmd)));
        } else if is_plain_step_command(cmd) {
            steps.push((cmd, Step::Shell(cmd)));
        } else {
            // An arbitrary shell expression can quote or conditionally skip a command.
            return vec![(suite, Step::Shell(suite))];
        }
    }
    if steps
        .iter()
        .any(|(_, step)| matches!(step, Step::Check(_) | Step::NshTest(_)))
    {
        steps
    } else {
        vec![(suite, Step::Shell(suite))]
    }
}

pub(crate) fn has_typecheck(command: &str) -> bool {
    command.contains("nsh check")
        && suite_steps(command)
            .iter()
            .any(|(_, step)| matches!(step, Step::Check(_)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepLock {
    None,
    Typecheck,
    Build,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ResourceKey {
    CargoManifest(String),
    NshApp(String),
    NpmProject(String),
}

fn step_lock(step: &Step<'_>, full: bool) -> StepLock {
    if full {
        return StepLock::Build;
    }
    match step {
        Step::Check(_) => StepLock::Typecheck,
        Step::Shell(cmd) if only_cargo_checks(cmd) => StepLock::None,
        Step::Shell(cmd) if npm_typecheck_dir(cmd).is_some() => StepLock::Typecheck,
        Step::NshTest(_) | Step::Shell(_) | Step::Focused(_, _) => StepLock::Build,
    }
}

fn is_plain_step_command(cmd: &str) -> bool {
    static PLAIN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"^(?:nsh|cargo|npm)(?: +(?:[\w./-]+|"[\w ./-]+"))+$"#)
            .expect("valid plain step regex")
    });
    PLAIN.is_match(cmd) || is_cargo_check_command(cmd) || npm_typecheck_dir(cmd).is_some()
}

fn quick_suite_steps(suite: &str) -> Vec<(&str, Step<'_>)> {
    let mut steps = Vec::new();
    for cmd in suite.split("&&") {
        let cmd = cmd.trim_matches([' ', '\t']);
        if let Some(app) = check_app(cmd) {
            steps.push((cmd, Step::Check(app)));
        } else if is_controlled_nsh_test(cmd) {
            steps.push((cmd, Step::NshTest(cmd)));
        } else if is_plain_step_command(cmd) {
            steps.push((cmd, Step::Shell(cmd)));
        } else {
            return vec![(suite, Step::Shell(suite))];
        }
    }
    if steps.iter().any(|(_, step)| {
        step_lock(step, false) != StepLock::Build || matches!(step, Step::NshTest(_))
    }) {
        steps
    } else {
        vec![(suite, Step::Shell(suite))]
    }
}

fn nsh_dependency_manifests(dir: &Path, app: &str) -> Vec<String> {
    let mut manifests = Vec::new();
    let app_dir = if app.is_empty() {
        dir.to_path_buf()
    } else {
        dir.join(app)
    };
    if app_dir.join("Cargo.toml").is_file() {
        manifests.push(normalize_rel_path(app, "Cargo.toml"));
    }
    let Ok(raw) = fs::read(app_dir.join("nsh.json")) else {
        return manifests;
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&raw) else {
        return manifests;
    };
    let Some(deps) = manifest.get("dependencies").and_then(Value::as_object) else {
        return manifests;
    };
    for dep in deps.values() {
        let Some(dep_path) = dep.get("path").and_then(Value::as_str) else {
            continue;
        };
        let resolved = normalize_rel_path(app, dep_path);
        if resolved.is_empty() {
            manifests.push("Cargo.toml".to_owned());
        } else if resolved == "Cargo.toml" || resolved.ends_with("/Cargo.toml") {
            manifests.push(resolved);
        } else {
            manifests.push(format!("{resolved}/Cargo.toml"));
        }
    }
    manifests
}

fn step_resources(dir: &Path, step: &Step<'_>) -> Vec<ResourceKey> {
    let mut keys = BTreeSet::new();
    match step {
        Step::Check(app) => {
            keys.insert(ResourceKey::NshApp(normalize_rel_path("", app)));
            for manifest in nsh_dependency_manifests(dir, app) {
                keys.insert(ResourceKey::CargoManifest(manifest));
            }
        }
        Step::Shell(cmd) => {
            if let Some(manifest) = cargo_check_manifest(cmd) {
                keys.insert(ResourceKey::CargoManifest(manifest));
            } else if let Some(prefix) = npm_typecheck_dir(cmd) {
                keys.insert(ResourceKey::NpmProject(normalize_rel_path("", prefix)));
            }
        }
        Step::NshTest(_) | Step::Focused(_, _) => {}
    }
    keys.into_iter().collect()
}

struct FilteredTest {
    label: String,
    program: String,
    args: Vec<String>,
}

fn is_filterable_nsh_test(words: &[&str]) -> bool {
    if words.first().copied() != Some("nsh") || words.get(1).copied() != Some("test") {
        return false;
    }
    let mut has_target_or_changed = false;
    let mut i = 2;
    while i < words.len() {
        let arg = words[i];
        if arg == "--changed" {
            if has_target_or_changed {
                return false;
            }
            has_target_or_changed = true;
            if let Some(&next) = words.get(i + 1)
                && !next.starts_with('-')
            {
                if !super::safe_changed_base(next) {
                    return false;
                }
                i += 2;
                continue;
            }
        } else if let Some(base) = arg.strip_prefix("--changed=") {
            if has_target_or_changed || !super::safe_changed_base(base) {
                return false;
            }
            has_target_or_changed = true;
        } else if arg == "--reporter" {
            if words.get(i + 1).copied() != Some("json") {
                return false;
            }
            i += 2;
            continue;
        } else if arg == "--reporter=json" {
            // Explicit JSON reporter is compatible with focused `--filter` re-tests.
        } else if !arg.starts_with('-') {
            if has_target_or_changed {
                return false;
            }
            has_target_or_changed = true;
        } else {
            return false;
        }
        i += 1;
    }
    true
}

fn filter_command(suite: &str, name: &str) -> Option<FilteredTest> {
    if !safe_filter(name) {
        return None;
    }
    let program = runner(suite)?;
    let words = split_plain_args(suite)?;
    let mut args: Vec<String> = words[1..].iter().map(|&w| w.to_owned()).collect();
    let label = match (program, words.as_slice()) {
        ("nsh", words) if is_filterable_nsh_test(words) => {
            args.push(format!("--filter={name}"));
            format!("{suite} --filter {name:?}")
        }
        (
            "cargo",
            [_, _] | [_, _, "--lib"] | [_, _, "--test", _] | [_, _, "--manifest-path", _],
        ) if !name.starts_with('-') => {
            args.extend([name.to_owned(), "--".into(), "--exact".into()]);
            format!("{suite} {name:?} -- --exact")
        }
        _ => return None,
    };
    Some(FilteredTest {
        label,
        program: program.into(),
        args,
    })
}

pub(super) fn normalize_error_fingerprint(raw: &str) -> String {
    static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\^_])",
        )
        .expect("valid ansi regex")
    });
    static WORKTREE_PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)(?:\\+\?\\+)?(?:(?:[a-z]:[\\/]+|/)[^\s"'`<>|()\[\]{};,=]*?[\\/]+)?(?:\.worktrees[\\/]+[^\\/\s"'`<>|()\[\]{};,:]+(?:[\\/]+[a-z0-9_-]+)?|\.git[\\/]+worktrees[\\/]+[^\\/\s"'`<>|()\[\]{};,:]+|worktrees[\\/]+[a-z0-9_-]+-[0-9a-f]{6,})(?P<end>$|[\\/\s"'`<>|()\[\]{};,:])"#,
        )
        .expect("valid worktree path regex")
    });
    static TEMP_PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)(?:\\+\?\\+)?(?:[a-z]:[\\/]+(?:users[\\/]+[^\\/\r\n"'`<>|]+[\\/]+appdata[\\/]+local[\\/]+temp|(?:windows[\\/]+)?temp)|(?:/private)?/(?:var/folders/[^/\s"'`<>|()\[\]{};,:]+/[^/\s"'`<>|()\[\]{};,:]+/t|var/tmp|tmp))(?:[\\/]+[^\\/\s"'`<>|()\[\]{};,:]+)?(?P<end>$|[\\/\s"'`<>|()\[\]{};,:])"#,
        )
        .expect("valid temp path regex")
    });
    static DOT_TMP_SEGMENT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?P<pre>[\\/])\.tmp[A-Za-z0-9]{6}(?P<end>$|[\\/\s"'`<>|()\[\]{};,:])"#,
        )
        .expect("valid dot-tmp segment regex")
    });
    static RFC2822_DATE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:mon|tue|wed|thu|fri|sat|sun),?\s+\d{1,2}\s+(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)\s+\d{4}\s+\d{1,2}:\d{2}:\d{2}(?:\s*(?:gmt|utc|[+-]\d{4}))?\b",
        )
        .expect("valid rfc2822 date regex")
    });
    static ISO_DATETIME: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:19|20)\d{2}[-/](?:0?[1-9]|1[0-2])[-/](?:0?[1-9]|[12]\d|3[01])(?:[T ](?:[01]?\d|2[0-3]):[0-5]\d:[0-5]\d(?:[.,]\d{1,9})?(?:Z|[+-]\d{2}:?\d{2})?)?\b",
        )
        .expect("valid iso datetime regex")
    });
    static TIME_ONLY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:[01]?\d|2[0-3]):[0-5]\d:[0-5]\d(?:[.,]\d{1,9})?(?:Z|[+-]\d{2}:?\d{2})?\b",
        )
        .expect("valid time regex")
    });
    static UNIX_TS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:timestamp|ts)\s*[:=]\s*\d{10,13}\b")
            .expect("valid unix timestamp regex")
    });
    static LOCAL_HOST_PORT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?P<host>127\.0\.0\.1|localhost|0\.0\.0\.0):\d{1,5}\b")
            .expect("valid local host port regex")
    });
    static LOCAL_IPV6_PORT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?P<host>\[::1?\]|::1):\d{1,5}\b")
            .expect("valid local ipv6 port regex")
    });
    static PORT_LABEL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)(?:\bport(?:\s*[:=]\s*|\s+)|端口\s*[:：=]?\s*)\d{1,5}\b")
            .expect("valid port label regex")
    });
    static PID_LABEL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)(?:\b(?:pid|ppid|pgid|process[_\s-]?id)(?:\s*[:=]\s*|\s+)|进程(?:号|\s*id)\s*[:：=]?\s*)\d+\b",
        )
        .expect("valid pid label regex")
    });
    static RUST_PANIC_TID: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(thread '[^']+') \(\d+\) (panicked at)")
            .expect("valid rust panic thread id regex")
    });
    static DURATION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\b(?:\d+m\s*)?\d+(?:\.\d+)?\s*(?:ms|MS|us|µs|μs|ns|secs?|s)\b")
            .expect("valid duration regex")
    });

    let s = ANSI.replace_all(raw, "");
    let s = WORKTREE_PATH.replace_all(&s, "<worktree>${end}");
    let s = TEMP_PATH.replace_all(&s, "<tmp>${end}");
    let s = DOT_TMP_SEGMENT.replace_all(&s, "${pre}<tmp>${end}");
    let s = RFC2822_DATE.replace_all(&s, "<time>");
    let s = ISO_DATETIME.replace_all(&s, "<time>");
    let s = TIME_ONLY.replace_all(&s, "<time>");
    let s = UNIX_TS.replace_all(&s, "timestamp=<time>");
    let s = LOCAL_HOST_PORT.replace_all(&s, "${host}:<port>");
    let s = LOCAL_IPV6_PORT.replace_all(&s, "${host}:<port>");
    let s = PORT_LABEL.replace_all(&s, "port <port>");
    let s = PID_LABEL.replace_all(&s, "pid <pid>");
    let s = RUST_PANIC_TID.replace_all(&s, "$1 $2");
    let s = DURATION.replace_all(&s, "<duration>");

    let mut out = String::with_capacity(s.len());
    for token in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
    }
    out
}

pub(super) fn error_fingerprint(raw: &str) -> String {
    let normalized = normalize_error_fingerprint(raw);
    let source = if normalized.is_empty() {
        raw
    } else {
        normalized.as_str()
    };
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hex::encode(hasher.finalize())
}

fn has_duplicate_failure(
    prior: &[Value],
    raw_error: &str,
    current_fingerprint: Option<&str>,
) -> bool {
    let current_norm = normalize_error_fingerprint(raw_error);
    let current_fp = current_fingerprint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Cow::Borrowed)
        .unwrap_or_else(|| Cow::Owned(error_fingerprint(raw_error)));
    prior.iter().any(|row| {
        let event = row.get("event").filter(|v| v.is_object()).unwrap_or(row);
        if let Some(prev_fp) = event["errorFingerprint"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return prev_fp == current_fp.as_ref();
        }
        if current_norm.is_empty() {
            event["error"].as_str() == Some(raw_error)
        } else {
            event["error"]
                .as_str()
                .is_some_and(|prev| normalize_error_fingerprint(prev) == current_norm)
        }
    })
}

fn short_error_fingerprint(raw: &str) -> String {
    let normalized = normalize_error_fingerprint(raw);
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..6])
}

fn compact_verification_error(
    failed_command: &str,
    exit_code: Option<i32>,
    key_tail: &str,
    infra_error: Option<&str>,
    first_failed_case: Option<&str>,
    diagnostics: &[Value],
) -> String {
    let fallback_diag = diagnostics.first().and_then(|d| {
        d["message"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    });
    let body = if !key_tail.is_empty() {
        key_tail
    } else if let Some(err) = infra_error.map(str::trim).filter(|s| !s.is_empty()) {
        err
    } else if let Some(msg) = fallback_diag {
        msg
    } else if let Some(case) = first_failed_case.map(str::trim).filter(|s| !s.is_empty()) {
        case
    } else {
        ""
    };
    let body = crate::prompts::extract_verification_key_tail(
        body,
        crate::prompts::VERIFICATION_KEY_TAIL_MAX_CHARS,
    );
    match (exit_code, body.is_empty()) {
        (Some(code), false) => format!("候选验证失败：{failed_command}: 退出码 {code}: {body}"),
        (Some(code), true) => format!("候选验证失败：{failed_command}: 退出码 {code}"),
        (None, false) => format!("候选验证失败：{failed_command}: {body}"),
        (None, true) => format!("候选验证失败：{failed_command}"),
    }
}

fn compact_verification_excerpt(raw: &str, max_chars: usize) -> String {
    static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\^_])")
            .expect("valid ansi regex")
    });
    let stripped = ANSI.replace_all(raw, "");
    let mut out = String::new();
    for token in stripped.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
        if out.char_indices().nth(max_chars).is_some() {
            break;
        }
    }
    match out.char_indices().nth(max_chars) {
        Some((idx, _)) if max_chars > 3 => {
            let cut = out
                .char_indices()
                .nth(max_chars - 3)
                .map_or(idx, |(pos, _)| pos);
            format!("{}...", out[..cut].trim_end())
        }
        Some((idx, _)) => out[..idx].to_owned(),
        None => out,
    }
}

fn format_verification_failure_summary(rev: i64, failure: &Value) -> String {
    let phase = failure["failedPhase"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("验证");
    let mut parts = vec![format!("验证失败 [{phase}] (rev {rev})")];
    if let Some(cmd) = failure["failedCommand"]
        .as_str()
        .or_else(|| failure["command"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("命令: {}", compact_verification_excerpt(cmd, 120)));
    }
    if let Some(case) = failure["firstFailedCase"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let total = failure["failedCases"]
            .as_array()
            .map_or(1, Vec::len)
            .max(1);
        if total > 1 {
            parts.push(format!("失败用例: {case} (共 {total} 项)"));
        } else {
            parts.push(format!("失败用例: {case}"));
        }
    }
    if let Some(state) = failure["lastObservedState"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("最后状态: {state}"));
    }
    let diag = failure["diagnostics"].as_array().and_then(|arr| {
        arr.iter()
            .find(|d| d["severity"] == "error")
            .or_else(|| arr.first())
    });
    if let Some(d) = diag {
        let file = d["file"].as_str().unwrap_or("").trim();
        let code = d["code"].as_str().unwrap_or("").trim();
        let msg = d["message"].as_str().unwrap_or("").trim();
        let mut detail = String::new();
        if !file.is_empty() {
            detail.push_str(file);
            detail.push(' ');
        }
        if !code.is_empty() {
            detail.push_str(code);
            detail.push(' ');
        }
        detail.push_str(msg);
        let compact = compact_verification_excerpt(&detail, 220);
        if !compact.is_empty() {
            parts.push(format!("诊断: {compact}"));
        }
    } else if let Some(key_tail) = failure["keyTail"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let compact = compact_verification_excerpt(key_tail, 240);
        if !compact.is_empty() {
            parts.push(format!("详情: {compact}"));
        }
    } else if let Some(raw_err) = failure["error"].as_str() {
        let tail = if let Some((_, after)) = raw_err.split_once("退出码 ") {
            after
                .split_once(": ")
                .map_or(raw_err, |(_, rest)| rest)
        } else {
            raw_err
        };
        let compact = compact_verification_excerpt(tail, 240);
        if !compact.is_empty() {
            parts.push(format!("详情: {compact}"));
        }
    }
    parts.join(" | ")
}

fn record_verification_failure_observation(
    db: &Connection,
    requirement: &str,
    scope: &str,
    rev: i64,
    failure: &Value,
) {
    let fp = failure["errorFingerprint"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|fp| fp.chars().take(12).collect::<String>())
        .unwrap_or_else(|| {
            let raw_error = failure["error"]
                .as_str()
                .or_else(|| failure["keyTail"].as_str())
                .unwrap_or("");
            short_error_fingerprint(raw_error)
        });
    let content = format_verification_failure_summary(rev, failure);
    let input = capsule::RecordObservationInput {
        kind: capsule::ObservationKind::Pitfall,
        priority: capsule::ObservationPriority::High,
        source_type: capsule::ObservationSourceType::Verification,
        source_ref: Some(format!("verify:{scope}:rev{rev}:failed:{fp}")),
        content,
    };
    if let Err(err) = capsule::record_observation(db, requirement, &input) {
        log::warn!(
            "记录验证失败观察条目失败 (session={requirement}, scope={scope}, rev={rev}): {err:#}"
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "verification pass summary combines session, scope, candidate sha, rev, command, mode flags, and deferred checks"
)]
fn record_verification_passed_observation(
    db: &Connection,
    requirement: &str,
    scope: &str,
    sha: &str,
    rev: i64,
    command: Option<&str>,
    full: bool,
    focused_only: bool,
    checks: &[&str],
) {
    let label = if focused_only {
        "失败用例复测通过"
    } else if full {
        "全量验证通过"
    } else if command.is_some() {
        "模块验证通过"
    } else {
        "子任务类型补验通过"
    };
    let short_sha = &sha[..sha.len().min(8)];
    let target = match command.map(str::trim).filter(|s| !s.is_empty()) {
        Some(cmd) => compact_verification_excerpt(cmd, 180),
        None => checks.join(", "),
    };
    let content = if target.is_empty() {
        format!("{label} (rev {rev}, {short_sha})")
    } else {
        format!("{label} (rev {rev}, {short_sha})：{target}")
    };
    let input = capsule::RecordObservationInput {
        kind: capsule::ObservationKind::Progress,
        priority: if full {
            capsule::ObservationPriority::High
        } else {
            capsule::ObservationPriority::Normal
        },
        source_type: capsule::ObservationSourceType::Verification,
        source_ref: Some(format!("verify:{scope}:rev{rev}:passed")),
        content,
    };
    if let Err(err) = capsule::record_observation(db, requirement, &input) {
        log::warn!(
            "记录验证通过观察条目失败 (session={requirement}, scope={scope}, rev={rev}): {err:#}"
        );
    }
}

fn record_verification_note_observation(
    db: &Connection,
    requirement: &str,
    scope: &str,
    rev: i64,
    kind: capsule::ObservationKind,
    tag: &str,
    content: String,
) {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return;
    }
    let input = capsule::RecordObservationInput {
        kind,
        priority: capsule::ObservationPriority::High,
        source_type: capsule::ObservationSourceType::Verification,
        source_ref: Some(format!("verify:{scope}:rev{rev}:{tag}")),
        content: trimmed.to_owned(),
    };
    if let Err(err) = capsule::record_observation(db, requirement, &input) {
        log::warn!(
            "记录验证状态观察条目失败 (session={requirement}, scope={scope}, rev={rev}, tag={tag}): {err:#}"
        );
    }
}

pub(super) fn scope_repair_count(db: &Connection, s: &str, scope: &str) -> Result<usize> {
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')='verification_repair' AND json_extract(event,'$.scope')=?",
        params![s, scope],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

#[derive(Debug, PartialEq, Eq)]
enum FailureResolution {
    Retry { reason: String },
    Repair { reason: String },
}

fn resolve_verification_failure_with_fingerprint(
    display_error: &str,
    raw_error: &str,
    current_fingerprint: Option<&str>,
    prior: &[Value],
    retries: usize,
    repair_count: usize,
    assess: impl FnOnce() -> Result<FailureDecision>,
) -> Result<FailureResolution> {
    ensure!(
        !has_duplicate_failure(prior, raw_error, current_fingerprint),
        "原命令再次出现相同失败，已停止自动重试。\n{display_error}"
    );
    if retries >= MAX_VERIFY_RETRIES && repair_count >= MAX_VERIFY_REPAIRS {
        bail!(
            "单轮验证重试（已达上限 {MAX_VERIFY_RETRIES} 次）与同 scope 自动返修（已达上限 {MAX_VERIFY_REPAIRS} 次）均已耗尽，已跳过归因并停止验证。\n{display_error}"
        );
    }
    let decision = assess()?;
    match decision.action {
        FailureAction::Retry => {
            ensure!(
                retries < MAX_VERIFY_RETRIES,
                "单轮验证重试已达上限（{MAX_VERIFY_RETRIES} 次），已停止自动重试。\n{display_error}"
            );
            Ok(FailureResolution::Retry {
                reason: decision.reason,
            })
        }
        FailureAction::Repair => {
            ensure!(
                repair_count < MAX_VERIFY_REPAIRS,
                "同 scope 自动返修已达上限（{MAX_VERIFY_REPAIRS} 次），已停止自动返修。\n{display_error}"
            );
            Ok(FailureResolution::Repair {
                reason: decision.reason,
            })
        }
        FailureAction::Blocked => bail!("{}\n{display_error}", decision.reason),
    }
}

#[cfg(test)]
fn resolve_verification_failure(
    error: &str,
    prior: &[Value],
    retries: usize,
    repair_count: usize,
    assess: impl FnOnce() -> Result<FailureDecision>,
) -> Result<FailureResolution> {
    resolve_verification_failure_with_fingerprint(
        error,
        error,
        None,
        prior,
        retries,
        repair_count,
        assess,
    )
}

struct PlannedStep<'a> {
    phase: &'static str,
    command: Cow<'a, str>,
    step: Step<'a>,
    lock: StepLock,
    resources: Vec<ResourceKey>,
}

enum ExecutionBatch<'a> {
    Serial(PlannedStep<'a>),
    Parallel(Vec<PlannedStep<'a>>),
}

struct StepFailure {
    phase: String,
    command: String,
    exit_code: Option<i32>,
    full_log: String,
    full_log_chars: usize,
    infra_error: Option<String>,
    evidence: Box<FailureEvidence>,
}

enum RoundOutcome {
    Passed,
    Failed(StepFailure),
}

enum BatchAbort {
    StepFailure(StepFailure),
    InfraError(anyhow::Error),
}

struct PhaseMetadata<'a> {
    sha: &'a str,
    rev: i64,
    command: Option<&'a str>,
    environment: &'a str,
    configuration: &'a Value,
}

struct BatchContext<'a, F> {
    temp_root: &'a Path,
    storage: Option<&'a Path>,
    max_parallel: usize,
    save: &'a (dyn Fn(Value) -> Result<()> + Sync),
    meta: &'a PhaseMetadata<'a>,
    run_step: &'a F,
}

fn plan_verification_batches<'a>(
    dir: &Path,
    full: bool,
    quick_mode: bool,
    install: Option<&'a str>,
    focused: &'a [FilteredTest],
    steps: Vec<(&'a str, Step<'a>)>,
    checks: &[&'a str],
) -> Vec<ExecutionBatch<'a>> {
    if !quick_mode {
        let mut batches = Vec::new();
        if let Some(setup) = install {
            batches.push(ExecutionBatch::Serial(PlannedStep {
                phase: "依赖安装",
                command: Cow::Borrowed(setup),
                step: Step::Shell(setup),
                lock: StepLock::Build,
                resources: vec![],
            }));
        }
        for test in focused {
            batches.push(ExecutionBatch::Serial(PlannedStep {
                phase: "失败用例复测",
                command: Cow::Borrowed(&test.label),
                step: Step::Focused(&test.program, &test.args),
                lock: StepLock::Build,
                resources: vec![],
            }));
        }
        let suite_phase = if full { "全量验证" } else { "模块检查" };
        for (cmd, step) in steps {
            let lock = step_lock(&step, full);
            batches.push(ExecutionBatch::Serial(PlannedStep {
                phase: suite_phase,
                command: Cow::Borrowed(cmd),
                step,
                lock,
                resources: vec![],
            }));
        }
        for &app in checks {
            batches.push(ExecutionBatch::Serial(PlannedStep {
                phase: "补验子任务类型",
                command: Cow::Owned(typecheck::check_label(app)),
                step: Step::Check(app),
                lock: StepLock::Typecheck,
                resources: vec![],
            }));
        }
        return batches;
    }

    let mut quick_steps = Vec::with_capacity(steps.len() + checks.len());
    for (cmd, step) in steps {
        let lock = step_lock(&step, false);
        let resources = if lock == StepLock::Build {
            vec![]
        } else {
            step_resources(dir, &step)
        };
        quick_steps.push(PlannedStep {
            phase: "模块检查",
            command: Cow::Borrowed(cmd),
            step,
            lock,
            resources,
        });
    }
    for &app in checks {
        let step = Step::Check(app);
        let resources = step_resources(dir, &step);
        quick_steps.push(PlannedStep {
            phase: "补验子任务类型",
            command: Cow::Owned(typecheck::check_label(app)),
            step,
            lock: StepLock::Typecheck,
            resources,
        });
    }

    let mut batches = Vec::new();
    let mut current_parallel = Vec::new();
    for planned in quick_steps {
        if planned.lock == StepLock::Build {
            if !current_parallel.is_empty() {
                batches.push(ExecutionBatch::Parallel(std::mem::take(
                    &mut current_parallel,
                )));
            }
            batches.push(ExecutionBatch::Serial(planned));
        } else {
            current_parallel.push(planned);
        }
    }
    if !current_parallel.is_empty() {
        batches.push(ExecutionBatch::Parallel(current_parallel));
    }
    batches
}

struct CancelBridge {
    child: Cancellation,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl CancelBridge {
    fn new(parent: &Cancellation, on_cancel: impl FnOnce() + Send + 'static) -> Result<Self> {
        let child = Cancellation::default();
        if parent.is_cancelled() {
            on_cancel();
            child.cancel();
            return Ok(Self { child, task: None });
        }
        let parent_clone = parent.clone();
        let child_clone = child.clone();
        let task = process::runtime()?.spawn(async move {
            tokio::select! {
                biased;
                _ = parent_clone.cancelled() => {
                    on_cancel();
                    child_clone.cancel();
                }
                _ = child_clone.cancelled() => {}
            }
        });
        Ok(Self {
            child,
            task: Some(task),
        })
    }

    fn cancel(&self) -> &Cancellation {
        &self.child
    }
}

impl Drop for CancelBridge {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

enum LockPhase {
    Idle,
    Acquiring,
    Held { file: fs::File, refs: usize },
}

/// Shares one cross-process `typecheck.lock` lease across concurrent typecheck steps in one batch.
struct SharedTypecheckLock {
    storage: PathBuf,
    state: Mutex<LockPhase>,
    ready: Condvar,
}

struct TypecheckLockGuard<'a> {
    lock: &'a SharedTypecheckLock,
}

impl Drop for TypecheckLockGuard<'_> {
    fn drop(&mut self) {
        let released = {
            let mut phase = self
                .lock
                .state
                .lock()
                .expect("shared typecheck lock poisoned");
            match &mut *phase {
                LockPhase::Held { refs, .. } if *refs > 1 => {
                    *refs -= 1;
                    None
                }
                LockPhase::Held { .. } => {
                    match std::mem::replace(&mut *phase, LockPhase::Idle) {
                        LockPhase::Held { file, .. } => Some(file),
                        _ => None,
                    }
                }
                LockPhase::Idle | LockPhase::Acquiring => None,
            }
        };
        drop(released);
    }
}

impl SharedTypecheckLock {
    fn new(storage: PathBuf) -> Self {
        Self {
            storage,
            state: Mutex::new(LockPhase::Idle),
            ready: Condvar::new(),
        }
    }

    fn acquire(
        &self,
        cancel: &Cancellation,
        on_wait: impl FnOnce() -> Result<()>,
    ) -> Result<TypecheckLockGuard<'_>> {
        let mut phase = self.state.lock().expect("shared typecheck lock poisoned");
        loop {
            ensure!(!cancel.is_cancelled(), "验证已停止");
            match &mut *phase {
                LockPhase::Held { refs, .. } => {
                    *refs += 1;
                    return Ok(TypecheckLockGuard { lock: self });
                }
                LockPhase::Idle => {
                    *phase = LockPhase::Acquiring;
                    drop(phase);
                    struct ResetOnExit<'a> {
                        lock: &'a SharedTypecheckLock,
                        armed: bool,
                    }
                    impl Drop for ResetOnExit<'_> {
                        fn drop(&mut self) {
                            if self.armed {
                                let mut phase = self
                                    .lock
                                    .state
                                    .lock()
                                    .expect("shared typecheck lock poisoned");
                                if matches!(*phase, LockPhase::Acquiring) {
                                    *phase = LockPhase::Idle;
                                }
                                self.lock.ready.notify_all();
                            }
                        }
                    }
                    let mut reset = ResetOnExit {
                        lock: self,
                        armed: true,
                    };
                    on_wait()?;
                    let file = crate::validation::wait_for_lock(
                        &self.storage,
                        crate::validation::TYPECHECK_LOCK,
                        cancel,
                    )?;
                    let mut phase = self.state.lock().expect("shared typecheck lock poisoned");
                    if cancel.is_cancelled() {
                        *phase = LockPhase::Idle;
                        reset.armed = false;
                        self.ready.notify_all();
                        drop(phase);
                        drop(file);
                        bail!("验证已停止");
                    }
                    *phase = LockPhase::Held { file, refs: 1 };
                    reset.armed = false;
                    self.ready.notify_all();
                    return Ok(TypecheckLockGuard { lock: self });
                }
                LockPhase::Acquiring => {
                    phase = self
                        .ready
                        .wait(phase)
                        .expect("shared typecheck lock poisoned");
                }
            }
        }
    }
}

struct SchedulerState {
    pending: Vec<usize>,
    active_resources: HashSet<ResourceKey>,
    running: usize,
    stopped: bool,
}

struct BatchScheduler {
    state: Mutex<SchedulerState>,
    ready: Condvar,
}

impl BatchScheduler {
    fn new(count: usize) -> Self {
        Self {
            state: Mutex::new(SchedulerState {
                pending: (0..count).collect(),
                active_resources: HashSet::new(),
                running: 0,
                stopped: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn stop(&self) {
        let mut state = self.state.lock().expect("batch scheduler lock poisoned");
        state.stopped = true;
        self.ready.notify_all();
    }

    fn next_step(&self, steps: &[PlannedStep<'_>], cancel: &Cancellation) -> Option<usize> {
        let mut state = self.state.lock().expect("batch scheduler lock poisoned");
        loop {
            if state.stopped || cancel.is_cancelled() || state.pending.is_empty() {
                return None;
            }
            let pick = state
                .pending
                .iter()
                .position(|&idx| {
                    steps[idx].lock == StepLock::None
                        && steps[idx]
                            .resources
                            .iter()
                            .all(|key| !state.active_resources.contains(key))
                })
                .or_else(|| {
                    state.pending.iter().position(|&idx| {
                        steps[idx]
                            .resources
                            .iter()
                            .all(|key| !state.active_resources.contains(key))
                    })
                });
            if let Some(pos) = pick {
                let idx = state.pending.remove(pos);
                for key in &steps[idx].resources {
                    state.active_resources.insert(key.clone());
                }
                state.running += 1;
                return Some(idx);
            }
            if state.running == 0 {
                return None;
            }
            state = self
                .ready
                .wait(state)
                .expect("batch scheduler lock poisoned");
        }
    }

    fn release(&self, resources: &[ResourceKey]) {
        let mut state = self.state.lock().expect("batch scheduler lock poisoned");
        for key in resources {
            state.active_resources.remove(key);
        }
        state.running = state.running.saturating_sub(1);
        self.ready.notify_all();
    }
}

struct StepSlotGuard<'a> {
    scheduler: &'a BatchScheduler,
    resources: &'a [ResourceKey],
    cancel: &'a Cancellation,
}

impl Drop for StepSlotGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.cancel.cancel();
            self.scheduler.stop();
        }
        self.scheduler.release(self.resources);
    }
}

fn phase_event(
    planned: &PlannedStep<'_>,
    meta: &PhaseMetadata<'_>,
    duration: u64,
    exit: Option<i32>,
    status: &str,
    evidence: &FailureEvidence,
) -> Value {
    json!({
        "kind": "verification_phase",
        "text": planned.phase,
        "command": planned.command.as_ref(),
        "duration": duration,
        "candidate": meta.sha,
        "suite": meta.command,
        "environment": meta.environment,
        "configuration": meta.configuration,
        "rev": meta.rev,
        "exit": exit,
        "status": status,
        "diagnostics": evidence.diagnostics,
        "firstFailedCase": evidence.cases.first(),
        "failedCases": evidence.cases,
        "lastObservedState": evidence.last_state,
    })
}

fn execute_serial_step<F>(
    planned: &PlannedStep<'_>,
    state_dir: &Path,
    cancel: &Cancellation,
    ctx: &BatchContext<'_, F>,
) -> Result<RoundOutcome>
where
    F: Fn(&PlannedStep<'_>, &Path, &Cancellation, &mut FailureEvidence) -> Result<StepOutput> + Sync,
{
    let lock = match planned.lock {
        StepLock::None => None,
        StepLock::Typecheck => {
            (ctx.save)(
                json!({"kind": "stage", "text": "等待仓库验证队列", "candidate": ctx.meta.sha}),
            )?;
            let storage = ctx.storage.context("缺少验证锁目录")?;
            Some(crate::validation::wait_for_lock(
                storage,
                crate::validation::TYPECHECK_LOCK,
                cancel,
            )?)
        }
        StepLock::Build => {
            (ctx.save)(
                json!({"kind": "stage", "text": "等待仓库验证队列", "candidate": ctx.meta.sha}),
            )?;
            let storage = ctx.storage.context("缺少验证锁目录")?;
            Some(crate::validation::wait_for_build(storage, cancel)?)
        }
    };
    fs::create_dir_all(state_dir)?;
    (ctx.save)(json!({
        "kind": "stage",
        "text": planned.phase,
        "candidate": ctx.meta.sha,
        "rev": ctx.meta.rev,
    }))?;
    let start = Instant::now();
    let mut evidence = FailureEvidence::default();
    let out = (ctx.run_step)(planned, state_dir, cancel, &mut evidence);
    let duration = start.elapsed().as_millis() as u64;
    let exit = out.as_ref().ok().map(|out| out.code);
    let passed = out.as_ref().is_ok_and(|out| out.passed);
    if passed {
        evidence = FailureEvidence::default();
    }
    let failed_payload = match out {
        Ok(out) => {
            evidence.diagnostics = crate::prompts::compact_verification_diagnostics_vec(
                &out.diagnostics,
                crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS,
                crate::prompts::VERIFICATION_DIAGNOSTICS_TOTAL_CHARS,
            );
            if out.passed {
                None
            } else {
                let full_log_chars = out
                    .full_log_chars
                    .unwrap_or_else(|| out.log.chars().count())
                    .max(evidence.observed_chars);
                Some((Some(out.code), out.log, full_log_chars, None))
            }
        }
        Err(err) => {
            let err_text = format!("{err:#}");
            let full_log_chars = err_text.chars().count().max(evidence.observed_chars);
            Some((None, err_text.clone(), full_log_chars, Some(err_text)))
        }
    };
    drop(lock);
    (ctx.save)(phase_event(
        planned,
        ctx.meta,
        duration,
        exit,
        if passed { "passed" } else { "failed" },
        &evidence,
    ))?;
    match failed_payload {
        None => Ok(RoundOutcome::Passed),
        Some((exit_code, full_log, full_log_chars, infra_error)) => {
            Ok(RoundOutcome::Failed(StepFailure {
                phase: planned.phase.to_owned(),
                command: planned.command.to_string(),
                exit_code,
                full_log,
                full_log_chars,
                infra_error,
                evidence: Box::new(evidence),
            }))
        }
    }
}

fn record_infra_abort(
    abort: &Mutex<Option<BatchAbort>>,
    err: anyhow::Error,
    child_cancel: &Cancellation,
    scheduler: &BatchScheduler,
) {
    let mut guard = abort.lock().expect("batch abort lock poisoned");
    if guard.is_none() {
        *guard = Some(BatchAbort::InfraError(err));
    }
    drop(guard);
    child_cancel.cancel();
    scheduler.stop();
}

struct ParallelRunState<'a> {
    parent_cancel: &'a Cancellation,
    child_cancel: &'a Cancellation,
    scheduler: &'a BatchScheduler,
    typecheck_lock: Option<&'a SharedTypecheckLock>,
    abort: &'a Mutex<Option<BatchAbort>>,
}

fn run_parallel_step<F>(
    planned: &PlannedStep<'_>,
    state_dir: &Path,
    state: &ParallelRunState<'_>,
    ctx: &BatchContext<'_, F>,
) -> bool
where
    F: Fn(&PlannedStep<'_>, &Path, &Cancellation, &mut FailureEvidence) -> Result<StepOutput> + Sync,
{
    let lock_guard = match planned.lock {
        StepLock::None => None,
        StepLock::Typecheck => {
            let Some(tc_lock) = state.typecheck_lock else {
                record_infra_abort(
                    state.abort,
                    anyhow::anyhow!("缺少类型检查锁目录"),
                    state.child_cancel,
                    state.scheduler,
                );
                return false;
            };
            match tc_lock.acquire(state.child_cancel, || {
                (ctx.save)(json!({
                    "kind": "stage",
                    "text": "等待仓库验证队列",
                    "candidate": ctx.meta.sha,
                }))
            }) {
                Ok(guard) => Some(guard),
                Err(err) => {
                    if !state.child_cancel.is_cancelled() && !state.parent_cancel.is_cancelled() {
                        record_infra_abort(state.abort, err, state.child_cancel, state.scheduler);
                    }
                    return false;
                }
            }
        }
        StepLock::Build => {
            unreachable!("build-locked steps must execute in ExecutionBatch::Serial")
        }
    };
    if state.child_cancel.is_cancelled() || state.parent_cancel.is_cancelled() {
        return false;
    }
    if let Err(err) = fs::create_dir_all(state_dir) {
        record_infra_abort(state.abort, err.into(), state.child_cancel, state.scheduler);
        return false;
    }
    if let Err(err) = (ctx.save)(json!({
        "kind": "stage",
        "text": planned.phase,
        "candidate": ctx.meta.sha,
        "rev": ctx.meta.rev,
    })) {
        record_infra_abort(state.abort, err, state.child_cancel, state.scheduler);
        return false;
    }
    let start = Instant::now();
    let mut evidence = FailureEvidence::default();
    let out = (ctx.run_step)(planned, state_dir, state.child_cancel, &mut evidence);
    let duration = start.elapsed().as_millis() as u64;
    let exit = out.as_ref().ok().map(|out| out.code);
    let passed = out.as_ref().is_ok_and(|out| out.passed);
    if passed {
        evidence = FailureEvidence::default();
    }
    let failed_payload = match out {
        Ok(out) => {
            evidence.diagnostics = crate::prompts::compact_verification_diagnostics_vec(
                &out.diagnostics,
                crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS,
                crate::prompts::VERIFICATION_DIAGNOSTICS_TOTAL_CHARS,
            );
            if out.passed {
                None
            } else {
                let full_log_chars = out
                    .full_log_chars
                    .unwrap_or_else(|| out.log.chars().count())
                    .max(evidence.observed_chars);
                Some((Some(out.code), out.log, full_log_chars, None))
            }
        }
        Err(err) => {
            let err_text = format!("{err:#}");
            let full_log_chars = err_text.chars().count().max(evidence.observed_chars);
            Some((None, err_text.clone(), full_log_chars, Some(err_text)))
        }
    };
    let status = match failed_payload {
        None => "passed",
        Some((exit_code, full_log, full_log_chars, infra_error)) => {
            let is_collateral = if state.parent_cancel.is_cancelled() {
                true
            } else {
                let mut guard = state.abort.lock().expect("batch abort lock poisoned");
                if guard.is_none() && !state.parent_cancel.is_cancelled() {
                    let failure = StepFailure {
                        phase: planned.phase.to_owned(),
                        command: planned.command.to_string(),
                        exit_code,
                        full_log,
                        full_log_chars,
                        infra_error,
                        evidence: Box::new(evidence.clone()),
                    };
                    *guard = Some(BatchAbort::StepFailure(failure));
                    drop(guard);
                    state.child_cancel.cancel();
                    state.scheduler.stop();
                    false
                } else {
                    exit.is_none() && state.child_cancel.is_cancelled()
                }
            };
            if is_collateral { "cancelled" } else { "failed" }
        }
    };
    drop(lock_guard);
    if !state.parent_cancel.is_cancelled()
        && let Err(err) = (ctx.save)(phase_event(
            planned, ctx.meta, duration, exit, status, &evidence,
        ))
    {
        record_infra_abort(state.abort, err, state.child_cancel, state.scheduler);
        return false;
    }
    true
}

fn execute_parallel_batch<F>(
    steps: &[PlannedStep<'_>],
    batch_idx: usize,
    parent_cancel: &Cancellation,
    ctx: &BatchContext<'_, F>,
) -> Result<RoundOutcome>
where
    F: Fn(&PlannedStep<'_>, &Path, &Cancellation, &mut FailureEvidence) -> Result<StepOutput> + Sync,
{
    if steps.is_empty() {
        return Ok(RoundOutcome::Passed);
    }
    if steps.len() == 1 {
        let state_dir = ctx.temp_root.join(format!("step-{batch_idx}-0"));
        return execute_serial_step(&steps[0], &state_dir, parent_cancel, ctx);
    }

    let scheduler = Arc::new(BatchScheduler::new(steps.len()));
    let bridge = CancelBridge::new(parent_cancel, {
        let scheduler = Arc::clone(&scheduler);
        move || scheduler.stop()
    })?;
    let child_cancel = bridge.cancel();
    let typecheck_lock = ctx
        .storage
        .map(|dir| SharedTypecheckLock::new(dir.to_path_buf()));
    let abort: Mutex<Option<BatchAbort>> = Mutex::new(None);
    let worker_count = steps.len().min(ctx.max_parallel.max(1));

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let run_state = ParallelRunState {
                parent_cancel,
                child_cancel,
                scheduler: &scheduler,
                typecheck_lock: typecheck_lock.as_ref(),
                abort: &abort,
            };
            scope.spawn(move || {
                while let Some(step_idx) = run_state.scheduler.next_step(steps, child_cancel) {
                    let planned = &steps[step_idx];
                    let _slot = StepSlotGuard {
                        scheduler: run_state.scheduler,
                        resources: &planned.resources,
                        cancel: child_cancel,
                    };
                    let state_dir = ctx.temp_root.join(format!("step-{batch_idx}-{step_idx}"));
                    if !run_parallel_step(planned, &state_dir, &run_state, ctx) {
                        break;
                    }
                }
            });
        }
    });

    drop(bridge);
    ensure!(!parent_cancel.is_cancelled(), "候选已替换");
    match abort.into_inner().expect("batch abort lock poisoned") {
        None => Ok(RoundOutcome::Passed),
        Some(BatchAbort::StepFailure(failure)) => Ok(RoundOutcome::Failed(failure)),
        Some(BatchAbort::InfraError(err)) => Err(err),
    }
}

fn execute_batches<F>(
    batches: &[ExecutionBatch<'_>],
    cancel: &Cancellation,
    ctx: &BatchContext<'_, F>,
) -> Result<RoundOutcome>
where
    F: Fn(&PlannedStep<'_>, &Path, &Cancellation, &mut FailureEvidence) -> Result<StepOutput> + Sync,
{
    for (batch_idx, batch) in batches.iter().enumerate() {
        ensure!(!cancel.is_cancelled(), "候选已替换");
        let outcome = match batch {
            ExecutionBatch::Serial(planned) => {
                let state_dir = ctx.temp_root.join(format!("step-{batch_idx}-0"));
                execute_serial_step(planned, &state_dir, cancel, ctx)?
            }
            ExecutionBatch::Parallel(steps) => {
                execute_parallel_batch(steps, batch_idx, cancel, ctx)?
            }
        };
        if let RoundOutcome::Failed(failure) = outcome {
            return Ok(RoundOutcome::Failed(failure));
        }
    }
    Ok(RoundOutcome::Passed)
}

pub(super) fn run_verification(
    work: super::CandidateRun<'_>,
    scope: &str,
    dir: &Path,
    sha: &str,
    rev: i64,
    tests: CandidateTests,
) -> Result<VerificationOutcome> {
    let run_step = |planned: &PlannedStep<'_>,
                    state_dir: &Path,
                    step_cancel: &Cancellation,
                    evidence: &mut FailureEvidence| {
        planned.step.run(
            dir,
            sha,
            |process| {
                process.current_dir(dir).env("WORKBENCH_STATE", state_dir);
            },
            step_cancel,
            evidence,
        )
    };
    run_verification_with_runner(
        work,
        scope,
        dir,
        sha,
        rev,
        tests,
        MAX_PARALLEL_CHECKS,
        &run_step,
    )
}

fn run_verification_with_runner<F>(
    work: super::CandidateRun<'_>,
    scope: &str,
    dir: &Path,
    sha: &str,
    rev: i64,
    mut tests: CandidateTests,
    max_parallel: usize,
    run_step: &F,
) -> Result<VerificationOutcome>
where
    F: Fn(&PlannedStep<'_>, &Path, &Cancellation, &mut FailureEvidence) -> Result<StepOutput> + Sync,
{
    let super::CandidateRun {
        st,
        root,
        session: s,
        attempt: run,
        cancel,
        ..
    } = work;
    tests.environment = project::verification_environment(dir, cancel)?;
    let configuration =
        || st.read_snapshot(|db| Ok(json!(crate::SessionRef::Repository(s).read_agents(db)?)));
    tests.configuration = configuration()?;
    project::check_candidate(dir, sha, cancel)?;
    let command = tests.command.as_deref();
    let (install, suite) = command_parts(command.unwrap_or_default());
    let mut focused: Vec<_> = tests
        .failed_cases
        .iter()
        .filter_map(|name| filter_command(suite, name))
        .collect();
    if !tests.focused_only && !focused.is_empty() {
        st.read_snapshot(|db| {
            let mut history = db.prepare("SELECT json_extract(event,'$.command'),json_extract(event,'$.status') FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')='verification_phase' AND json_extract(event,'$.text')='失败用例复测' AND json_extract(event,'$.candidate')=? AND json_extract(event,'$.suite')=? AND json_extract(event,'$.environment')=? AND json_extract(event,'$.configuration')=? ORDER BY id")?;
            let prior = history.query_map(params![s, sha, command, tests.environment, tests.configuration], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?.collect::<rusqlite::Result<std::collections::HashMap<_,_>>>()?;
            focused.retain(|test| prior.get(&test.label).is_none_or(|status| status != "passed"));
            Ok(())
        })?;
    }
    let quick_mode = !tests.full
        && install.is_none()
        && focused.is_empty()
        && !tests.focused_only;
    let steps = if tests.focused_only || command.is_none() {
        vec![]
    } else if quick_mode {
        quick_suite_steps(suite)
    } else {
        suite_steps(suite)
    };
    let suite_apps: HashSet<_> = steps
        .iter()
        .filter_map(|(_, step)| match step {
            Step::Check(app) => Some(*app),
            _ => None,
        })
        .collect();
    let deferred = st.read_snapshot(|db| {
        typecheck::pending_apps(db, s, sha, &tests.environment, &tests.configuration)
    })?;
    let checks: Vec<_> = deferred
        .iter()
        .map(String::as_str)
        .filter(|app| !suite_apps.contains(app) && dir.join(app).join("nsh.json").is_file())
        .collect();
    if command.is_none() && checks.is_empty() {
        return Ok(VerificationOutcome::Ready(tests));
    }
    let batches = plan_verification_batches(
        dir,
        tests.full,
        quick_mode,
        install,
        &focused,
        steps,
        &checks,
    );
    let needs_repo_lock = batches.iter().any(|batch| match batch {
        ExecutionBatch::Serial(step) => step.lock != StepLock::None,
        ExecutionBatch::Parallel(steps) => steps.iter().any(|step| step.lock != StepLock::None),
    });
    let storage = if needs_repo_lock {
        Some(crate::validation::repo_storage(dir, cancel)?)
    } else {
        None
    };
    let save = |event: Value| st.write(root, |db| log(db, s, None, Some(run), &event));
    let meta = PhaseMetadata {
        sha,
        rev,
        command,
        environment: &tests.environment,
        configuration: &tests.configuration,
    };
    let mut retries = 0usize;
    loop {
        ensure!(!cancel.is_cancelled(), "候选已替换");
        save(
            json!({"kind":"stage","text":format!("正在验证候选：{}",command.unwrap_or("补验子任务类型")),"candidate":sha,"rev":rev,"command":command,
            "complete":tests.complete,"full":tests.full,"focusedOnly":tests.focused_only,"failedCases":tests.failed_cases}),
        )?;
        let temp = tempfile::tempdir()?;
        project::check_candidate(dir, sha, cancel)?;
        let ctx = BatchContext {
            temp_root: temp.path(),
            storage: storage.as_deref(),
            max_parallel,
            save: &save,
            meta: &meta,
            run_step,
        };
        let outcome = execute_batches(&batches, cancel, &ctx)?;
        let RoundOutcome::Failed(StepFailure {
            phase,
            command: failed_command,
            exit_code,
            full_log,
            full_log_chars,
            infra_error,
            evidence,
        }) = outcome
        else {
            project::check_candidate(dir, sha, cancel)?;
            if tests.environment != project::verification_environment(dir, cancel)? {
                let _ = st.write_silent(|db| {
                    record_verification_note_observation(
                        db,
                        s,
                        scope,
                        rev,
                        capsule::ObservationKind::Pitfall,
                        "conflict:env",
                        format!("验证环境冲突 (rev {rev})：验证期间项目声明的环境已改变"),
                    );
                    Ok(())
                });
                bail!("验证期间项目声明的环境已改变");
            }
            if tests.configuration != configuration()? {
                let _ = st.write_silent(|db| {
                    record_verification_note_observation(
                        db,
                        s,
                        scope,
                        rev,
                        capsule::ObservationKind::Pitfall,
                        "conflict:config",
                        format!("验证配置冲突 (rev {rev})：验证期间会话代理配置已改变"),
                    );
                    Ok(())
                });
                bail!("验证期间会话代理配置已改变");
            }
            let mut cache = typecheck::DeclarationCache::new(dir, cancel);
            for &app in checks.iter().chain(&suite_apps) {
                save(
                    json!({"kind":"candidate_typecheck","reportVersion":1,"text":"候选类型检查通过","app":app,"candidate":sha,
                    "environment":tests.environment,"configuration":tests.configuration}),
                )?;
                if let Err(error) = cache.remember(app) {
                    log::warn!("无法缓存 {app} 的类型声明: {error:#}");
                }
            }
            if let Err(err) = st.write_silent(|db| {
                record_verification_passed_observation(
                    db,
                    s,
                    scope,
                    sha,
                    rev,
                    command,
                    tests.full,
                    tests.focused_only,
                    &checks,
                );
                Ok(())
            }) {
                log::warn!("写入验证通过观察条目失败 (session={s}, scope={scope}): {err:#}");
            }
            break;
        };
        let full_raw_error = match exit_code {
            Some(code) => format!("候选验证失败：{failed_command}: 退出码 {code}: {full_log}"),
            None => format!(
                "候选验证失败：{failed_command}: {}",
                infra_error.as_deref().unwrap_or(&full_log)
            ),
        };
        let error_fp = error_fingerprint(&full_raw_error);
        let key_tail_source = if full_log.trim().is_empty() {
            infra_error.as_deref().unwrap_or("")
        } else {
            full_log.as_str()
        };
        let key_tail = crate::prompts::extract_verification_key_tail(
            key_tail_source,
            crate::prompts::VERIFICATION_KEY_TAIL_MAX_CHARS,
        );
        let has_full_log = !full_log.is_empty();
        let effective_full_log_chars = if has_full_log {
            full_log_chars.max(full_log.chars().count())
        } else {
            0
        };
        let compact_diagnostics = crate::prompts::compact_verification_diagnostics_vec(
            &evidence.diagnostics,
            crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS,
            crate::prompts::VERIFICATION_DIAGNOSTICS_TOTAL_CHARS,
        );
        let compact_error = compact_verification_error(
            &failed_command,
            exit_code,
            &key_tail,
            infra_error.as_deref(),
            evidence.cases.first().map(String::as_str),
            &compact_diagnostics,
        );
        let retry_cases = evidence
            .cases
            .iter()
            .chain(
                tests
                    .failed_cases
                    .iter()
                    .filter(|name| !evidence.seen.contains(*name)),
            )
            .collect::<Vec<_>>();
        let mut failure = json!({
            "kind": "verification",
            "scope": scope,
            "candidate": sha,
            "rev": rev,
            "command": command,
            "failedCommand": failed_command,
            "exitCode": exit_code,
            "passed": false,
            "status": "failed",
            "complete": tests.complete,
            "full": tests.full,
            "focusedOnly": tests.focused_only,
            "failedPhase": phase,
            "firstFailedCase": evidence.cases.first(),
            "failedCases": evidence.cases,
            "retryCases": retry_cases,
            "lastObservedState": evidence.last_state,
            "diagnostics": compact_diagnostics,
            "keyTail": key_tail,
            "error": compact_error,
            "fullLogChars": effective_full_log_chars,
            "hasFullLog": has_full_log,
            "errorFingerprint": error_fp,
            "environment": tests.environment,
            "configuration": tests.configuration,
        });
        if has_full_log {
            failure["fullOutputChars"] = json!(effective_full_log_chars);
        }
        let (prior, repair_count, timeline_id) = st.write(root, |db| {
            let r = session(db, s)?;
            ensure!(
                !cancel.is_cancelled() && r["state"] == "building"
                    && r["rev"] == rev && r["candidate_run"].as_str() == run.strip_prefix("build:")
                    && (r["candidate"] == sha || db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM worktrees WHERE id=? AND requirement=? AND dir=? AND base=? AND artifact=?)",
                        params![r["candidate_run"].as_str(), s, dir.to_str(), r["base"].as_str(), sha],
                        |row| row.get::<_, bool>(0),
                    )?),
                "候选已替换"
            );
            let mut history = rows(
                db,
                "SELECT id AS timelineId, event AS 'event:json' FROM timeline WHERE requirement=? AND json_extract(event,'$.scope')=? AND json_extract(event,'$.kind')='verification' ORDER BY id",
                params![s, scope],
            )?;
            for row in &mut history {
                let tid = row["timelineId"].clone();
                if let Some(ev) = row["event"].as_object_mut() {
                    ev.entry("timelineId").or_insert(tid);
                }
            }
            let repairs = scope_repair_count(db, s, scope)?;
            let timeline_id = crate::repo::log_with_output(
                db,
                s,
                None,
                Some(run),
                &failure,
                has_full_log.then_some(full_log.as_str()),
            )?;
            let mut obs_failure = failure.clone();
            obs_failure["timelineId"] = json!(timeline_id);
            record_verification_failure_observation(db, s, scope, rev, &obs_failure);
            Ok((history, repairs, timeline_id))
        })?;
        failure["timelineId"] = json!(timeline_id);
        if has_full_log {
            failure["hasFullOutput"] = json!(true);
        }
        let resolution = match resolve_verification_failure_with_fingerprint(
            &compact_error,
            &full_raw_error,
            Some(&error_fp),
            &prior,
            retries,
            repair_count,
            || {
                save(json!({"kind":"stage","text":"协调员正在判断验证失败原因"}))?;
                let decision = assess_verification_failure(
                    st,
                    root,
                    s,
                    dir,
                    &failure,
                    &prior,
                    cancel,
                    |event| {
                        let _ = save(event);
                    },
                )
                .with_context(|| format!("验证失败分析未完成。\n{compact_error}"))?;
                ensure!(!cancel.is_cancelled(), "候选已替换");
                Ok(decision)
            },
        ) {
            Ok(resolution) => resolution,
            Err(err) => {
                if !cancel.is_cancelled() {
                    let headline = err
                        .to_string()
                        .lines()
                        .next()
                        .map(str::trim)
                        .unwrap_or("")
                        .to_owned();
                    let summary = compact_verification_excerpt(&headline, 240);
                    if !summary.is_empty() {
                        let _ = st.write_silent(|db| {
                            record_verification_note_observation(
                                db,
                                s,
                                scope,
                                rev,
                                capsule::ObservationKind::Pitfall,
                                "blocked",
                                format!("验证中止 (rev {rev})：{summary}"),
                            );
                            Ok(())
                        });
                    }
                }
                return Err(err);
            }
        };
        match resolution {
            FailureResolution::Retry { reason } => {
                retries += 1;
                project::check_candidate(dir, sha, cancel).with_context(|| compact_error)?;
                save(json!({"kind":"stage","text":format!("按原命令重试: {reason}")}))?;
            }
            FailureResolution::Repair { reason } => {
                if !cancel.is_cancelled() {
                    let summary = compact_verification_excerpt(&reason, 260);
                    let _ = st.write_silent(|db| {
                        record_verification_note_observation(
                            db,
                            s,
                            scope,
                            rev,
                            capsule::ObservationKind::OpenItem,
                            "repair",
                            format!("验证触发自动返修 (rev {rev})：{summary}"),
                        );
                        Ok(())
                    });
                }
                return Ok(VerificationOutcome::Repair { failure, reason });
            }
        }
    }
    if tests.focused_only {
        tests.full = false;
        tests.complete = false;
        // The phase labels describe argv; only user and repository commands can be replayed in a shell.
        tests.command = None;
    }
    Ok(VerificationOutcome::Ready(tests))
}

#[cfg(test)]
mod lock_and_parallel_tests {
    use super::{
        CancelBridge, CandidateTests, FailureEvidence, PlannedStep, ResourceKey, Step, StepLock,
        StepOutput, VerificationOutcome, has_typecheck, only_cargo_checks, quick_suite_steps,
        run_verification_with_runner, step_lock, step_resources, suite_steps,
    };
    use super::super::{CandidateRun, log, rows};
    use crate::{
        process::{self, Cancellation, MockAgent},
        state::State,
        validation::{BUILD_LOCK, TYPECHECK_LOCK, repo_storage, wait_for_lock},
    };
    use anyhow::{Context, Result, anyhow};
    use rusqlite::params;
    use serde_json::json;
    use std::{
        collections::HashSet,
        fs,
        path::{Path, PathBuf},
        sync::{
            Arc, Barrier, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    fn setup_fixture(mock: MockAgent) -> Result<(tempfile::TempDir, Arc<State>, PathBuf, String)> {
        let tmp = tempfile::tempdir()?;
        let repo_dir = tmp.path().join("repo");
        fs::create_dir(&repo_dir)?;
        crate::project::git(&repo_dir, &["init", "-b", "main"])?;
        crate::project::git(&repo_dir, &["config", "core.autocrlf", "false"])?;
        crate::project::git(&repo_dir, &["config", "user.name", "Test"])?;
        crate::project::git(&repo_dir, &["config", "user.email", "test@example.com"])?;
        fs::write(repo_dir.join("README.md"), "seed\n")?;
        crate::project::git(&repo_dir, &["add", "."])?;
        crate::project::git(&repo_dir, &["commit", "-m", "seed"])?;
        let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
        let mut st = State::open(&tmp.path().join("state"))?;
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(mock);
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,candidate_run,lead_config)
                 VALUES('s1',?,'goal','main',?,'building',1,?,?,'run1',?)",
                params![
                    root,
                    sha,
                    sha,
                    repo_dir.to_str(),
                    r#"{"provider":"antigravity","model":null,"effort":null}"#
                ],
            )?;
            Ok(())
        })?;
        Ok((tmp, st, repo_dir, sha))
    }

    fn is_lock_held(storage: &Path, name: &str) -> Result<bool> {
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(storage.join(name))?;
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(err)) => Err(err.into()),
        }
    }

    fn ok_output() -> StepOutput {
        StepOutput {
            code: 0,
            passed: true,
            log: String::new(),
            full_log_chars: Some(0),
            diagnostics: vec![],
        }
    }

    #[test]
    fn quick_suite_steps_and_lock_classification_handle_checks_and_tests_flag() {
        assert!(only_cargo_checks("cargo check --tests"));
        assert!(only_cargo_checks(
            "cargo check --tests --manifest-path \"./a/Cargo.toml\" && cargo check --manifest-path \"./b/Cargo.toml\" --tests"
        ));
        assert!(!only_cargo_checks("cargo check --tests && cargo test"));

        let two_checks = "cargo check --tests --manifest-path \"./a/Cargo.toml\" && cargo check --manifest-path \"./b/Cargo.toml\" --tests";
        assert_eq!(suite_steps(two_checks).len(), 1);
        assert!(!has_typecheck(two_checks));
        let quick = quick_suite_steps(two_checks);
        assert_eq!(quick.len(), 2);
        assert_eq!(step_lock(&quick[0].1, false), StepLock::None);
        assert_eq!(step_lock(&quick[1].1, false), StepLock::None);
        assert_eq!(step_lock(&quick[0].1, true), StepLock::Build);

        let mixed =
            "cargo check --tests --manifest-path \"./a/Cargo.toml\" && npm --prefix \"./web\" run typecheck";
        let mixed_quick = quick_suite_steps(mixed);
        assert_eq!(mixed_quick.len(), 2);
        assert_eq!(step_lock(&mixed_quick[0].1, false), StepLock::None);
        assert_eq!(step_lock(&mixed_quick[1].1, false), StepLock::Typecheck);

        let with_nsh =
            "cargo check --tests --manifest-path \"./a/Cargo.toml\" && nsh check --format json \"./web\"";
        assert!(has_typecheck(with_nsh));
        let suite_with_nsh = suite_steps(with_nsh);
        assert_eq!(suite_with_nsh.len(), 2);
        assert_eq!(suite_with_nsh[1].1, Step::Check("web"));
        assert_eq!(step_lock(&suite_with_nsh[1].1, false), StepLock::Typecheck);
        assert_eq!(step_lock(&suite_with_nsh[1].1, true), StepLock::Build);

        let two_tests = "cargo test --manifest-path \"./a/Cargo.toml\" && cargo test --manifest-path \"./b/Cargo.toml\"";
        let kept_serial = quick_suite_steps(two_tests);
        assert_eq!(kept_serial.len(), 1);
        assert_eq!(step_lock(&kept_serial[0].1, false), StepLock::Build);

        let arbitrary = "echo \"cargo check && npm run typecheck\"";
        let arbitrary_steps = quick_suite_steps(arbitrary);
        assert_eq!(arbitrary_steps.len(), 1);
        assert_eq!(step_lock(&arbitrary_steps[0].1, false), StepLock::Build);

        let focused_args = vec!["test".to_owned()];
        assert_eq!(
            step_lock(&Step::Focused("cargo", &focused_args), false),
            StepLock::Build
        );
    }

    #[test]
    fn step_resources_detects_manifest_app_and_nsh_rust_dependencies() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::create_dir_all(dir.join("mobile"))?;
        fs::create_dir_all(dir.join("web"))?;
        fs::write(
            dir.join("nsh.json"),
            serde_json::to_vec(&json!({
                "dependencies": {
                    "workbench-native": { "path": "ext/workbench-native" }
                }
            }))?,
        )?;
        fs::write(
            dir.join("mobile/nsh.json"),
            serde_json::to_vec(&json!({
                "dependencies": {
                    "workbench-mobile-native": { "path": "../ext/workbench-mobile-native" }
                }
            }))?,
        )?;
        fs::write(dir.join("web/nsh.json"), "{}")?;

        assert_eq!(
            step_resources(dir, &Step::Check("")),
            vec![
                ResourceKey::CargoManifest("ext/workbench-native/Cargo.toml".into()),
                ResourceKey::NshApp(String::new()),
            ]
        );
        assert_eq!(
            step_resources(dir, &Step::Check("mobile")),
            vec![
                ResourceKey::CargoManifest("ext/workbench-mobile-native/Cargo.toml".into()),
                ResourceKey::NshApp("mobile".into()),
            ]
        );
        assert_eq!(
            step_resources(dir, &Step::Check("web")),
            vec![ResourceKey::NshApp("web".into())]
        );
        assert_eq!(
            step_resources(
                dir,
                &Step::Shell("cargo check --tests --manifest-path \"./ext/workbench-native/Cargo.toml\"")
            ),
            vec![ResourceKey::CargoManifest(
                "ext/workbench-native/Cargo.toml".into()
            )]
        );
        assert_eq!(
            step_resources(dir, &Step::Shell("cargo check")),
            step_resources(
                dir,
                &Step::Shell("cargo check --manifest-path \"./Cargo.toml\" --tests")
            )
        );
        assert_eq!(
            step_resources(dir, &Step::Shell("npm --prefix \"./web\" run typecheck")),
            step_resources(dir, &Step::Shell("npm --prefix web run typecheck"))
        );
        Ok(())
    }

    #[test]
    fn run_verification_step_level_locking_separates_cargo_typecheck_and_build() -> Result<()> {
        let (_tmp, st, repo_dir, sha) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"unexpected"}).to_string())
        }))?;
        let root = repo_dir.to_string_lossy().into_owned();
        let cancel = Cancellation::default();
        let storage = repo_storage(&repo_dir, &cancel)?;

        // 1. Pure cargo check holds neither build.lock nor typecheck.lock.
        let build_hold = wait_for_lock(&storage, BUILD_LOCK, &cancel)?;
        let typecheck_hold = wait_for_lock(&storage, TYPECHECK_LOCK, &cancel)?;
        let cargo_cmd = "cargo check --tests --manifest-path \"./a/Cargo.toml\" && cargo check --tests --manifest-path \"./b/Cargo.toml\"";
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:cargo-unlocked",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(cargo_cmd.into()), true, false),
            4,
            &|_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                Ok(ok_output())
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        drop(typecheck_hold);

        // 2. Typecheck steps acquire typecheck.lock and do not block on build.lock.
        let saw_typecheck_locked = Arc::new(AtomicBool::new(false));
        let saw_tc = Arc::clone(&saw_typecheck_locked);
        let storage_for_tc = storage.clone();
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:tc-lock",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(
                Some("npm --prefix \"./web\" run typecheck && nsh check --format json \"./mobile\"".into()),
                true,
                false,
            ),
            4,
            &move |_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                if is_lock_held(&storage_for_tc, TYPECHECK_LOCK)? {
                    saw_tc.store(true, Ordering::SeqCst);
                }
                Ok(ok_output())
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        assert!(saw_typecheck_locked.load(Ordering::SeqCst));
        assert!(
            !is_lock_held(&storage, TYPECHECK_LOCK)?,
            "typecheck.lock must be released after verification"
        );

        // 3. Full verification holds build.lock even for cargo check (blocks while build_hold is active).
        let queue_stages_before: i64 = st.read_snapshot(|db| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='stage' AND json_extract(event,'$.text')='等待仓库验证队列'",
                [],
                |row| row.get(0),
            )?)
        })?;
        let full_cancel = Cancellation::default();
        let full_finished = Arc::new(AtomicBool::new(false));
        let full_waiter = {
            let st = Arc::clone(&st);
            let root = root.clone();
            let repo_dir = repo_dir.clone();
            let sha = sha.clone();
            let cancel = full_cancel.clone();
            let full_finished = Arc::clone(&full_finished);
            thread::spawn(move || {
                let res = run_verification_with_runner(
                    CandidateRun {
                        st: &st,
                        root: &root,
                        session: "s1",
                        token: "run1",
                        attempt: "build:run1",
                        cancel: &cancel,
                    },
                    "build:full-lock",
                    &repo_dir,
                    &sha,
                    1,
                    CandidateTests::new(Some("cargo check --tests".into()), true, true),
                    4,
                    &|_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                        Ok(ok_output())
                    },
                );
                full_finished.store(true, Ordering::SeqCst);
                res
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let count: i64 = st.read_snapshot(|db| {
                Ok(db.query_row(
                    "SELECT COUNT(*) FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='stage' AND json_extract(event,'$.text')='等待仓库验证队列'",
                    [],
                    |row| row.get(0),
                )?)
            })?;
            if count > queue_stages_before {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for full verification to enter build.lock queue"
            );
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(20));
        assert!(
            !full_finished.load(Ordering::SeqCst),
            "full verification must remain blocked while build.lock is held"
        );
        full_cancel.cancel();
        let err = full_waiter
            .join()
            .expect("full waiter panicked")
            .err()
            .context("full verification must block on build.lock until cancelled")?;
        assert!(err.to_string().contains("验证已停止"), "{err:#}");
        drop(build_hold);

        // 4. Full verification, install, and focused runs hold build.lock and do not block on typecheck.lock.
        let typecheck_hold = wait_for_lock(&storage, TYPECHECK_LOCK, &cancel)?;
        let observed_phases: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
        let phases_ref = Arc::clone(&observed_phases);
        let storage_for_build = storage.clone();
        let mut install_and_focused =
            CandidateTests::new(Some("npm ci && cargo test".into()), true, false);
        install_and_focused.failed_cases = vec!["my_case".into()];
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:install-focused",
            &repo_dir,
            &sha,
            1,
            install_and_focused,
            4,
            &move |planned: &PlannedStep<'_>,
                   _: &Path,
                   _: &Cancellation,
                   _: &mut FailureEvidence| {
                let held = is_lock_held(&storage_for_build, BUILD_LOCK)?;
                phases_ref
                    .lock()
                    .expect("observed phases lock poisoned")
                    .push((planned.phase.to_owned(), held));
                Ok(ok_output())
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        assert_eq!(
            *observed_phases.lock().expect("observed phases lock poisoned"),
            vec![
                ("依赖安装".to_owned(), true),
                ("失败用例复测".to_owned(), true),
                ("模块检查".to_owned(), true),
            ]
        );
        assert!(!is_lock_held(&storage, BUILD_LOCK)?);
        drop(typecheck_hold);
        Ok(())
    }

    #[test]
    fn run_verification_quick_checks_run_in_parallel_bounded_and_isolated() -> Result<()> {
        let (_tmp, st, repo_dir, _) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"unexpected"}).to_string())
        }))?;
        fs::create_dir_all(repo_dir.join("mobile"))?;
        fs::write(repo_dir.join("mobile/nsh.json"), "{}")?;
        crate::project::git(&repo_dir, &["add", "mobile/nsh.json"])?;
        crate::project::git(&repo_dir, &["commit", "-m", "add mobile app"])?;
        let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET base=?, candidate=? WHERE id='s1'",
                params![sha, sha],
            )?;
            Ok(())
        })?;

        let cancel = Cancellation::default();
        let storage = repo_storage(&repo_dir, &cancel)?;
        let barrier = Arc::new(Barrier::new(2));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let state_dirs: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));

        let cmd = "cargo check --tests --manifest-path \"./a/Cargo.toml\" && cargo check --tests --manifest-path \"./b/Cargo.toml\" && npm --prefix \"./web\" run typecheck && nsh check --format json \"./mobile\"";
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:parallel-bounded",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(cmd.into()), true, false),
            2,
            &{
                let barrier = Arc::clone(&barrier);
                let in_flight = Arc::clone(&in_flight);
                let peak = Arc::clone(&peak);
                let state_dirs = Arc::clone(&state_dirs);
                move |planned: &PlannedStep<'_>,
                      state_dir: &Path,
                      _: &Cancellation,
                      _: &mut FailureEvidence| {
                    let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(active, Ordering::SeqCst);
                    assert!(
                        state_dir.is_dir(),
                        "isolated WORKBENCH_STATE dir must exist"
                    );
                    state_dirs
                        .lock()
                        .expect("state dirs lock poisoned")
                        .insert(state_dir.to_path_buf());
                    if planned.command.starts_with("cargo check") {
                        barrier.wait();
                    } else {
                        thread::sleep(Duration::from_millis(15));
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    Ok(ok_output())
                }
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        assert_eq!(
            state_dirs.lock().expect("state dirs lock poisoned").len(),
            4
        );

        let phases = st.read_snapshot(|db| {
            rows(
                db,
                "SELECT event AS 'event:json' FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='verification_phase' ORDER BY id",
                [],
            )
        })?;
        assert_eq!(phases.len(), 4);
        assert!(phases.iter().all(|row| row["event"]["status"] == "passed"));

        // Independent typecheck steps in the same batch share typecheck.lock and run concurrently.
        let tc_barrier = Arc::new(Barrier::new(2));
        let storage_ref = storage.clone();
        let tc_outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:parallel-tc",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(
                Some("npm --prefix \"./a\" run typecheck && npm --prefix \"./b\" run typecheck".into()),
                true,
                false,
            ),
            2,
            &move |_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                assert!(is_lock_held(&storage_ref, TYPECHECK_LOCK)?);
                tc_barrier.wait();
                Ok(ok_output())
            },
        )?;
        assert!(matches!(tc_outcome, VerificationOutcome::Ready(_)));
        assert!(!is_lock_held(&storage, TYPECHECK_LOCK)?);
        Ok(())
    }

    #[test]
    fn run_verification_serializes_conflicting_resources_within_parallel_batch() -> Result<()> {
        let (_tmp, st, repo_dir, _) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"unexpected"}).to_string())
        }))?;
        fs::create_dir_all(repo_dir.join("web"))?;
        fs::write(
            repo_dir.join("nsh.json"),
            serde_json::to_vec(&json!({
                "dependencies": {
                    "workbench-native": { "path": "ext/workbench-native" }
                }
            }))?,
        )?;
        fs::write(repo_dir.join("web/nsh.json"), "{}")?;
        crate::project::git(&repo_dir, &["add", "nsh.json", "web/nsh.json"])?;
        crate::project::git(&repo_dir, &["commit", "-m", "add nsh apps"])?;
        let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET base=?, candidate=? WHERE id='s1'",
                params![sha, sha],
            )?;
            Ok(())
        })?;

        let cancel = Cancellation::default();
        let overlap_barrier = Arc::new(Barrier::new(2));
        let native_active = Arc::new(AtomicUsize::new(0));
        let native_peak = Arc::new(AtomicUsize::new(0));

        let cmd = "cargo check --tests --manifest-path \"./ext/workbench-native/Cargo.toml\" && nsh check --format json && nsh check --format json \"./web\"";
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:resource-stagger",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(cmd.into()), true, false),
            4,
            &{
                let overlap_barrier = Arc::clone(&overlap_barrier);
                let native_active = Arc::clone(&native_active);
                let native_peak = Arc::clone(&native_peak);
                move |planned: &PlannedStep<'_>,
                      _: &Path,
                      _: &Cancellation,
                      _: &mut FailureEvidence| {
                    let touches_native = matches!(planned.step, Step::Check(""))
                        || planned.command.contains("ext/workbench-native/Cargo.toml");
                    if touches_native {
                        let cur = native_active.fetch_add(1, Ordering::SeqCst) + 1;
                        native_peak.fetch_max(cur, Ordering::SeqCst);
                    }
                    if planned.command.contains("ext/workbench-native/Cargo.toml")
                        || matches!(planned.step, Step::Check("web"))
                    {
                        overlap_barrier.wait();
                    } else {
                        thread::sleep(Duration::from_millis(15));
                    }
                    if touches_native {
                        native_active.fetch_sub(1, Ordering::SeqCst);
                    }
                    Ok(ok_output())
                }
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        assert_eq!(
            native_peak.load(Ordering::SeqCst),
            1,
            "root nsh check and cargo check on its rust dependency must not overlap"
        );

        let dup_active = Arc::new(AtomicUsize::new(0));
        let dup_peak = Arc::new(AtomicUsize::new(0));
        let dup_cmd =
            "cargo check --manifest-path \"./a/Cargo.toml\" && cargo check --tests --manifest-path \"a/Cargo.toml\"";
        let dup_outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:same-manifest",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(dup_cmd.into()), true, false),
            2,
            &{
                let dup_active = Arc::clone(&dup_active);
                let dup_peak = Arc::clone(&dup_peak);
                move |_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                    let cur = dup_active.fetch_add(1, Ordering::SeqCst) + 1;
                    dup_peak.fetch_max(cur, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(15));
                    dup_active.fetch_sub(1, Ordering::SeqCst);
                    Ok(ok_output())
                }
            },
        )?;
        assert!(matches!(dup_outcome, VerificationOutcome::Ready(_)));
        assert_eq!(
            dup_peak.load(Ordering::SeqCst),
            1,
            "cargo check commands targeting the same manifest must serialize"
        );
        Ok(())
    }

    #[test]
    fn run_verification_parallel_fast_fail_cancels_siblings_and_returns_first_real_error()
    -> Result<()> {
        let (_tmp, st, repo_dir, sha) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"编译失败"}).to_string())
        }))?;
        let root = repo_dir.to_string_lossy().into_owned();
        let parent_cancel = Cancellation::default();
        let started = Arc::new(Barrier::new(2));
        let sibling_cancelled = Arc::new(AtomicBool::new(false));

        let cmd = "cargo check --tests --manifest-path \"./fast-fail/Cargo.toml\" && cargo check --tests --manifest-path \"./slow-sibling/Cargo.toml\"";
        let err = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &parent_cancel,
            },
            "build:fast-fail",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(cmd.into()), true, false),
            2,
            &{
                let started = Arc::clone(&started);
                let sibling_cancelled = Arc::clone(&sibling_cancelled);
                move |planned: &PlannedStep<'_>,
                      _: &Path,
                      step_cancel: &Cancellation,
                      evidence: &mut FailureEvidence| {
                    started.wait();
                    if planned.command.contains("fast-fail") {
                        evidence.observe("test broken_case ... FAILED");
                        Ok(StepOutput {
                            code: 1,
                            passed: false,
                            log: "real rustc error".into(),
                            full_log_chars: None,
                            diagnostics: vec![],
                        })
                    } else {
                        process::runtime()?.block_on(step_cancel.cancelled());
                        sibling_cancelled.store(true, Ordering::SeqCst);
                        Err(anyhow!("已停止"))
                    }
                }
            },
        )
        .err()
        .context("expected fast-fail verification error")?;

        let msg = format!("{err:#}");
        assert!(msg.contains("real rustc error"), "{msg}");
        assert!(msg.contains("fast-fail"), "{msg}");
        assert!(!msg.contains("slow-sibling"), "{msg}");
        assert!(sibling_cancelled.load(Ordering::SeqCst));
        assert!(
            !parent_cancel.is_cancelled(),
            "child fast-fail must not cancel parent token"
        );

        let failures = st.read_snapshot(|db| {
            rows(
                db,
                "SELECT event AS 'event:json' FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='verification' ORDER BY id",
                [],
            )
        })?;
        assert_eq!(failures.len(), 1);
        assert!(
            failures[0]["event"]["failedCommand"]
                .as_str()
                .is_some_and(|c| c.contains("fast-fail"))
        );
        assert_eq!(failures[0]["event"]["firstFailedCase"], "broken_case");

        let phases = st.read_snapshot(|db| {
            rows(
                db,
                "SELECT event AS 'event:json' FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='verification_phase' ORDER BY id",
                [],
            )
        })?;
        assert_eq!(phases.len(), 2);
        let fast_phase = phases
            .iter()
            .find(|row| {
                row["event"]["command"]
                    .as_str()
                    .is_some_and(|c| c.contains("fast-fail"))
            })
            .context("missing fast-fail verification_phase")?;
        assert_eq!(fast_phase["event"]["status"], "failed");
        assert_eq!(fast_phase["event"]["exit"], 1);
        assert_eq!(fast_phase["event"]["firstFailedCase"], "broken_case");

        let slow_phase = phases
            .iter()
            .find(|row| {
                row["event"]["command"]
                    .as_str()
                    .is_some_and(|c| c.contains("slow-sibling"))
            })
            .context("missing slow-sibling verification_phase")?;
        assert_eq!(slow_phase["event"]["status"], "cancelled");
        assert!(slow_phase["event"]["exit"].is_null());
        Ok(())
    }

    #[test]
    fn cancel_bridge_propagates_parent_cancel_and_aborts_task_on_drop() -> Result<()> {
        let parent = Cancellation::default();
        let fired = Arc::new(AtomicBool::new(false));
        let bridge = CancelBridge::new(&parent, {
            let fired = Arc::clone(&fired);
            move || fired.store(true, Ordering::SeqCst)
        })?;
        let child = bridge.cancel().clone();
        parent.cancel();
        process::runtime()?.block_on(async {
            tokio::time::timeout(Duration::from_secs(1), child.cancelled())
                .await
                .expect("child cancel should fire promptly");
        });
        assert!(fired.load(Ordering::SeqCst));
        drop(bridge);

        let parent2 = Cancellation::default();
        let fired2 = Arc::new(AtomicBool::new(false));
        let bridge2 = CancelBridge::new(&parent2, {
            let fired2 = Arc::clone(&fired2);
            move || fired2.store(true, Ordering::SeqCst)
        })?;
        let child2 = bridge2.cancel().clone();
        drop(bridge2);
        parent2.cancel();
        thread::sleep(Duration::from_millis(25));
        assert!(!child2.is_cancelled());
        assert!(!fired2.load(Ordering::SeqCst));
        Ok(())
    }

    #[test]
    fn run_verification_deferred_checks_run_in_parallel_with_suite_quick_checks() -> Result<()> {
        let (_tmp, st, repo_dir, _) = setup_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"blocked","reason":"unexpected"}).to_string())
        }))?;
        fs::create_dir_all(repo_dir.join("web"))?;
        fs::write(repo_dir.join("web/nsh.json"), "{}")?;
        crate::project::git(&repo_dir, &["add", "web/nsh.json"])?;
        crate::project::git(&repo_dir, &["commit", "-m", "add web app"])?;
        let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET base=?, candidate=? WHERE id='s1'",
                params![sha, sha],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled,current_attempt,artifact)
                 VALUES('t1','s1','k1','{}',0,'artifact_ready',1,'a1','art1')",
                [],
            )?;
            log(
                db,
                "s1",
                Some("t1"),
                Some("a1"),
                &json!({"kind":"task","typecheck":"deferred","app":"web","artifact":"art1"}),
            )?;
            Ok(())
        })?;

        let cancel = Cancellation::default();
        let barrier = Arc::new(Barrier::new(2));
        let seen_phases: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let outcome = run_verification_with_runner(
            CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:deferred-parallel",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(
                Some("cargo check --tests --manifest-path \"./a/Cargo.toml\"".into()),
                true,
                false,
            ),
            2,
            &{
                let barrier = Arc::clone(&barrier);
                let seen_phases = Arc::clone(&seen_phases);
                move |planned: &PlannedStep<'_>,
                      _: &Path,
                      _: &Cancellation,
                      _: &mut FailureEvidence| {
                    seen_phases
                        .lock()
                        .expect("seen phases lock poisoned")
                        .push(planned.phase.to_owned());
                    barrier.wait();
                    Ok(ok_output())
                }
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        let mut phases = seen_phases.lock().expect("seen phases lock poisoned").clone();
        phases.sort();
        assert_eq!(phases, vec!["补验子任务类型", "模块检查"]);

        let tc_events = st.read_snapshot(|db| {
            rows(
                db,
                "SELECT event AS 'event:json' FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='candidate_typecheck' ORDER BY id",
                [],
            )
        })?;
        assert_eq!(tc_events.len(), 1);
        assert_eq!(tc_events[0]["event"]["app"], "web");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_check_requires_successful_exit_and_consistent_report() {
        let check = |code, stdout| {
            typecheck::check_result(
                "web",
                process::CapturedOutput {
                    code,
                    stdout,
                    stderr: "compiler unavailable".into(),
                },
            )
        };
        let mut report = json!({"version":1,"ok":true,"errors":0,"warnings":1,"diagnostics":[
            {"severity":"warning","code":"nsh-unknown-class","file":"../shared/View.tsx","message":"unknown class"}
        ]});
        let warnings = check(0, serde_json::to_vec(&report).unwrap());
        assert!(warnings.passed);
        assert_eq!(warnings.diagnostics[0]["file"], "shared/View.tsx");
        let failed = check(1, serde_json::to_vec(&report).unwrap());
        assert!(!failed.passed && failed.log.contains("compiler unavailable"));
        report["warnings"] = json!(0);
        assert!(!check(0, serde_json::to_vec(&report).unwrap()).passed);
        report["diagnostics"] = json!([]);
        assert!(check(0, serde_json::to_vec(&report).unwrap()).passed);
        report["version"] = json!(2);
        assert!(!check(0, serde_json::to_vec(&report).unwrap()).passed);
        report["version"] = json!(1);
        report["diagnostics"] =
            json!([{"severity":"error","code":"nsh-error","message":"missing tsconfig.json"}]);
        assert!(!check(0, serde_json::to_vec(&report).unwrap()).passed);
        report["ok"] = json!(false);
        report["errors"] = json!(1);
        for exit in [0, 1] {
            let env = check(exit, serde_json::to_vec(&report).unwrap());
            assert!(!env.passed);
            assert_eq!(env.diagnostics[0]["code"], "nsh-error");
            assert!(env.diagnostics[0]["file"].is_null());
            assert!(env.log.contains("missing tsconfig.json"));
        }
        for raw in ["", "progress\n{}", "{}", r#"{"ok":true,"diagnostics":[]}"#] {
            let result = check(0, raw.as_bytes().to_vec());
            assert!(!result.passed && result.log.contains("compiler unavailable"));
        }
    }

    fn setup_verification_fixture(
        mock: crate::process::MockAgent,
    ) -> Result<(
        tempfile::TempDir,
        std::sync::Arc<crate::state::State>,
        std::path::PathBuf,
        String,
    )> {
        let tmp = tempfile::tempdir()?;
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir(&repo_dir)?;
        crate::project::git(&repo_dir, &["init", "-b", "main"])?;
        crate::project::git(&repo_dir, &["config", "core.autocrlf", "false"])?;
        crate::project::git(&repo_dir, &["config", "user.name", "Test"])?;
        crate::project::git(&repo_dir, &["config", "user.email", "test@example.com"])?;
        std::fs::write(repo_dir.join("README.md"), "seed\n")?;
        crate::project::git(&repo_dir, &["add", "."])?;
        crate::project::git(&repo_dir, &["commit", "-m", "seed"])?;
        let sha = crate::project::git(&repo_dir, &["rev-parse", "HEAD"])?;
        let mut st = crate::state::State::open(&tmp.path().join("state"))?;
        std::sync::Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(mock);
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,candidate_run,lead_config)
                 VALUES('s1',?,'goal','main',?,'building',1,?,?,'run1',?)",
                params![
                    root,
                    sha,
                    sha,
                    repo_dir.to_str(),
                    r#"{"provider":"antigravity","model":null,"effort":null}"#
                ],
            )?;
            Ok(())
        })?;
        Ok((tmp, st, repo_dir, sha))
    }

    fn failing_command(msg_path: &Path) -> String {
        #[cfg(windows)]
        {
            format!("type \"{}\" & exit /b 1", msg_path.display())
        }
        #[cfg(not(windows))]
        {
            format!("cat \"{}\"; exit 1", msg_path.display())
        }
    }

    fn pass_if_exists_command(flag_path: &Path) -> String {
        #[cfg(windows)]
        {
            format!("type \"{}\"", flag_path.display())
        }
        #[cfg(not(windows))]
        {
            format!("cat \"{}\"", flag_path.display())
        }
    }

    #[test]
    fn error_fingerprint_strips_dynamic_noise_and_preserves_distinct_failures() {
        let win_a = "\x1b[31m2026-12-20T19:40:43.123456Z ERROR\x1b[0m  thread 'verify' (1234) panicked at D:\\rust\\.worktrees\\agent\\candidate-1111aaaa\\ext\\src\\lib.rs:42:5:\r\n  http://127.0.0.1:54321/api port=54321 pid=10234 state=C:\\Users\\alice\\AppData\\Local\\Temp\\.tmpAbCdEf\\workbench.sqlite\n  finished in 12.5ms (total 0.42s)\t";
        let win_b = "  2026/12/21 08:05:09,456   ERROR thread 'verify' (9876) panicked at D:\\rust\\.worktrees\\agent\\candidate-2222bbbb\\ext\\src\\lib.rs:42:5:\nhttp://127.0.0.1:49152/api   Port 49152 PID: 98765 state=C:\\Users\\alice\\AppData\\Local\\Temp\\.tmpXyZ987\\workbench.sqlite\nfinished in 480 ms (total 1.85 s)";
        let fp_a = normalize_error_fingerprint(win_a);
        let fp_b = normalize_error_fingerprint(win_b);
        assert_eq!(fp_a, fp_b);
        for noise in [
            "\x1b",
            "2026-12-20",
            "54321",
            "10234",
            "12.5ms",
            "0.42s",
            ".tmpAbCdEf",
            "candidate-1111aaaa",
            "  ",
        ] {
            assert!(
                !fp_a.contains(noise),
                "fingerprint should strip {noise:?}: {fp_a}"
            );
        }

        let unix_a = "Sun, 20 Dec 2026 19:40:43 GMT timestamp=1734694843123 ws://[::1]:38123/ws 端口: 38123 进程号 4321 /home/dev/repo/.worktrees/agent/wt-11111111/app.ts /var/folders/ab/cdef12345/T/.tmpAbCdEf/sock 1m 02.3s";
        let unix_b = "19:40:59.500Z ts:1734694999999 ws://[::1]:49999/ws port: 49999 process_id=9999 /home/dev/repo/.worktrees/agent/wt-22222222/app.ts /tmp/.tmpXyZ987/sock 250µs";
        assert_eq!(
            normalize_error_fingerprint(unix_a),
            normalize_error_fingerprint(unix_b)
        );

        assert_ne!(
            normalize_error_fingerprint(
                r"D:\rust\.worktrees\agent\candidate-1111aaaa\src\foo.rs:10: assertion failed"
            ),
            normalize_error_fingerprint(
                r"D:\rust\.worktrees\agent\candidate-2222bbbb\src\bar.rs:10: assertion failed"
            )
        );
        assert_ne!(
            normalize_error_fingerprint("src/lib.rs:10: left: 3, right: 4"),
            normalize_error_fingerprint("src/lib.rs:11: left: 3, right: 4")
        );
        assert_ne!(
            normalize_error_fingerprint("failed to process 3 items"),
            normalize_error_fingerprint("failed to process 5 items")
        );
        assert!(
            normalize_error_fingerprint(r"D:\repo\src\template.rs:10: syntax error")
                .contains("template.rs")
        );
    }

    #[test]
    fn resolve_verification_failure_enforces_duplicate_caps_and_short_circuit() -> Result<()> {
        let prior = vec![json!({
            "event": {
                "kind": "verification",
                "error": "\x1b[31m2026-12-20T10:00:00Z pid=1111 localhost:51000 failed in 15ms at /tmp/.tmpAbCdEf/db\x1b[0m"
            }
        })];
        let mut assess_calls = 0usize;
        let dup = resolve_verification_failure(
            "2026-12-20 10:01:00 PID: 2222 localhost:52000 failed in 250 ms at /tmp/.tmpXyZ987/db",
            &prior,
            0,
            0,
            || {
                assess_calls += 1;
                Ok(FailureDecision {
                    action: FailureAction::Retry,
                    reason: "retry".into(),
                })
            },
        );
        assert!(dup.unwrap_err().to_string().contains("原命令再次出现相同失败"));
        assert_eq!(assess_calls, 0);

        let allowed_retry = resolve_verification_failure(
            "distinct failure 1",
            &prior,
            MAX_VERIFY_RETRIES - 1,
            0,
            || {
                assess_calls += 1;
                Ok(FailureDecision {
                    action: FailureAction::Retry,
                    reason: "transient".into(),
                })
            },
        )?;
        assert_eq!(
            allowed_retry,
            FailureResolution::Retry {
                reason: "transient".into()
            }
        );
        assert_eq!(assess_calls, 1);

        let retry_capped = resolve_verification_failure(
            "distinct failure 2",
            &prior,
            MAX_VERIFY_RETRIES,
            0,
            || {
                assess_calls += 1;
                Ok(FailureDecision {
                    action: FailureAction::Retry,
                    reason: "retry again".into(),
                })
            },
        );
        assert!(
            retry_capped
                .unwrap_err()
                .to_string()
                .contains("单轮验证重试已达上限")
        );
        assert_eq!(assess_calls, 2);

        let repair_allowed_when_retry_capped = resolve_verification_failure(
            "distinct failure 3",
            &prior,
            MAX_VERIFY_RETRIES,
            MAX_VERIFY_REPAIRS - 1,
            || {
                assess_calls += 1;
                Ok(FailureDecision {
                    action: FailureAction::Repair,
                    reason: "fix code".into(),
                })
            },
        )?;
        assert_eq!(
            repair_allowed_when_retry_capped,
            FailureResolution::Repair {
                reason: "fix code".into()
            }
        );
        assert_eq!(assess_calls, 3);

        let repair_capped = resolve_verification_failure(
            "distinct failure 4",
            &prior,
            0,
            MAX_VERIFY_REPAIRS,
            || {
                assess_calls += 1;
                Ok(FailureDecision {
                    action: FailureAction::Repair,
                    reason: "repair again".into(),
                })
            },
        );
        assert!(
            repair_capped
                .unwrap_err()
                .to_string()
                .contains("同 scope 自动返修已达上限")
        );
        assert_eq!(assess_calls, 4);

        let short_circuit = resolve_verification_failure(
            "distinct failure 5",
            &prior,
            MAX_VERIFY_RETRIES,
            MAX_VERIFY_REPAIRS,
            || {
                assess_calls += 1;
                Ok(FailureDecision {
                    action: FailureAction::Blocked,
                    reason: "should not run".into(),
                })
            },
        );
        assert!(short_circuit.unwrap_err().to_string().contains("均已耗尽"));
        assert_eq!(assess_calls, 4);
        Ok(())
    }

    #[test]
    fn dispatch_verification_repair_propagates_scope_and_enforces_scope_cap() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let st = crate::state::State::open(tmp.path())?;
        st.write("root", |db| {
            db.execute("INSERT INTO projects(root) VALUES('root')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,rev)
                 VALUES('s1','root','goal','main','base','building',1)",
                [],
            )?;
            let scope_a = "build:scope-a";
            for expected_count in 1..=MAX_VERIFY_REPAIRS {
                let failure = json!({
                    "kind": "verification",
                    "scope": scope_a,
                    "candidate": format!("sha-{expected_count}"),
                    "rev": expected_count as i64,
                    "command": "cargo test",
                    "complete": true,
                    "full": false,
                    "error": format!("failure {expected_count}"),
                });
                super::super::dispatch_verification_repair(
                    db,
                    "s1",
                    &failure,
                    format!("修复 {expected_count}"),
                )?;
                assert_eq!(scope_repair_count(db, "s1", scope_a)?, expected_count);
                let rev = session(db, "s1")?["rev"]
                    .as_i64()
                    .context("missing rev")?;
                assert_eq!(rev, (expected_count + 1) as i64);
                let repair = rows(
                    db,
                    "SELECT t.artifact,e.event AS 'event:json' FROM timeline e JOIN tasks t ON t.id=e.task
                     WHERE e.requirement=? AND t.enabled=1 AND json_extract(e.event,'$.kind')='verification_repair' AND json_extract(e.event,'$.rev')=? ORDER BY e.id",
                    params!["s1", rev],
                )?
                .pop()
                .context("missing verification_repair row")?;
                assert_eq!(repair["event"]["scope"], scope_a);
            }
            let over_cap = super::super::dispatch_verification_repair(
                db,
                "s1",
                &json!({
                    "kind": "verification",
                    "scope": scope_a,
                    "candidate": "sha-over",
                    "rev": (MAX_VERIFY_REPAIRS + 1) as i64,
                    "command": "cargo test",
                    "error": "failure over cap",
                }),
                "超限返修".into(),
            );
            assert!(
                over_cap
                    .unwrap_err()
                    .to_string()
                    .contains("同 scope 自动返修已达上限")
            );
            assert_eq!(scope_repair_count(db, "s1", scope_a)?, MAX_VERIFY_REPAIRS);

            let scope_b = "build:scope-b";
            assert_eq!(scope_repair_count(db, "s1", scope_b)?, 0);
            super::super::dispatch_verification_repair(
                db,
                "s1",
                &json!({
                    "kind": "verification",
                    "scope": scope_b,
                    "candidate": "sha-b",
                    "rev": (MAX_VERIFY_REPAIRS + 1) as i64,
                    "command": "cargo test",
                    "error": "failure b",
                }),
                "新 scope 返修".into(),
            )?;
            assert_eq!(scope_repair_count(db, "s1", scope_b)?, 1);
            assert_eq!(scope_repair_count(db, "s1", scope_a)?, MAX_VERIFY_REPAIRS);
            Ok(())
        })
    }

    #[test]
    fn run_verification_aborts_on_normalized_duplicate_failure() -> Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let msg_holder: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
            Arc::new(std::sync::Mutex::new(None));
        let mock_calls = calls.clone();
        let mock_msg = msg_holder.clone();
        let (tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(move |_, _, _| {
            mock_calls.fetch_add(1, Ordering::SeqCst);
            let path = mock_msg
                .lock()
                .expect("msg path lock poisoned")
                .clone()
                .expect("msg path set");
            std::fs::write(
                path,
                "2026-12-20 19:40:49 PID: 2222 127.0.0.1:50002 failed in 340 ms at D:\\rust\\.worktrees\\agent\\candidate-22222222\\src\\lib.rs:9 state=/tmp/.tmpXyZ987/db\n",
            )?;
            Ok(json!({"action":"retry","reason":"偶发波动"}).to_string())
        }))?;
        let msg_path = tmp.path().join("dup.txt");
        std::fs::write(
            &msg_path,
            "\x1b[31m2026-12-20T19:40:43.123Z pid=1111 127.0.0.1:50001 failed in 12ms at D:\\rust\\.worktrees\\agent\\candidate-11111111\\src\\lib.rs:9 state=/tmp/.tmpAbCdEf/db\x1b[0m\n",
        )?;
        *msg_holder.lock().expect("msg path lock poisoned") = Some(msg_path.clone());

        let root = repo_dir.to_string_lossy().into_owned();
        let cancel = Cancellation::default();
        let run = super::super::CandidateRun {
            st: &st,
            root: &root,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        };
        let err = run_verification(
            run,
            "build:scope-dup",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(failing_command(&msg_path)), true, false),
        )
        .err()
        .context("expected duplicate failure abort")?;
        assert!(err.to_string().contains("原命令再次出现相同失败"), "{err:#}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn run_verification_enforces_single_round_retry_cap() -> Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let msg_holder: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
            Arc::new(std::sync::Mutex::new(None));
        let mock_calls = calls.clone();
        let mock_msg = msg_holder.clone();
        let (tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(move |_, _, _| {
            let n = mock_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let path = mock_msg
                .lock()
                .expect("msg path lock poisoned")
                .clone()
                .expect("msg path set");
            std::fs::write(path, format!("distinct failure {n}\n"))?;
            Ok(json!({"action":"retry","reason":"继续重试"}).to_string())
        }))?;
        let msg_path = tmp.path().join("retry.txt");
        std::fs::write(&msg_path, "distinct failure 0\n")?;
        *msg_holder.lock().expect("msg path lock poisoned") = Some(msg_path.clone());

        let root = repo_dir.to_string_lossy().into_owned();
        let cancel = Cancellation::default();
        let run = super::super::CandidateRun {
            st: &st,
            root: &root,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        };
        let err = run_verification(
            run,
            "build:scope-retry",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(failing_command(&msg_path)), true, false),
        )
        .err()
        .context("expected retry cap error")?;
        assert!(err.to_string().contains("单轮验证重试已达上限"), "{err:#}");
        assert_eq!(calls.load(Ordering::SeqCst), MAX_VERIFY_RETRIES + 1);
        Ok(())
    }

    #[test]
    fn run_verification_enforces_scope_repair_cap_and_short_circuits_when_both_exhausted()
    -> Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let calls = Arc::new(AtomicUsize::new(0));
        let mock_calls = calls.clone();
        let (tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(move |_, _, _| {
            mock_calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"action":"repair","reason":"再次返修"}).to_string())
        }))?;
        let root = repo_dir.to_string_lossy().into_owned();
        st.write(&root, |db| {
            for i in 1..=MAX_VERIFY_REPAIRS {
                log(
                    db,
                    "s1",
                    None,
                    None,
                    &json!({"kind":"verification_repair","rev":i as i64,"scope":"build:scope-rep"}),
                )?;
            }
            Ok(())
        })?;
        let msg_path = tmp.path().join("repair.txt");
        std::fs::write(&msg_path, "distinct repair failure\n")?;
        let cancel = Cancellation::default();
        let run = super::super::CandidateRun {
            st: &st,
            root: &root,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        };
        let err = run_verification(
            run,
            "build:scope-rep",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(failing_command(&msg_path)), true, false),
        )
        .err()
        .context("expected repair cap error")?;
        assert!(err.to_string().contains("同 scope 自动返修已达上限"), "{err:#}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let both_calls = Arc::new(AtomicUsize::new(0));
        let msg_holder: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
            Arc::new(std::sync::Mutex::new(None));
        let mock_both_calls = both_calls.clone();
        let mock_both_msg = msg_holder.clone();
        let (tmp2, st2, repo_dir2, sha2) = setup_verification_fixture(Box::new(move |_, _, _| {
            let n = mock_both_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let path = mock_both_msg
                .lock()
                .expect("msg path lock poisoned")
                .clone()
                .expect("msg path set");
            std::fs::write(path, format!("distinct exhaust {n}\n"))?;
            Ok(json!({"action":"retry","reason":"继续重试"}).to_string())
        }))?;
        let root2 = repo_dir2.to_string_lossy().into_owned();
        st2.write(&root2, |db| {
            for i in 1..=MAX_VERIFY_REPAIRS {
                log(
                    db,
                    "s1",
                    None,
                    None,
                    &json!({"kind":"verification_repair","rev":i as i64,"scope":"build:scope-both"}),
                )?;
            }
            Ok(())
        })?;
        let msg_path2 = tmp2.path().join("both.txt");
        std::fs::write(&msg_path2, "distinct exhaust 0\n")?;
        *msg_holder.lock().expect("msg path lock poisoned") = Some(msg_path2.clone());
        let run2 = super::super::CandidateRun {
            st: &st2,
            root: &root2,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        };
        let err2 = run_verification(
            run2,
            "build:scope-both",
            &repo_dir2,
            &sha2,
            1,
            CandidateTests::new(Some(failing_command(&msg_path2)), true, false),
        )
        .err()
        .context("expected combined exhaustion short-circuit error")?;
        assert!(err2.to_string().contains("均已耗尽"), "{err2:#}");
        assert_eq!(both_calls.load(Ordering::SeqCst), MAX_VERIFY_RETRIES);
        Ok(())
    }

    #[test]
    fn run_verification_allows_retry_and_repair_within_caps() -> Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let retry_calls = Arc::new(AtomicUsize::new(0));
        let flag_holder: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> =
            Arc::new(std::sync::Mutex::new(None));
        let mock_retry_calls = retry_calls.clone();
        let mock_flag = flag_holder.clone();
        let (tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(move |_, _, _| {
            mock_retry_calls.fetch_add(1, Ordering::SeqCst);
            let path = mock_flag
                .lock()
                .expect("flag path lock poisoned")
                .clone()
                .expect("flag path set");
            std::fs::write(path, "ok\n")?;
            Ok(json!({"action":"retry","reason":"文件尚未就绪"}).to_string())
        }))?;
        let flag_path = tmp.path().join("ready.txt");
        *flag_holder.lock().expect("flag path lock poisoned") = Some(flag_path.clone());
        let root = repo_dir.to_string_lossy().into_owned();
        let cancel = Cancellation::default();
        let run = super::super::CandidateRun {
            st: &st,
            root: &root,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        };
        let outcome = run_verification(
            run,
            "build:scope-pass",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some(pass_if_exists_command(&flag_path)), true, false),
        )?;
        match outcome {
            VerificationOutcome::Ready(tests) => assert!(tests.passed()),
            VerificationOutcome::Repair { .. } => bail!("expected Ready after retry"),
        }
        assert_eq!(retry_calls.load(Ordering::SeqCst), 1);

        let (tmp2, st2, repo_dir2, sha2) = setup_verification_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"repair","reason":"修复失败用例"}).to_string())
        }))?;
        let root2 = repo_dir2.to_string_lossy().into_owned();
        st2.write(&root2, |db| {
            for i in 1..MAX_VERIFY_REPAIRS {
                log(
                    db,
                    "s1",
                    None,
                    None,
                    &json!({"kind":"verification_repair","rev":i as i64,"scope":"build:scope-ok"}),
                )?;
            }
            for i in 1..=5 {
                log(
                    db,
                    "s1",
                    None,
                    None,
                    &json!({"kind":"verification_repair","rev":(10 + i) as i64,"scope":"build:scope-other"}),
                )?;
            }
            Ok(())
        })?;
        let msg_path2 = tmp2.path().join("fixable.txt");
        std::fs::write(&msg_path2, "fixable failure\n")?;
        let run2 = super::super::CandidateRun {
            st: &st2,
            root: &root2,
            session: "s1",
            token: "run1",
            attempt: "build:run1",
            cancel: &cancel,
        };
        let outcome2 = run_verification(
            run2,
            "build:scope-ok",
            &repo_dir2,
            &sha2,
            1,
            CandidateTests::new(Some(failing_command(&msg_path2)), true, false),
        )?;
        match outcome2 {
            VerificationOutcome::Repair { failure, reason } => {
                assert_eq!(failure["scope"], "build:scope-ok");
                assert_eq!(reason, "修复失败用例");
            }
            VerificationOutcome::Ready(_) => bail!("expected Repair within cap"),
        }
        Ok(())
    }

    #[test]
    fn only_cargo_checks_accepts_tests_flag_and_rejects_non_check_commands() {
        for command in [
            "cargo check",
            "cargo check --tests",
            r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml""#,
            r#"cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#,
            r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml" --tests"#,
            r#"cargo check --tests && cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#,
            r#"cargo check --tests --manifest-path "./crates/a/Cargo.toml" && cargo check --manifest-path "./crates/b/Cargo.toml" --tests"#,
        ] {
            assert!(only_cargo_checks(command), "should accept: {command}");
        }
        for command in [
            "",
            "cargo test",
            r#"cargo test --manifest-path "./ext/workbench-native/Cargo.toml""#,
            "cargo build",
            "cargo build --tests",
            "cargo check --tests && cargo test",
            "cargo check --tests && cargo build",
            r#"cargo check --tests && nsh check --format json "./web""#,
        ] {
            assert!(!only_cargo_checks(command), "should reject: {command}");
        }
    }

    #[test]
    fn suite_steps_splits_nsh_check_and_cargo_check_tests_commands() {
        let subcrate = r#"nsh check --format json "./web" && cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#;
        let steps = suite_steps(subcrate);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].0, r#"nsh check --format json "./web""#);
        assert!(matches!(steps[0].1, Step::Check("web")));
        assert_eq!(
            steps[1].0,
            r#"cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#
        );
        assert!(matches!(
            steps[1].1,
            Step::Shell(
                r#"cargo check --tests --manifest-path "./ext/workbench-native/Cargo.toml""#
            )
        ));
        assert!(has_typecheck(subcrate));

        let root_crate = "cargo check --tests && nsh check --format json";
        let steps = suite_steps(root_crate);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].0, "cargo check --tests");
        assert!(matches!(steps[0].1, Step::Shell("cargo check --tests")));
        assert_eq!(steps[1].0, "nsh check --format json");
        assert!(matches!(steps[1].1, Step::Check("")));
        assert!(has_typecheck(root_crate));

        let trailing_tests = r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml" --tests && nsh check --format json "./desktop""#;
        let steps = suite_steps(trailing_tests);
        assert_eq!(steps.len(), 2);
        assert_eq!(
            steps[0].0,
            r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml" --tests"#
        );
        assert!(matches!(
            steps[0].1,
            Step::Shell(
                r#"cargo check --manifest-path "./ext/workbench-native/Cargo.toml" --tests"#
            )
        ));
        assert_eq!(steps[1].0, r#"nsh check --format json "./desktop""#);
        assert!(matches!(steps[1].1, Step::Check("desktop")));
        assert!(has_typecheck(trailing_tests));
    }

    #[test]
    fn verification_hooks_record_pass_fail_dedup_repair_and_never_block() -> Result<()> {
        let (_tmp, st, repo_dir, sha) = setup_verification_fixture(Box::new(|_, _, _| {
            Ok(json!({"action":"repair","reason":"修复边界断言并补齐空值处理"}).to_string())
        }))?;
        let root = repo_dir.to_string_lossy().into_owned();
        let cancel = Cancellation::default();

        // 1. Passing verification records Progress observation and deduplicates on same (scope, rev).
        for _ in 0..2 {
            let outcome = run_verification_with_runner(
                super::super::CandidateRun {
                    st: &st,
                    root: &root,
                    session: "s1",
                    token: "run1",
                    attempt: "build:run1",
                    cancel: &cancel,
                },
                "build:obs-pass",
                &repo_dir,
                &sha,
                1,
                CandidateTests::new(Some("cargo check --tests".into()), true, true),
                2,
                &|_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                    Ok(StepOutput {
                        code: 0,
                        passed: true,
                        log: String::new(),
                        full_log_chars: None,
                        diagnostics: vec![],
                    })
                },
            )?;
            assert!(matches!(outcome, VerificationOutcome::Ready(_)));
        }
        let pass_obs = st.read_snapshot(|db| capsule::load_active_observations(db, "s1"))?;
        assert_eq!(pass_obs.len(), 1);
        assert_eq!(pass_obs[0].kind, capsule::ObservationKind::Progress);
        assert_eq!(pass_obs[0].priority, capsule::ObservationPriority::High);
        assert_eq!(
            pass_obs[0].source_type,
            capsule::ObservationSourceType::Verification
        );
        assert_eq!(
            pass_obs[0].source_ref.as_deref(),
            Some("verify:build:obs-pass:rev1:passed")
        );
        assert!(pass_obs[0].content.contains("全量验证通过"));

        // 2. Failing verification records Pitfall + Repair OpenItem, and duplicate normalized error deduplicates.
        let outcome = run_verification_with_runner(
            super::super::CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:obs-fail",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some("cargo check --tests".into()), true, false),
            2,
            &|_: &PlannedStep<'_>,
              _: &Path,
              _: &Cancellation,
              evidence: &mut FailureEvidence| {
                evidence.observe("test capsule::tests::watermark_remap ... FAILED");
                Ok(StepOutput {
                    code: 1,
                    passed: false,
                    log: "2026-12-20T10:00:00Z pid=1111 assertion failed at src/handoff.rs:42"
                        .into(),
                    full_log_chars: None,
                    diagnostics: vec![],
                })
            },
        )?;
        assert!(matches!(outcome, VerificationOutcome::Repair { .. }));

        // Re-recording an equivalent failure with different timestamp/pid deduplicates idempotently.
        st.write_silent(|db| {
            record_verification_failure_observation(
                db,
                "s1",
                "build:obs-fail",
                1,
                &json!({
                    "failedPhase": "模块检查",
                    "failedCommand": "cargo check --tests",
                    "firstFailedCase": "capsule::tests::watermark_remap",
                    "error": "候选验证失败：cargo check --tests: 退出码 1: 2026-12-21 12:34:56 PID: 9999 assertion failed at src/handoff.rs:42",
                }),
            );
            Ok(())
        })?;

        let all_obs = st.read_snapshot(|db| capsule::load_active_observations(db, "s1"))?;
        assert_eq!(all_obs.len(), 3);
        let fail_obs = all_obs
            .iter()
            .find(|o| {
                o.source_ref
                    .as_deref()
                    .is_some_and(|r| r.starts_with("verify:build:obs-fail:rev1:failed:"))
            })
            .context("missing verification failure observation")?;
        assert_eq!(fail_obs.kind, capsule::ObservationKind::Pitfall);
        assert!(fail_obs.content.contains("capsule::tests::watermark_remap"));

        let repair_obs = all_obs
            .iter()
            .find(|o| o.source_ref.as_deref() == Some("verify:build:obs-fail:rev1:repair"))
            .context("missing verification repair observation")?;
        assert_eq!(repair_obs.kind, capsule::ObservationKind::OpenItem);
        assert!(repair_obs.content.contains("修复边界断言并补齐空值处理"));

        // 3. Simulated DB failure on session_observations must not block verification pass.
        st.write_silent(|db| {
            db.execute_batch(
                "CREATE TRIGGER fail_verify_obs BEFORE INSERT ON session_observations
                 BEGIN
                     SELECT RAISE(ABORT, 'simulated verification observation failure');
                 END;",
            )?;
            Ok(())
        })?;
        let resilient = run_verification_with_runner(
            super::super::CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:obs-resilient",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some("cargo check --tests".into()), true, false),
            2,
            &|_: &PlannedStep<'_>, _: &Path, _: &Cancellation, _: &mut FailureEvidence| {
                Ok(StepOutput {
                    code: 0,
                    passed: true,
                    log: String::new(),
                    full_log_chars: None,
                    diagnostics: vec![],
                })
            },
        )?;
        assert!(matches!(resilient, VerificationOutcome::Ready(_)));
        Ok(())
    }

    #[test]
    fn verification_failure_offloads_full_log_to_timeline_outputs_fts_and_preserves_metadata()
    -> Result<()> {
        let captured_prompt: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let saw_board_mcp = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tmp, mut st, repo_dir, sha) = setup_verification_fixture(Box::new(|_, _, _| {
            unreachable!("mock_session takes precedence")
        }))?;
        {
            let captured_prompt = Arc::clone(&captured_prompt);
            let saw_board_mcp = Arc::clone(&saw_board_mcp);
            let agent = &mut Arc::get_mut(&mut st).expect("unique state").agent;
            agent.mock = None;
            agent.mock_session = Some(Box::new(
                move |_cfg, invocation, session, board_mcp, _control, _cancel, _emit| {
                    assert!(matches!(session, process::AgentSession::Ephemeral));
                    saw_board_mcp.store(board_mcp.is_some(), std::sync::atomic::Ordering::SeqCst);
                    *captured_prompt.lock().expect("prompt lock") =
                        Some(invocation.prompt.to_owned());
                    Ok(json!({"action": "repair", "reason": "修复认证过期校验"}).to_string())
                },
            ));
        }
        let _keep_tmp = tmp;
        let root = repo_dir.to_string_lossy().into_owned();
        let cancel = Cancellation::default();

        let middle_token = "MIDDLE_STACK_SECRET_TOKEN_9942 中文栈帧";
        let full_log = format!(
            "HEAD_START_LINE\n{}\n{middle_token}\n{}\nTAIL_ASSERTION_LINE: expected token valid",
            "a".repeat(30_000),
            "b".repeat(30_000)
        );
        let raw_diags: Vec<Value> = (0..12)
            .map(|i| {
                json!({
                    "severity": if i < 2 { "warning" } else { "error" },
                    "file": format!("src/auth_{i}.rs"),
                    "line": i + 1,
                    "code": format!("E{i:04}"),
                    "message": format!("diag {i}: {}", "详细报错".repeat(80)),
                })
            })
            .collect();

        let outcome = run_verification_with_runner(
            super::super::CandidateRun {
                st: &st,
                root: &root,
                session: "s1",
                token: "run1",
                attempt: "build:run1",
                cancel: &cancel,
            },
            "build:offload-1",
            &repo_dir,
            &sha,
            1,
            CandidateTests::new(Some("cargo test --lib".into()), true, false),
            2,
            &{
                let full_log = full_log.clone();
                let raw_diags = raw_diags.clone();
                move |_: &PlannedStep<'_>,
                      _: &Path,
                      _: &Cancellation,
                      evidence: &mut FailureEvidence| {
                    evidence.observe("test auth::tests::token_expiry ... FAILED");
                    evidence.observe("last observed state: waiting_for_ack");
                    Ok(StepOutput {
                        code: 101,
                        passed: false,
                        log: full_log.clone(),
                        full_log_chars: Some(700_000),
                        diagnostics: raw_diags.clone(),
                    })
                }
            },
        )?;

        assert!(saw_board_mcp.load(std::sync::atomic::Ordering::SeqCst));
        let VerificationOutcome::Repair { failure, reason } = outcome else {
            bail!("expected Repair outcome");
        };
        assert_eq!(reason, "修复认证过期校验");

        let timeline_id = failure["timelineId"]
            .as_i64()
            .context("missing timelineId on failure")?;
        assert!(timeline_id > 0);
        assert_eq!(failure["exitCode"], 101);
        assert_eq!(failure["firstFailedCase"], "auth::tests::token_expiry");
        assert_eq!(failure["lastObservedState"], "waiting_for_ack");
        assert_eq!(failure["hasFullLog"], true);
        assert_eq!(failure["fullLogChars"], 700_000);
        assert_eq!(failure["fullOutputChars"], 700_000);
        assert_eq!(failure["hasFullOutput"], true);
        assert_eq!(
            failure["errorFingerprint"].as_str().map(str::len),
            Some(64)
        );
        let key_tail = failure["keyTail"].as_str().context("missing keyTail")?;
        assert!(key_tail.chars().count() <= crate::prompts::VERIFICATION_KEY_TAIL_MAX_CHARS);
        assert!(key_tail.contains("TAIL_ASSERTION_LINE: expected token valid"));
        assert!(!key_tail.contains(middle_token));

        let prompt = captured_prompt
            .lock()
            .expect("prompt lock")
            .clone()
            .context("missing assessor prompt")?;
        assert!(prompt.contains(&format!(
            "context_read(source=\"timeline\", id=\"{timeline_id}\")"
        )));
        assert!(prompt.contains("context_search(sources=[\"verification\"])"));
        assert!(!prompt.contains(middle_token));

        st.read_snapshot(|db| {
            let stored_event_raw: String = db.query_row(
                "SELECT event FROM timeline WHERE id=?1",
                [timeline_id],
                |r| r.get(0),
            )?;
            assert!(!stored_event_raw.contains(middle_token));
            let stored_event: Value = serde_json::from_str(&stored_event_raw)?;
            assert_eq!(stored_event["hasFullOutput"], true);
            assert_eq!(stored_event["fullOutputChars"], 700_000);
            assert_eq!(stored_event["hasFullLog"], true);
            assert_eq!(stored_event["fullLogChars"], 700_000);
            let stored_diags = stored_event["diagnostics"]
                .as_array()
                .context("missing diagnostics")?;
            assert!(stored_diags.len() <= crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS);
            assert_eq!(stored_diags[0]["severity"], "error");

            let stored_output: String = db.query_row(
                "SELECT content FROM timeline_outputs WHERE timeline_id=?1",
                [timeline_id],
                |r| r.get(0),
            )?;
            assert_eq!(stored_output, full_log);

            let scope = crate::repo::context_recall::RecallScope {
                root: &root,
                requirement: "s1",
            };
            let search_res = crate::repo::context_recall::search(
                db,
                scope,
                &crate::repo::context_recall::ContextSearchQuery {
                    query: "MIDDLE_STACK_SECRET_TOKEN_9942".into(),
                    scope: crate::repo::context_recall::RecallSearchScope::Session,
                    sources: vec![crate::repo::context_recall::RecallSearchSource::Verification],
                    limit: Some(5),
                    before_id: None,
                    after_id: None,
                },
            )?;
            assert!(search_res.used_fts);
            assert_eq!(search_res.hits.len(), 1);
            assert_eq!(
                search_res.hits[0].source,
                crate::repo::context_recall::RecallItemSource::Timeline
            );
            assert_eq!(search_res.hits[0].id, timeline_id.to_string());
            assert!(search_res.hits[0].snippet.contains(middle_token));

            let mut offset = 0usize;
            let mut full_recalled = String::new();
            loop {
                let page = crate::repo::context_recall::read_item(
                    db,
                    scope,
                    &crate::repo::context_recall::ContextReadRequest {
                        source: crate::repo::context_recall::RecallItemSource::Timeline,
                        id: Some(timeline_id.to_string()),
                        session_id: None,
                        offset_chars: offset,
                        max_chars: Some(crate::repo::context_recall::MAX_READ_MAX_CHARS),
                    },
                )?;
                full_recalled.push_str(&page.content);
                match page.next_offset {
                    Some(next) => offset = next,
                    None => break,
                }
            }
            assert!(full_recalled.contains(middle_token));
            assert!(full_recalled.contains("TAIL_ASSERTION_LINE: expected token valid"));
            Ok(())
        })
    }

    #[test]
    fn duplicate_failure_prioritizes_error_fingerprint_and_falls_back_for_legacy_rows() {
        let err_a = format!(
            "候选验证失败：cargo test: 退出码 101: 2026-12-20T10:00:00Z pid=1111 {}\nUNIQUE_MID_A\nSAME_TAIL_END",
            "x".repeat(4_000)
        );
        let err_a_noisy = format!(
            "候选验证失败：cargo test: 退出码 101: 2026-12-21 11:22:33 PID: 9999 {}\nUNIQUE_MID_A\nSAME_TAIL_END",
            "x".repeat(4_000)
        );
        let err_b = format!(
            "候选验证失败：cargo test: 退出码 101: 2026-12-21 11:22:33 PID: 9999 {}\nUNIQUE_MID_B\nSAME_TAIL_END",
            "x".repeat(4_000)
        );
        let fp_a = error_fingerprint(&err_a);
        let fp_a_noisy = error_fingerprint(&err_a_noisy);
        let fp_b = error_fingerprint(&err_b);
        assert_eq!(fp_a, fp_a_noisy);
        assert_ne!(fp_a, fp_b);

        // Structured prior row with compact error (same tail) + full-log errorFingerprint.
        let structured_prior = vec![json!({
            "timelineId": 10,
            "event": {
                "kind": "verification",
                "error": "候选验证失败：cargo test: 退出码 101: SAME_TAIL_END",
                "errorFingerprint": fp_a,
            }
        })];
        assert!(has_duplicate_failure(
            &structured_prior,
            &err_a_noisy,
            Some(&fp_a_noisy),
        ));
        assert!(!has_duplicate_failure(
            &structured_prior,
            &err_b,
            Some(&fp_b),
        ));

        // Legacy prior row without errorFingerprint still deduplicates via normalized error.
        let legacy_prior = vec![json!({
            "timelineId": 5,
            "event": {
                "kind": "verification",
                "error": err_a,
            }
        })];
        assert!(has_duplicate_failure(
            &legacy_prior,
            &err_a_noisy,
            Some(&fp_a_noisy),
        ));
        assert!(!has_duplicate_failure(
            &legacy_prior,
            &err_b,
            Some(&fp_b),
        ));
    }

    #[test]
    fn typecheck_check_result_preserves_full_log_above_40k_and_compacts_diagnostics() {
        let mut diagnostics = Vec::new();
        for i in 0..25 {
            let marker = if i == 12 {
                "MID_TS_ERR_7788"
            } else {
                "regular_ts_error"
            };
            diagnostics.push(json!({
                "severity": if i == 0 { "warning" } else { "error" },
                "code": format!("TS23{:02}", i),
                "file": format!("src/file_{i}.ts"),
                "line": i + 1,
                "column": 3,
                "message": format!("{marker}: {}", "type mismatch detail ".repeat(110)),
            }));
        }
        let report = json!({
            "version": 1,
            "ok": false,
            "errors": 24,
            "warnings": 1,
            "diagnostics": diagnostics,
        });
        let result = typecheck::check_result(
            "web",
            process::CapturedOutput {
                code: 1,
                stdout: serde_json::to_vec(&report).unwrap(),
                stderr: String::new(),
            },
        );
        assert!(!result.passed);
        assert!(result.log.chars().count() > 40_960);
        assert_eq!(result.full_log_chars, Some(result.log.chars().count()));
        assert!(result.log.contains("MID_TS_ERR_7788"));
        assert!(result.diagnostics.len() <= crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS);
        assert_eq!(result.diagnostics[0]["severity"], "error");
        let diag_total_chars: usize = result
            .diagnostics
            .iter()
            .map(|d| d.to_string().chars().count())
            .sum();
        assert!(diag_total_chars <= crate::prompts::VERIFICATION_DIAGNOSTICS_TOTAL_CHARS);
    }
}
