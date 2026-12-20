use super::command_error_tail;
use serde::Serialize;
use serde_json::{Value, json};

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
        if let Some(output) = self.output.map(str::trim).filter(|s| !s.is_empty()) {
            event["output"] = json!(command_error_tail(output));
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
