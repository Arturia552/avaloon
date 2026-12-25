use crate::repo::capsule;
use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::HashSet, sync::LazyLock};

pub(super) fn strip_ansi(line: &str) -> Cow<'_, str> {
    static ANSI: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap());
    if line.contains('\x1b') {
        ANSI.replace_all(line, "")
    } else {
        Cow::Borrowed(line)
    }
}

#[derive(Clone, Default)]
pub(super) struct FailureEvidence {
    pub(super) diagnostics: Vec<Value>,
    pub(super) cases: Vec<String>,
    pub(super) seen: HashSet<String>,
    pub(super) last_state: Option<String>,
    pub(super) observed_chars: usize,
}

impl FailureEvidence {
    pub(super) fn record_case(&mut self, name: &str) {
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

    pub(super) fn observe_state(&mut self, line: &str) {
        let clean = strip_ansi(line);
        self.observe_clean_state(clean.trim());
    }

    pub(super) fn observe(&mut self, line: &str) {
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

pub(in crate::repo) fn normalize_error_fingerprint(raw: &str) -> String {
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

pub(in crate::repo) fn error_fingerprint(raw: &str) -> String {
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

pub(super) fn has_duplicate_failure(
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

pub(super) fn compact_verification_error(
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

pub(super) fn compact_verification_excerpt(raw: &str, max_chars: usize) -> String {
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

pub(super) fn record_verification_failure_observation(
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
pub(super) fn record_verification_passed_observation(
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

pub(super) fn record_verification_note_observation(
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
