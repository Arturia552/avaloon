use super::nsh_report::is_controlled_nsh_test;
use serde_json::Value;
use std::{collections::BTreeSet, fs, path::Path, sync::LazyLock};

pub(super) fn safe_filter(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_control)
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
pub(super) fn command_parts(command: &str) -> (Option<&str>, &str) {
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

pub(super) fn only_cargo_checks(command: &str) -> bool {
    !command.trim().is_empty() && command.split("&&").all(is_cargo_check_command)
}

fn is_plain_arg_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '@' | ':' | '=' | '-')
}

pub(super) fn split_plain_args(cmd: &str) -> Option<Vec<&str>> {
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

pub(super) fn normalize_rel_path(base: &str, rel: &str) -> String {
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
        && crate::repo::safe_test_path(app)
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
pub(super) enum StepLock {
    None,
    Typecheck,
    Build,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum ResourceKey {
    CargoManifest(String),
    NshApp(String),
    NpmProject(String),
}

pub(super) fn step_lock(step: &Step<'_>, full: bool) -> StepLock {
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
        regex::Regex::new(
            r#"^(?:(?:nsh|cargo|npm)(?: +(?:[\w./-]+|"[\w ./-]+"))+|pytest(?: +(?:[\w./-]+|"[\w ./-]+"))*)$"#,
        )
        .expect("valid plain step regex")
    });
    PLAIN.is_match(cmd) || is_cargo_check_command(cmd) || npm_typecheck_dir(cmd).is_some()
}

pub(super) fn quick_suite_steps(suite: &str) -> Vec<(&str, Step<'_>)> {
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

pub(super) fn step_resources(dir: &Path, step: &Step<'_>) -> Vec<ResourceKey> {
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

pub(super) struct FilteredTest {
    pub(super) label: String,
    pub(super) program: String,
    pub(super) args: Vec<String>,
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
                if !crate::repo::safe_changed_base(next) {
                    return false;
                }
                i += 2;
                continue;
            }
        } else if let Some(base) = arg.strip_prefix("--changed=") {
            if has_target_or_changed || !crate::repo::safe_changed_base(base) {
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

pub(super) fn filter_command(suite: &str, name: &str) -> Option<FilteredTest> {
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
