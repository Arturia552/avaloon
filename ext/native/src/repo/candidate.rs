use super::*;
use crate::state::VerificationScope;
use std::collections::BTreeMap;

pub(super) enum CandidateAction {
    Merge,
    Resolve,
    Rebase { head: String },
    Verify,
    Resume,
    PromoteDirect,
}

impl CandidateAction {
    fn uses_existing_candidate(&self) -> bool {
        matches!(self, Self::Verify | Self::Resume | Self::PromoteDirect)
    }

    fn replays_verification(&self) -> bool {
        matches!(self, Self::Verify | Self::Resume)
    }
}

enum CandidateSource {
    Saved(String),
    Restore(String),
    Rebase,
    Tasks(Vec<(String, String)>),
}

/// 候选验证失败后的处理动作：retry 原样重试、repair 派发代码返修、blocked 停止并报告阻塞。
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(super) enum FailureAction {
    Retry,
    Repair,
    Blocked,
}

/// 协调员对候选验证失败的归因与处理决策。
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct FailureDecision {
    /// 针对本次验证失败选择的后续处理动作。
    pub(super) action: FailureAction,
    /// 选择该动作的具体判断理由、返修要求或阻塞说明。
    pub(super) reason: String,
}

pub(super) enum VerificationOutcome {
    Ready(CandidateTests),
    Repair { failure: Value, reason: String },
}

#[expect(
    clippy::too_many_arguments,
    reason = "verification failure assessment binds state, repo root, session, workspace dir, failure payload, prior history, cancellation, and progress callback"
)]
pub(super) fn assess_verification_failure(
    st: &Arc<State>,
    root: &str,
    s: &str,
    attempt: &str,
    dir: &Path,
    failure: &Value,
    prior: &[Value],
    cancel: &Cancellation,
    mut report: impl FnMut(Value) + Send,
) -> Result<FailureDecision> {
    let agents = st.read_snapshot(|db| crate::SessionRef::Repository(s).read_agents(db))?;
    let prompt =
        crate::prompts::verification_failure_prompt(&crate::prompts::VerificationFailurePrompt {
            failure,
            prior,
        });
    let schema_val = schema::<FailureDecision>()?;
    let (board_endpoint, _board_guard) = st.register_board_token(
        crate::board_mcp::BoardTokenSpec::observer(root, s, "verification-assessor")
            .with_limits(st.board_limits()),
    )?;
    let mut capture =
        process::UsageCapture::from_agent_config(&agents.lead).with_purpose("verification_assess");
    let answer_res = process::runtime()?.block_on(st.agent.run_session_with_board_async(
        agents.lead,
        process::Invocation {
            dir,
            system_prompt: None,
            prompt: &prompt,
            schema: Some(&schema_val),
            images: &[],
        },
        process::AgentSession::Ephemeral,
        None,
        Some(&board_endpoint),
        process::CodexPolicy::ReadOnly,
        None,
        None,
        cancel,
        |event| {
            if let Some(event) = capture.observe_raw(event)
                && let Some(cleaned) = sanitize_agent_event(&event)
            {
                report(cleaned);
            }
        },
    ));
    timeline::persist_usage_capture(
        st,
        s,
        attempt,
        &capture,
        answer_res.is_ok(),
        cancel.is_cancelled(),
    );
    let answer = answer_res?;
    let decision: FailureDecision = serde_json::from_str(&answer)?;
    ensure!(
        !decision.reason.trim().is_empty(),
        "协调员未说明验证失败原因"
    );
    Ok(decision)
}

fn repair_error(failure: &Value) -> Option<&str> {
    const ERROR_PREFIXES: &[&str] = &[
        "error:",
        "error[",
        "error TS",
        "Error:",
        "TypeError:",
        "fatal:",
        "assertion ",
        "AssertionError",
    ];
    let raw = failure["error"]
        .as_str()
        .or_else(|| failure["keyTail"].as_str())
        .or_else(|| {
            failure["diagnostics"]
                .as_array()?
                .first()?
                .get("message")?
                .as_str()
        })?;
    let cause = if let Some(context) = raw.strip_prefix("候选验证失败：") {
        let command = failure["failedCommand"]
            .as_str()
            .or_else(|| failure["command"].as_str())?;
        context.strip_prefix(command)?.strip_prefix(": ")?
    } else {
        raw
    };
    let exit = cause.split_once(": ").filter(|(status, _)| {
        status
            .strip_prefix("退出码 ")
            .is_some_and(|n| n.parse::<i32>().is_ok())
    });
    let output = exit.map_or(cause, |(_, output)| output);
    let mut lines = output.lines().map(str::trim);
    while let Some(line) = lines.next() {
        if line.starts_with("thread '") && line.contains("' panicked at ") {
            return Some(lines.next().filter(|s| !s.is_empty()).unwrap_or(line));
        }
        if !line.starts_with("error: test failed, to rerun")
            && (ERROR_PREFIXES.iter().any(|prefix| line.starts_with(prefix))
                || line.contains(": error TS"))
        {
            return Some(line);
        }
    }
    exit.map(|(status, _)| status)
        .or_else(|| (cause.lines().count() == 1).then_some(cause))
}

fn verification_repair_notice(failure: &Value) -> String {
    fn brief(text: &str) -> Option<String> {
        let line = text.lines().next()?.trim();
        if line.is_empty() {
            return None;
        }
        let mut chars = line.chars();
        let mut text: String = chars.by_ref().take(160).collect();
        if chars.next().is_some() {
            text.push_str("...");
        }
        Some(text)
    }

    let case = failure["firstFailedCase"]
        .as_str()
        .and_then(brief)
        .or_else(|| {
            failure["failedCases"]
                .as_array()?
                .iter()
                .find_map(|v| brief(v.as_str()?))
        });
    let summary = if let Some(case) = case {
        format!("失败用例: {case}")
    } else if let Some(phase) = failure["failedPhase"].as_str().and_then(brief) {
        format!("失败阶段: {phase}")
    } else {
        "候选验证失败。".into()
    };
    let mut notice = format!("## 已安排自动返修\n\n{summary}");
    if let Some(error) = repair_error(failure).and_then(brief) {
        notice.push_str(&format!("\n\n错误: {error}"));
    }
    notice
}

