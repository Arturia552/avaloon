use super::{
    COMMAND_ERROR_TAIL_CHARS, MAX_CAPTURED_COMMAND_OUTPUT_CHARS, bound_command_output,
    command_error_tail,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::borrow::Cow;

const OUTPUT_TRUNCATED_MARKER: &str = "\n...[已截断]...\n";

/// Streaming bounded buffer for incremental command output deltas.
///
/// Preserves all characters verbatim up to `max_chars`; once exceeded, retains
/// head and tail segments with a truncation marker in amortized O(1) time.
pub(super) struct CommandOutputBuffer {
    max_chars: usize,
    head_limit: usize,
    tail_limit: usize,
    head: String,
    head_chars: usize,
    tail: String,
    tail_chars: usize,
    truncated: bool,
}

impl Default for CommandOutputBuffer {
    fn default() -> Self {
        Self::new(MAX_CAPTURED_COMMAND_OUTPUT_CHARS)
    }
}

impl CommandOutputBuffer {
    pub(super) fn new(max_chars: usize) -> Self {
        let head_limit = if max_chars == 0 {
            0
        } else {
            (max_chars * 2 / 5).max(1)
        };
        let tail_limit = max_chars.saturating_sub(head_limit);
        Self {
            max_chars,
            head_limit,
            tail_limit,
            head: String::new(),
            head_chars: 0,
            tail: String::new(),
            tail_chars: 0,
            truncated: false,
        }
    }

    pub(super) fn push_str(&mut self, mut delta: &str) {
        if delta.is_empty() {
            return;
        }
        if self.max_chars == 0 {
            self.truncated = true;
            return;
        }
        if self.head_chars < self.head_limit {
            let need = self.head_limit - self.head_chars;
            match delta.char_indices().nth(need) {
                Some((byte_idx, _)) => {
                    self.head.push_str(&delta[..byte_idx]);
                    self.head_chars = self.head_limit;
                    delta = &delta[byte_idx..];
                }
                None => {
                    self.head.push_str(delta);
                    self.head_chars += delta.chars().count();
                    return;
                }
            }
        }
        if delta.is_empty() {
            return;
        }
        if self.tail_limit == 0 {
            self.truncated = true;
            return;
        }
        let delta_chars = delta.chars().count();
        if delta_chars >= self.tail_limit {
            if !self.tail.is_empty() || delta_chars > self.tail_limit {
                self.truncated = true;
            }
            let suffix = crate::prompts::take_suffix_chars(delta, self.tail_limit);
            self.tail.clear();
            self.tail.push_str(suffix);
            self.tail_chars = self.tail_limit;
            return;
        }
        self.tail.push_str(delta);
        self.tail_chars += delta_chars;
        if self.tail_chars > self.tail_limit {
            self.truncated = true;
            let compact_threshold = self.tail_limit + (self.tail_limit / 4).max(1024);
            if self.tail_chars >= compact_threshold {
                let drop_chars = self.tail_chars - self.tail_limit;
                if let Some((byte_idx, _)) = self.tail.char_indices().nth(drop_chars) {
                    self.tail.drain(..byte_idx);
                    self.tail_chars = self.tail_limit;
                }
            }
        }
    }

    pub(super) fn render(&self) -> String {
        if self.max_chars == 0 || (self.head.is_empty() && self.tail.is_empty()) {
            return String::new();
        }
        if !self.truncated {
            let mut out = String::with_capacity(self.head.len() + self.tail.len());
            out.push_str(&self.head);
            out.push_str(&self.tail);
            return out;
        }
        let marker_chars = OUTPUT_TRUNCATED_MARKER.chars().count();
        if self.max_chars <= marker_chars + 1 {
            let mut combined = String::with_capacity(self.head.len() + self.tail.len());
            combined.push_str(&self.head);
            combined.push_str(&self.tail);
            return crate::prompts::truncate_chars_counted(&combined, self.max_chars)
                .0
                .into_owned();
        }
        let budget = self.max_chars - marker_chars;
        let keep_head = (budget * 2 / 5).max(1).min(self.head_chars);
        let keep_tail = (budget - keep_head).min(self.tail_chars);
        let head_slice = match self.head.char_indices().nth(keep_head) {
            Some((byte_idx, _)) => &self.head[..byte_idx],
            None => &self.head,
        };
        let tail_slice = crate::prompts::take_suffix_chars(&self.tail, keep_tail);
        let mut out = String::with_capacity(
            head_slice.len() + OUTPUT_TRUNCATED_MARKER.len() + tail_slice.len(),
        );
        out.push_str(head_slice);
        out.push_str(OUTPUT_TRUNCATED_MARKER);
        out.push_str(tail_slice);
        out
    }

    pub(super) fn into_string(mut self) -> String {
        if !self.truncated {
            if self.tail.is_empty() {
                return self.head;
            }
            self.head.push_str(&self.tail);
            return self.head;
        }
        self.render()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CommandOutcome {
    Success,
    NoMatch,
    Cancelled,
    Declined,
    Failed,
}

impl CommandOutcome {
    pub(super) fn from_status(status: &str) -> Option<Self> {
        match status {
            "completed" => Some(Self::Success),
            "failed" => Some(Self::Failed),
            "cancelled" | "canceled" | "interrupted" => Some(Self::Cancelled),
            "declined" | "rejected" | "denied" => Some(Self::Declined),
            _ => None,
        }
    }

    pub(super) fn exit(self, code: Option<i64>) -> i64 {
        code.filter(|&n| n != 0)
            .unwrap_or(i64::from(self != Self::Success))
    }
}

pub(super) struct CommandEvent<'a> {
    pub command: &'a str,
    pub status: Option<&'a str>,
    pub code: Option<i64>,
    pub error: Option<&'a str>,
    pub output: Option<&'a str>,
    pub full_output: Option<&'a str>,
}

fn combine_inline_outputs<'a>(
    output: Option<&'a str>,
    error: Option<&'a str>,
) -> Option<Cow<'a, str>> {
    match (output, error) {
        (Some(out), None) => Some(Cow::Borrowed(out)),
        (None, Some(err)) => Some(Cow::Borrowed(err)),
        (Some(out), Some(err)) if out == err => Some(Cow::Borrowed(out)),
        (Some(out), Some(err)) => Some(Cow::Owned(format!("{out}\n{err}"))),
        (None, None) => None,
    }
}

