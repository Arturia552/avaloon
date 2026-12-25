//! Deterministic, zero-resident-LLM team-level Watchdog with injectable clock and thresholds.
//!
//! Performs 0-latency structural stall detection on schedule/sleep/terminal transitions
//! (wait-for cycles, orphan sleeps, all-sleeping deadlocks) and lightweight periodic scans
//! for timed-out sleeps and unresolved worker blockers, escalating progressively through
//! L1 (board nudge) -> L2 (controlled `@lead` coordinator escalation) -> L3 (pause + attention).

use super::{board, log, session_read_only};
use crate::{
    process::Cancellation,
    state::{State, now},
};
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::task::JoinHandle;

/// Default periodic background scan interval (30 seconds).
pub(crate) const DEFAULT_WATCHDOG_SCAN_INTERVAL: Duration = Duration::from_secs(30);
/// Default maximum sleep wait duration before Watchdog treats a sleeping task as timed out (5 min).
pub(crate) const DEFAULT_WATCHDOG_SLEEP_TIMEOUT_MS: i64 = 5 * 60 * 1_000;
/// Default maximum age for an unresolved worker `blocker` post before Watchdog intervenes (3 min).
pub(crate) const DEFAULT_WATCHDOG_BLOCKER_TIMEOUT_MS: i64 = 3 * 60 * 1_000;
/// Default minimum interval between timed L1 -> L2 -> L3 escalation steps (1 min).
pub(crate) const DEFAULT_WATCHDOG_ESCALATION_STEP_MS: i64 = 60 * 1_000;
/// Default consecutive identical failed commands in one running attempt before Watchdog flags a loop.
pub(crate) const DEFAULT_WATCHDOG_REPEATED_COMMAND_FAILURE_THRESHOLD: usize = 3;
/// Default maximum idle duration without progress for a running worker before stall triggers (8 min).
pub(crate) const DEFAULT_WATCHDOG_ACTIVE_WORKER_STALL_TIMEOUT_MS: i64 = 8 * 60 * 1_000;
/// Default overflow compact recoveries within a single running attempt before Watchdog intervenes.
pub(crate) const DEFAULT_WATCHDOG_EXCESSIVE_CONTEXT_ROLLOVER_THRESHOLD: usize = 2;

/// Injectable millisecond wall clock for deterministic Watchdog tests.
pub(crate) trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// Default production [`Clock`] backed by [`crate::state::now`].
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        now()
    }
}

/// Configurable thresholds for deterministic team-level Watchdog checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WatchdogConfig {
    /// Background scan cadence; `Duration::ZERO` disables automatic background timer spawning.
    pub scan_interval: Duration,
    /// Maximum duration a task may stay `sleeping` without progress before timeout triggers.
    pub sleep_timeout_ms: i64,
    /// Maximum duration a worker `blocker` post may remain unresolved before Watchdog intervenes.
    pub blocker_timeout_ms: i64,
    /// Minimum wait before stepping L1 -> L2 -> L3 on time-based or non-waking incidents.
    pub escalation_step_ms: i64,
    /// Consecutive identical failed commands in a running attempt before flagging a loop; `0` disables.
    pub repeated_command_failure_threshold: usize,
    /// Maximum duration a running worker may go without progress before stall triggers; `<= 0` disables.
    pub active_worker_stall_timeout_ms: i64,
    /// Overflow compact recoveries in one running attempt before flagging; `0` disables.
    pub excessive_context_rollover_threshold: usize,
}

impl WatchdogConfig {
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            scan_interval: DEFAULT_WATCHDOG_SCAN_INTERVAL,
            sleep_timeout_ms: DEFAULT_WATCHDOG_SLEEP_TIMEOUT_MS,
            blocker_timeout_ms: DEFAULT_WATCHDOG_BLOCKER_TIMEOUT_MS,
            escalation_step_ms: DEFAULT_WATCHDOG_ESCALATION_STEP_MS,
            repeated_command_failure_threshold: DEFAULT_WATCHDOG_REPEATED_COMMAND_FAILURE_THRESHOLD,
            active_worker_stall_timeout_ms: DEFAULT_WATCHDOG_ACTIVE_WORKER_STALL_TIMEOUT_MS,
            excessive_context_rollover_threshold: DEFAULT_WATCHDOG_EXCESSIVE_CONTEXT_ROLLOVER_THRESHOLD,
        }
    }
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Progressive Watchdog intervention level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum WatchdogLevel {
    L1,
    L2,
    L3,
}

impl WatchdogLevel {
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
        }
    }
}

/// Concrete deterministic stall or active-idle condition detected for a running session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WatchdogIncident {
    WaitCycle {
        cycle: Vec<String>,
        task_ids: Vec<String>,
    },
    OrphanSleep {
        task_ids: Vec<String>,
        task_keys: Vec<String>,
        dead_targets: Vec<String>,
    },
    AllSleepingDeadlock {
        task_ids: Vec<String>,
        task_keys: Vec<String>,
    },
    SleepTimeout {
        task_ids: Vec<String>,
        task_keys: Vec<String>,
        oldest_wait_ms: i64,
    },
    UnresolvedBlocker {
        post_id: i64,
        author_key: String,
        author_task_id: Option<String>,
        age_ms: i64,
    },
    RepeatedCommandFailureLoop {
        task_id: String,
        task_key: String,
        attempt: Option<String>,
        command: String,
        failure_count: usize,
    },
    ActiveWorkerStall {
        task_id: String,
        task_key: String,
        attempt: Option<String>,
        idle_ms: i64,
    },
    ExcessiveContextRollover {
        task_id: String,
        task_key: String,
        attempt: Option<String>,
        rollover_count: usize,
    },
}

fn truncate_command_excerpt(cmd: &str, max_chars: usize) -> String {
    let count = cmd.chars().count();
    if count <= max_chars {
        return cmd.to_owned();
    }
    let prefix: String = cmd.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

impl WatchdogIncident {
    #[must_use]
    pub(crate) const fn kind(&self) -> &'static str {
        match self {
            Self::WaitCycle { .. } => "wait_cycle",
            Self::OrphanSleep { .. } => "orphan_sleep",
            Self::AllSleepingDeadlock { .. } => "all_sleeping_deadlock",
            Self::SleepTimeout { .. } => "sleep_timeout",
            Self::UnresolvedBlocker { .. } => "unresolved_blocker",
            Self::RepeatedCommandFailureLoop { .. } => "repeated_command_failure_loop",
            Self::ActiveWorkerStall { .. } => "active_worker_stall",
            Self::ExcessiveContextRollover { .. } => "excessive_context_rollover",
        }
    }

    #[must_use]
    pub(crate) const fn is_structural(&self) -> bool {
        matches!(
            self,
            Self::WaitCycle { .. } | Self::OrphanSleep { .. } | Self::AllSleepingDeadlock { .. }
        )
    }

    #[must_use]
    pub(crate) const fn is_active_worker(&self) -> bool {
        matches!(
            self,
            Self::RepeatedCommandFailureLoop { .. }
                | Self::ActiveWorkerStall { .. }
                | Self::ExcessiveContextRollover { .. }
        )
    }

    fn attempt(&self) -> Option<&str> {
        match self {
            Self::RepeatedCommandFailureLoop { attempt, .. }
            | Self::ActiveWorkerStall { attempt, .. }
            | Self::ExcessiveContextRollover { attempt, .. } => attempt.as_deref(),
            _ => None,
        }
    }

    const fn blocker_post_id(&self) -> Option<i64> {
        match self {
            Self::UnresolvedBlocker { post_id, .. } => Some(*post_id),
            _ => None,
        }
    }

    #[must_use]
    pub(crate) fn fingerprint(&self) -> String {
        match self {
            Self::WaitCycle { cycle, .. } => format!("wait_cycle:{}", cycle.join("->")),
            Self::OrphanSleep { task_keys, .. } => {
                format!("orphan_sleep:{}", task_keys.join(","))
            }
            Self::AllSleepingDeadlock { task_keys, .. } => {
                format!("all_sleeping_deadlock:{}", task_keys.join(","))
            }
            Self::SleepTimeout { task_keys, .. } => {
                format!("sleep_timeout:{}", task_keys.join(","))
            }
            Self::UnresolvedBlocker { post_id, .. } => {
                format!("unresolved_blocker:{post_id}")
            }
            Self::RepeatedCommandFailureLoop {
                task_id,
                attempt,
                command,
                ..
            } => format!(
                "repeated_command_failure_loop:{task_id}:{}:{command}",
                attempt.as_deref().unwrap_or("-")
            ),
            Self::ActiveWorkerStall {
                task_id, attempt, ..
            } => format!(
                "active_worker_stall:{task_id}:{}",
                attempt.as_deref().unwrap_or("-")
            ),
            Self::ExcessiveContextRollover {
                task_id, attempt, ..
            } => format!(
                "excessive_context_rollover:{task_id}:{}",
                attempt.as_deref().unwrap_or("-")
            ),
        }
    }

    #[must_use]
    pub(crate) fn involved_task_ids(&self) -> Vec<String> {
        match self {
            Self::WaitCycle { task_ids, .. }
            | Self::OrphanSleep { task_ids, .. }
            | Self::AllSleepingDeadlock { task_ids, .. }
            | Self::SleepTimeout { task_ids, .. } => task_ids.clone(),
            Self::UnresolvedBlocker { author_task_id, .. } => {
                author_task_id.iter().cloned().collect()
            }
            Self::RepeatedCommandFailureLoop { task_id, .. }
            | Self::ActiveWorkerStall { task_id, .. }
            | Self::ExcessiveContextRollover { task_id, .. } => vec![task_id.clone()],
        }
    }

    #[must_use]
    pub(crate) fn involved_task_keys(&self) -> Vec<String> {
        match self {
            Self::WaitCycle { cycle, .. } => cycle.clone(),
            Self::OrphanSleep { task_keys, .. }
            | Self::AllSleepingDeadlock { task_keys, .. }
            | Self::SleepTimeout { task_keys, .. } => task_keys.clone(),
            Self::UnresolvedBlocker { author_key, .. } => vec![author_key.clone()],
            Self::RepeatedCommandFailureLoop { task_key, .. }
            | Self::ActiveWorkerStall { task_key, .. }
            | Self::ExcessiveContextRollover { task_key, .. } => vec![task_key.clone()],
        }
    }

    #[must_use]
    pub(crate) fn summary(&self) -> String {
        match self {
            Self::WaitCycle { cycle, .. } => {
                let mut ring = cycle.clone();
                if let Some(first) = cycle.first().cloned() {
                    ring.push(first);
                }
                format!("检测到互等环路：{}", ring.join(" -> "))
            }
            Self::OrphanSleep {
                task_keys,
                dead_targets,
                ..
            } => format!(
                "检测到孤儿休眠：任务 [{}] 等待的目标 [{}] 已结束或不可达",
                task_keys.join(", "),
                dead_targets.join(", ")
            ),
            Self::AllSleepingDeadlock { task_keys, .. } => format!(
                "检测到全员休眠死锁：任务 [{}] 均处于休眠且无其他可推进任务",
                task_keys.join(", ")
            ),
            Self::SleepTimeout {
                task_keys,
                oldest_wait_ms,
                ..
            } => format!(
                "检测到休眠等待超时：任务 [{}] 已持续等待 {} 秒",
                task_keys.join(", "),
                oldest_wait_ms / 1_000
            ),
            Self::UnresolvedBlocker {
                post_id,
                author_key,
                age_ms,
                ..
            } => format!(
                "检测到未决 blocker：帖子 #{post_id}（来自 {author_key}）已滞留 {} 秒未获裁决或回复",
                age_ms / 1_000
            ),
            Self::RepeatedCommandFailureLoop {
                task_key,
                command,
                failure_count,
                ..
            } => format!(
                "检测到重复失败命令空转：任务 {task_key} 已连续 {failure_count} 次执行 `{}` 失败",
                truncate_command_excerpt(command, 120)
            ),
            Self::ActiveWorkerStall {
                task_key, idle_ms, ..
            } => format!(
                "检测到活跃任务无进展停滞：任务 {task_key} 已持续 {} 秒无新进展",
                idle_ms / 1_000
            ),
            Self::ExcessiveContextRollover {
                task_key,
                rollover_count,
                ..
            } => format!(
                "检测到高频上下文超限恢复：任务 {task_key} 当前轮次已连续触发 {rollover_count} 次超限紧凑恢复"
            ),
        }
    }
}