pub(super) fn dispatch_verification_repair(
    db: &Connection,
    s: &str,
    failure: &Value,
    reason: String,
) -> Result<board::BoardPost> {
    let scope = field(failure, "scope")?;
    ensure!(!scope.trim().is_empty(), "缺少验证 scope");
    ensure!(
        verification::scope_repair_count(db, s, scope)? < verification::MAX_VERIFY_REPAIRS,
        "同 scope 自动返修已达上限（{} 次），已停止继续派发返修",
        verification::MAX_VERIFY_REPAIRS
    );
    let tasks = rows(
        db,
        "SELECT plan_key FROM tasks WHERE requirement=? AND enabled=1 ORDER BY ordinal,rowid",
        [s],
    )?;
    let key = format!("repair-{}", id());
    let source_verification_id = failure["timelineId"]
        .as_i64()
        .or_else(|| failure["id"].as_i64())
        .filter(|&id| id > 0);
    let exit_code = failure["exitCode"].as_i64().or_else(|| {
        failure["error"].as_str().and_then(|raw| {
            raw.split_once("退出码 ").and_then(|(_, rest)| {
                rest.split([':', '\n', ' '])
                    .next()
                    .and_then(|code| code.parse::<i64>().ok())
            })
        })
    });
    let compact_diagnostics = failure["diagnostics"]
        .as_array()
        .map(|arr| {
            crate::prompts::compact_verification_diagnostics_vec(
                arr,
                crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS,
                crate::prompts::VERIFICATION_DIAGNOSTICS_TOTAL_CHARS,
            )
        })
        .unwrap_or_default();
    let key_tail = failure["keyTail"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            crate::prompts::extract_verification_key_tail(
                s,
                crate::prompts::VERIFICATION_KEY_TAIL_MAX_CHARS,
            )
        })
        .or_else(|| {
            failure["error"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| {
                    let body = raw
                        .split_once("退出码 ")
                        .and_then(|(_, rest)| rest.split_once(": ").map(|(_, body)| body))
                        .unwrap_or(raw);
                    crate::prompts::extract_verification_key_tail(
                        body,
                        crate::prompts::VERIFICATION_KEY_TAIL_MAX_CHARS,
                    )
                })
        })
        .filter(|s| !s.is_empty());
    let full_log_chars = failure["fullLogChars"]
        .as_u64()
        .or_else(|| failure["fullOutputChars"].as_u64());
    let has_full_log = failure["hasFullLog"]
        .as_bool()
        .or_else(|| failure["hasFullOutput"].as_bool())
        .unwrap_or(false);

    let mut repair_body = format!(
        "候选验证失败返修（scope: {scope}）：{reason}\n交接要求：修复失败原因并保留原验证要求，工作台会重新执行原命令。"
    );
    if let Some(source_id) = source_verification_id {
        repair_body.push_str(&format!(
            "\n验证记录 ID：#{source_id}（如需完整堆栈请调用 context_read(source=\"timeline\", id=\"{source_id}\") 或 context_search(sources=[\"verification\"])）"
        ));
    }
    let cmd = failure["command"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(cmd) = cmd {
        repair_body.push_str(&format!("\n验证命令：{cmd}"));
    }
    if let Some(failed_cmd) = failure["failedCommand"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && Some(*s) != cmd)
    {
        repair_body.push_str(&format!("\n失败命令：{failed_cmd}"));
    }
    if let Some(code) = exit_code {
        repair_body.push_str(&format!("\n退出码：{code}"));
    }
    if let Some(case) = failure["firstFailedCase"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        repair_body.push_str(&format!("\n首个失败用例：{case}"));
    }
    if let Some(state) = failure["lastObservedState"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        repair_body.push_str(&format!("\n最后观测状态：{state}"));
    }
    if !compact_diagnostics.is_empty() {
        repair_body.push_str("\n精简诊断：");
        for diag in compact_diagnostics.iter().take(3) {
            let file = diag["file"].as_str().unwrap_or("").trim();
            let code = diag["code"].as_str().unwrap_or("").trim();
            let msg = diag["message"].as_str().unwrap_or("").trim();
            let mut line = String::new();
            if !file.is_empty() {
                line.push_str(file);
                if let Some(ln) = diag["line"].as_u64() {
                    line.push_str(&format!(":{ln}"));
                }
                line.push(' ');
            }
            if !code.is_empty() {
                line.push_str(&format!("[{code}] "));
            }
            line.push_str(msg);
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                repair_body.push_str(&format!("\n- {trimmed}"));
            }
        }
    }
    if let Some(tail) = &key_tail {
        repair_body.push_str(&format!("\n关键尾部：\n{tail}"));
    }
    if has_full_log && let Some(chars) = full_log_chars {
        repair_body.push_str(&format!("\n完整日志长度：{chars} 字符"));
    }
    let repair_body = crate::prompts::truncate_head_tail_counted(
        &repair_body,
        board::MAX_POST_BODY_CHARS,
    )
    .0
    .into_owned();
    let spec = TaskSpec {
        key: key.clone(),
        title: "修复候选验证失败".into(),
        delivery: reason,
        depends_on: tasks
            .iter()
            .map(|t| Ok(field(t, "plan_key")?.into()))
            .collect::<Result<_>>()?,
        paths: vec![],
        reuse_paths: vec![],
        reuse_attempt: None,
        fork_from: None,
        skills: vec![],
        workspace: TaskWorkspace::Worktree,
        canvas_slug: None,
    };
    db.execute(
        "INSERT INTO messages(requirement,role,content,created_at) VALUES(?,'lead',?,?)",
        params![s, verification_repair_notice(failure), now()],
    )?;
    let rev = append_task_revision(db, s, &[spec], &[], db.last_insert_rowid())?;
    let task = one(
        db,
        "SELECT id FROM tasks WHERE requirement=? AND plan_key=? AND enabled=1",
        params![s, key],
    )?;
    let repair_post = board::create_post(
        db,
        &board::BoardPostInput {
            requirement: s.to_owned(),
            rev: Some(rev),
            author_kind: board::BoardAuthorKind::System,
            author_task_id: None,
            author_key: String::new(),
            author_attempt: None,
            kind: board::BoardPostKind::Request,
            body: repair_body,
            mentions: vec![key],
            reply_to: None,
            supersedes: None,
            pinned: false,
        },
        &board::BoardCircuitLimits::default(),
    )?;
    log(
        db,
        s,
        Some(field(&task, "id")?),
        None,
        &json!({
            "kind": "verification_repair",
            "rev": rev,
            "candidate": failure["candidate"],
            "sourceVerificationId": source_verification_id,
            "command": failure["command"],
            "failedCommand": failure["failedCommand"],
            "exitCode": exit_code,
            "scope": scope,
            "complete": failure["complete"],
            "full": failure["full"],
            "failedCases": failure["failedCases"],
            "failedPhase": failure["failedPhase"],
            "firstFailedCase": failure["firstFailedCase"],
            "lastObservedState": failure["lastObservedState"],
            "retryCases": failure["retryCases"],
            "diagnostics": compact_diagnostics,
            "keyTail": key_tail,
            "fullLogChars": full_log_chars,
            "hasFullLog": has_full_log,
            "errorFingerprint": failure["errorFingerprint"],
        }),
    )?;
    if let Some(previous) = failure["rev"].as_i64()
        && full_test_requested(db, s, previous)?
    {
        log(
            db,
            s,
            None,
            None,
            &json!({"kind":"full_test_requested","rev":rev}),
        )?;
    }
    Ok(repair_post)
}

pub(super) const MISSING_MERGE_TEST: &str =
    "当前候选缺少完整验证。可在卡片中填写测试命令，通过后合并，或选择跳过本次测试。";

pub(super) fn full_test_requested(db: &Connection, s: &str, rev: i64) -> Result<bool> {
    verification_requested(db, s, rev, "full_test_requested")
}

fn verification_requested(db: &Connection, s: &str, rev: i64, kind: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')=? AND json_extract(event,'$.rev')=?)",
        params![s, kind, rev], |row| row.get(0),
    )?)
}

pub(super) fn safe_test_path(path: &str) -> bool {
    // Only interpolate paths that are literal inside double quotes in both cmd.exe and sh.
    path.chars()
        .all(|c| c.is_alphanumeric() || "/._- ".contains(c))
}

pub(super) fn safe_changed_base(base: &str) -> bool {
    !base.is_empty()
        && !base.starts_with('-')
        && !base.starts_with('/')
        && !base.ends_with('/')
        && !base.ends_with('.')
        && !base.ends_with(".lock")
        && !base.contains("..")
        && !base.contains("//")
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
}

fn version_pins_pre_0_11(req: &str) -> bool {
    let req = req.trim();
    if req.contains(',') || req.starts_with('>') || req.starts_with('*') {
        return false;
    }
    let bare = req.trim_start_matches(['=', '^', '~', '<']).trim_start();
    let mut parts = bare.split('.');
    let Some(major) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return false;
    };
    let Some(minor) = parts
        .next()
        .and_then(|s| s.split(['-', '+']).next())
        .and_then(|s| s.parse::<u32>().ok())
    else {
        return false;
    };
    major == 0 && minor < 11
}

fn cargo_pins_pre_0_11(manifest: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(manifest) else {
        return false;
    };
    let Ok(doc) = toml_edit::ImDocument::parse(raw) else {
        return false;
    };
    let dep = doc
        .get("dependencies")
        .and_then(|deps| deps.get("nsh-core"))
        .or_else(|| {
            doc.get("workspace")
                .and_then(|ws| ws.get("dependencies"))
                .and_then(|deps| deps.get("nsh-core"))
        });
    let req = dep.and_then(|item| {
        item.as_str()
            .or_else(|| item.get("version").and_then(|v| v.as_str()))
    });
    req.is_some_and(version_pins_pre_0_11)
}

fn repo_supports_nsh_0_11(dir: &Path) -> bool {
    let manifest_path = dir.join("nsh.json");
    if !manifest_path.is_file() {
        return false;
    }
    if cargo_pins_pre_0_11(&dir.join("Cargo.toml")) {
        return false;
    }
    let Ok(raw) = fs::read(&manifest_path) else {
        return true;
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&raw) else {
        return true;
    };
    let Some(deps) = manifest.get("dependencies").and_then(Value::as_object) else {
        return true;
    };
    for dep in deps.values() {
        let Some(dep_path) = dep.get("path").and_then(Value::as_str) else {
            continue;
        };
        let target = dir.join(dep_path);
        let cargo = if target.file_name().is_some_and(|name| name == "Cargo.toml") {
            target
        } else {
            target.join("Cargo.toml")
        };
        if cargo_pins_pre_0_11(&cargo) {
            return false;
        }
    }
    true
}

fn is_nsh_source_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext,
                "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs"
            )
        })
}

pub(super) fn pending_repair_tests(
    db: &Connection,
    s: &str,
    rev: i64,
) -> Result<Option<CandidateTests>> {
    db.query_row(
        "SELECT e.event FROM timeline e JOIN tasks t ON t.id=e.task WHERE e.requirement=? AND t.enabled=1 AND json_extract(e.event,'$.kind')='verification_repair' AND json_extract(e.event,'$.command') IS NOT NULL AND json_extract(e.event,'$.rev')<=? AND coalesce(json_extract(e.event,'$.complete'),1)=1 ORDER BY e.id DESC LIMIT 1",
        params![s, rev], |row| row.get::<_, Value>(0),
    ).optional()?.as_ref().map(CandidateTests::replay).transpose()
}

pub(super) fn candidate_tests(
    dir: &Path,
    base: &str,
    sha: &str,
    full: bool,
    cancel: &Cancellation,
) -> Result<CandidateTests> {
    if full {
        return Ok(CandidateTests::new(
            project::verification_command(dir, cancel)?,
            true,
            full,
        ));
    }
    affected_tests(dir, base, sha, false, cancel)
}

pub(super) fn preview_tests(
    dir: &Path,
    base: &str,
    sha: &str,
    full: bool,
    cancel: &Cancellation,
) -> Result<CandidateTests> {
    if full {
        return candidate_tests(dir, base, sha, true, cancel);
    }
    affected_tests(dir, base, sha, true, cancel)
}

fn is_requirements_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("requirements") && name.ends_with(".txt"))
}

fn is_python_related_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext == "py")
        || is_requirements_file(path)
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                matches!(
                    name,
                    "pyproject.toml" | "pytest.ini" | ".pytest.ini" | "setup.cfg" | "tox.ini"
                )
            })
}

#[derive(Clone)]
enum DirMatch {
    Command(String),
    NshSuite(String),
    PytestRoot,
    PytestDir(String),
}

#[derive(Clone)]
enum CachedDir {
    Match(DirMatch),
    SkipNonPython,
    None,
}

struct PytestIndex {
    root_is_pytest: bool,
    test_dirs: HashSet<PathBuf>,
}

impl PytestIndex {
    fn get_or_load<'a>(
        cache: &'a mut Option<Self>,
        dir: &Path,
        cancel: &Cancellation,
    ) -> Result<&'a Self> {
        if cache.is_none() {
            let tracked =
                project::git_cancellable(dir, &["ls-files", "-z", "--", "*.py"], cancel)?;
            let mut test_dirs = HashSet::new();
            for file in tracked.split_terminator('\0') {
                let path = Path::new(file);
                if !project::is_pytest_test_file(path) {
                    continue;
                }
                for ancestor in path
                    .ancestors()
                    .skip(1)
                    .take_while(|p| !p.as_os_str().is_empty())
                {
                    test_dirs.insert(ancestor.to_path_buf());
                }
            }
            let root_is_pytest =
                project::is_python_pytest_root_with_files(dir, tracked.split_terminator('\0'));
            *cache = Some(Self {
                root_is_pytest,
                test_dirs,
            });
        }
        Ok(cache.as_ref().expect("pytest index initialized"))
    }
}