impl CommandEvent<'_> {
    pub(super) fn progress(
        self,
        op: &str,
        duration: Option<u64>,
        outcome: Option<CommandOutcome>,
    ) -> Value {
        use CommandOutcome::*;
        let mut event = json!({
            "kind":"command","op":op,"command":self.command,"duration":duration,"exit":null
        });
        if let Some(status) = self.status {
            event["rawStatus"] = json!(status);
        }
        if let Some(code) = self.code {
            event["rawExitCode"] = json!(code);
        }
        let error = self.error.map(str::trim).filter(|s| !s.is_empty());
        if let Some(error) = error {
            event["error"] = json!(command_error_tail(error));
        }
        let output = self.output.map(str::trim).filter(|s| !s.is_empty());
        if let Some(output) = output {
            event["output"] = json!(command_error_tail(output));
        }
        let full_candidate = self
            .full_output
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Cow::Borrowed)
            .or_else(|| combine_inline_outputs(output, error));
        if let Some(full) = full_candidate {
            let (bounded, chars) = bound_command_output(&full);
            if chars > COMMAND_ERROR_TAIL_CHARS {
                event["_fullOutput"] = json!(bounded.as_ref());
                event["fullOutputChars"] = json!(chars);
            }
        }
        if let Some(outcome) = outcome {
            let outcome = match outcome {
                Declined | Cancelled => outcome,
                _ if error.is_some() => Failed,
                _ if self.code == Some(1) && is_rg_search(self.command) => NoMatch,
                _ if self.code.is_some_and(|code| code != 0) => Failed,
                _ => outcome,
            };
            event["exit"] = json!(outcome.exit(self.code));
            event["outcome"] = json!(outcome);
        }
        event
    }
}

// Only accept complete literal words. Ambiguous shell syntax keeps the normal failure result.
fn word(input: &str) -> Option<(&str, &str)> {
    let first = input.chars().next()?;
    let (value, rest) = if matches!(first, '"' | '\'') {
        let (value, rest) = input[1..].split_once(first)?;
        if (!rest.is_empty() && !rest.starts_with([' ', '\t'])) || value.ends_with('\\') {
            return None;
        }
        (value, rest)
    } else {
        let (value, rest) = input.split_once([' ', '\t']).unwrap_or((input, ""));
        if value.contains(['|', '&', ';', '<', '>', '(', ')', '"', '\'', '#', '^']) {
            return None;
        }
        (value, rest)
    };
    Some((value, rest.trim_start_matches([' ', '\t'])))
}