/// Result returned when [`check_session`] or [`scan_session`] takes an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WatchdogAction {
    pub level: WatchdogLevel,
    pub issue: WatchdogIncident,
}

#[derive(Debug, Clone)]
struct IncidentState {
    rev: i64,
    fingerprint: String,
    level: WatchdogLevel,
    last_action_at: i64,
    l1_woke_tasks: bool,
    l2_escalated: bool,
    is_active_worker: bool,
    attempt: Option<String>,
    involved_task_ids: Vec<String>,
    blocker_post_id: Option<i64>,
}

impl IncidentState {
    fn new(
        rev: i64,
        issue: &WatchdogIncident,
        level: WatchdogLevel,
        now_ms: i64,
        l1_woke_tasks: bool,
        l2_escalated: bool,
    ) -> Self {
        Self {
            rev,
            fingerprint: issue.fingerprint(),
            level,
            last_action_at: now_ms,
            l1_woke_tasks,
            l2_escalated,
            is_active_worker: issue.is_active_worker(),
            attempt: issue.attempt().map(str::to_owned),
            involved_task_ids: issue.involved_task_ids(),
            blocker_post_id: issue.blocker_post_id(),
        }
    }
}

struct WatchdogInner {
    clock: Arc<dyn Clock>,
    config: WatchdogConfig,
    incidents: HashMap<String, IncidentState>,
    /// Tracks sessions currently running a Watchdog check; `true` means another transition
    /// arrived mid-check and requires one immediate recheck pass before exiting.
    in_flight: HashMap<String, bool>,
    shutdown: bool,
    cancel: Option<Cancellation>,
    scan_task: Option<JoinHandle<()>>,
}

impl Default for WatchdogInner {
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            config: WatchdogConfig::default(),
            incidents: HashMap::new(),
            in_flight: HashMap::new(),
            shutdown: false,
            cancel: None,
            scan_task: None,
        }
    }
}

struct InFlightGuard<'a> {
    watchdog: &'a Watchdog,
    session_id: String,
    released: bool,
}

impl InFlightGuard<'_> {
    /// Returns `true` and clears the dirty flag if another transition arrived mid-check;
    /// otherwise releases the in-flight entry and returns `false`.
    fn take_recheck_or_release(&mut self) -> bool {
        if self.released {
            return false;
        }
        let mut inner = self
            .watchdog
            .inner
            .lock()
            .expect("watchdog lock poisoned");
        if inner.shutdown {
            inner.in_flight.remove(&self.session_id);
            self.released = true;
            return false;
        }
        if let Some(dirty) = inner.in_flight.get_mut(&self.session_id)
            && *dirty
        {
            *dirty = false;
            return true;
        }
        inner.in_flight.remove(&self.session_id);
        self.released = true;
        false
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.watchdog
                .inner
                .lock()
                .expect("watchdog lock poisoned")
                .in_flight
                .remove(&self.session_id);
            self.released = true;
        }
    }
}

/// Deterministic team-level Watchdog controller mounted on [`State`].
#[derive(Default)]
pub(crate) struct Watchdog {
    inner: Mutex<WatchdogInner>,
}

impl Watchdog {
    /// Creates an idle Watchdog with the system clock and default thresholds.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Replaces the Watchdog clock (primarily for deterministic tests).
    #[cfg(test)]
    pub(crate) fn set_clock(&self, clock: Arc<dyn Clock>) {
        self.inner
            .lock()
            .expect("watchdog lock poisoned")
            .clock = clock;
    }

    /// Replaces the Watchdog threshold configuration (primarily for deterministic tests).
    #[cfg(test)]
    pub(crate) fn set_config(&self, config: WatchdogConfig) {
        self.inner
            .lock()
            .expect("watchdog lock poisoned")
            .config = config;
    }

    /// Returns whether the background periodic scan task is currently running.
    #[cfg(test)]
    pub(crate) fn is_background_running(&self) -> bool {
        self.inner
            .lock()
            .expect("watchdog lock poisoned")
            .scan_task
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
    }

    /// Clears tracked Watchdog incident state for `session_id` (e.g., on manual resume or wake).
    pub(crate) fn reset_session(&self, session_id: &str) {
        self.inner
            .lock()
            .expect("watchdog lock poisoned")
            .incidents
            .remove(session_id);
    }

    /// Returns whether `session_id` currently has an active tracked Watchdog incident.
    #[must_use]
    pub(crate) fn has_incident(&self, session_id: &str) -> bool {
        self.inner
            .lock()
            .expect("watchdog lock poisoned")
            .incidents
            .contains_key(session_id)
    }

    /// Lazily spawns the lightweight periodic scan timer if not already running.
    /// Holds only `Weak<State>` so dropping [`State`] never leaks or cycles.
    pub(crate) fn ensure_started(&self, st: &Arc<State>) {
        let mut inner = self.inner.lock().expect("watchdog lock poisoned");
        if inner.shutdown || inner.config.scan_interval.is_zero() {
            return;
        }
        if inner
            .scan_task
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
        {
            return;
        }
        let Ok(rt) = crate::process::runtime() else {
            return;
        };
        let cancel = Cancellation::default();
        let loop_cancel = cancel.clone();
        let state_weak = Arc::downgrade(st);
        let handle = rt.spawn(async move {
            run_periodic_scan(state_weak, loop_cancel).await;
        });
        inner.cancel = Some(cancel);
        inner.scan_task = Some(handle);
    }

    /// Stops any active periodic scan loop and prevents further background restarts.
    pub(crate) fn shutdown(&self) {
        let (cancel, handle) = {
            let mut inner = self.inner.lock().expect("watchdog lock poisoned");
            inner.shutdown = true;
            inner.incidents.clear();
            (inner.cancel.take(), inner.scan_task.take())
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        if let Some(handle) = handle {
            handle.abort();
        }
    }

    fn try_enter_session(&self, session_id: &str) -> Option<InFlightGuard<'_>> {
        let mut inner = self.inner.lock().expect("watchdog lock poisoned");
        if inner.shutdown {
            return None;
        }
        if let Some(dirty) = inner.in_flight.get_mut(session_id) {
            *dirty = true;
            return None;
        }
        inner.in_flight.insert(session_id.to_owned(), false);
        Some(InFlightGuard {
            watchdog: self,
            session_id: session_id.to_owned(),
            released: false,
        })
    }