struct AffectedScan {
    commands: BTreeSet<String>,
    legacy_nsh_targets: BTreeSet<String>,
    pytest_root: bool,
    pytest_dirs: BTreeSet<String>,
    pytest_files: BTreeSet<String>,
    nsh_changed_needed: bool,
    can_use_changed: bool,
    complete: bool,
}

fn scan_affected_tests(
    dir: &Path,
    base: &str,
    sha: &str,
    quick: bool,
    allow_nsh_changed: bool,
    cancel: &Cancellation,
) -> Result<AffectedScan> {
    let git = |dir: &Path, args: &[&str]| project::git_cancellable(dir, args, cancel);
    let changed = git(
        dir,
        &["diff", "--no-renames", "--name-only", "-z", base, sha, "--"],
    )?;
    let mut commands = BTreeSet::new();
    let mut legacy_nsh_targets = BTreeSet::new();
    let mut pytest_root = false;
    let mut pytest_dirs = BTreeSet::new();
    let mut pytest_files = BTreeSet::new();
    let mut nsh_changed_needed = false;
    let mut complete = !quick;
    let is_nsh_repo = dir.join("nsh.json").is_file();
    let suites = if is_nsh_repo {
        git(dir, &["ls-files", "-z", "--", "*.test.ts", "*.test.tsx"])?
    } else {
        String::new()
    };
    let mut suite_files = HashSet::new();
    let mut suite_dirs = HashSet::new();
    for suite in suites.split_terminator('\0') {
        suite_files.insert(suite);
        for ancestor in Path::new(suite)
            .ancestors()
            .take_while(|p| !p.as_os_str().is_empty())
        {
            suite_dirs.insert(ancestor);
        }
    }
    // `nsh test --changed <base>` diffs HEAD/worktree against <base>, so only enable it
    // when HEAD matches `sha`, `base` is a safe commit ref, and the repo is NSH 0.11 compatible.
    let can_use_changed = allow_nsh_changed
        && !quick
        && is_nsh_repo
        && !suite_files.is_empty()
        && safe_changed_base(base)
        && repo_supports_nsh_0_11(dir)
        && git(
            dir,
            &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
        )
        .is_ok()
        && git(dir, &["rev-parse", "HEAD"])
            .ok()
            .zip(
                git(
                    dir,
                    &["rev-parse", "--verify", &format!("{sha}^{{commit}}")],
                )
                .ok(),
            )
            .is_some_and(|(head, target)| !head.is_empty() && head == target);
    let has_root_cargo = dir.join("Cargo.toml").is_file();
    let has_root_lib = has_root_cargo && dir.join("src/lib.rs").is_file();
    let root_pkg_json = dir
        .join("package.json")
        .is_file()
        .then(|| fs::read(dir.join("package.json")))
        .transpose()?
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
    let has_root_npm_typecheck = root_pkg_json
        .as_ref()
        .is_some_and(|p| p["scripts"]["typecheck"].is_string());
    let has_root_npm_test = root_pkg_json
        .as_ref()
        .is_some_and(|p| p["scripts"]["test"].is_string());
    let has_non_python_root = is_nsh_repo || has_root_cargo || has_root_npm_test;
    let mut pytest_index: Option<PytestIndex> = None;
    let mut dir_cache: HashMap<&Path, CachedDir> = HashMap::new();
    for file in changed.split_terminator('\0') {
        let path = Path::new(file);
        if quick {
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default();
            if !matches!(
                extension,
                "rs" | "ts" | "tsx" | "js" | "jsx" | "json" | "toml" | "lock" | "py" | "ini" | "cfg"
            ) && !is_requirements_file(path)
            {
                continue;
            }
            if safe_test_path(file) && suite_files.contains(file) && dir.join(path).is_file() {
                commands.insert(format!("nsh test \"./{file}\""));
                continue;
            }
        }
        let mut matched: Option<DirMatch> = None;
        let mut unsafe_parent = false;
        let mut blocked_by_non_python = false;
        for parent in path
            .ancestors()
            .skip(1)
            .take_while(|p| !p.as_os_str().is_empty())
        {
            let module = parent.to_str().context("模块路径无效")?;
            if !safe_test_path(module) {
                unsafe_parent = true;
                break;
            }
            let entry = if let Some(cached) = dir_cache.get(parent) {
                cached
            } else {
                let package = dir.join(parent);
                let has_cargo = package.join("Cargo.toml").is_file();
                let has_nsh = package.join("nsh.json").is_file();
                let resolved = if quick && has_cargo {
                    CachedDir::Match(DirMatch::Command(format!(
                        "cargo check --tests --manifest-path \"./{module}/Cargo.toml\""
                    )))
                } else if quick && has_nsh {
                    CachedDir::Match(DirMatch::Command(typecheck::check_label(module)))
                } else if has_cargo {
                    CachedDir::Match(DirMatch::Command(format!(
                        "cargo test --manifest-path \"./{module}/Cargo.toml\""
                    )))
                } else {
                    let pkg_json = package
                        .join("package.json")
                        .is_file()
                        .then(|| fs::read(package.join("package.json")))
                        .transpose()?
                        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
                    let has_npm_typecheck = pkg_json
                        .as_ref()
                        .is_some_and(|p| p["scripts"]["typecheck"].is_string());
                    let has_npm_test = pkg_json
                        .as_ref()
                        .is_some_and(|p| p["scripts"]["test"].is_string());
                    if quick && has_npm_typecheck {
                        CachedDir::Match(DirMatch::Command(format!(
                            "npm --prefix \"./{module}\" run typecheck"
                        )))
                    } else if !quick && has_npm_test {
                        CachedDir::Match(DirMatch::Command(format!(
                            "npm --prefix \"./{module}\" test"
                        )))
                    } else if !quick && suite_dirs.contains(parent) {
                        CachedDir::Match(DirMatch::NshSuite(format!("./{module}")))
                    } else if has_nsh || (quick && has_npm_test) {
                        CachedDir::SkipNonPython
                    } else if project::has_pytest_config(&package)
                        || (project::has_python_project_marker(&package)
                            && PytestIndex::get_or_load(&mut pytest_index, dir, cancel)?
                                .test_dirs
                                .contains(parent))
                    {
                        CachedDir::Match(DirMatch::PytestDir(module.to_owned()))
                    } else {
                        CachedDir::None
                    }
                };
                dir_cache.entry(parent).or_insert(resolved)
            };
            match entry {
                CachedDir::Match(DirMatch::PytestDir(_)) if blocked_by_non_python => {}
                CachedDir::Match(found) => {
                    matched = Some(found.clone());
                    break;
                }
                CachedDir::SkipNonPython => {
                    blocked_by_non_python = true;
                }
                CachedDir::None => {}
            }
        }
        let mut covered = false;
        if !unsafe_parent && matched.is_none() {
            if quick && has_root_cargo {
                matched = Some(DirMatch::Command("cargo check --tests".into()));
            } else if quick && is_nsh_repo {
                matched = Some(DirMatch::Command(typecheck::check_label("")));
            } else if quick && has_root_npm_typecheck {
                matched = Some(DirMatch::Command("npm run typecheck".into()));
            } else if safe_test_path(file) && suite_files.contains(file) {
                matched = Some(DirMatch::NshSuite(format!("./{file}")));
            } else if has_root_cargo {
                if file.starts_with("src/")
                    && !file.starts_with("src/bin/")
                    && file != "src/main.rs"
                    && has_root_lib
                {
                    matched = Some(DirMatch::Command("cargo test --lib".into()));
                } else if path.parent() == Some(Path::new("tests"))
                    && path.extension().is_some_and(|ext| ext == "rs")
                    && dir.join(path).is_file()
                    && let Some(name) = path
                        .file_stem()
                        .and_then(|stem| stem.to_str())
                        .filter(|name| safe_test_path(name))
                {
                    matched = Some(DirMatch::Command(format!("cargo test --test \"{name}\"")));
                }
            }
            if matched.is_none() && can_use_changed && is_nsh_source_file(path) {
                nsh_changed_needed = true;
                covered = true;
            }
            if matched.is_none()
                && !covered
                && !blocked_by_non_python
                && !has_non_python_root
                && is_python_related_file(path)
                && (project::has_pytest_config(dir)
                    || PytestIndex::get_or_load(&mut pytest_index, dir, cancel)?.root_is_pytest)
            {
                matched = Some(DirMatch::PytestRoot);
            }
        }
        let narrow_pytest_file = quick
            && safe_test_path(file)
            && project::is_pytest_test_file(path)
            && dir.join(path).is_file();
        match matched {
            Some(DirMatch::Command(command)) => {
                commands.insert(command);
            }
            Some(DirMatch::NshSuite(target)) => {
                legacy_nsh_targets.insert(target);
                nsh_changed_needed = true;
            }
            Some(DirMatch::PytestRoot) => {
                if narrow_pytest_file {
                    pytest_files.insert(file.to_owned());
                } else {
                    pytest_root = true;
                }
            }
            Some(DirMatch::PytestDir(target)) => {
                if narrow_pytest_file {
                    pytest_files.insert(file.to_owned());
                } else {
                    pytest_dirs.insert(target);
                }
            }
            None if !covered => {
                complete = false;
            }
            None => {}
        }
    }
    Ok(AffectedScan {
        commands,
        legacy_nsh_targets,
        pytest_root,
        pytest_dirs,
        pytest_files,
        nsh_changed_needed,
        can_use_changed,
        complete,
    })
}

