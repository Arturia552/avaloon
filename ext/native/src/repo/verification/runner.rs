use super::{
    command::{
        FilteredTest, ResourceKey, Step, StepLock, StepOutput, command_parts, filter_command,
        has_typecheck, quick_suite_steps, safe_filter, step_lock, step_resources, suite_steps,
    },
    diagnostics::{
        FailureEvidence, compact_verification_error, compact_verification_excerpt,
        error_fingerprint, failure_observations, has_duplicate_failure,
        record_verification_failure_observation, record_verification_note_observation,
        record_verification_passed_observation,
    },
    nsh_report::{parse_nsh_test_args, run_nsh_test_step},
};
use crate::process::{self, Cancellation};
use crate::repo::{
    FailureAction, FailureDecision, VerificationOutcome, assess_verification_failure, capsule, log,
    project, rows, session, typecheck,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Condvar, Mutex},
    time::Instant,
};

/// Maximum number of independent quick verification checks allowed to run concurrently.
const MAX_PARALLEL_CHECKS: usize = 4;

/// 单轮 `run_verification` 允许的最多自动重试次数。
pub(in crate::repo) const MAX_VERIFY_RETRIES: usize = 2;
/// 同一 `scope` 下允许的最多自动返修次数。
pub(in crate::repo) const MAX_VERIFY_REPAIRS: usize = 3;

pub(crate) struct CandidateTests {
    pub(crate) command: Option<String>,
    pub(crate) complete: bool,
    pub(crate) full: bool,
    pub(crate) environment: String,
    pub(crate) configuration: Value,
    pub(super) failed_cases: Vec<String>,
    focused_only: bool,
}

impl CandidateTests {
    pub(in crate::repo) fn new(command: Option<String>, complete: bool, full: bool) -> Self {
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

    pub(in crate::repo) fn attach_verification_metadata(&self, event: &mut Value) {
        if self.command.as_deref().is_some_and(has_typecheck) {
            event["reportVersion"] = json!(1);
        }
    }

    pub(in crate::repo) fn replay(event: &Value) -> Result<Self> {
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

    pub(in crate::repo) fn passed(&self) -> bool {
        self.complete && self.command.is_some()
    }

    pub(in crate::repo) fn focused(mut self) -> Option<Self> {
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

pub(in crate::repo) fn scope_repair_count(db: &Connection, s: &str, scope: &str) -> Result<usize> {
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')='verification_repair' AND json_extract(event,'$.scope')=?",
        params![s, scope],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FailureResolution {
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
pub(super) fn resolve_verification_failure(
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

pub(super) struct PlannedStep<'a> {
    pub(super) phase: &'static str,
    pub(super) command: Cow<'a, str>,
    pub(super) step: Step<'a>,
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

pub(in crate::repo) struct CancelBridge {
    child: Cancellation,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl CancelBridge {
    pub(in crate::repo) fn new(
        parent: &Cancellation,
        on_cancel: impl FnOnce() + Send + 'static,
    ) -> Result<Self> {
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

    pub(in crate::repo) fn cancel(&self) -> &Cancellation {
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

pub(in crate::repo) fn run_verification(
    work: crate::repo::CandidateRun<'_>,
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

pub(super) fn run_verification_with_runner<F>(
    work: crate::repo::CandidateRun<'_>,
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
    let crate::repo::CandidateRun {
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
        let round = retries;
        let save = |mut event: Value| {
            if matches!(event["kind"].as_str(), Some("stage" | "verification_phase")) {
                if event["phase"].is_null() {
                    event["phase"] = json!("verify");
                }
                if event["round"].is_null() {
                    event["round"] = json!(round);
                }
            }
            st.write(root, |db| {
                ensure!(!cancel.is_cancelled(), "验证已停止");
                log(db, s, None, Some(run), &event)
            })
        };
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
            {
                let gate = st.gate("session", s);
                let _guard = gate.lock().expect("session lock poisoned");
                ensure!(!cancel.is_cancelled(), "验证已停止");
                st.set_candidate_verification(s, work.token, None);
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
            "phase": "verify",
            "round": retries,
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
                    run,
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
                save(json!({
                    "kind":"stage","phase":"verify_retry","round":retries,
                    "text":format!("按原命令重试: {reason}"),"reason":reason
                }))?;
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
