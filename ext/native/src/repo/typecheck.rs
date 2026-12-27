use super::field;
use crate::{
    process::{self, Cancellation},
    project, validation,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) fn projects(dir: &Path, changes: &[Value]) -> Result<BTreeSet<String>> {
    let mut apps = BTreeSet::new();
    for change in changes {
        let path = Path::new(field(change, "path")?);
        let new_app = path.file_name().is_some_and(|name| name == "nsh.json")
            && dir.join(path).is_file()
            && dir.join(path).with_file_name("tsconfig.json").is_file();
        if !new_app && !path.extension().is_some_and(|e| e == "ts" || e == "tsx") {
            continue;
        }
        if let Some(parent) = path
            .ancestors()
            .skip(1)
            .find(|p| dir.join(p).join("nsh.json").is_file())
        {
            let app = parent
                .to_str()
                .context("应用路径编码无效")?
                .replace('\\', "/");
            apps.insert(app);
        }
    }
    Ok(apps)
}

pub(super) fn check_label(app: &str) -> String {
    if app.is_empty() {
        "nsh check --format json".into()
    } else {
        let path = format!("./{app}");
        format!("nsh check --format json {path:?}")
    }
}

pub(super) fn check_command(app: &str) -> Command {
    let mut cmd = Command::new(validation::executable("nsh").unwrap_or_else(|| "nsh".into()));
    cmd.args(["check", "--format", "json"]);
    if !app.is_empty() {
        cmd.arg(format!("./{app}"));
    }
    cmd
}