pub(super) fn legacy_nsh_test_targets(
    dir: &Path,
    base: &str,
    sha: &str,
    cancel: &Cancellation,
) -> Result<Vec<String>> {
    let scan = scan_affected_tests(dir, base, sha, false, false, cancel)?;
    Ok(scan.legacy_nsh_targets.into_iter().collect())
}

fn affected_tests(
    dir: &Path,
    base: &str,
    sha: &str,
    quick: bool,
    cancel: &Cancellation,
) -> Result<CandidateTests> {
    let mut scan = scan_affected_tests(dir, base, sha, quick, true, cancel)?;
    if scan.can_use_changed && scan.nsh_changed_needed {
        scan.commands.insert(format!("nsh test --changed {base}"));
    } else {
        for target in scan.legacy_nsh_targets {
            scan.commands.insert(format!("nsh test \"{target}\""));
        }
    }
    if scan.pytest_root {
        scan.commands.insert("pytest".into());
    } else {
        let kept_dirs: Vec<String> = scan
            .pytest_dirs
            .iter()
            .filter(|dir| {
                let path = Path::new(dir.as_str());
                !scan
                    .pytest_dirs
                    .iter()
                    .any(|other| other != *dir && path.starts_with(Path::new(other.as_str())))
            })
            .cloned()
            .collect();
        for target in &kept_dirs {
            scan.commands.insert(format!("pytest \"./{target}\""));
        }
        for file in scan.pytest_files {
            let path = Path::new(&file);
            if !kept_dirs
                .iter()
                .any(|dir| path.starts_with(Path::new(dir.as_str())))
            {
                scan.commands.insert(format!("pytest \"./{file}\""));
            }
        }
    }
    Ok(CandidateTests::new(
        (!scan.commands.is_empty())
            .then(|| scan.commands.into_iter().collect::<Vec<_>>().join(" && ")),
        scan.complete,
        false,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DeliveredCommit {
    pub(super) base: Option<String>,
    pub(super) sha: String,
}

pub(super) fn deliver_locked(
    st: &State,
    root: &str,
    s: &str,
    r: &Value,
    target: &Value,
) -> Result<DeliveredCommit> {
    st.write(root, |db| {
        review::require_finished(&review::current(db, r)?)?;
        ensure!(db.execute("UPDATE sessions SET state='delivering' WHERE id=? AND state=? AND rev=? AND base=? AND candidate=?
            AND candidate_run=? AND branch=? AND dir IS ? AND analyzing=0 AND plan IS NULL AND question IS NULL",
            params![s,r["state"].as_str(),r["rev"].as_i64(),field(r,"base")?,field(r,"candidate")?,
                field(r,"candidate_run")?,field(r,"branch")?,r["dir"].as_str()])? == 1, "候选已更新");
        Ok(())
    })?;
    st.cancel(s, Some("candidate-review"));
    let result = merge_target(st, root, s, r, target);
    if let Err(error) = &result {
        st.write(root, |db| {
            db.execute(
                "UPDATE sessions SET state=? WHERE id=? AND state='delivering' AND candidate_run=?",
                params![r["state"].as_str(), s, r["candidate_run"].as_str()],
            )?;
            Ok(())
        })?;
        // Git can reject a fast-forward if another writer advances HEAD after inspection.
        if !error.is::<delivery::TargetMoved>()
            && git(Path::new(root), &["rev-parse", "HEAD"]).is_ok_and(|head| target["head"] != head)
        {
            return Err(delivery::TargetMoved.into());
        }
    }
    result
}

pub(crate) fn validate_merge_request(input: &str, seen: &Value, current: &Value) -> Result<()> {
    ensure!(
        seen["state"] == "artifact_ready"
            && seen["plan"].is_null()
            && current["state"] == "artifact_ready"
            && current["plan"].is_null()
            && current["candidate"]
                .as_str()
                .is_some_and(|sha| !sha.is_empty())
            && current["rev"].is_i64()
            && ["candidate", "rev", "base", "branch"]
                .iter()
                .all(|&key| seen[key] == current[key]),
        "当前没有可合并的候选"
    );
    // Only a standalone instruction can authorize delivery.
    static COMMAND: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?ix)\A
            (?:
                (?:我?(?:确认|同意|授权)[，,]?\s*)?(?:请|麻烦)?\s*(?:帮我)?\s*(?:现在|立即|直接)?\s*
                (?:
                    (?:合并|merge)\s*(?:当前|现有|这个|本次|该)的?候选(?:版本|提交)?
                  | (?:把|将)\s*(?:当前|现有|这个|本次|该)的?候选(?:版本|提交)?\s*(?:直接)?合并
                )
              | (?:please\s+)?merge\s+(?:the\s+)?(?:current|existing|this)\s+candidate
            )
            (?:(?:\s*(?:到|至|进)\s*|\s+(?:into|to)\s+)
                (?:目标分支|(?:the\s+)?target\s+branch|(?P<branch>\S+?)(?:\s+分支)?)
            )?
            (?:吧|\s+now)?\z",
        )
        .expect("valid candidate merge command")
    });
    let request = input
        .trim()
        .trim_end_matches(['。', '！', '!', '.'])
        .trim_end();
    let branch = field(current, "branch")?;
    ensure!(
        COMMAND.captures(request).is_some_and(|captures| {
            captures.name("branch").is_none_or(|name| {
                let target = name.as_str();
                target == branch
                    || target.strip_suffix("分支") == Some(branch)
                    || (target == "主分支" && matches!(branch, "main" | "master"))
            })
        }),
        "请明确指定要合并当前候选"
    );
    Ok(())
}

pub(super) fn awaiting_merge_command(r: &Value) -> bool {
    r["state"] == "paused"
        && r["plan"].is_null()
        && r["candidate"].is_string()
        && r["question"]["mergeCandidate"] == r["candidate"]
        && (r["question"]["rev"].is_null() || r["question"]["rev"] == r["rev"])
}

pub(super) fn task_analysis_paused(r: &Value) -> bool {
    r["state"] == "paused" && !awaiting_merge_command(r)
}

fn delivery_messages(
    st: &State,
    s: &str,
    root: &Path,
    head: &str,
    sha: &str,
    cancel: Option<&Cancellation>,
) -> Result<String> {
    // 整合可能多次把原候选压成单提交，只有提示词和回退文案需要回溯原提交。
    let (base, original) = st.read_snapshot(|db| {
        let mut stmt = db.prepare(
            "SELECT id,json_extract(event,'$.base'),json_extract(event,'$.original')
             FROM timeline WHERE requirement=? AND task IS NULL AND id<?
               AND json_extract(event,'$.kind')='integration_result'
               AND json_extract(event,'$.head')=? AND json_extract(event,'$.candidate')=?
             ORDER BY id DESC LIMIT 1",
        )?;
        let mut range = (i64::MAX, head.to_owned(), sha.to_owned());
        while let Some(previous) = stmt
            .query_row(params![s, range.0, range.1, range.2], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?
        {
            range = previous;
        }
        Ok((range.1, range.2))
    })?;
    let args = [
        "--no-replace-objects",
        "log",
        "--reverse",
        "--no-show-signature",
        "--encoding=UTF-8",
        "--format=%B",
        "-z",
        "--end-of-options",
        &format!("{base}..{original}"),
        "--",
    ];
    let bytes = match cancel {
        Some(cancel) => project::git_bytes_cancellable(root, &args, cancel),
        None => project::git_bytes(root, &args, None),
    };
    let bytes = match bytes {
        Ok(bytes) => bytes,
        Err(_) if original != sha && cancel.is_none() => return Ok(String::new()),
        Err(e) => return Err(e),
    };
    Ok(String::from_utf8_lossy(&bytes)
        .strip_suffix('\0')
        .context("缺少候选提交")?
        .to_owned())
}

fn squash_key(head: &str, sha: &str) -> String {
    // 两个提交共同确定净差异，重验和交付会更换 build attempt。
    format!("squash:{head}:{sha}")
}

fn cached_squash(db: &Connection, s: &str, key: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT coalesce(json_extract(event,'$.message'),'') FROM timeline
             WHERE requirement=? AND task IS NULL AND attempt=?
               AND json_extract(event,'$.kind')='squash_draft' ORDER BY id DESC LIMIT 1",
            params![s, key],
            |row| row.get(0),
        )
        .optional()?)
}

pub(super) fn prepare_squash(
    st: &Arc<State>,
    root: &str,
    s: &str,
    attempt: &str,
    head: &str,
    sha: &str,
    parent: &Cancellation,
) {
    if head == sha {
        return;
    }
    let key = squash_key(head, sha);
    let job = st.read(|db| {
        let r = session(db, s)?;
        if parent.is_cancelled()
            || !matches!(r["state"].as_str(), Some("building" | "artifact_ready"))
            || r["base"] != head
            || r["candidate"] != sha
            || cached_squash(db, s, &key)?.is_some()
        {
            return Ok(None);
        }
        Ok(Some(st.register_job(s, "squash-draft")))
    });
    let Ok(Some(job)) = job else { return };
    let [root, s, attempt, head, sha] = [root, s, attempt, head, sha].map(str::to_owned);
    let parent = parent.clone();
    job.start(move |st, cancel| {
        let Ok(runtime) = process::runtime() else {
            return;
        };
        let deadline = cancel.clone();
        let timer = runtime.spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => (),
                _ = parent.cancelled() => (),
                _ = deadline.cancelled() => return,
            }
            deadline.cancel();
        });
        let result = squash_draft(&st, &s, &attempt, Path::new(&root), &head, &sha, &cancel);
        timer.abort();
        if let Err(e) = result
            && !cancel.is_cancelled()
        {
            log::warn!("未能预生成交付提交信息: {e:#}");
        }
    });
}