fn program_and_args(command: &str) -> Option<(String, &str)> {
    let (program, args) = word(command.trim())?;
    if program.contains(['=', '$', '%', '*', '?', '|', '&', ';', '<', '>']) {
        return None;
    }
    let name = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    Some((name, args))
}

fn rg_args(command: &str) -> Option<&str> {
    if command.contains(['\r', '\n', '\x60']) || command.contains("$(") || command.contains("${") {
        return None;
    }
    let (name, mut args) = program_and_args(command)?;
    let shell = name.strip_suffix(".exe").unwrap_or(&name);
    if shell == "rg" {
        return Some(args);
    }
    loop {
        let (flag, rest) = word(args)?;
        args = rest;
        match (shell, flag.to_ascii_lowercase().as_str()) {
            ("pwsh" | "powershell", "-noprofile" | "-nologo" | "-noninteractive") => continue,
            ("cmd", "/d" | "/s") => continue,
            ("sh" | "bash" | "zsh", "-lc" | "-c")
            | ("pwsh" | "powershell", "-command" | "-c")
            | ("cmd", "/c") => break,
            _ => return None,
        }
    }
    let script = if args.starts_with(['"', '\'']) {
        let (script, "") = word(args)? else {
            return None;
        };
        script
    } else if matches!(shell, "pwsh" | "powershell" | "cmd") {
        args
    } else {
        return None;
    };
    if shell == "cmd" && script.contains(['\'', '%', '^']) {
        return None;
    }
    let (name, args) = program_and_args(script)?;
    matches!(name.as_str(), "rg" | "rg.exe").then_some(args)
}

fn is_rg_search(command: &str) -> bool {
    let Some(mut args) = rg_args(command) else {
        return false;
    };
    let mut search = false;
    while !args.is_empty() {
        let Some((arg, rest)) = word(args) else {
            return false;
        };
        match arg {
            "--files" | "--type-list" | "--help" | "-h" | "--version" | "-V"
            | "--pcre2-version" | "--generate" => return false,
            _ if !arg.starts_with('-') => search = true,
            _ => {}
        }
        args = rest;
    }
    search
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_output_buffer_preserves_verbatim_up_to_limit_and_caps_overflow() {
        let mut exact = CommandOutputBuffer::new(64);
        let payload = "头".repeat(20) + &"中".repeat(24) + &"尾".repeat(20);
        assert_eq!(payload.chars().count(), 64);
        for ch in payload.chars() {
            let mut buf = [0u8; 4];
            exact.push_str(ch.encode_utf8(&mut buf));
        }
        assert_eq!(exact.render(), payload);
        assert_eq!(exact.into_string(), payload);

        let mut overflow = CommandOutputBuffer::new(80);
        overflow.push_str("HEAD_START_");
        for _ in 0..40 {
            overflow.push_str("middle_chunk_");
        }
        overflow.push_str("_TAIL_END");
        let rendered = overflow.into_string();
        assert!(rendered.starts_with("HEAD_START_"));
        assert!(rendered.contains(OUTPUT_TRUNCATED_MARKER));
        assert!(rendered.ends_with("_TAIL_END"));
        assert_eq!(rendered.chars().count(), 80);
    }

    #[test]
    fn command_event_progress_attaches_full_output_only_over_tail_limit() {
        let exact_600 = "x".repeat(COMMAND_ERROR_TAIL_CHARS);
        let short_event = CommandEvent {
            command: "echo short",
            status: Some("completed"),
            code: Some(0),
            error: None,
            output: Some(&exact_600),
            full_output: None,
        }
        .progress("op-short", Some(5), Some(CommandOutcome::Success));
        assert_eq!(short_event["output"].as_str(), Some(exact_600.as_str()));
        assert!(short_event.get("_fullOutput").is_none());
        assert!(short_event.get("fullOutputChars").is_none());

        let over_600 = format!("HEAD_{}_TAIL", "m".repeat(COMMAND_ERROR_TAIL_CHARS + 50));
        let long_event = CommandEvent {
            command: "echo long",
            status: Some("completed"),
            code: Some(0),
            error: None,
            output: Some(&over_600),
            full_output: None,
        }
        .progress("op-long", Some(12), Some(CommandOutcome::Success));
        assert_eq!(
            long_event["output"].as_str(),
            Some(command_error_tail(&over_600))
        );
        assert_eq!(long_event["_fullOutput"].as_str(), Some(over_600.as_str()));
        assert_eq!(
            long_event["fullOutputChars"].as_u64(),
            Some(over_600.chars().count() as u64)
        );
    }
}