#[derive(Deserialize)]
struct Report {
    version: u32,
    ok: bool,
    errors: usize,
    warnings: usize,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Severity {
    Error,
    Warning,
}

#[derive(Deserialize, Serialize)]
struct Diagnostic {
    file: Option<String>,
    line: Option<std::num::NonZeroUsize>,
    column: Option<std::num::NonZeroUsize>,
    code: String,
    severity: Severity,
    source: Option<String>,
    message: String,
}

fn repo_file(app: &str, file: &str) -> String {
    let file = file.replace('\\', "/");
    if file.starts_with('/') || file.as_bytes().get(1) == Some(&b':') {
        return file;
    }
    let mut parts = Vec::new();
    for part in app.split('/').chain(file.split('/')) {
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

pub(super) fn check_result(
    app: &str,
    output: process::CapturedOutput,
) -> super::verification::StepOutput {
    let process::CapturedOutput {
        code,
        stdout,
        stderr,
    } = output;
    let mut result = super::verification::StepOutput {
        code,
        passed: false,
        log: String::new(),
        full_log_chars: None,
        diagnostics: vec![],
    };
    let report = serde_json::from_slice::<Report>(&stdout)
        .context("无法解析 JSON")
        .and_then(|report| {
            ensure!(report.version == 1, "不支持报告版本 {}", report.version);
            Ok(report)
        });
    let mut report = match report {
        Ok(report) => report,
        Err(error) => {
            let text = String::from_utf8_lossy(&stdout);
            let raw = format!("error: NSH 类型检查报告无效 ({error:#})\n{stderr}\n{text}");
            let trimmed = raw.trim_end();
            result.full_log_chars = Some(trimmed.chars().count());
            result.log = crate::prompts::truncate_verification_log(
                trimmed,
                crate::repo::timeline::MAX_TIMELINE_OUTPUT_CHARS,
            );
            return result;
        }
    };
    let errors = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let valid = report.errors == errors
        && report.warnings == report.diagnostics.len() - errors
        && report.ok == (errors == 0)
        && report.diagnostics.iter().all(|d| {
            !d.code.trim().is_empty()
                && !d.message.trim().is_empty()
                && d.file.as_ref().is_none_or(|file| !file.trim().is_empty())
                && (d.column.is_none() || d.line.is_some())
                && (d.line.is_none() || d.file.is_some())
        });
    result.passed = code == 0 && valid && report.ok;
    if !valid {
        result.log.push_str("error: NSH 类型检查报告内容不一致\n");
    }
    if code != 0 && errors == 0 {
        result
            .log
            .push_str(&format!("error: NSH 类型检查异常退出\n{stderr}\n"));
    }

    // NSH emits manifest warnings first. Reserve the bounded repair context for errors.
    report
        .diagnostics
        .sort_by_key(|d| d.severity != Severity::Error);
    let mut remaining = crate::prompts::VERIFICATION_DIAGNOSTICS_TOTAL_CHARS;
    for mut d in report.diagnostics {
        if let Some(file) = &mut d.file {
            *file = repo_file(app, file);
        }
        let mut location = d.file.as_deref().unwrap_or(app).to_owned();
        for pos in [d.line, d.column].into_iter().flatten() {
            location.push_str(&format!(":{pos}"));
        }
        let level = if d.severity == Severity::Error {
            "error"
        } else {
            "warning"
        };
        result
            .log
            .push_str(&format!("{level}: {location} [{}] {}\n", d.code, d.message));
        if remaining > 0
            && result.diagnostics.len() < crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS
        {
            d.message = crate::prompts::truncate_verification_log(
                &d.message,
                crate::prompts::VERIFICATION_DIAGNOSTIC_MESSAGE_MAX_CHARS,
            );
            let mut item = json!(d);
            item["app"] = json!(app);
            let size = item.to_string().chars().count();
            if size <= remaining {
                result.diagnostics.push(item);
                remaining = remaining.saturating_sub(size);
            }
        }
    }
    let trimmed = result.log.trim_end();
    result.full_log_chars = Some(trimmed.chars().count());
    result.log = crate::prompts::truncate_verification_log(
        trimmed,
        crate::repo::timeline::MAX_TIMELINE_OUTPUT_CHARS,
    );
    result
}

// Share declarations across task worktrees. NSH owns each app's local .nsh/tsc.tsbuildinfo.
struct CacheInputs {
    root: PathBuf,
    tree: Sha256,
    environment: Vec<u8>,
}

fn cache_inputs(dir: &Path, cancel: &Cancellation) -> Result<CacheInputs> {
    let mut digest = Sha256::new();
    let inputs = project::git_cancellable(dir, &["ls-tree", "-r", "-z", "HEAD"], cancel)?;
    for entry in inputs.split_terminator('\0') {
        let (_, name) = entry.split_once('\t').context("无效 Git 文件记录")?;
        if !(name.ends_with(".ts") || name.ends_with(".tsx")) || name.ends_with(".d.ts") {
            digest.update(entry);
            digest.update([0]);
        }
    }
    let mut environment = project::verification_environment(dir, cancel)?.into_bytes();
    for key in ["NSH_TSC", "NSH_CACHE"] {
        environment.push(0);
        environment.extend_from_slice(env::var_os(key).unwrap_or_default().as_encoded_bytes());
    }
    if let Some(nsh) = validation::executable("nsh") {
        let info = fs::metadata(&nsh)?;
        environment
            .extend_from_slice(format!("{nsh:?}/{:?}/{}", info.modified()?, info.len()).as_bytes());
    }
    Ok(CacheInputs {
        root: validation::repo_storage(dir, cancel)?.join("types"),
        tree: digest,
        environment,
    })
}

fn copy_types(source: &Path, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let dest = dest.join(entry.file_name());
        let kind = entry.file_type()?;
        ensure!(!kind.is_symlink(), "声明目录包含符号链接");
        if kind.is_dir() {
            copy_types(&entry.path(), &dest)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

pub(super) struct DeclarationCache<'a> {
    dir: &'a Path,
    cancel: &'a Cancellation,
    inputs: Option<CacheInputs>,
}

impl<'a> DeclarationCache<'a> {
    pub(super) fn new(dir: &'a Path, cancel: &'a Cancellation) -> Self {
        Self {
            dir,
            cancel,
            inputs: None,
        }
    }

    fn entry(&mut self, app: &str) -> Result<PathBuf> {
        let inputs = match &self.inputs {
            Some(inputs) => inputs,
            None => self.inputs.insert(cache_inputs(self.dir, self.cancel)?),
        };
        let mut digest = inputs.tree.clone();
        digest.update(app);
        digest.update([0]);
        digest.update(&inputs.environment);
        Ok(inputs.root.join(hex::encode(digest.finalize())))
    }

    pub(super) fn remember(&mut self, app: &str) -> Result<()> {
        let generated = self.dir.join(app).join(".nsh");
        if !generated.join("tsconfig.json").is_file() || !generated.join("types").is_dir() {
            return Ok(());
        }
        let dest = self.entry(app)?;
        let parent = dest.parent().unwrap();
        fs::create_dir_all(parent)?;
        let lock = cache_lock(parent)?;
        lock.lock()?;
        if !dest.is_dir() {
            let tmp = tempfile::tempdir_in(parent)?;
            fs::copy(
                generated.join("tsconfig.json"),
                tmp.path().join("tsconfig.json"),
            )?;
            copy_types(&generated.join("types"), &tmp.path().join("types"))?;
            fs::rename(tmp.path(), &dest)?;
        }
        if let Some(tsc) = nsh_compiler(self.dir) {
            fs::write(
                dest.join("compiler"),
                tsc.to_str().context("编译器路径编码无效")?,
            )?;
        }
        prune(parent, &dest)
    }

    pub(super) fn check(&mut self, app: &str) -> Result<bool> {
        let entry = self.entry(app)?;
        let parent = entry.parent().unwrap();
        if !parent.is_dir() {
            return Ok(false);
        }
        let lock = cache_lock(parent)?;
        lock.lock_shared()?;
        let Ok(tsc) = fs::read_to_string(entry.join("compiler")) else {
            return Ok(false);
        };
        let tsc = PathBuf::from(tsc);
        let tsc = if tsc.components().count() > 1 {
            self.dir.join(tsc)
        } else {
            tsc
        };
        if tsc.is_absolute() && !tsc.is_file() {
            return Ok(false);
        }
        let base = entry.join("tsconfig.json");
        if !base.is_file() {
            return Ok(false);
        }
        let project = self.dir.join(app);
        let config = project.join("tsconfig.json");
        let Some(mut config) = fs::read_to_string(config).ok().and_then(|s| {
            jsonc_parser::parse_to_serde_value(
                s.trim_start_matches('\u{feff}'),
                &Default::default(),
            )
            .ok()
            .flatten()
        }) else {
            return Ok(false);
        };
        if !matches!(
            config["extends"].as_str(),
            Some("./.nsh/tsconfig.json" | ".nsh/tsconfig.json")
        ) {
            return Ok(false);
        }
        config["extends"] = Value::from(base.to_str().context("声明路径编码无效")?);
        let mut file = tempfile::Builder::new()
            .prefix(".workbench-ts-")
            .suffix(".json")
            .tempfile_in(&project)?;
        serde_json::to_writer(&mut file, &config)?;
        file.flush()?;
        let mut tsc = Command::new(tsc);
        tsc.current_dir(&project)
            .args(["--noEmit", "-p"])
            .arg(file.path());
        process::run(tsc, None, self.cancel, None)?.checked()?;
        Ok(true)
    }
}

fn cache_lock(parent: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(parent.join("cache.lock"))
}

fn prune(parent: &Path, keep: &Path) -> Result<()> {
    const MAX_ENTRIES: usize = 16;
    let mut entries = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        if entry.path() != keep
            && entry.file_type()?.is_dir()
            && name
                .to_str()
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            entries.push((entry.metadata()?.modified()?, entry.path()));
        }
    }
    entries.sort_unstable();
    for (_, path) in entries
        .iter()
        .take(entries.len().saturating_sub(MAX_ENTRIES - 1))
    {
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

// Workaround for NSH upstream limitation: NSH exposes no CLI/API to resolve its pinned TypeScript
// compiler, so we probe its internal cache directory immediately after NSH runs. Multiple matching
// installations are ambiguous without an explicit NSH_TSC.
// TODO(longbridge/nsh): replace once NSH provides a stable CLI/env way to locate its pinned tsc.
fn nsh_compiler(dir: &Path) -> Option<PathBuf> {
    if let Some(tsc) = env::var_os("NSH_TSC") {
        return Some(tsc.into());
    }
    let nsh = env::var_os("NSH_CACHE").map(PathBuf::from).or_else(|| {
        let base = match env::consts::OS {
            "windows" => env::var_os("LOCALAPPDATA").map(PathBuf::from),
            "macos" => env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Caches")),
            _ => env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache"))),
        }?;
        Some(base.join("nsh"))
    })?;
    let os = match env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        os => os,
    };
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return None,
    };
    let suffix = format!("-{os}-{arch}");
    let mut installed = fs::read_dir(dir.join(nsh))
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("typescript-") && n.ends_with(&suffix))
        })
        .map(|e| {
            e.path()
                .join(format!("package/lib/tsc{}", env::consts::EXE_SUFFIX))
        })
        .filter(|p| p.is_file());
    let tsc = installed.next()?;
    installed.next().is_none().then_some(tsc)
}

pub(super) fn pending_apps(
    db: &rusqlite::Connection,
    session: &str,
    sha: &str,
    environment: &str,
    configuration: &Value,
) -> Result<Vec<String>> {
    let mut q = db.prepare(
        "SELECT DISTINCT e.event->>'$.app' FROM timeline e
         JOIN tasks t ON t.id=e.task AND e.attempt=t.current_attempt
         WHERE t.requirement=?1 AND t.enabled=1 AND e.event->>'$.typecheck'='deferred'
           AND e.event->>'$.artifact'=t.artifact
           AND e.event->>'$.app' NOT IN (
               SELECT event->>'$.app' FROM timeline
               WHERE requirement=?1 AND event->>'$.kind'='candidate_typecheck'
                 AND event->>'$.reportVersion'=1
                 AND event->>'$.candidate'=?2 AND event->>'$.environment'=?3
                 AND event->'$.configuration'=?4 AND event->>'$.app' IS NOT NULL
           )
         ORDER BY 1",
    )?;
    Ok(q.query_map(
        rusqlite::params![session, sha, environment, configuration],
        |r| r.get(0),
    )?
    .collect::<rusqlite::Result<_>>()?)
}