fn squash_draft(
    st: &State,
    s: &str,
    attempt: &str,
    root: &Path,
    head: &str,
    sha: &str,
    cancel: &Cancellation,
) -> Result<()> {
    let messages = delivery_messages(st, s, root, head, sha, Some(cancel))?;
    if !messages.contains('\0') {
        return Ok(());
    }
    let key = squash_key(head, sha);
    // 先登记请求，失败或超时也不对同一候选重复调用。
    st.write_silent(|db| {
        ensure!(!cancel.is_cancelled(), "候选已替换");
        log(db, s, None, Some(&key), &json!({"kind":"squash_draft"}))
    })?;
    let diff = project::git_bytes_cancellable(
        root,
        &[
            "--no-replace-objects",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--ignore-submodules=none",
            head,
            sha,
            "--",
        ],
        cancel,
    )?;
    if diff.is_empty() {
        return Ok(());
    }
    let prompt = crate::prompts::squash_commit_prompt(&String::from_utf8_lossy(&diff), &messages);
    let agents = st.read_snapshot(|db| crate::SessionRef::Repository(s).read_agents(db))?;
    let mut capture = process::UsageCapture::from_agent_config(&agents.lead).with_purpose("merge");
    let scratch = tempfile::tempdir()?;
    let result = st.agent.call(
        agents.lead,
        process::Invocation {
            dir: scratch.path(),
            system_prompt: None,
            prompt: &prompt,
            schema: None,
            images: &[],
        },
        cancel,
        |event| {
            capture.observe_raw(event);
        },
    );
    timeline::persist_usage_capture(
        st,
        s,
        attempt,
        &capture,
        result.is_ok(),
        cancel.is_cancelled(),
    );
    let reply = result?.replace("\r\n", "\n");
    let message = commit::validate(&reply)?;
    st.write_silent(|db| {
        let r = session(db, s)?;
        if !cancel.is_cancelled() && r["base"] == head && r["candidate"] == sha {
            log(
                db,
                s,
                None,
                Some(&key),
                &json!({"kind":"squash_draft","message":message}),
            )?;
        }
        Ok(())
    })
}

fn task_summaries(db: &Connection, s: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare(
        "WITH latest AS (
             SELECT task,attempt,substr(json_extract(event,'$.text'),1,256) AS summary,
                    row_number() OVER (PARTITION BY task,attempt ORDER BY id DESC) AS rn
             FROM timeline WHERE requirement=?1 AND task IS NOT NULL AND json_extract(event,'$.kind')='summary'
         )
         SELECT summary FROM tasks t JOIN latest ON task=t.id AND attempt=t.current_attempt
         WHERE t.requirement=?1 AND t.enabled=1 AND t.artifact<>'' AND rn=1
         ORDER BY t.ordinal,t.rowid",
    )?;
    Ok(stmt
        .query_map([s], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn merge_target(
    st: &State,
    root: &str,
    s: &str,
    r: &Value,
    target: &Value,
) -> Result<DeliveredCommit> {
    let meta = refresh_meta(st, root)?;
    st.notify(root);
    ensure!(
        r["branch"] == meta["branch"]
            && r["branch"] == target["branch"]
            && !field(r, "branch")?.is_empty()
            && meta["commonDir"] == target["commonDir"],
        "当前不是目标分支"
    );
    ensure!(meta["head"] == target["head"], delivery::TargetMoved);
    let repo_root = Path::new(root);
    let head = field(&meta, "head")?;
    let sha = field(r, "candidate")?;
    match delivery::relation(repo_root, head, sha)? {
        delivery::Relation::Included => {
            return Ok(DeliveredCommit {
                base: None,
                sha: sha.to_owned(),
            });
        }
        delivery::Relation::Diverged => {
            if let Some(delivered) = st.read_snapshot(|db| {
                delivery::delivered_commit_on_head(db, repo_root, s, head, sha)
            })? {
                return Ok(delivered);
            }
            let commits = git(
                repo_root,
                &[
                    "log",
                    "-6",
                    "--oneline",
                    &format!("{}..{head}", field(r, "base")?),
                ],
            )?;
            bail!(
                "验证期间目标分支再次分叉，候选与验证记录已保留。再次交付时将整合这些提交：\n{commits}"
            );
        }
        delivery::Relation::FastForward => {
            delivery::ensure_base_included(repo_root, head, field(r, "base")?)?;
        }
    }
    ensure!(
        meta["changes"].as_array().is_some_and(Vec::is_empty),
        "工作区有未提交改动"
    );
    let rev = r["rev"].as_i64().context("缺少候选版本")?;
    let attempt = r["candidate_run"]
        .as_str()
        .filter(|run| !run.is_empty())
        .map(|run| format!("build:{run}"));
    let files = project::git_bytes(
        repo_root,
        &[
            "--no-replace-objects",
            "diff",
            "--name-status",
            "--no-renames",
            "--ignore-submodules=none",
            "-z",
            head,
            sha,
            "--",
        ],
        None,
    )?;
    let files = String::from_utf8_lossy(&files);
    let cached = st
        .read(|db| cached_squash(db, s, &squash_key(head, sha)))
        .ok()
        .flatten();
    let draft = cached.as_deref().and_then(|msg| commit::validate(msg).ok());
    let message = if let Some(draft) = draft {
        Some(commit::message_from_diff(draft, &files))
    } else {
        let messages = delivery_messages(st, s, repo_root, head, sha, None)?;
        if messages.contains('\0') || messages.is_empty() {
            Some(commit::squash_fallback(&messages, &files, || {
                st.read_snapshot(|db| task_summaries(db, s)).unwrap_or_default()
            }))
        } else {
            let message = commit::message_from_diff(&messages, &files);
            (message != messages.trim_end_matches('\n')).then_some(message)
        }
    };
    let current = refresh_meta(st, root)?;
    ensure!(
        current["branch"] == meta["branch"]
            && current["head"] == head
            && current["changes"].as_array().is_some_and(Vec::is_empty),
        "目标分支或工作区已变化，请重新交付"
    );
    let Some(message) = message else {
        git(
            repo_root,
            &["--no-replace-objects", "merge", "--ff-only", sha],
        )?;
        return Ok(DeliveredCommit {
            base: Some(head.to_owned()),
            sha: sha.to_owned(),
        });
    };
    let tree = git(
        repo_root,
        &[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            &format!("{sha}^{{tree}}"),
        ],
    )?;
    let squash_sha = project::commit_tree(repo_root, &tree, head, &message)?;
    st.write(root, |db| {
        log(
            db,
            s,
            None,
            attempt.as_deref(),
            &json!({
                "kind": "delivery_squash",
                "rev": rev,
                "candidate": sha,
                "base": head,
                "squash": squash_sha,
            }),
        )
    })?;
    git(
        repo_root,
        &["--no-replace-objects", "merge", "--ff-only", &squash_sha],
    )?;
    Ok(DeliveredCommit {
        base: Some(head.to_owned()),
        sha: squash_sha,
    })
}

pub(crate) fn cleanup_delivery(
    st: &State,
    root: &str,
    s: &str,
    finished: Option<&str>,
) -> Result<()> {
    st.cancel(s, Some("squash-draft"));
    st.cancel(s, Some("candidate-review"));
    st.drain_key(s, "candidate-review");
    let trees = st.read_snapshot(|db| {
        rows(
            db,
            "SELECT id,dir,task FROM worktrees WHERE requirement=?",
            [s],
        )
    })?;
    let mut removed = Vec::new();
    for t in trees {
        let wid = field(&t, "id")?;
        let dir = field(&t, "dir")?;
        let path = Path::new(dir);
        let busy = if t["task"].is_string() {
            st.is_busy(s, wid)
        } else {
            st.has_other_candidate(s, finished)
        };
        if busy {
            continue;
        }
        if remove_worktree_dir(st, Path::new(root), path).is_ok() {
            removed.push((wid.to_owned(), dir.to_owned()));
        }
    }
    if !removed.is_empty() {
        let _ = git(Path::new(root), &["worktree", "prune"]);
        delete_worktree_rows(st, root, &removed)?;
    }
    if finished.is_none() {
        memory_auto::on_delivery_cleanup(st, root, s);
    }
    Ok(())
}

/// 候选测试用例审查结果。
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TestReview {
    /// 确应删除的过时、重复或临时测试用例列表；全部保留时为空数组。
    remove: Vec<TestCaseRange>,
    commit: Option<String>,
}

/// 待删除测试用例的 1-based 闭区间行号与首尾行文本锚点。
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TestCaseRange {
    /// 相对仓库根目录的 Git 文件路径。
    path: String,
    /// 待删除用例的起始行号（1-based，包含该行）。
    start_line: usize,
    /// 待删除用例的结束行号（1-based，包含该行，且不小于 startLine）。
    end_line: usize,
    /// 起始行去除首尾空白后的精确文本锚点，用于防止行号偏移误删。
    first_line: String,
    /// 结束行去除首尾空白后的精确文本锚点，用于防止行号偏移误删。
    last_line: String,
}

struct LineSpan<'a> {
    start: usize,
    end: usize,
    text: &'a str,
}

fn line_spans(source: &str) -> Vec<LineSpan<'_>> {
    let mut spans = Vec::new();
    let mut offset = 0;
    for raw in source.split_inclusive('\n') {
        let start = offset;
        let end = offset + raw.len();
        let text = raw.strip_suffix('\n').unwrap_or(raw);
        let text = text.strip_suffix('\r').unwrap_or(text);
        spans.push(LineSpan { start, end, text });
        offset = end;
    }
    spans
}