    fn snapshot_clock_and_config(&self) -> (Arc<dyn Clock>, WatchdogConfig) {
        let inner = self.inner.lock().expect("watchdog lock poisoned");
        (Arc::clone(&inner.clock), inner.config)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn run_periodic_scan(state: Weak<State>, cancel: Cancellation) {
    loop {
        let Some(st) = state.upgrade() else {
            break;
        };
        let interval = st
            .watchdog
            .inner
            .lock()
            .expect("watchdog lock poisoned")
            .config
            .scan_interval;
        if interval.is_zero() {
            break;
        }
        drop(st);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(interval) => {}
        }
        let Some(st) = state.upgrade() else {
            break;
        };
        let scan_state = Arc::clone(&st);
        drop(st);
        let _ = tokio::task::spawn_blocking(move || {
            let _ = scan_once(&scan_state);
        })
        .await;
    }
}

/// Invoked at 0 latency on `schedule`, task sleep commit, and task/escalation terminal transitions.
pub(crate) fn on_transition(st: &Arc<State>, root: &str, session_id: &str) {
    if let Err(err) = check_session(st, root, session_id, false) {
        log::debug!("Watchdog 跃迁检测异常 ({session_id}): {err:#}");
    }
}

/// Returns all running non-read-only sessions with sleeping/running tasks or active worker blockers
/// that need periodic Watchdog inspection.
///
/// # Errors
/// Returns an error if querying active sessions from SQLite fails.
pub(crate) fn find_sessions_needing_scan(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = db.prepare_cached(
        "SELECT s.root, s.id
         FROM sessions s
         WHERE s.state = 'running'
           AND s.read_only = 0
           AND s.plan IS NULL
           AND s.candidate IS NULL
           AND (
               EXISTS(
                   SELECT 1 FROM tasks t
                   WHERE t.requirement = s.id AND t.enabled = 1 AND t.state IN ('sleeping', 'running')
               )
               OR EXISTS(
                   SELECT 1 FROM board_posts p
                   WHERE p.requirement = s.id
                     AND p.kind = 'blocker'
                     AND p.author_kind = 'worker'
                     AND NOT EXISTS(
                         SELECT 1 FROM board_posts newer
                         WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
                     )
               )
           )
         ORDER BY s.rowid ASC",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Runs a full Watchdog scan (structural, timed, and active-worker detectors) for one session.
///
/// # Errors
/// Returns an error if SQLite inspection or intervention persistence fails.
pub(crate) fn scan_session(
    st: &Arc<State>,
    root: &str,
    session_id: &str,
) -> Result<Option<WatchdogAction>> {
    check_session(st, root, session_id, true)
}

/// Runs one lightweight periodic sweep across all running non-read-only sessions that have
/// sleeping tasks, active running tasks, or active worker blockers.
///
/// # Errors
/// Returns an error if querying active sessions from SQLite fails.
pub(crate) fn scan_once(st: &Arc<State>) -> Result<Vec<(String, WatchdogAction)>> {
    let candidates = st.read(find_sessions_needing_scan)?;
    let mut actions = Vec::new();
    for (root, session_id) in candidates {
        if let Some(action) = scan_session(st, &root, &session_id)? {
            actions.push((session_id, action));
        }
    }
    Ok(actions)
}

#[derive(Debug, Clone)]
struct RunningTaskRuntime {
    id: String,
    key: String,
    attempt: Option<String>,
    stopping: bool,
}

struct SessionObservation {
    rev: i64,
    tasks: Vec<board::ActiveTask>,
    running_tasks: Vec<RunningTaskRuntime>,
    has_sleeping: bool,
    has_running: bool,
    has_worker_blocker: bool,
    coordinator_busy: bool,
    issue: Option<WatchdogIncident>,
}

fn load_running_tasks(
    db: &Connection,
    session_id: &str,
    tasks: &[board::ActiveTask],
) -> Result<Vec<RunningTaskRuntime>> {
    let mut meta_by_id: HashMap<String, (Option<String>, String)> = HashMap::new();
    let mut stmt = db.prepare_cached(
        "SELECT id, current_attempt, stage
         FROM tasks
         WHERE requirement = ?1 AND enabled = 1 AND state = 'running'",
    )?;
    for row in stmt.query_map([session_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (id, attempt, stage) = row?;
        meta_by_id.insert(id, (attempt, stage));
    }

    let mut out = Vec::new();
    for task in tasks {
        if task.state != "running" {
            continue;
        }
        let (attempt, stage) = meta_by_id.remove(&task.id).unwrap_or_default();
        let stopping = matches!(stage.as_str(), "自动核验执行者停止" | "等待执行者停止");
        out.push(RunningTaskRuntime {
            id: task.id.clone(),
            key: task.key.clone(),
            attempt: attempt.filter(|s| !s.is_empty()),
            stopping,
        });
    }
    out.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

fn observe_session(
    db: &Connection,
    root: &str,
    session_id: &str,
    now_ms: i64,
    config: &WatchdogConfig,
    include_timed: bool,
) -> Result<Option<SessionObservation>> {
    let Some(r) = crate::state::rows(
        db,
        "SELECT id, root, state, rev, analyzing, plan, candidate, question, read_only
         FROM sessions WHERE id = ?1",
        [session_id],
    )?
    .pop() else {
        return Ok(None);
    };
    if r["root"].as_str() != Some(root)
        || session_read_only(&r)
        || r["state"].as_str() != Some("running")
        || r["plan"].is_string()
        || r["candidate"].is_string()
        || !r["question"].is_null()
    {
        return Ok(None);
    }

    let rev = r["rev"].as_i64().context("缺少会话版本")?;
    let tasks = board::load_active_tasks(db, session_id)?;
    let has_running = tasks.iter().any(|t| t.state == "running");
    let running_tasks = if has_running {
        load_running_tasks(db, session_id, &tasks)?
    } else {
        Vec::new()
    };

    let has_sleeping = tasks.iter().any(|t| t.state == "sleeping");
    let has_worker_blocker: bool = db.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM board_posts p
             WHERE p.requirement = ?1
               AND p.kind = 'blocker'
               AND p.author_kind = 'worker'
               AND NOT EXISTS(
                   SELECT 1 FROM board_posts newer
                   WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
               )
         )",
        [session_id],
        |row| row.get(0),
    )?;

    // Wait while coordinator analysis or queued escalation/message is already in progress.
    let coordinator_busy = r["analyzing"] == 1
        || db.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM messages WHERE requirement = ?1 AND analysis_state IN ('queued', 'running')
             ) OR EXISTS(
                 SELECT 1 FROM timeline
                 WHERE requirement = ?1 AND task IS NULL
                   AND json_extract(event, '$.kind') = 'board_escalation'
                   AND json_extract(event, '$.rev') = ?2
                   AND json_extract(event, '$.status') IN ('queued', 'running')
             )",
            params![session_id, rev],
            |row| row.get::<_, bool>(0),
        )?;
    if coordinator_busy {
        return Ok(Some(SessionObservation {
            rev,
            tasks,
            running_tasks,
            has_sleeping,
            has_running,
            has_worker_blocker,
            coordinator_busy: true,
            issue: None,
        }));
    }

    let mut cursors = HashMap::new();
    for cur in board::list_cursors(db, session_id)? {
        cursors.insert(cur.task_id.clone(), cur);
    }

    let mut issue = detect_structural_issue(&tasks, &cursors);
    if issue.is_none() && include_timed {
        issue = detect_timed_issue(
            db,
            session_id,
            &tasks,
            &running_tasks,
            &cursors,
            now_ms,
            config,
            has_worker_blocker,
        )?;
    }

    Ok(Some(SessionObservation {
        rev,
        tasks,
        running_tasks,
        has_sleeping,
        has_running,
        has_worker_blocker,
        coordinator_busy: false,
        issue,
    }))
}

fn detect_structural_issue(
    tasks: &[board::ActiveTask],
    cursors: &HashMap<String, board::BoardCursor>,
) -> Option<WatchdogIncident> {
    let by_key: BTreeMap<&str, &board::ActiveTask> =
        tasks.iter().map(|t| (t.key.as_str(), t)).collect();

    let sleeping: Vec<&board::ActiveTask> = tasks.iter().filter(|t| t.state == "sleeping").collect();
    if sleeping.is_empty() {
        return None;
    }

    // 1. Wait-for cycle detection (combining sleep_wait_for and unsatisfied dependsOn).
    if let Some(cycle) = find_wait_cycle(&by_key, cursors) {
        let task_ids = cycle
            .iter()
            .filter_map(|k| by_key.get(k.as_str()).map(|t| t.id.clone()))
            .collect();
        return Some(WatchdogIncident::WaitCycle { cycle, task_ids });
    }

    let running_count = tasks.iter().filter(|t| t.state == "running").count();
    let schedulable_waiting = tasks
        .iter()
        .filter(|t| {
            t.state == "waiting"
                && t.depends_on.iter().all(|dep| {
                    by_key
                        .get(dep.as_str())
                        .is_some_and(|d| d.state == "artifact_ready")
                })
        })
        .count();

    // 2. Orphan sleep detection: sleeping tasks whose explicit wait_for targets are all dead/unreachable.
    let mut orphan_ids = Vec::new();
    let mut orphan_keys = Vec::new();
    let mut dead_targets = BTreeSet::new();
    for task in &sleeping {
        let wait_for = cursors
            .get(&task.id)
            .map(|c| c.sleep_wait_for.as_slice())
            .unwrap_or(&[]);
        if wait_for.is_empty() {
            continue;
        }
        let mut any_alive = false;
        let mut task_dead = Vec::new();
        for target in wait_for {
            if is_wait_target_alive(target, &by_key, cursors, &mut HashSet::new()) {
                any_alive = true;
            } else {
                task_dead.push(target.clone());
            }
        }
        if !any_alive {
            orphan_ids.push(task.id.clone());
            orphan_keys.push(task.key.clone());
            for dead in task_dead {
                dead_targets.insert(dead);
            }
        }
    }
    if !orphan_keys.is_empty() {
        orphan_keys.sort();
        return Some(WatchdogIncident::OrphanSleep {
            task_ids: orphan_ids,
            task_keys: orphan_keys,
            dead_targets: dead_targets.into_iter().collect(),
        });
    }

    // 3. All-sleeping deadlock: zero running tasks, zero schedulable waiting tasks, no human wait.
    if running_count == 0 && schedulable_waiting == 0 {
        let waiting_on_user = sleeping.iter().any(|t| {
            cursors.get(&t.id).is_some_and(|c| {
                c.sleep_wait_for
                    .iter()
                    .any(|w| w.eq_ignore_ascii_case(board::USER_KEY))
            })
        });
        if !waiting_on_user {
            let mut task_keys: Vec<String> = sleeping.iter().map(|t| t.key.clone()).collect();
            task_keys.sort();
            let task_ids: Vec<String> = task_keys
                .iter()
                .filter_map(|k| by_key.get(k.as_str()).map(|t| t.id.clone()))
                .collect();
            return Some(WatchdogIncident::AllSleepingDeadlock {
                task_ids,
                task_keys,
            });
        }
    }

    None
}

fn find_wait_cycle(
    by_key: &BTreeMap<&str, &board::ActiveTask>,
    cursors: &HashMap<String, board::BoardCursor>,
) -> Option<Vec<String>> {
    let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (&key, task) in by_key {
        if !matches!(task.state.as_str(), "sleeping" | "waiting") {
            continue;
        }
        let entry = edges.entry(key).or_default();
        if task.state == "sleeping"
            && let Some(cur) = cursors.get(&task.id)
        {
            for target in &cur.sleep_wait_for {
                if let Some((&target_key, target_task)) = by_key.get_key_value(target.as_str())
                    && target_key != key
                    && matches!(target_task.state.as_str(), "sleeping" | "waiting")
                {
                    entry.insert(target_key);
                }
            }
        }
        for dep in &task.depends_on {
            if let Some((&dep_key, dep_task)) = by_key.get_key_value(dep.as_str())
                && dep_key != key
                && matches!(dep_task.state.as_str(), "sleeping" | "waiting")
            {
                entry.insert(dep_key);
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Color {
        White,
        Gray,
        Black,
    }

    fn dfs<'a>(
        node: &'a str,
        edges: &BTreeMap<&'a str, BTreeSet<&'a str>>,
        by_key: &BTreeMap<&'a str, &board::ActiveTask>,
        colors: &mut HashMap<&'a str, Color>,
        stack: &mut Vec<&'a str>,
    ) -> Option<Vec<String>> {
        colors.insert(node, Color::Gray);
        stack.push(node);
        if let Some(neighbors) = edges.get(node) {
            for &next in neighbors {
                match colors.get(next).copied().unwrap_or(Color::White) {
                    Color::Gray => {
                        if let Some(pos) = stack.iter().position(|&n| n == next) {
                            let slice = &stack[pos..];
                            if slice.iter().any(|&k| {
                                by_key.get(k).is_some_and(|t| t.state == "sleeping")
                            }) {
                                let mut cycle: Vec<String> =
                                    slice.iter().map(|s| (*s).to_owned()).collect();
                                if let Some((min_idx, _)) =
                                    cycle.iter().enumerate().min_by(|a, b| a.1.cmp(b.1))
                                {
                                    cycle.rotate_left(min_idx);
                                }
                                return Some(cycle);
                            }
                        }
                    }
                    Color::White => {
                        if let Some(found) = dfs(next, edges, by_key, colors, stack) {
                            return Some(found);
                        }
                    }
                    Color::Black => {}
                }
            }
        }
        stack.pop();
        colors.insert(node, Color::Black);
        None
    }

    let mut colors: HashMap<&str, Color> = HashMap::new();
    let mut stack = Vec::new();
    for &node in edges.keys() {
        if colors.get(node).copied().unwrap_or(Color::White) == Color::White
            && let Some(cycle) = dfs(node, &edges, by_key, &mut colors, &mut stack)
        {
            return Some(cycle);
        }
    }
    None
}

fn is_wait_target_alive(
    target: &str,
    by_key: &BTreeMap<&str, &board::ActiveTask>,
    cursors: &HashMap<String, board::BoardCursor>,
    visiting: &mut HashSet<String>,
) -> bool {
    if target.eq_ignore_ascii_case(board::USER_KEY) {
        return true;
    }
    if board::is_lead_key(target) {
        // Coordinator busy/queued cases were filtered out before structural detection.
        return false;
    }
    let Some(task) = by_key.get(target) else {
        return false;
    };
    if !visiting.insert(task.key.clone()) {
        return false;
    }
    let alive = match task.state.as_str() {
        "running" => true,
        "waiting" => task.depends_on.iter().all(|dep| {
            by_key.get(dep.as_str()).is_some_and(|d| {
                d.state == "artifact_ready" || is_wait_target_alive(dep, by_key, cursors, visiting)
            })
        }),
        "sleeping" => cursors.get(&task.id).is_some_and(|c| {
            c.sleep_wait_for
                .iter()
                .any(|next| is_wait_target_alive(next, by_key, cursors, visiting))
        }),
        _ => false,
    };
    visiting.remove(&task.key);
    alive
}

fn normalize_command_signature(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandOutcomeKind {
    Running,
    Failed,
    NonFailed,
}

struct RecordedCommand {
    command: String,
    state: CommandOutcomeKind,
}

struct TaskRuntimeStats {
    overflow_rollover_count: usize,
    trailing_failed_command: Option<(String, usize)>,
    last_progress_at: Option<i64>,
}

fn collect_running_task_stats(
    db: &Connection,
    session_id: &str,
    task: &RunningTaskRuntime,
) -> Result<TaskRuntimeStats> {
    let mut stmt = db.prepare_cached(
        "SELECT at, event
         FROM timeline
         WHERE requirement = ?1
           AND task = ?2
           AND ((?3 IS NOT NULL AND attempt = ?3) OR (?3 IS NULL AND attempt IS NULL))
         ORDER BY id ASC",
    )?;
    let mut rows = stmt.query(params![session_id, &task.id, task.attempt.as_deref()])?;

    let mut attempt_started_at: Option<i64> = None;
    let mut last_progress_at: Option<i64> = None;
    let mut compact_recovery_events = 0_usize;
    let mut max_recovery_count = 0_usize;
    let mut commands: Vec<RecordedCommand> = Vec::new();
    let mut command_by_op: HashMap<String, usize> = HashMap::new();

    while let Some(row) = rows.next()? {
        let at: i64 = row.get(0)?;
        let raw_event = row.get_ref(1)?.as_str()?;
        let Ok(ev) = serde_json::from_str::<serde_json::Value>(raw_event) else {
            continue;
        };
        let kind = ev["kind"].as_str().unwrap_or("");
        attempt_started_at = Some(attempt_started_at.map_or(at, |prev| prev.min(at)));

        let is_bookkeeping = matches!(
            kind,
            "usage"
                | "context_usage"
                | "acp"
                | "thread"
                | "codex_fork"
                | "turn_status"
                | "watchdog"
        );
        if !is_bookkeeping {
            last_progress_at = Some(last_progress_at.map_or(at, |prev| prev.max(at)));
        }

        if kind == "worker_context_rollover" {
            let trigger = ev["trigger"].as_str();
            let recovery_count = ev["recoveryCount"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(0);
            let is_overflow_recovery = trigger == Some("compact_recovery")
                || (trigger != Some("proactive") && recovery_count > 0);
            if is_overflow_recovery {
                compact_recovery_events += 1;
                max_recovery_count = max_recovery_count.max(recovery_count);
            }
        } else if kind == "command" {
            let command = ev["command"]
                .as_str()
                .map(normalize_command_signature)
                .unwrap_or_default();
            let state = match ev["outcome"].as_str() {
                Some("failed") => CommandOutcomeKind::Failed,
                Some(_) => CommandOutcomeKind::NonFailed,
                None => match ev["exit"].as_i64() {
                    Some(0) => CommandOutcomeKind::NonFailed,
                    Some(_) => CommandOutcomeKind::Failed,
                    None => CommandOutcomeKind::Running,
                },
            };
            if let Some(op) = ev["op"].as_str().filter(|s| !s.is_empty()) {
                if let Some(&idx) = command_by_op.get(op) {
                    if !command.is_empty() {
                        commands[idx].command = command;
                    }
                    commands[idx].state = state;
                } else {
                    let idx = commands.len();
                    command_by_op.insert(op.to_owned(), idx);
                    commands.push(RecordedCommand { command, state });
                }
            } else {
                commands.push(RecordedCommand { command, state });
            }
        }
    }

    let last_board_post_at: Option<i64> = db.query_row(
        "SELECT max(created_at)
         FROM board_posts
         WHERE requirement = ?1
           AND author_task_id = ?2
           AND (?3 IS NULL OR author_attempt IS NULL OR author_attempt = ?3)",
        params![session_id, &task.id, task.attempt.as_deref()],
        |r| r.get(0),
    )?;
    if let Some(post_at) = last_board_post_at {
        last_progress_at = Some(last_progress_at.map_or(post_at, |prev| prev.max(post_at)));
    }

    let mut trailing_failed_command: Option<(String, usize)> = None;
    for entry in commands.iter().rev() {
        match entry.state {
            CommandOutcomeKind::Running => continue,
            CommandOutcomeKind::NonFailed => break,
            CommandOutcomeKind::Failed => {
                if entry.command.is_empty() {
                    break;
                }
                match &mut trailing_failed_command {
                    None => {
                        trailing_failed_command = Some((entry.command.clone(), 1));
                    }
                    Some((cmd, count)) if *cmd == entry.command => {
                        *count += 1;
                    }
                    Some(_) => break,
                }
            }
        }
    }

    Ok(TaskRuntimeStats {
        overflow_rollover_count: compact_recovery_events.max(max_recovery_count),
        trailing_failed_command,
        last_progress_at: last_progress_at.or(attempt_started_at),
    })
}

fn detect_active_worker_issue(
    db: &Connection,
    session_id: &str,
    running_tasks: &[RunningTaskRuntime],
    now_ms: i64,
    config: &WatchdogConfig,
) -> Result<Option<WatchdogIncident>> {
    if running_tasks.is_empty()
        || (config.excessive_context_rollover_threshold == 0
            && config.repeated_command_failure_threshold == 0
            && config.active_worker_stall_timeout_ms <= 0)
    {
        return Ok(None);
    }

    let mut collected: Vec<(&RunningTaskRuntime, TaskRuntimeStats)> = Vec::new();
    for task in running_tasks {
        if task.stopping {
            continue;
        }
        let stats = collect_running_task_stats(db, session_id, task)?;
        collected.push((task, stats));
    }

    if config.excessive_context_rollover_threshold > 0 {
        for (task, stats) in &collected {
            if stats.overflow_rollover_count >= config.excessive_context_rollover_threshold {
                return Ok(Some(WatchdogIncident::ExcessiveContextRollover {
                    task_id: task.id.clone(),
                    task_key: task.key.clone(),
                    attempt: task.attempt.clone(),
                    rollover_count: stats.overflow_rollover_count,
                }));
            }
        }
    }

    if config.repeated_command_failure_threshold > 0 {
        for (task, stats) in &collected {
            if let Some((command, failure_count)) = &stats.trailing_failed_command
                && *failure_count >= config.repeated_command_failure_threshold
            {
                return Ok(Some(WatchdogIncident::RepeatedCommandFailureLoop {
                    task_id: task.id.clone(),
                    task_key: task.key.clone(),
                    attempt: task.attempt.clone(),
                    command: command.clone(),
                    failure_count: *failure_count,
                }));
            }
        }
    }

    if config.active_worker_stall_timeout_ms > 0 {
        let mut worst: Option<(&RunningTaskRuntime, i64)> = None;
        for (task, stats) in &collected {
            let Some(last_at) = stats.last_progress_at else {
                continue;
            };
            let idle_ms = now_ms.saturating_sub(last_at).max(0);
            if idle_ms >= config.active_worker_stall_timeout_ms
                && worst.is_none_or(|(_, best_idle)| idle_ms > best_idle)
            {
                worst = Some((task, idle_ms));
            }
        }
        if let Some((task, idle_ms)) = worst {
            return Ok(Some(WatchdogIncident::ActiveWorkerStall {
                task_id: task.id.clone(),
                task_key: task.key.clone(),
                attempt: task.attempt.clone(),
                idle_ms,
            }));
        }
    }

    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn detect_timed_issue(
    db: &Connection,
    session_id: &str,
    tasks: &[board::ActiveTask],
    running_tasks: &[RunningTaskRuntime],
    cursors: &HashMap<String, board::BoardCursor>,
    now_ms: i64,
    config: &WatchdogConfig,
    has_worker_blocker: bool,
) -> Result<Option<WatchdogIncident>> {
    // 4. Timed-out sleeping tasks.
    let mut timed_out: Vec<(&board::ActiveTask, i64)> = Vec::new();
    for task in tasks {
        if task.state != "sleeping" {
            continue;
        }
        let Some(cur) = cursors.get(&task.id) else {
            continue;
        };
        if !cur.is_sleeping() {
            continue;
        }
        let wait_ms = now_ms.saturating_sub(cur.updated_at);
        if wait_ms >= config.sleep_timeout_ms {
            timed_out.push((task, wait_ms));
        }
    }
    if !timed_out.is_empty() {
        timed_out.sort_by(|a, b| a.0.key.cmp(&b.0.key));
        let oldest_wait_ms = timed_out.iter().map(|(_, ms)| *ms).max().unwrap_or(0);
        let task_ids = timed_out.iter().map(|(t, _)| t.id.clone()).collect();
        let task_keys = timed_out.iter().map(|(t, _)| t.key.clone()).collect();
        return Ok(Some(WatchdogIncident::SleepTimeout {
            task_ids,
            task_keys,
            oldest_wait_ms,
        }));
    }

    // 5. Unresolved worker blockers exceeding blocker_timeout_ms.
    if let Some(issue) = detect_unresolved_blocker(
        db,
        session_id,
        tasks,
        now_ms,
        config.blocker_timeout_ms,
        has_worker_blocker,
    )? {
        return Ok(Some(issue));
    }

    // 6-8. Active running worker idle/loop/rollover detection.
    detect_active_worker_issue(db, session_id, running_tasks, now_ms, config)
}

fn detect_unresolved_blocker(
    db: &Connection,
    session_id: &str,
    tasks: &[board::ActiveTask],
    now_ms: i64,
    blocker_timeout_ms: i64,
    has_worker_blocker: bool,
) -> Result<Option<WatchdogIncident>> {
    if !has_worker_blocker {
        return Ok(None);
    }
    let active = board::read_posts(
        db,
        session_id,
        &board::BoardReadQuery {
            include_superseded: false,
            limit: Some(board::MAX_READ_LIMIT),
            ..Default::default()
        },
    )?;
    let task_by_id: HashMap<&str, &board::ActiveTask> =
        tasks.iter().map(|t| (t.id.as_str(), t)).collect();
    for (idx, post) in active.posts.iter().enumerate() {
        if post.kind != board::BoardPostKind::Blocker
            || post.author_kind != board::BoardAuthorKind::Worker
        {
            continue;
        }
        let age_ms = now_ms.saturating_sub(post.created_at);
        if age_ms < blocker_timeout_ms {
            continue;
        }
        if let Some(tid) = post.author_task_id.as_deref() {
            match task_by_id.get(tid) {
                None => continue,
                Some(task) if task.state == "artifact_ready" => continue,
                Some(_) => {}
            }
        }
        let resolved = active.posts[idx + 1..].iter().any(|later| {
            if later.author_key == post.author_key {
                return false;
            }
            if later.reply_to == Some(post.id) {
                return true;
            }
            matches!(
                later.author_kind,
                board::BoardAuthorKind::Coordinator | board::BoardAuthorKind::User
            ) && matches!(
                later.kind,
                board::BoardPostKind::Decision
                    | board::BoardPostKind::Contract
                    | board::BoardPostKind::Answer
            ) && (later.mentions.is_empty()
                || later.mentions.iter().any(|m| m == &post.author_key))
        });
        if !resolved {
            return Ok(Some(WatchdogIncident::UnresolvedBlocker {
                post_id: post.id,
                author_key: post.author_key.clone(),
                author_task_id: post.author_task_id.clone(),
                age_ms,
            }));
        }
    }
    Ok(None)
}

fn incident_resolved(
    db: &Connection,
    session_id: &str,
    incident: &IncidentState,
    obs: &SessionObservation,
    checked_timed: bool,
) -> Result<bool> {
    if obs.rev != incident.rev {
        return Ok(true);
    }
    if obs.coordinator_busy {
        return Ok(false);
    }
    if incident.is_active_worker {
        if checked_timed {
            return Ok(true);
        }
        let still_same_running_attempt = incident.involved_task_ids.iter().all(|tid| {
            obs.running_tasks
                .iter()
                .any(|rt| &rt.id == tid && !rt.stopping && rt.attempt == incident.attempt)
        });
        return Ok(!still_same_running_attempt);
    }
    if let Some(post_id) = incident.blocker_post_id {
        let still_open = detect_unresolved_blocker(
            db,
            session_id,
            &obs.tasks,
            i64::MAX / 4,
            0,
            obs.has_worker_blocker,
        )?
        .is_some_and(|issue| matches!(issue, WatchdogIncident::UnresolvedBlocker { post_id: id, .. } if id == post_id));
        return Ok(!still_open);
    }
    if incident.involved_task_ids.is_empty() {
        return Ok(false);
    }
    let any_completed_or_removed = incident.involved_task_ids.iter().any(|tid| {
        match obs.tasks.iter().find(|t| &t.id == tid) {
            None => true,
            Some(task) => task.state == "artifact_ready",
        }
    });
    Ok(any_completed_or_removed)
}

#[allow(clippy::too_many_arguments)]
fn record_watchdog_post(
    db: &Connection,
    session_id: &str,
    rev: i64,
    level: WatchdogLevel,
    issue: &WatchdogIncident,
    fp: &str,
    summary: &str,
    kind: board::BoardPostKind,
    body: String,
    mentions: Vec<String>,
    limits: &board::BoardCircuitLimits,
) -> Result<i64> {
    let post = board::create_post(
        db,
        &board::BoardPostInput {
            requirement: session_id.to_owned(),
            rev: Some(rev),
            author_kind: board::BoardAuthorKind::System,
            author_task_id: None,
            author_key: String::new(),
            author_attempt: None,
            kind,
            body,
            mentions,
            reply_to: issue.blocker_post_id(),
            supersedes: None,
            pinned: false,
        },
        limits,
    )?;
    log(
        db,
        session_id,
        None,
        None,
        &json!({
            "kind": "watchdog",
            "level": level.as_str(),
            "rev": rev,
            "issue": issue.kind(),
            "incident": issue.kind(),
            "fingerprint": fp,
            "postId": post.id,
            "summary": summary,
        }),
    )?;
    Ok(post.id)
}

/// Evaluates `session_id` deterministically and performs at most one progressive Watchdog step
/// (L1 -> L2 -> L3) if warranted.
///
/// # Errors
/// Returns an error if SQLite inspection or intervention persistence fails.
pub(crate) fn check_session(
    st: &Arc<State>,
    root: &str,
    session_id: &str,
    include_timed: bool,
) -> Result<Option<WatchdogAction>> {
    let Some(mut in_flight) = st.watchdog.try_enter_session(session_id) else {
        return Ok(None);
    };

    enum CommitPlan {
        None {
            clear_incident: bool,
            arm_periodic: bool,
        },
        L1 {
            issue: WatchdogIncident,
            rev: i64,
            nudge_post_id: i64,
            woke_any: bool,
            notify_running: Vec<String>,
        },
        L2 {
            issue: WatchdogIncident,
            rev: i64,
            blocker_post_id: i64,
        },
        L3 {
            issue: WatchdogIncident,
            summary: String,
        },
    }

    fn next_watchdog_level(
        obs: &SessionObservation,
        issue: &WatchdogIncident,
        existing_incident: Option<&IncidentState>,
        now_ms: i64,
        config: &WatchdogConfig,
    ) -> Option<WatchdogLevel> {
        let fp = issue.fingerprint();
        match existing_incident {
            Some(inc) if inc.rev == obs.rev && inc.fingerprint == fp => match inc.level {
                WatchdogLevel::L1 => {
                    let step_due =
                        now_ms.saturating_sub(inc.last_action_at) >= config.escalation_step_ms;
                    if (issue.is_structural() && inc.l1_woke_tasks) || step_due {
                        Some(WatchdogLevel::L2)
                    } else {
                        None
                    }
                }
                WatchdogLevel::L2 => {
                    let step_due =
                        now_ms.saturating_sub(inc.last_action_at) >= config.escalation_step_ms;
                    if inc.l2_escalated || step_due {
                        Some(WatchdogLevel::L3)
                    } else {
                        None
                    }
                }
                WatchdogLevel::L3 => None,
            },
            _ => Some(WatchdogLevel::L1),
        }
    }

    loop {
        let (clock, config) = st.watchdog.snapshot_clock_and_config();
        let now_ms = clock.now_ms();
        let limits = st.board_limits();
        let existing_incident = st
            .watchdog
            .inner
            .lock()
            .expect("watchdog lock poisoned")
            .incidents
            .get(session_id)
            .cloned();
        let check_timed = include_timed
            || existing_incident
                .as_ref()
                .is_some_and(|inc| inc.level == WatchdogLevel::L2 && inc.l2_escalated);

        let gate = st.gate("session", session_id);
        let guard = gate.lock().expect("session lock poisoned");
        let precheck_none = st.read_snapshot(|db| -> Result<Option<CommitPlan>> {
            let Some(obs) =
                observe_session(db, root, session_id, now_ms, &config, check_timed)?
            else {
                return Ok(Some(CommitPlan::None {
                    clear_incident: true,
                    arm_periodic: false,
                }));
            };
            let arm_periodic = obs.has_sleeping || obs.has_running || obs.has_worker_blocker;
            let Some(issue) = obs.issue.as_ref() else {
                let clear = match existing_incident.as_ref() {
                    Some(inc) => incident_resolved(db, session_id, inc, &obs, check_timed)?,
                    None => false,
                };
                return Ok(Some(CommitPlan::None {
                    clear_incident: clear,
                    arm_periodic,
                }));
            };
            if next_watchdog_level(&obs, issue, existing_incident.as_ref(), now_ms, &config)
                .is_none()
            {
                return Ok(Some(CommitPlan::None {
                    clear_incident: false,
                    arm_periodic,
                }));
            }
            Ok(None)
        })?;
        let plan = if let Some(none_plan) = precheck_none {
            none_plan
        } else {
            st.write(root, |db| -> Result<CommitPlan> {
                let Some(obs) =
                    observe_session(db, root, session_id, now_ms, &config, check_timed)?
                else {
                    return Ok(CommitPlan::None {
                        clear_incident: true,
                        arm_periodic: false,
                    });
                };
                let arm_periodic = obs.has_sleeping || obs.has_running || obs.has_worker_blocker;
                let Some(issue) = obs.issue.clone() else {
                    let clear = match existing_incident.as_ref() {
                        Some(inc) => incident_resolved(db, session_id, inc, &obs, check_timed)?,
                        None => false,
                    };
                    return Ok(CommitPlan::None {
                        clear_incident: clear,
                        arm_periodic,
                    });
                };

                let Some(level) =
                    next_watchdog_level(&obs, &issue, existing_incident.as_ref(), now_ms, &config)
                else {
                    return Ok(CommitPlan::None {
                        clear_incident: false,
                        arm_periodic,
                    });
                };

                let fp = issue.fingerprint();
                let summary = issue.summary();
                match level {
                    WatchdogLevel::L1 => {
                        let nudge_post_id = record_watchdog_post(
                            db,
                            session_id,
                            obs.rev,
                            WatchdogLevel::L1,
                            &issue,
                            &fp,
                            &summary,
                            board::BoardPostKind::Notice,
                            format!(
                                "[Watchdog L1 轻推] {summary}。请相关任务核对公告板最新状态、打破等待或明确上报 @lead。"
                            ),
                            issue.involved_task_keys(),
                            &limits,
                        )?;

                        let mut woke_any = false;
                        let mut notify_running = Vec::new();
                        for tid in issue.involved_task_ids() {
                            let Some(task) = obs.tasks.iter().find(|t| t.id == tid) else {
                                continue;
                            };
                            match task.state.as_str() {
                                "running" => notify_running.push(tid),
                                "sleeping" => {
                                    let res = board::try_wake_task(
                                        db,
                                        root,
                                        &board::BoardWakeInput {
                                            requirement: session_id.to_owned(),
                                            target_task_id: tid,
                                            waker_kind: board::BoardAuthorKind::System,
                                            waker_task_id: None,
                                            waker_key: board::SYSTEM_KEY.to_owned(),
                                            rework: false,
                                        },
                                        Some(&task.depends_on),
                                        "sleeping",
                                        "Watchdog L1 唤醒",
                                        &limits,
                                    )?;
                                    if matches!(res, board::TaskWakeResult::Woken(_)) {
                                        woke_any = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                        Ok(CommitPlan::L1 {
                            issue,
                            rev: obs.rev,
                            nudge_post_id,
                            woke_any,
                            notify_running,
                        })
                    }
                    WatchdogLevel::L2 => {
                        let blocker_post_id = record_watchdog_post(
                            db,
                            session_id,
                            obs.rev,
                            WatchdogLevel::L2,
                            &issue,
                            &fp,
                            &summary,
                            board::BoardPostKind::Blocker,
                            format!(
                                "[Watchdog L2 升级裁决] {summary}。L1 公告板轻推未能恢复推进，请 @coordinator 立即裁决或调整任务。"
                            ),
                            vec![board::COORDINATOR_KEY.to_owned()],
                            &limits,
                        )?;
                        Ok(CommitPlan::L2 {
                            issue,
                            rev: obs.rev,
                            blocker_post_id,
                        })
                    }
                    WatchdogLevel::L3 => {
                        let pause_reason =
                            format!("Watchdog L3 已暂停会话：{summary}，请人工介入处理。");
                        record_watchdog_post(
                            db,
                            session_id,
                            obs.rev,
                            WatchdogLevel::L3,
                            &issue,
                            &fp,
                            &summary,
                            board::BoardPostKind::Notice,
                            format!("[Watchdog L3 暂停通知] {pause_reason}"),
                            vec![board::USER_KEY.to_owned()],
                            &limits,
                        )?;
                        db.execute(
                            "UPDATE sessions SET state = 'paused', error = ?1 WHERE id = ?2 AND state = 'running'",
                            params![pause_reason, session_id],
                        )?;
                        db.execute(
                            "UPDATE tasks SET state = 'stopped', stage = '已停止'
                             WHERE requirement = ?1 AND enabled = 1 AND state IN ('waiting', 'running')",
                            [session_id],
                        )?;
                        Ok(CommitPlan::L3 {
                            issue,
                            summary: pause_reason,
                        })
                    }
                }
            })?
        };
        drop(guard);

        match plan {
            CommitPlan::None {
                clear_incident,
                arm_periodic,
            } => {
                if clear_incident {
                    st.watchdog.reset_session(session_id);
                }
                if arm_periodic {
                    st.watchdog.ensure_started(st);
                }
                if in_flight.take_recheck_or_release() {
                    continue;
                }
                return Ok(None);
            }
            CommitPlan::L1 {
                issue,
                rev,
                nudge_post_id,
                woke_any,
                notify_running,
            } => {
                {
                    let mut inner = st.watchdog.inner.lock().expect("watchdog lock poisoned");
                    inner.incidents.insert(
                        session_id.to_owned(),
                        IncidentState::new(rev, &issue, WatchdogLevel::L1, now_ms, woke_any, false),
                    );
                }
                drop(in_flight);
                st.watchdog.ensure_started(st);
                for tid in notify_running {
                    st.notify(&format!("board_mention:{tid}:{nudge_post_id}"));
                }
                if woke_any {
                    let _ = super::worker::schedule(st, root, session_id);
                }
                return Ok(Some(WatchdogAction {
                    level: WatchdogLevel::L1,
                    issue,
                }));
            }
            CommitPlan::L2 {
                issue,
                rev,
                blocker_post_id,
            } => {
                {
                    let mut inner = st.watchdog.inner.lock().expect("watchdog lock poisoned");
                    inner.incidents.insert(
                        session_id.to_owned(),
                        IncidentState::new(rev, &issue, WatchdogLevel::L2, now_ms, false, true),
                    );
                }
                drop(in_flight);
                let escalated = super::enqueue_board_escalation(
                    st,
                    root,
                    session_id,
                    "watchdog_l2",
                    Some(blocker_post_id),
                )
                .unwrap_or(false);
                if !escalated {
                    let mut inner = st.watchdog.inner.lock().expect("watchdog lock poisoned");
                    if let Some(inc) = inner.incidents.get_mut(session_id)
                        && inc.level == WatchdogLevel::L2
                        && inc.rev == rev
                    {
                        inc.l2_escalated = false;
                    }
                }
                st.watchdog.ensure_started(st);
                return Ok(Some(WatchdogAction {
                    level: WatchdogLevel::L2,
                    issue,
                }));
            }
            CommitPlan::L3 { issue, summary } => {
                st.watchdog.reset_session(session_id);
                drop(in_flight);
                st.cancel(session_id, None);
                st.notify("attention");
                crate::gateway::repo_notice(
                    root,
                    session_id,
                    "团队协作已由 Watchdog 暂停，请介入处理",
                    Some(summary),
                );
                return Ok(Some(WatchdogAction {
                    level: WatchdogLevel::L3,
                    issue,
                }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    struct ManualClock(AtomicI64);

    impl ManualClock {
        fn new(initial_ms: i64) -> Self {
            Self(AtomicI64::new(initial_ms))
        }

        fn advance(&self, delta_ms: i64) {
            self.0.fetch_add(delta_ms, Ordering::SeqCst);
        }
    }

    impl Clock for ManualClock {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn setup_watchdog_state(clock: Arc<ManualClock>, config: WatchdogConfig) -> Result<(tempfile::TempDir, Arc<State>)> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.watchdog.set_clock(clock);
        st.watchdog.set_config(config);
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo', 'watchdog test', 'running', 1, 'main', 'base1')",
                [],
            )?;
            Ok(())
        })?;
        Ok((dir, st))
    }

    fn seed_task(
        db: &Connection,
        id: &str,
        key: &str,
        deps: &[&str],
        state: &str,
    ) -> Result<()> {
        let def = json!({
            "key": key,
            "title": key,
            "delivery": format!("deliver {key}"),
            "dependsOn": deps,
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        })
        .to_string();
        db.execute(
            "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled)
             VALUES(?1, 's1', ?2, ?3, 0, ?4, 1)",
            params![id, key, def, state],
        )?;
        Ok(())
    }

    fn seed_sleep(
        db: &Connection,
        task_id: &str,
        wait_for: &[&str],
        updated_at: i64,
    ) -> Result<()> {
        db.execute(
            "INSERT INTO board_cursors(
                requirement, task_id, last_read_post_id,
                sleep_after_post_id, sleep_reason, sleep_wait_for, updated_at
             ) VALUES ('s1', ?1, 0, 0, 'waiting', ?2, ?3)
             ON CONFLICT(requirement, task_id) DO UPDATE SET
                 sleep_after_post_id = 0,
                 sleep_reason = 'waiting',
                 sleep_wait_for = excluded.sleep_wait_for,
                 updated_at = excluded.updated_at",
            params![task_id, serde_json::to_string(wait_for)?, updated_at],
        )?;
        Ok(())
    }

    #[test]
    fn detects_wait_cycle_orphan_sleep_and_all_sleeping_deadlock_at_zero_latency() -> Result<()> {
        let clock = Arc::new(ManualClock::new(10_000));
        let cfg = WatchdogConfig {
            scan_interval: Duration::ZERO,
            sleep_timeout_ms: 60_000,
            blocker_timeout_ms: 60_000,
            escalation_step_ms: 10_000,
            ..WatchdogConfig::default()
        };

        // 1. Wait cycle: a <-> b even while unrelated c is running.
        let (_dir1, st1) = setup_watchdog_state(clock.clone(), cfg)?;
        st1.write_silent(|db| {
            seed_task(db, "t-a", "a", &[], "sleeping")?;
            seed_task(db, "t-b", "b", &[], "sleeping")?;
            seed_task(db, "t-c", "c", &[], "running")?;
            seed_sleep(db, "t-a", &["b"], 10_000)?;
            seed_sleep(db, "t-b", &["a"], 10_000)?;
            let obs = observe_session(db, "/repo", "s1", 10_000, &cfg, false)?.unwrap();
            assert_eq!(
                obs.issue,
                Some(WatchdogIncident::WaitCycle {
                    cycle: vec!["a".into(), "b".into()],
                    task_ids: vec!["t-a".into(), "t-b".into()],
                })
            );
            Ok(())
        })?;

        // 2. Mixed cycle: a sleeps waiting on b, b is waiting with dependsOn=[a].
        let (_dir2, st2) = setup_watchdog_state(clock.clone(), cfg)?;
        st2.write_silent(|db| {
            seed_task(db, "t-a", "a", &[], "sleeping")?;
            seed_task(db, "t-b", "b", &["a"], "waiting")?;
            seed_sleep(db, "t-a", &["b"], 10_000)?;
            let obs = observe_session(db, "/repo", "s1", 10_000, &cfg, false)?.unwrap();
            assert!(matches!(obs.issue, Some(WatchdogIncident::WaitCycle { .. })));
            Ok(())
        })?;

        // 3. Orphan sleep: waiting on failed / already-ready / nonexistent / idle coordinator targets.
        let (_dir3, st3) = setup_watchdog_state(clock.clone(), cfg)?;
        st3.write_silent(|db| {
            seed_task(db, "t-a", "a", &[], "sleeping")?;
            seed_task(db, "t-b", "b", &[], "failed")?;
            seed_task(db, "t-c", "c", &[], "running")?;
            seed_sleep(db, "t-a", &["b", "ghost"], 10_000)?;
            let obs = observe_session(db, "/repo", "s1", 10_000, &cfg, false)?.unwrap();
            assert_eq!(
                obs.issue,
                Some(WatchdogIncident::OrphanSleep {
                    task_ids: vec!["t-a".into()],
                    task_keys: vec!["a".into()],
                    dead_targets: vec!["b".into(), "ghost".into()],
                })
            );
            // Switching target to "user" is NOT an orphan sleep.
            seed_sleep(db, "t-a", &["user"], 10_000)?;
            let obs_user = observe_session(db, "/repo", "s1", 10_000, &cfg, false)?.unwrap();
            assert_eq!(obs_user.issue, None);
            Ok(())
        })?;

        // 4. All-sleeping deadlock with empty wait_for and no runnable tasks.
        let (_dir4, st4) = setup_watchdog_state(clock, cfg)?;
        st4.write_silent(|db| {
            seed_task(db, "t-a", "a", &[], "sleeping")?;
            seed_task(db, "t-b", "b", &["a"], "waiting")?;
            seed_sleep(db, "t-a", &[], 10_000)?;
            let obs = observe_session(db, "/repo", "s1", 10_000, &cfg, false)?.unwrap();
            assert_eq!(
                obs.issue,
                Some(WatchdogIncident::AllSleepingDeadlock {
                    task_ids: vec!["t-a".into()],
                    task_keys: vec!["a".into()],
                })
            );
            Ok(())
        })
    }

    #[test]
    fn timed_scan_detects_sleep_timeout_and_unresolved_blocker_and_progresses_l1_l2_l3() -> Result<()> {
        let base_ts = 1_000_000_i64;
        let clock = Arc::new(ManualClock::new(base_ts));
        let cfg = WatchdogConfig {
            scan_interval: Duration::ZERO,
            sleep_timeout_ms: 5_000,
            blocker_timeout_ms: 3_000,
            escalation_step_ms: 2_000,
            ..WatchdogConfig::default()
        };
        let dir = tempfile::tempdir()?;
        let mut st = State::open(dir.path())?;
        let lead_calls = Arc::new(AtomicUsize::new(0));
        {
            let lead_calls = Arc::clone(&lead_calls);
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock = Some(Box::new(move |_, _, _| {
                lead_calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!({
                    "intent": "reply",
                    "title": "观察中",
                    "message": "暂不改动任务",
                    "question": null,
                    "targetTaskId": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "cancelTasks": [],
                    "tasks": [],
                    "boardPosts": []
                })
                .to_string())
            }));
        }
        st.watchdog.set_clock(clock.clone());
        st.watchdog.set_config(cfg);
        let mut events = st.events.subscribe();

        let blocker_id = st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo', 'timed test', 'running', 1, 'main', 'base1')",
                [],
            )?;
            seed_task(db, "t-run", "worker-a", &[], "running")?;
            let post_id: i64 = db.query_row(
                "INSERT INTO board_posts(
                    requirement, rev, author_kind, author_task_id, author_key,
                    kind, body, mentions, pinned, created_at
                 ) VALUES ('s1', 1, 'worker', 't-run', 'worker-a', 'blocker', '缺少凭证', '[]', 0, ?1)
                 RETURNING id",
                [base_ts],
                |r| r.get(0),
            )?;
            Ok(post_id)
        })?;

        // Before blocker_timeout_ms: no action.
        clock.advance(2_999);
        assert!(scan_once(&st)?.is_empty());

        // At blocker_timeout_ms: L1 nudge fires and notifies running worker-a.
        clock.advance(1);
        let l1 = scan_once(&st)?;
        assert_eq!(l1.len(), 1);
        assert_eq!(l1[0].1.level, WatchdogLevel::L1);
        assert!(matches!(
            l1[0].1.issue,
            WatchdogIncident::UnresolvedBlocker { post_id, .. } if post_id == blocker_id
        ));
        let mut saw_mention = false;
        while let Ok(topic) = events.try_recv() {
            if topic.starts_with("board_mention:t-run:") {
                saw_mention = true;
            }
        }
        assert!(saw_mention, "L1 should push live mention to running blocker author");

        // Before escalation_step_ms: L2 waits.
        clock.advance(1_000);
        assert!(scan_once(&st)?.is_empty());

        // At escalation_step_ms: L2 triggers controlled @lead escalation.
        clock.advance(1_000);
        let l2 = scan_once(&st)?;
        assert_eq!(l2.len(), 1);
        assert_eq!(l2[0].1.level, WatchdogLevel::L2);
        st.drain("s1");
        assert_eq!(lead_calls.load(Ordering::SeqCst), 1);

        // Because coordinator replied without resolving the blocker, post-escalation check
        // (triggered on commit->schedule or next scan) advances to L3 and pauses session.
        let paused = st.read(|db| Ok(crate::repo::session(db, "s1")?["state"].clone()))?;
        if paused == "running" {
            let l3 = scan_once(&st)?;
            assert_eq!(l3.len(), 1);
            assert_eq!(l3[0].1.level, WatchdogLevel::L3);
        }

        st.read(|db| {
            let sess = crate::repo::session(db, "s1")?;
            assert_eq!(sess["state"], "paused");
            assert!(
                sess["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("Watchdog L3"))
            );
            let levels: Vec<String> = db
                .prepare(
                    "SELECT json_extract(event, '$.level') FROM timeline
                     WHERE requirement = 's1' AND json_extract(event, '$.kind') = 'watchdog'
                     ORDER BY id ASC",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(levels, vec!["L1", "L2", "L3"]);
            Ok(())
        })?;
        let mut saw_attention = false;
        while let Ok(topic) = events.try_recv() {
            if topic == "attention" {
                saw_attention = true;
            }
        }
        assert!(saw_attention, "L3 must fire attention notification");
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn watchdog_background_task_shuts_down_cleanly_without_arc_cycle() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.watchdog.set_config(WatchdogConfig {
            scan_interval: Duration::from_secs(60),
            ..WatchdogConfig::default()
        });
        st.watchdog.ensure_started(&st);
        assert!(st.watchdog.is_background_running());

        let weak = Arc::downgrade(&st);
        crate::bridge::shutdown_state(&st);
        assert!(!st.watchdog.is_background_running());
        drop(st);
        assert!(
            weak.upgrade().is_none(),
            "watchdog background loop must not hold strong Arc<State>"
        );
        Ok(())
    }

    fn seed_running_task_with_attempt(
        db: &Connection,
        id: &str,
        key: &str,
        attempt: &str,
    ) -> Result<()> {
        seed_task(db, id, key, &[], "running")?;
        db.execute(
            "UPDATE tasks SET current_attempt = ?1, stage = '执行中' WHERE id = ?2",
            params![attempt, id],
        )?;
        Ok(())
    }

    fn insert_task_timeline(
        db: &Connection,
        task_id: &str,
        attempt: &str,
        at: i64,
        event: &serde_json::Value,
    ) -> Result<()> {
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event)
             VALUES('s1', ?1, ?2, ?3, ?4)",
            params![task_id, attempt, at, event.to_string()],
        )?;
        Ok(())
    }

    #[test]
    fn active_worker_repeated_command_failure_loop_escalates_and_clears_on_success() -> Result<()> {
        let base_ts = 2_000_000_i64;
        let clock = Arc::new(ManualClock::new(base_ts));
        let cfg = WatchdogConfig {
            scan_interval: Duration::ZERO,
            escalation_step_ms: 2_000,
            repeated_command_failure_threshold: 3,
            active_worker_stall_timeout_ms: 600_000,
            excessive_context_rollover_threshold: 2,
            ..WatchdogConfig::default()
        };
        let dir = tempfile::tempdir()?;
        let mut st = State::open(dir.path())?;
        let lead_calls = Arc::new(AtomicUsize::new(0));
        {
            let lead_calls = Arc::clone(&lead_calls);
            Arc::get_mut(&mut st).expect("fresh state").agent.mock = Some(Box::new(move |_, _, _| {
                lead_calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!({
                    "intent": "reply",
                    "title": "已提示",
                    "message": "继续观察",
                    "question": null,
                    "targetTaskId": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "cancelTasks": [],
                    "tasks": [],
                    "boardPosts": []
                })
                .to_string())
            }));
        }
        st.watchdog.set_clock(clock.clone());
        st.watchdog.set_config(cfg);
        let mut events = st.events.subscribe();

        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo', 'active loop test', 'running', 1, 'main', 'base1')",
                [],
            )?;
            seed_running_task_with_attempt(db, "t-run", "worker-a", "att-1")?;
            // Two consecutive failures are below threshold (3).
            insert_task_timeline(
                db,
                "t-run",
                "att-1",
                base_ts,
                &json!({"kind": "command", "op": "c1", "command": "cargo test --lib", "outcome": "failed", "exit": 1}),
            )?;
            insert_task_timeline(
                db,
                "t-run",
                "att-1",
                base_ts + 100,
                &json!({"kind": "command", "op": "c2", "command": "cargo test --lib", "outcome": "failed", "exit": 1}),
            )?;
            Ok(())
        })?;

        // Active running session (without sleeping tasks or blockers) must be discovered by find_sessions_needing_scan.
        let candidates = st.read(find_sessions_needing_scan)?;
        assert_eq!(candidates, vec![("/repo".to_owned(), "s1".to_owned())]);
        assert!(scan_once(&st)?.is_empty());

        // 3rd failure with same op start+finish deduplicates to 1 failure (total 3) and normalizes whitespace.
        st.write_silent(|db| {
            insert_task_timeline(
                db,
                "t-run",
                "att-1",
                base_ts + 200,
                &json!({"kind": "command", "op": "c3", "command": "cargo   test   --lib", "exit": null}),
            )?;
            insert_task_timeline(
                db,
                "t-run",
                "att-1",
                base_ts + 250,
                &json!({"kind": "command", "op": "c3", "command": "cargo   test   --lib", "outcome": "failed", "exit": 101}),
            )?;
            Ok(())
        })?;

        let l1 = scan_once(&st)?;
        assert_eq!(l1.len(), 1);
        assert_eq!(l1[0].1.level, WatchdogLevel::L1);
        assert_eq!(
            l1[0].1.issue,
            WatchdogIncident::RepeatedCommandFailureLoop {
                task_id: "t-run".into(),
                task_key: "worker-a".into(),
                attempt: Some("att-1".into()),
                command: "cargo test --lib".into(),
                failure_count: 3,
            }
        );

        let mut saw_mention = false;
        while let Ok(topic) = events.try_recv() {
            if topic.starts_with("board_mention:t-run:") {
                saw_mention = true;
            }
        }
        assert!(saw_mention, "L1 must push live mention to running worker");

        st.read(|db| {
            let ev: serde_json::Value = db.query_row(
                "SELECT event FROM timeline WHERE requirement='s1' AND json_extract(event,'$.kind')='watchdog' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(ev["incident"], "repeated_command_failure_loop");
            assert_eq!(ev["issue"], "repeated_command_failure_loop");
            assert_eq!(ev["level"], "L1");
            Ok(())
        })?;

        // 4th failure within cooldown must NOT reset L1 or re-trigger before escalation_step_ms.
        st.write_silent(|db| {
            insert_task_timeline(
                db,
                "t-run",
                "att-1",
                base_ts + 500,
                &json!({"kind": "command", "op": "c4", "command": "cargo test --lib", "outcome": "failed", "exit": 1}),
            )?;
            Ok(())
        })?;
        clock.advance(1_000);
        assert!(scan_once(&st)?.is_empty());

        // A succeeding command breaks the trailing failure streak and clears the tracked incident cleanly.
        st.write_silent(|db| {
            insert_task_timeline(
                db,
                "t-run",
                "att-1",
                base_ts + 1_200,
                &json!({"kind": "command", "op": "c5", "command": "cargo test --lib", "outcome": "success", "exit": 0}),
            )?;
            Ok(())
        })?;
        assert!(scan_once(&st)?.is_empty());
        assert!(
            !st.watchdog.has_incident("s1"),
            "resolving the failing command streak must clear the tracked Watchdog incident"
        );
        st.read(|db| {
            assert_eq!(crate::repo::session(db, "s1")?["state"], "running");
            Ok(())
        })?;

        // A fresh repeated failure loop re-enters L1 and escalates to L2 @coordinator after escalation_step_ms.
        st.write_silent(|db| {
            for (idx, op) in ["c6", "c7", "c8"].iter().enumerate() {
                insert_task_timeline(
                    db,
                    "t-run",
                    "att-1",
                    base_ts + 1_300 + (idx as i64) * 50,
                    &json!({"kind": "command", "op": op, "command": "cargo clippy", "outcome": "failed", "exit": 1}),
                )?;
            }
            Ok(())
        })?;
        let l1_again = scan_once(&st)?;
        assert_eq!(l1_again.len(), 1);
        assert_eq!(l1_again[0].1.level, WatchdogLevel::L1);
        assert_eq!(l1_again[0].1.issue.kind(), "repeated_command_failure_loop");

        clock.advance(2_000);
        let l2 = scan_once(&st)?;
        assert_eq!(l2.len(), 1);
        assert_eq!(l2[0].1.level, WatchdogLevel::L2);
        assert_eq!(l2[0].1.issue.kind(), "repeated_command_failure_loop");
        st.drain("s1");
        assert_eq!(lead_calls.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[test]
    fn active_worker_stall_detects_idle_and_ignores_bookkeeping_only_events() -> Result<()> {
        let base_ts = 3_000_000_i64;
        let clock = Arc::new(ManualClock::new(base_ts));
        let cfg = WatchdogConfig {
            scan_interval: Duration::ZERO,
            escalation_step_ms: 2_000,
            active_worker_stall_timeout_ms: 10_000,
            ..WatchdogConfig::default()
        };
        let (_dir, st) = setup_watchdog_state(clock.clone(), cfg)?;

        st.write_silent(|db| {
            seed_running_task_with_attempt(db, "t-stall", "worker-s", "att-s1")?;
            insert_task_timeline(
                db,
                "t-stall",
                "att-s1",
                base_ts,
                &json!({"kind": "stage", "text": "执行中"}),
            )?;
            Ok(())
        })?;

        // Bookkeeping events alone do not reset the stall timer.
        clock.advance(9_999);
        st.write_silent(|db| {
            insert_task_timeline(
                db,
                "t-stall",
                "att-s1",
                base_ts + 8_000,
                &json!({"kind": "context_usage", "used": 40_000, "size": 200_000}),
            )?;
            insert_task_timeline(
                db,
                "t-stall",
                "att-s1",
                base_ts + 9_000,
                &json!({"kind": "usage", "input": 1000}),
            )?;
            Ok(())
        })?;
        assert!(scan_session(&st, "/repo", "s1")?.is_none());

        // Reaching active_worker_stall_timeout_ms triggers L1 ActiveWorkerStall.
        clock.advance(1);
        let l1 = scan_session(&st, "/repo", "s1")?.expect("stall L1 action");
        assert_eq!(l1.level, WatchdogLevel::L1);
        assert_eq!(
            l1.issue,
            WatchdogIncident::ActiveWorkerStall {
                task_id: "t-stall".into(),
                task_key: "worker-s".into(),
                attempt: Some("att-s1".into()),
                idle_ms: 10_000,
            }
        );

        st.read(|db| {
            let incident: String = db.query_row(
                "SELECT json_extract(event, '$.incident') FROM timeline
                 WHERE requirement='s1' AND json_extract(event,'$.kind')='watchdog'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(incident, "active_worker_stall");
            Ok(())
        })?;

        // Real progress clears the stall incident on next scan.
        st.write_silent(|db| {
            insert_task_timeline(
                db,
                "t-stall",
                "att-s1",
                base_ts + 10_000,
                &json!({"kind": "file_change", "files": [{"path": "src/lib.rs", "kind": "update"}]}),
            )?;
            Ok(())
        })?;
        assert!(scan_session(&st, "/repo", "s1")?.is_none());
        assert!(!st.watchdog.has_incident("s1"));
        Ok(())
    }

    #[test]
    fn active_worker_excessive_context_rollover_ignores_proactive_and_escalates_to_l3() -> Result<()> {
        let base_ts = 4_000_000_i64;
        let clock = Arc::new(ManualClock::new(base_ts));
        let cfg = WatchdogConfig {
            scan_interval: Duration::ZERO,
            escalation_step_ms: 2_000,
            excessive_context_rollover_threshold: 2,
            active_worker_stall_timeout_ms: 600_000,
            ..WatchdogConfig::default()
        };
        let dir = tempfile::tempdir()?;
        let mut st = State::open(dir.path())?;
        let lead_calls = Arc::new(AtomicUsize::new(0));
        {
            let lead_calls = Arc::clone(&lead_calls);
            Arc::get_mut(&mut st).expect("fresh state").agent.mock = Some(Box::new(move |_, _, _| {
                lead_calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!({
                    "intent": "reply",
                    "title": "观察中",
                    "message": "暂未拆解任务",
                    "question": null,
                    "targetTaskId": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "cancelTasks": [],
                    "tasks": [],
                    "boardPosts": []
                })
                .to_string())
            }));
        }
        st.watchdog.set_clock(clock.clone());
        st.watchdog.set_config(cfg);

        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo', 'rollover test', 'running', 1, 'main', 'base1')",
                [],
            )?;
            seed_running_task_with_attempt(db, "t-ro", "worker-r", "att-r1")?;
            // 1 proactive rollover + 1 compact recovery stay below threshold 2.
            insert_task_timeline(
                db,
                "t-ro",
                "att-r1",
                base_ts,
                &json!({"kind": "worker_context_rollover", "trigger": "proactive", "recoveryCount": 0}),
            )?;
            insert_task_timeline(
                db,
                "t-ro",
                "att-r1",
                base_ts + 100,
                &json!({"kind": "worker_context_rollover", "trigger": "compact_recovery", "recoveryCount": 1}),
            )?;
            Ok(())
        })?;
        assert!(scan_once(&st)?.is_empty());

        // 2nd compact recovery hits threshold 2 -> L1 -> L2 -> L3.
        st.write_silent(|db| {
            insert_task_timeline(
                db,
                "t-ro",
                "att-r1",
                base_ts + 200,
                &json!({"kind": "worker_context_rollover", "trigger": "compact_recovery", "recoveryCount": 2}),
            )?;
            Ok(())
        })?;

        let l1 = scan_once(&st)?;
        assert_eq!(l1.len(), 1);
        assert_eq!(l1[0].1.level, WatchdogLevel::L1);
        assert_eq!(
            l1[0].1.issue,
            WatchdogIncident::ExcessiveContextRollover {
                task_id: "t-ro".into(),
                task_key: "worker-r".into(),
                attempt: Some("att-r1".into()),
                rollover_count: 2,
            }
        );

        clock.advance(2_000);
        let l2 = scan_once(&st)?;
        assert_eq!(l2.len(), 1);
        assert_eq!(l2[0].1.level, WatchdogLevel::L2);
        st.drain("s1");
        assert_eq!(lead_calls.load(Ordering::SeqCst), 1);

        let state_after_l2 = st.read(|db| Ok(crate::repo::session(db, "s1")?["state"].clone()))?;
        if state_after_l2 == "running" {
            let l3 = scan_once(&st)?;
            assert_eq!(l3.len(), 1);
            assert_eq!(l3[0].1.level, WatchdogLevel::L3);
        }

        st.read(|db| {
            let sess = crate::repo::session(db, "s1")?;
            assert_eq!(sess["state"], "paused");
            let incidents: Vec<(String, String)> = db
                .prepare(
                    "SELECT json_extract(event, '$.level'), json_extract(event, '$.incident')
                     FROM timeline
                     WHERE requirement = 's1' AND json_extract(event, '$.kind') = 'watchdog'
                     ORDER BY id ASC",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(
                incidents,
                vec![
                    ("L1".into(), "excessive_context_rollover".into()),
                    ("L2".into(), "excessive_context_rollover".into()),
                    ("L3".into(), "excessive_context_rollover".into()),
                ]
            );
            Ok(())
        })
    }
}
