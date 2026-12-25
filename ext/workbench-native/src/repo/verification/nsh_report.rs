use super::{
    command::{StepOutput, normalize_rel_path, split_plain_args},
    diagnostics::{FailureEvidence, strip_ansi},
};
use crate::process::{self, Cancellation};
use anyhow::Result;
use serde_json::{Map, Value, json};
use std::{fmt::Write as _, path::Path, process::Command};

const NSH_TEST_LOG_MAX_CHARS: usize = crate::repo::timeline::MAX_TIMELINE_OUTPUT_CHARS;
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

pub(super) fn parse_nsh_test_args(cmd: &str) -> Option<Vec<String>> {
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

pub(super) fn is_controlled_nsh_test(cmd: &str) -> bool {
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

pub(super) fn run_nsh_test_step(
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
        .filter(|base| crate::repo::safe_changed_base(base))
        .and_then(|base| crate::repo::legacy_nsh_test_targets(dir, base, sha, cancel).ok())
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