fn remove_test_case_ranges(
    source: &str,
    path: &str,
    ranges: &mut [TestCaseRange],
) -> Result<String> {
    let spans = line_spans(source);
    ranges.sort_unstable_by_key(|r| (r.start_line, r.end_line));
    let mut kept = String::with_capacity(source.len());
    let mut cursor = 0usize;
    let mut prev_end_line = 0usize;
    for range in ranges.iter() {
        ensure!(
            range.start_line >= 1
                && range.start_line <= range.end_line
                && range.end_line <= spans.len(),
            "测试用例行号范围无效: {path} L{}-L{} (总行数 {})",
            range.start_line,
            range.end_line,
            spans.len()
        );
        ensure!(
            range.start_line > prev_end_line,
            "测试用例行号范围重叠: {path} L{}-L{} 与前序结束行 L{prev_end_line}",
            range.start_line,
            range.end_line
        );
        let expected_first = range.first_line.trim();
        let expected_last = range.last_line.trim();
        ensure!(
            !expected_first.is_empty() && !expected_last.is_empty(),
            "测试用例锚点不能为空: {path} L{}-L{}",
            range.start_line,
            range.end_line
        );
        let first_span = &spans[range.start_line - 1];
        let last_span = &spans[range.end_line - 1];
        ensure!(
            first_span.text.trim() == expected_first && last_span.text.trim() == expected_last,
            "测试用例锚点不匹配: {path} L{}-L{}",
            range.start_line,
            range.end_line
        );
        kept.push_str(&source[cursor..first_span.start]);
        cursor = last_span.end;
        prev_end_line = range.end_line;
    }
    kept.push_str(&source[cursor..]);
    Ok(kept)
}

fn apply_test_review(
    dir: &Path,
    head: String,
    review: TestReview,
    cancel: &Cancellation,
) -> Result<String> {
    let git = |dir: &Path, args: &[&str]| project::git_cancellable(dir, args, cancel);
    ensure!(
        git(dir, &["rev-parse", "HEAD"])? == head
            && git(dir, &["status", "--porcelain", "-z"])?.is_empty(),
        "协调员判断期间候选工作区已改变"
    );
    if review.remove.is_empty() {
        return Ok(head);
    }
    let mut files: BTreeMap<String, Vec<TestCaseRange>> = BTreeMap::new();
    for case in review.remove {
        files.entry(case.path.clone()).or_default().push(case);
    }
    let mut ls_args = vec!["--literal-pathspecs", "ls-tree", "-z", &head, "--"];
    ls_args.extend(files.keys().map(String::as_str));
    let listed = git(dir, &ls_args)?;
    let blobs: HashSet<&str> = listed
        .split_terminator('\0')
        .filter(|entry| entry.starts_with("100644 blob ") || entry.starts_with("100755 blob "))
        .filter_map(|entry| entry.split_once('\t').map(|(_, name)| name))
        .collect();
    let mut edits = Vec::with_capacity(files.len());
    for (path, mut ranges) in files {
        ensure!(
            blobs.contains(path.as_str()),
            "测试用例路径不是候选中的普通文件: {path}"
        );
        let source = fs::read_to_string(dir.join(&path))
            .with_context(|| format!("读取测试用例 UTF-8 文本失败: {path}"))?;
        let kept = remove_test_case_ranges(&source, &path, &mut ranges)?;
        edits.push((path, kept));
    }
    for (path, kept) in &edits {
        fs::write(dir.join(path), kept)?;
    }
    let mut add_args = vec!["--literal-pathspecs", "add", "--"];
    add_args.extend(edits.iter().map(|(path, _)| path.as_str()));
    git(dir, &add_args)?;
    let staged = git(
        dir,
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-renames",
            "-z",
            "--",
        ],
    )?;
    if staged.is_empty() {
        return Ok(head);
    }
    let paths: Vec<_> = staged.split_terminator('\0').collect();
    ensure!(
        paths.iter().all(|path| blobs.contains(path)),
        "测试审查修改了选定范围之外的文件"
    );
    let message = commit::message(
        review.commit.as_deref().unwrap_or_default(),
        &paths,
        commit::Operation::RemoveTests,
    );
    git(dir, &["commit", "-m", &message])?;
    git(dir, &["rev-parse", "HEAD"])
}

#[derive(Clone, Copy)]
pub(super) enum ConflictSource {
    Synthesis,
    Delivery,
    Rebase,
}

impl ConflictSource {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Synthesis => "synthesis",
            Self::Delivery => "delivery",
            Self::Rebase => "rebase",
        }
    }
}

pub(super) fn record_conflict_resolved(
    db: &Connection,
    session: &str,
    attempt: &str,
    rev: i64,
    candidate: &str,
    source: ConflictSource,
    paths: &[String],
) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    log(
        db,
        session,
        None,
        Some(attempt),
        &json!({
            "kind": "conflict_resolved",
            "rev": rev,
            "candidate": candidate,
            "source": source.as_str(),
            "paths": paths,
        }),
    )
}

#[derive(Clone, Copy)]
pub(super) struct CandidateRun<'a> {
    pub(super) st: &'a Arc<State>,
    pub(super) root: &'a str,
    pub(super) session: &'a str,
    pub(super) token: &'a str,
    pub(super) attempt: &'a str,
    pub(super) cancel: &'a Cancellation,
}

impl VerificationScope {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Module => "模块检查",
            Self::Full => "全量测试",
        }
    }
}

impl CandidateRun<'_> {
    pub(super) fn skipped(self, kind: VerificationScope) -> Result<()> {
        self.st.write(self.root, |db| {
            let r = session(db, self.session)?;
            ensure!(
                !self.cancel.is_cancelled()
                    && r["state"] == "building"
                    && r["candidate_run"] == self.token,
                "候选已替换"
            );
            log(
                db,
                self.session,
                None,
                Some(self.attempt),
                &json!({
                    "kind":"stage","phase":"verify","status":"skipped","text":format!("已跳过{}",kind.label())
                }),
            )
        })
    }

    pub(super) fn verify(
        self,
        scope: &str,
        dir: &Path,
        sha: &str,
        rev: i64,
        tests: CandidateTests,
        optional: Option<VerificationScope>,
    ) -> Result<Option<VerificationOutcome>> {
        let Some(kind) = optional else {
            return run_verification(self, scope, dir, sha, rev, tests).map(Some);
        };
        let gate = self.st.gate("session", self.session);
        let bridge = verification::CancelBridge::new(self.cancel, || {})?;
        let cancel = bridge.cancel();
        {
            // Serialize registration and completion with set-skip-verification.
            let _guard = gate.lock().expect("session lock poisoned");
            let skip = self.st.read(|db| {
                let r = session(db, self.session)?;
                ensure!(
                    !self.cancel.is_cancelled()
                        && r["state"] == "building"
                        && r["candidate_run"] == self.token
                        && r["rev"] == rev,
                    "候选已替换"
                );
                Ok(match kind {
                    VerificationScope::Module => r["skip_module_verification"] == 1,
                    VerificationScope::Full => r["skip_full_verification"] == 1,
                })
            })?;
            if skip {
                self.skipped(kind)?;
                return Ok(None);
            }
            self.st.set_candidate_verification(
                self.session,
                self.token,
                Some((kind, cancel.clone())),
            );
        }
        let result = run_verification(CandidateRun { cancel, ..self }, scope, dir, sha, rev, tests);
        {
            let _guard = gate.lock().expect("session lock poisoned");
            self.st
                .set_candidate_verification(self.session, self.token, None);
        }
        if cancel.is_cancelled() && !self.cancel.is_cancelled() {
            project::check_candidate(dir, sha, self.cancel)?;
            self.skipped(kind)?;
            return Ok(None);
        }
        result.map(Some)
    }
}

pub(super) fn with_candidate_resolver<T>(
    run: CandidateRun<'_>,
    resolve: impl FnOnce(&merge::Resolver<'_>) -> Result<T>,
) -> Result<T> {
    let CandidateRun {
        st,
        root,
        session,
        token,
        attempt,
        ..
    } = run;
    let agents = st.read_snapshot(|db| crate::SessionRef::Repository(session).read_agents(db))?;
    let contracts = merge::contracts(st, session, &[], None)?;
    resolve(&merge::Resolver {
        st: st.as_ref(),
        worker: &agents.worker,
        contracts: &contracts,
        candidate: Some(merge::CandidateContext {
            session,
            run: token,
        }),
        stage: &|text| {
            st.write(root, |db| {
                log(
                    db,
                    session,
                    None,
                    Some(attempt),
                    &json!({"kind":"stage","text":text}),
                )
            })
        },
        event: &|event| {
            let _ = log_agent_event(st, root, session, attempt, &event);
        },
    })
}

pub(super) fn task_inputs(db: &Connection, s: &str) -> Result<Vec<(String, String)>> {
    // Downstream worktree artifacts already contain their dependencies, possibly with rewritten IDs.
    // Ignore tasks without commit artifacts so readonly/direct tasks never mask worktree commits.
    rows(
        db,
        "SELECT artifact, definition AS 'definition:json' FROM tasks
         WHERE requirement=?1 AND enabled=1 AND artifact IS NOT NULL AND artifact != ''
           AND plan_key NOT IN (
               SELECT d.value FROM tasks t, json_each(t.definition,'$.dependsOn') d
               WHERE t.requirement=?1 AND t.enabled=1 AND t.artifact IS NOT NULL AND t.artifact != ''
           ) ORDER BY ordinal,rowid",
        [s],
    )?
    .into_iter()
    .enumerate()
    .map(|(i, t)| {
        let title = t["definition"]["title"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("任务 {}", i + 1));
        Ok((title, field(&t, "artifact")?.to_owned()))
    })
    .collect()
}

pub(super) fn candidate(
    st: &Arc<State>,
    root: &str,
    s: &str,
    action: CandidateAction,
) -> Result<()> {
    let wid = id();
    let build_attempt = format!("build:{wid}");
    let (job, dir, base, rev, full, source, saved_tests, scope, retained) = st.write(root, |db| {
        let r = session(db, s)?;
        let base = field(&r, "base")?.to_owned();
        let rev = r["rev"].as_i64().context("缺少会话版本")?;
        let full = full_test_requested(db, s, rev)?;
        let retained = delivery::simplification_checkpoint(db, s, rev)?;
        let repair = if action.uses_existing_candidate() {
            None
        } else {
            rows(db,
                "SELECT t.artifact,e.event AS 'event:json' FROM timeline e JOIN tasks t ON t.id=e.task
                 WHERE e.requirement=? AND t.enabled=1 AND json_extract(e.event,'$.kind')='verification_repair' AND json_extract(e.event,'$.rev')=? ORDER BY e.id", params![s, rev])?.pop()
        };
        if action.uses_existing_candidate() {
            let sha = field(&r, "candidate")?.to_owned();
            let missing_dir = r["dir"]
                .as_str()
                .is_none_or(|p| p.trim().is_empty() || !Path::new(p).is_dir());
            let dir = if missing_dir {
                ensure!(
                    !sha.trim().is_empty()
                        && !sha.starts_with('-')
                        && git(
                            Path::new(root),
                            &[
                                "--no-replace-objects",
                                "cat-file",
                                "-e",
                                &format!("{sha}^{{commit}}"),
                            ],
                        )
                        .is_ok(),
                    "候选提交不存在，无法恢复工作区"
                );
                worktree_dir(st, Path::new(root), "verify", "verify", &wid)
            } else {
                PathBuf::from(field(&r, "dir")?)
            };
            let scope = build_attempt.clone();
            let tests = if action.replays_verification() {
                let event = db.query_row(
                    "SELECT event FROM timeline WHERE requirement=? AND json_extract(event,'$.kind') IN ('verification','stage') AND json_extract(event,'$.command') IS NOT NULL AND json_extract(event,'$.candidate')=? AND json_extract(event,'$.rev')=? ORDER BY id DESC LIMIT 1",
                    params![s, sha, rev], |row| row.get::<_, Value>(0),
                ).optional()?;
                event.as_ref().map(CandidateTests::replay).transpose()?
            } else {
                None
            };
            let (reason, stage) = match action {
                CandidateAction::Resume => ("恢复候选", "恢复候选处理"),
                CandidateAction::PromoteDirect => ("直改转正", "验证转正候选"),
                _ => ("手动重验", "重新验证候选"),
            };
            log(db,s,None,Some(&build_attempt),&json!({"kind":"delivery_reason","text":reason}))?;
            if missing_dir {
                let path = dir.to_str().context("候选工作区路径无效")?;
                db.execute(
                    "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES(?,?,?,?,?)",
                    params![wid, s, path, base, sha],
                )?;
                db.execute(
                    "UPDATE sessions SET dir=?,state='building',candidate_run=?,error=NULL,question=NULL WHERE id=?",
                    params![path, wid, s],
                )?;
                log(
                    db,
                    s,
                    None,
                    Some(&build_attempt),
                    &json!({"kind":"stage","text":"从保存的候选提交恢复工作区"}),
                )?;
            } else {
                db.execute(
                    "UPDATE sessions SET state='building',candidate_run=?,error=NULL,question=NULL WHERE id=?",
                    params![wid, s],
                )?;
            }
            log(db, s, None, Some(&build_attempt), &json!({"kind":"stage","phase":"verify","text":stage}))?;
            let source = if missing_dir {
                CandidateSource::Restore(sha)
            } else {
                CandidateSource::Saved(sha)
            };
            return Ok((st.register_candidate(root, s, &wid), dir, base, rev, full, source, tests, scope, retained));
        }
        let tests = repair.as_ref().map(|row| CandidateTests::replay(&row["event"])).transpose()?;
        let scope = match repair.as_ref() {
            Some(row) => field(&row["event"], "scope")?.to_owned(),
            None => build_attempt.clone(),
        };
        let reason = match &action {
            CandidateAction::Rebase { .. } => "重建候选",
            CandidateAction::Resolve => "解决冲突",
            CandidateAction::Merge if repair.is_some() => "代码返修",
            _ => "合成候选",
        };
        log(db,s,None,Some(&build_attempt),&json!({"kind":"delivery_reason","text":reason}))?;
        if let CandidateAction::Rebase { head } = &action {
            let dir = worktree_dir(st, Path::new(root), "rebase", "candidate", &wid);
            db.execute("UPDATE sessions SET state='building',candidate_run=?,error=NULL WHERE id=?", params![wid,s])?;
            return Ok((st.register_candidate(root, s, &wid), dir, head.clone(), rev, full, CandidateSource::Rebase, tests, scope, retained));
        }
        let mut shas = if let Some(repair) = repair {
            vec![("修复候选验证失败".into(), field(&repair,"artifact")?.to_owned())]
        } else {
            task_inputs(db, s)?
        };
        if let Some(sha) = &retained {
            shas.insert(0, ("先前简化候选".into(), sha.clone()));
        }
        ensure!(!shas.is_empty(), "没有可合成的提交");
        let dir = if matches!(action, CandidateAction::Resolve) {
            let dir = PathBuf::from(field(&r, "dir")?);
            ensure!(r["candidate"].is_null() && is_managed_worktree_dir(st, Path::new(root), &dir), "冲突工作区已改变");
            dir
        } else {
            let dir = worktree_dir(st, Path::new(root), "candidate", "candidate", &wid);
            db.execute(
                "INSERT INTO worktrees(id,requirement,dir,base) VALUES(?,?,?,?)",
                params![wid, s, dir.to_str(), base],
            )?;
            log(db, s, None, Some(&build_attempt), &json!({"kind":"stage","phase":"candidate_build","text":"创建候选工作区"}))?;
            dir
        };
        db.execute(
            "UPDATE sessions SET dir=?,candidate=NULL,state='building',candidate_run=?,error=NULL WHERE id=?",
            params![dir.to_str(), wid, s],
        )?;
        Ok((st.register_candidate(root, s, &wid), dir, base, rev, full, CandidateSource::Tasks(shas), tests, scope, retained))
    })?;
    let (s, root) = (s.to_owned(), root.to_owned());
    job.start(move |st, cancel| {
        let step = |event: Value| {
            let _ = st.write(&root, |db| {
                log(db, &s, None, Some(&build_attempt), &event)
            });
        };
        let run = CandidateRun { st: &st, root: &root, session: &s, token: &wid, attempt: &build_attempt, cancel: &cancel };
        let merge_tasks = |shas: Vec<(String, String)>| -> Result<merge::MergeOutcome> {
            let (titles, inputs): (Vec<_>, Vec<_>) = shas.into_iter().unzip();
            if matches!(action, CandidateAction::Resolve) {
                return with_candidate_resolver(run, |resolver| {
                    merge::resume(&dir, &base, &inputs, resolver, &cancel)
                });
            }
            let git = |dir: &Path, args: &[&str]| project::git_cancellable(dir, args, &cancel);
            fs::create_dir_all(dir.parent().expect("worktrees parent"))?;
            git(Path::new(&root), &["worktree", "add", "--detach", dir.to_str().context("工作区路径无效")?, &base])?;
            let progress = |i: usize| {
                step(json!({
                    "kind":"stage","phase":"candidate_build","source":"synthesis",
                    "current":i + 1,"total":titles.len(),
                    "text":format!("正在合成候选 {}/{}: {}", i + 1, titles.len(), titles[i])
                }));
                Ok(())
            };
            let integration = merge::Integration {
                st: &st,
                worktree: Some(&wid),
                stage: &|text| {
                    step(json!({"kind":"stage","phase":"candidate_build","text":text}));
                    Ok(())
                },
            };
            with_candidate_resolver(run, |resolver| {
                merge::ordered(integration, &dir, &inputs, &cancel, progress, Some(resolver))
            })
            .map_err(|e| match &retained {
                Some(sha) => anyhow::anyhow!("{e:#}\n先前简化候选 {sha} 已保留"),
                None => e,
            })
        };
        let review_tests = |head: String| {
            let requested = st.read_snapshot(|db| {
                verification_requested(db, &s, rev, "test_review_requested")
            })?;
            if !requested { return Ok(head); }
            step(json!({"kind":"stage","phase":"test_review","text":"协调员正在判断候选测试用例"}));
            let (agents, goal, requests, tasks) = st.read_snapshot(|db| {
                let goal = session(db, &s)?["goal"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let task_rows = rows(
                    db,
                    "SELECT t.definition AS 'definition:json',m.content AS request
                     FROM tasks t LEFT JOIN messages m ON m.id=t.source
                     WHERE t.requirement=? AND t.enabled=1 ORDER BY t.ordinal,t.rowid",
                    [&s],
                )?;
                let mut requests = Vec::with_capacity(task_rows.len());
                let mut tasks = Vec::with_capacity(task_rows.len());
                for mut row in task_rows {
                    if let Some(req) = row["request"].as_str().filter(|s| !s.trim().is_empty()) {
                        requests.push(req.to_owned());
                    }
                    tasks.push(row["definition"].take());
                }
                Ok((
                    crate::SessionRef::Repository(&s).read_agents(db)?,
                    goal,
                    requests,
                    tasks,
                ))
            })?;
            let prompt = crate::prompts::test_review_prompt(&crate::prompts::TestReviewPrompt {
                head: &head,
                base: &base,
                goal: &goal,
                requests: &requests,
                tasks: &tasks,
            });
            let mut capture =
                process::UsageCapture::from_agent_config(&agents.lead).with_purpose("test_review");
            let answer_res = st.agent.call(
                agents.lead,
                process::Invocation {
                    dir: &dir,
                    system_prompt: None,
                    prompt: &prompt,
                    schema: Some(&schema::<TestReview>()?),
                    images: &[],
                },
                &cancel,
                |event| {
                    if let Some(event) = capture.observe_raw(event) {
                        let _ = log_agent_event(&st, &root, &s, &build_attempt, &event);
                    }
                },
            );
            timeline::persist_usage_capture(
                &st,
                &s,
                &build_attempt,
                &capture,
                answer_res.is_ok(),
                cancel.is_cancelled(),
            );
            let answer = answer_res?;
            ensure!(!cancel.is_cancelled(), "候选已替换");
            apply_test_review(&dir, head, serde_json::from_str(&answer)?, &cancel)
        };
        let repair_preview = !action.uses_existing_candidate() && saved_tests.is_some() && !full;
        let replaying_full = matches!(action, CandidateAction::Resume)
            && saved_tests.as_ref().is_some_and(|tests| tests.full);
        let restore_worktree = matches!(source, CandidateSource::Restore(_));
        let merged = match source {
            CandidateSource::Saved(sha) | CandidateSource::Restore(sha) => Ok(merge::MergeOutcome {
                head: sha,
                resolved_paths: Vec::new(),
            }),
            CandidateSource::Tasks(shas) => merge_tasks(shas).and_then(|outcome| {
                let resolved_paths = outcome.resolved_paths;
                review_tests(outcome.head).map(|head| merge::MergeOutcome {
                    head,
                    resolved_paths,
                })
            }),
            CandidateSource::Rebase => {
                let delivery = delivery::Delivery::new(&root, &s, wid.clone(), rev);
                let Some(sha) = delivery.rebuild(&st, &dir, &base, &cancel) else { return };
                Ok(merge::MergeOutcome {
                    head: sha,
                    resolved_paths: Vec::new(),
                })
            }
        };
        let sha = merged.as_ref().ok().map(|outcome| outcome.head.clone());
        let current_build = |r: &Value| {
            !cancel.is_cancelled()
                && r["state"] == "building"
                && r["candidate_run"] == wid
                && r["rev"] == rev
                && r["dir"].as_str() == dir.to_str()
        };
        let result = merged.and_then(|outcome| {
            let merge::MergeOutcome {
                head: sha,
                resolved_paths,
            } = outcome;
            if restore_worktree {
                let path = dir.to_str().context("候选工作区路径无效")?;
                fs::create_dir_all(dir.parent().context("缺少工作区父目录")?)?;
                project::git_cancellable(
                    Path::new(&root),
                    &["worktree", "add", "--detach", path, &sha],
                    &cancel,
                )?;
                project::check_candidate(&dir, &sha, &cancel)?;
            }
            st.write(&root, |db| {
                ensure!(!cancel.is_cancelled() && db.execute("UPDATE sessions SET candidate=? WHERE id=? AND rev=? AND state='building' AND dir=? AND candidate_run=? AND (candidate IS NULL OR candidate=?)", params![sha, s, rev, dir.to_str(), wid, sha])? == 1, "候选已替换");
                record_conflict_resolved(
                    db,
                    &s,
                    &build_attempt,
                    rev,
                    &sha,
                    ConflictSource::Synthesis,
                    &resolved_paths,
                )
            })?;
            if !matches!(action, CandidateAction::Rebase { .. }) {
                prepare_squash(&st, &root, &s, &build_attempt, &base, &sha, &cancel);
            }
            let skip_module_verification = st.read_snapshot(|db| {
                let r = session(db, &s)?;
                ensure!(current_build(&r), "候选已替换");
                Ok(r["skip_module_verification"] == 1)
            })?;
            let optional = (!matches!(action, CandidateAction::Verify) && !full && !replaying_full)
                .then_some(VerificationScope::Module);
            if let Some(kind) = optional && skip_module_verification {
                run.skipped(kind)?;
                return Ok(VerificationOutcome::Ready(CandidateTests::new(None, false, false)));
            }
            let tests = if repair_preview { saved_tests.and_then(CandidateTests::focused) } else { saved_tests };
            let tests = if full && action.uses_existing_candidate() {
                match project::verification_command(&dir,&cancel)? {
                    Some(command) if !tests.as_ref().is_some_and(|known| known.full && known.command.as_ref() == Some(&command)) =>
                        Some(CandidateTests::new(Some(command), true, true)),
                    _ => tests,
                }
            } else { tests };
            let tests = match tests {
                Some(tests) => tests,
                None => preview_tests(&dir, &base, &sha, full, &cancel)?,
            };
            let Some(result) = run.verify(&scope, &dir, &sha, rev, tests, optional)? else {
                return Ok(VerificationOutcome::Ready(CandidateTests::new(None, false, false)));
            };
            if let VerificationOutcome::Ready(tests) = &result {
                step(json!({"kind":"stage","phase":"candidate_ready",
                    "text":if tests.passed() { "候选合成完成" } else { "候选合成完成，尚未验证" }}));
            }
            Ok(result)
        });
        let gate = st.gate("session", &s);
        let _guard = gate.lock().expect("session lock poisoned");
        let Ok(r) = st.read_snapshot(|db| session(db, &s)) else { return };
        if r["state"] != "building" || r["candidate_run"] != wid ||
            r["rev"] != rev || r["dir"].as_str() != dir.to_str() ||
            (r["candidate"].is_string() && r["candidate"].as_str() != sha.as_deref()) {
            return;
        }
        let Some(stopping) = st.finish_candidate(&s, &cancel) else { return };
        if !stopping && cancel.is_cancelled() { return; }
        let mut verified = None;
        let outcome = match result {
            _ if stopping => Ok("stopped"),
            Ok(VerificationOutcome::Repair { failure, reason }) => {
                st.cancel(&s, Some("squash-draft"));
                st.cancel(&s, Some("candidate-review"));
                let dispatched = st.write(&root, |db| {
                    let r = session(db, &s)?;
                    ensure!(current_build(&r) && r["candidate"] == failure["candidate"] && r["plan"].is_null() && r["analyzing"] == 0, "会话已更新，自动返修已停止");
                    dispatch_verification_repair(db, &s, &failure, reason)
                });
                match dispatched {
                    Ok(repair_post) => {
                        drop(_guard);
                        st.emit_board_event(board::BoardEvent::PostCreated {
                            root: root.clone(),
                            post: repair_post,
                        });
                        let _ = schedule(&st, &root, &s);
                        return;
                    }
                    Err(e) => Err(e.context(format!("返修派发失败。\n{}", field(&failure, "error").unwrap_or_default()))),
                }
            }
            Ok(VerificationOutcome::Ready(tests)) => {
                verified = Some(tests);
                Ok("artifact_ready")
            }
            Err(e) => Err(e),
        };
        let outcome = st.write(&root, |db| {
            let mut pass_event_id = None;
            if let Some(tests) = verified {
                let passed = tests.passed();
                let mut ev = json!({
                    "kind":"verification","candidate":sha,"rev":rev,"passed":passed,
                    "status":if passed { "passed" } else { "unverified" },
                    "command":tests.command,"complete":tests.complete,"full":tests.full,"environment":tests.environment,"configuration":tests.configuration,
                });
                tests.attach_verification_metadata(&mut ev);
                let event_id = log_returning_id(db, &s, None, Some(&build_attempt), &ev)?;
                if passed {
                    pass_event_id = Some(event_id);
                }
                if let (Some(previous), Some(candidate)) = (&retained, &sha)
                    && candidate != previous
                {
                    db.execute("UPDATE worktrees SET artifact=? WHERE requirement=? AND dir=?", params![candidate, s, dir.to_str()])?;
                    delivery::save_simplification_checkpoint(db, &s, rev, candidate)?;
                }
            } else if outcome.is_err() && sha.is_some() && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM timeline WHERE requirement=? AND attempt=? AND json_extract(event,'$.kind')='verification' AND json_extract(event,'$.status')='failed')",
                params![s,build_attempt], |r| r.get::<_,bool>(0),
            )? {
                log(db, &s, None, Some(&build_attempt), &json!({"kind":"verification","candidate":sha,"rev":rev,"passed":false,"status":"failed","full":full || replaying_full}))?;
            }
            let (state, error) = match outcome {
                Ok(state) => (state, None),
                Err(e) => ("failed", Some(format!("{e:#}"))),
            };
            if let Some(message) = &error {
                log(db, &s, None, Some(&build_attempt), &json!({"kind":"error","error":message}))?;
            }
            let changed = db.execute("UPDATE sessions SET state=?,candidate=?,error=? WHERE id=? AND rev=? AND state IN ('building','delivering') AND dir=?", params![state, sha, error, s, rev, dir.to_str()])?;
            let review_version = if changed == 1
                && state == "artifact_ready"
                && sha.is_some()
                && matches!(
                    action,
                    CandidateAction::Merge
                        | CandidateAction::Resolve
                        | CandidateAction::Verify
                        | CandidateAction::Resume
                        | CandidateAction::PromoteDirect
                ) {
                review::claim(db, &s, &build_attempt)?
            } else {
                None
            };
            Ok((changed == 1).then_some((state, review_version, pass_event_id)))
        });
        drop(_guard);
        if let Ok(Some((state, review_version, pass_event_id))) = outcome {
            if state == "artifact_ready"
                && let Some(event_id) = pass_event_id
            {
                memory_auto::on_verification_recovered(
                    &st,
                    &root,
                    &s,
                    rev,
                    &dir,
                    &base,
                    sha.as_deref(),
                    event_id,
                );
            }
            if let (Some(version), Some(sha)) = (review_version, sha) {
                review::spawn_advisory(&st, &root, &s, version, dir, base, sha);
            }
            st.notify("attention");
            crate::gateway::repo_notice(
                &root,
                &s,
                match state {
                    "artifact_ready" => "候选已就绪，请审查",
                    "stopped" => "候选已停止",
                    _ => "候选合成或验证失败",
                },
                None,
            );
        }
    });
    Ok(())
}

pub(crate) fn trigger_verify(st: &Arc<State>, root: &str, s: &str) -> Result<()> {
    candidate(st, root, s, CandidateAction::Verify)
}

pub(crate) fn stop_candidate(st: &State, b: &Value) -> Result<Value> {
    st.stop_candidate(
        field(b, "root")?,
        field(b, "requirement")?,
        field(b, "run")?,
    )
}

#[cfg(test)]
mod tests;
