//! Task dependency prioritization, global worker slot management, and execution orchestration.

use super::super::*;
use super::{direct, events, fork, lifecycle, rollover};
use crate::prompts::RequestBudget;

pub(crate) fn can_resume_tasks(db: &Connection, s: &str) -> Result<bool> {
    Ok(db.query_row(
        "WITH active AS (SELECT state,plan_key,definition FROM tasks WHERE requirement=? AND enabled=1)
         SELECT NOT EXISTS(SELECT 1 FROM active WHERE state='resume_failed')
             OR EXISTS(SELECT 1 FROM active t WHERE t.state IN ('waiting','stopped')
                       AND NOT EXISTS(SELECT 1 FROM json_each(t.definition,'$.dependsOn') d
                                      WHERE NOT EXISTS(SELECT 1 FROM active a WHERE a.plan_key=d.value AND a.state='artifact_ready')))",
        [s],
        |row| row.get(0),
    )?)
}

pub(super) enum WorkerWorkspace {
    Readonly,
    Direct(direct::DirectBaseline),
    Canvas,
    Worktree {
        commands: crate::validation::WorkerCommands,
        before: String,
        start_head: String,
        task_base_head: String,
        initial_tree: Option<String>,
    },
}

const CANVAS_VERIFY_JOB_KEY: &str = "canvas_verify";
const CANVAS_VERIFY_HANDOFF_JOB_KEY: &str = "canvas_verify_handoff";
const MAX_CANVAS_AUTO_REPAIR_ROUNDS: usize = 2;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskDeps {
    #[serde(default)]
    depends_on: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TaskPriority {
    pub(super) max_depth: usize,
    pub(super) descendants: usize,
    pub(super) order: usize,
}

impl TaskPriority {
    pub(super) fn sort_key(self) -> (std::cmp::Reverse<usize>, std::cmp::Reverse<usize>, usize) {
        (
            std::cmp::Reverse(self.max_depth),
            std::cmp::Reverse(self.descendants),
            self.order,
        )
    }
}

pub(super) fn task_priorities(tasks: &[Value]) -> Vec<TaskPriority> {
    let n = tasks.len();
    let mut key_to_idx: HashMap<&str, usize> = HashMap::with_capacity(n);
    for (idx, task) in tasks.iter().enumerate() {
        if let Some(key) = task["plan_key"].as_str() {
            key_to_idx.entry(key).or_insert(idx);
        }
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (idx, task) in tasks.iter().enumerate() {
        let Some(raw) = task["definition"].as_str() else {
            continue;
        };
        let Ok(deps) = serde_json::from_str::<TaskDeps>(raw) else {
            continue;
        };
        let mut seen_deps = HashSet::new();
        for dep in deps.depends_on {
            if let Some(&parent_idx) = key_to_idx.get(dep.as_str())
                && seen_deps.insert(parent_idx)
            {
                children[parent_idx].push(idx);
            }
        }
    }

    let mut depth_memo = vec![None; n];
    let mut visiting = vec![false; n];
    let mut priorities = Vec::with_capacity(n);
    for idx in 0..n {
        let max_depth = downstream_max_depth(idx, &children, &mut depth_memo, &mut visiting);
        let descendants = downstream_descendant_count(idx, &children);
        priorities.push(TaskPriority {
            max_depth,
            descendants,
            order: idx,
        });
    }
    priorities
}

fn downstream_max_depth(
    node: usize,
    children: &[Vec<usize>],
    memo: &mut [Option<usize>],
    visiting: &mut [bool],
) -> usize {
    if let Some(depth) = memo[node] {
        return depth;
    }
    visiting[node] = true;
    let mut best = 0;
    for &child in &children[node] {
        if visiting[child] {
            continue;
        }
        best = best.max(1 + downstream_max_depth(child, children, memo, visiting));
    }
    visiting[node] = false;
    memo[node] = Some(best);
    best
}

fn downstream_descendant_count(start: usize, children: &[Vec<usize>]) -> usize {
    let mut visited = vec![false; children.len()];
    visited[start] = true;
    let mut stack = children[start].clone();
    let mut count = 0;
    while let Some(node) = stack.pop() {
        if !visited[node] {
            visited[node] = true;
            count += 1;
            stack.extend_from_slice(&children[node]);
        }
    }
    count
}

pub(super) struct ActiveWorkerSlot {
    pub(super) state: Arc<State>,
    pub(super) slot: Option<crate::state::WorkerSlot>,
}

impl ActiveWorkerSlot {
    pub(super) fn new(state: Arc<State>, slot: crate::state::WorkerSlot) -> Self {
        Self {
            state,
            slot: Some(slot),
        }
    }

    pub(super) fn release_quietly(mut self) -> bool {
        self.slot
            .take()
            .is_some_and(crate::state::WorkerSlot::release)
    }
}

impl Drop for ActiveWorkerSlot {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take()
            && slot.release()
        {
            spawn_wake_waiting_sessions(Arc::clone(&self.state));
        }
    }
}

pub(super) fn wake_waiting_sessions(st: &Arc<State>) {
    while let Some((root, session_id)) = st.take_waiting_session_if_available() {
        let _ = schedule(st, &root, &session_id);
    }
}

fn spawn_wake_waiting_sessions(st: Arc<State>) {
    if let Ok(runtime) = process::runtime() {
        runtime.spawn_blocking(move || wake_waiting_sessions(&st));
    }
}

pub(crate) fn recover_task_sessions(st: &Arc<State>) -> Result<()> {
    let sessions = st.read(|db| {
        rows(
            db,
            "SELECT DISTINCT s.root,s.id FROM sessions s JOIN tasks t ON t.requirement=s.id
              WHERE s.state='running' AND t.enabled=1
              AND ((t.state='running' AND t.stage='自动核验执行者停止')
                OR (t.state='resume_failed' AND t.stage='停止核验暂停')
                OR (t.state='waiting' AND t.current_attempt IS NOT NULL AND t.stage IN ('等待修正续跑','等待公告板新帖续跑','等待画布自检返修'))
                OR (t.state='artifact_ready' AND t.stage='画布自检中')
                OR t.state='sleeping')",
            [],
        )
    })?;
    if !sessions.is_empty() {
        st.watchdog.ensure_started(st);
    }
    for session in sessions {
        let st = Arc::clone(st);
        let root = field(&session, "root")?.to_owned();
        let s = field(&session, "id")?.to_owned();
        let job = st.register_job(&s, "recover");
        process::runtime()?.spawn_blocking(move || {
            let _job = job;
            if let Err(error) = schedule(&st, &root, &s) {
                log::error!("恢复任务调度失败: {error:#}");
                watchdog::on_transition(&st, &root, &s);
            }
        });
    }
    Ok(())
}

struct ScheduledTask {
    tid: String,
    attempt: String,
    dir: PathBuf,
    spec: TaskSpec,
    inputs: Vec<String>,
    base: String,
    repair: Option<Value>,
    session_plan: fork::TaskSessionPlan,
    checkpoint: Option<String>,
    direct_baseline: Option<direct::DirectBaseline>,
    worker: crate::AgentConfig,
    slot: ActiveWorkerSlot,
}

struct CanvasVerifyPlan {
    rev: i64,
    slugs: Vec<String>,
}

struct SchedulePlan {
    selected: Vec<ScheduledTask>,
    build: bool,
    canvas_verify: Option<CanvasVerifyPlan>,
    completed: bool,
    failed: bool,
    wake_others: bool,
    check_watchdog: bool,
    board_events: Vec<board::BoardEvent>,
}

type RecheckTarget = (String, String, Option<PathBuf>);

#[expect(
    clippy::too_many_arguments,
    reason = "resolves resume, same-task fork, cross-task fork, or fresh session plan atomically inside schedule DB transaction"
)]
fn resolve_scheduled_session_plan(
    st: &Arc<State>,
    db: &Connection,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    base: &str,
    task: &Value,
    def: &TaskSpec,
    inputs: &[String],
    previous_run: Option<(String, Value)>,
    worker: &crate::AgentConfig,
    cli: process::Cli,
) -> Result<Option<(PathBuf, fork::TaskSessionPlan)>> {
    let create_worktree = |db: &Connection| -> Result<PathBuf> {
        let dir = worktree_dir(st, Path::new(root), &def.key, "task", attempt);
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base,task) VALUES(?,?,?,?,?)",
            params![attempt, s, dir.to_str(), base, tid],
        )?;
        Ok(dir)
    };
    if let Some((previous, run)) = previous_run {
        if run["provider"] != worker.provider {
            lifecycle::pause_resume(
                db,
                s,
                tid,
                None,
                "原会话与当前子代理的 CLI 不一致。可选择新开会话。",
            )?;
            return Ok(None);
        }
        let inputs_json = serde_json::to_string(inputs)?;
        let can_resume_in_place = match def.workspace {
            TaskWorkspace::Worktree => {
                run["base"] == base
                    && run["inputs"] == inputs_json
                    && (run["task"] == tid
                        || (cli == process::Cli::Codex
                            && run["enabled"] == 0
                            && run["current_attempt"] == previous))
                    && run["worktree_task"] == run["task"]
                    && run["already_resumed"] == 0
                    && run["dir"].as_str().is_some_and(|d| {
                        let path = Path::new(d);
                        if cli == process::Cli::Codex {
                            lifecycle::check_codex_worktree(st, Path::new(root), path, &run, inputs)
                                .is_ok()
                        } else {
                            is_managed_worktree_dir(st, Path::new(root), path)
                                && path.join(".git").is_file()
                        }
                    })
            }
            TaskWorkspace::Readonly | TaskWorkspace::Direct | TaskWorkspace::Canvas => {
                let expected_ws = def.workspace.as_str();
                run["inputs"] == inputs_json
                    && (run["task"] == tid
                        || (cli == process::Cli::Codex
                            && run["enabled"] == 0
                            && run["current_attempt"] == previous))
                    && run["worktree_task"].is_null()
                    && run["prev_workspace"].as_str() == Some(expected_ws)
                    && run["task_dir"].as_str() == Some(root)
                    && run["already_resumed"] == 0
                    && Path::new(root).is_dir()
            }
        };
        if can_resume_in_place {
            if def.workspace == TaskWorkspace::Worktree {
                if let Some(sha) = run["checkpoint"].as_str() {
                    db.execute(
                        "UPDATE task_runs SET expected_head=? WHERE attempt=? AND expected_head IS NULL",
                        params![sha, previous],
                    )?;
                }
                db.execute(
                    "UPDATE worktrees SET id=?,task=?,artifact=NULL WHERE id=?",
                    params![attempt, tid, previous],
                )?;
                db.execute(
                    "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider,model_override,effort_override,session_model)
                     SELECT ?,?,thread,untracked,inputs,?,provider,model_override,effort_override,session_model FROM task_runs WHERE attempt=?",
                    params![attempt, tid, run["checkpoint"].as_str(), previous],
                )?;
                return Ok(Some((
                    PathBuf::from(field(&run, "dir")?),
                    fork::TaskSessionPlan::Resume(run),
                )));
            }
            db.execute(
                "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider,model_override,effort_override,session_model)
                 SELECT ?,?,thread,untracked,inputs,NULL,provider,model_override,effort_override,session_model FROM task_runs WHERE attempt=?",
                params![attempt, tid, previous],
            )?;
            return Ok(Some((
                PathBuf::from(root),
                fork::TaskSessionPlan::Resume(run),
            )));
        }
        // Without lastTurnId the server forks the latest turn, including later repairs.
        if cli == process::Cli::Codex && run["already_resumed"] == 1 && run["last_turn"].is_null() {
            lifecycle::pause_resume(
                db,
                s,
                tid,
                None,
                "原 Codex 会话已续跑，缺少指定轮次标识，无法从该次任务派生。可选择新开会话。",
            )?;
            return Ok(None);
        }
        if cli == process::Cli::Antigravity
            && run["last_turn"]
                .as_str()
                .is_none_or(|id| id.trim().is_empty())
        {
            lifecycle::pause_resume(
                db,
                s,
                tid,
                None,
                "原 Antigravity 任务缺少回复 messageId，无法精确派生任务会话。可选择新开会话。",
            )?;
            return Ok(None);
        }
        let (dir, source_artifact) = if def.workspace == TaskWorkspace::Worktree {
            let source_artifact = match run["source_artifact"].as_str() {
                Some(sha) => Some(sha.to_owned()),
                None if task["artifact"].is_null() && def.reuse_paths.is_empty() => {
                    match def.reuse_attempt.as_deref() {
                        Some(reuse) => fork::resolve_attempt_artifact(db, s, reuse)?,
                        None => None,
                    }
                }
                None => None,
            };
            (create_worktree(db)?, source_artifact)
        } else {
            (PathBuf::from(root), None)
        };
        let event = if cli == process::Cli::Codex {
            json!({"kind":"codex_fork","forkFrom":previous,"parentThread":run["thread"],"lastTurnId":run["last_turn"]})
        } else {
            json!({"kind":"acp","forkFrom":previous,"messageId":run["last_turn"]})
        };
        log(db, s, Some(tid), Some(attempt), &event)?;
        return Ok(Some((
            dir,
            fork::TaskSessionPlan::Fork {
                run,
                source_artifact,
                cross_task: None,
            },
        )));
    }

    if task["fresh_session"] == 0
        && def.reuse_attempt.is_none()
        && let Some(fork_target) = def.fork_from.as_deref()
    {
        let dir = if def.workspace == TaskWorkspace::Worktree {
            create_worktree(db)?
        } else {
            PathBuf::from(root)
        };
        match fork::resolve_cross_task_fork(db, s, fork_target, worker, cli)? {
            fork::CrossTaskForkResolution::Fork { run, origin } => {
                let (wire_kind, turn_key) = if cli == process::Cli::Codex {
                    ("codex_fork", "lastTurnId")
                } else {
                    ("acp", "messageId")
                };
                let mut wire_event = json!({
                    "kind": wire_kind,
                    "crossTask": true,
                    "forkFrom": origin.from,
                    "sourceKind": origin.source_kind,
                    "sourceTaskId": origin.source_task_id,
                    "sourceAttempt": origin.source_attempt,
                    "parentThread": run["thread"],
                });
                wire_event[turn_key] = run["last_turn"].clone();
                log(db, s, Some(tid), Some(attempt), &wire_event)?;
                let mut info_event = json!({
                    "kind": "cross_task_fork",
                    "forkFrom": origin.from,
                    "sourceKind": origin.source_kind,
                    "provider": worker.provider,
                    "parentThread": run["thread"],
                });
                if let Some(turn) = run["last_turn"].as_str().filter(|t| !t.is_empty()) {
                    if cli == process::Cli::Codex {
                        info_event["lastTurnId"] = json!(turn);
                    } else {
                        info_event["messageId"] = json!(turn);
                    }
                }
                if let Some(ref src_tid) = origin.source_task_id {
                    info_event["sourceTaskId"] = json!(src_tid);
                }
                if let Some(ref src_att) = origin.source_attempt {
                    info_event["sourceAttempt"] = json!(src_att);
                }
                if let Some(ws) = origin.source_workspace {
                    info_event["sourceWorkspace"] = json!(ws);
                }
                log(db, s, Some(tid), Some(attempt), &info_event)?;
                return Ok(Some((
                    dir,
                    fork::TaskSessionPlan::Fork {
                        run,
                        // Never inherit git source_artifact via cross-task forkFrom;
                        // worktree dependencies already rebase via `inputs` (dependsOn),
                        // and readonly/direct/coordinator upstreams produce no commit artifact.
                        source_artifact: None,
                        cross_task: Some(origin),
                    },
                )));
            }
            fork::CrossTaskForkResolution::Fallback(fallback) => {
                fork::log_cross_task_fork_fallback(db, s, tid, attempt, &fallback)?;
                return Ok(Some((dir, fork::TaskSessionPlan::New)));
            }
        }
    }

    let dir = if def.workspace == TaskWorkspace::Worktree {
        create_worktree(db)?
    } else {
        PathBuf::from(root)
    };
    Ok(Some((dir, fork::TaskSessionPlan::New)))
}

fn plan_schedule(
    st: &Arc<State>,
    db: &Connection,
    root: &str,
    s: &str,
    rechecks: &mut Vec<RecheckTarget>,
) -> Result<SchedulePlan> {
    let r = session(db, s)?;
    if r["state"] != "running" {
        st.remove_waiting_session(root, s);
        return Ok(SchedulePlan {
            selected: Vec::new(),
            build: false,
            canvas_verify: None,
            completed: false,
            failed: false,
            wake_others: false,
            check_watchdog: false,
            board_events: Vec::new(),
        });
    }
    let (mut board_events, breaker_trips) =
        board::wake_unblocked_sleeping_tasks(db, root, s, &st.board_limits())?;
    for reason in breaker_trips {
        board_events.push(board::BoardEvent::CircuitBreakerTripped {
            root: root.to_owned(),
            requirement: s.to_owned(),
            reason,
        });
    }
    let tasks = rows(
        db,
        "SELECT * FROM tasks WHERE requirement=? AND enabled=1 ORDER BY ordinal,rowid",
        [s],
    )?;
    let worker = crate::SessionRef::Repository(s).read_agents(db)?.worker;
    let cli = process::Cli::try_from(worker.provider.as_str())?;
    let running_count = tasks.iter().filter(|t| t["state"] == "running").count();
    let mut stopping = 0;
    for task in tasks.iter().filter(|t| t["state"] == "running") {
        match task["stage"].as_str() {
            Some("自动核验执行者停止") => {
                stopping += 1;
                let attempt = field(task, "current_attempt")?;
                if !st.rechecking_stop(s, attempt) {
                    let worktree = task["dir"]
                        .as_str()
                        .filter(|dir| *dir != root)
                        .map(PathBuf::from);
                    rechecks.push((field(task, "id")?.to_owned(), attempt.to_owned(), worktree));
                }
            }
            Some("等待执行者停止") => stopping += 1,
            _ => {}
        }
    }
    let session_slots = MAX_CONCURRENCY.saturating_sub(running_count - stopping);
    let mut picked = Vec::new();
    let mut throttled_by_global = false;
    let mut blocked_by_direct = false;
    let mut released_unused_slot = false;
    if session_slots > 0 {
        let priorities = task_priorities(&tasks);
        let mut scopes = direct::direct_scopes(db, root, s)?;
        let mut ready = Vec::new();
        for (idx, task) in tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| t["state"] == "waiting")
        {
            let def: TaskSpec = serde_json::from_str(field(task, "definition")?)?;
            let mut all_deps_ready = true;
            let mut inputs = Vec::new();
            for k in &def.depends_on {
                if let Some(dep_task) = tasks
                    .iter()
                    .find(|t| t["plan_key"] == *k && t["state"] == "artifact_ready")
                {
                    if let Some(sha) = dep_task["artifact"].as_str().filter(|s| !s.is_empty()) {
                        inputs.push(sha.to_owned());
                    }
                } else {
                    all_deps_ready = false;
                    break;
                }
            }
            if all_deps_ready {
                ready.push((idx, task, def, inputs));
            }
        }
        ready.sort_by_key(|(idx, _, _, _)| priorities[*idx].sort_key());

        for (_, task, def, mut inputs) in ready {
            if picked.len() >= session_slots {
                break;
            }
            let tid = field(task, "id")?.to_owned();
            let retry_direct = def.workspace == TaskWorkspace::Direct
                && matches!(
                    task["stage"].as_str(),
                    Some("等待公告板新帖续跑" | "等待修正续跑")
                );
            let (direct_previous_run, direct_baseline_source, direct_baseline, direct_scope) =
                if def.workspace == TaskWorkspace::Direct {
                    let resolved = direct::resolve_direct_schedule_context(
                        db,
                        s,
                        &tid,
                        task,
                        direct::DirectScopeInput {
                            paths: &def.paths,
                            reuse_paths: &def.reuse_paths,
                            reuse_attempt: def.reuse_attempt.as_deref(),
                        },
                    )?;
                    (
                        resolved.previous_run,
                        resolved.baseline_source,
                        resolved.baseline,
                        Some(resolved.scope),
                    )
                } else {
                    (None, None, None, None)
                };
            if let Some(ref scope) = direct_scope {
                let overlaps = |paths: &Vec<String>| direct::direct_paths_conflict(scope, paths);
                if scopes.paused_here.iter().any(overlaps) {
                    continue;
                }
                // Keep competing writers out between snapshots, including across sessions.
                if scopes.running.iter().any(overlaps)
                    || (!retry_direct && scopes.retrying.iter().any(overlaps))
                {
                    blocked_by_direct = true;
                    if !retry_direct && task["stage"] != "等待主工作区释放" {
                        db.execute(
                            "UPDATE tasks SET stage='等待主工作区释放' WHERE id=? AND state='waiting'",
                            [&tid],
                        )?;
                    }
                    continue;
                }
            }
            let Some(slot) = st.try_acquire_worker_slot_or_enqueue(root, s) else {
                throttled_by_global = true;
                break;
            };
            let active_slot = ActiveWorkerSlot::new(Arc::clone(st), slot);
            let attempt = id();
            let is_waiting_canvas_repair = def.workspace == TaskWorkspace::Canvas
                && task["stage"].as_str() == Some("等待画布自检返修");
            let repair: Option<Value> = if is_waiting_canvas_repair {
                db.query_row(
                    "SELECT event FROM timeline WHERE requirement=?1 AND task=?2
                     AND json_extract(event,'$.kind')='canvas_verify_repair'
                     AND json_extract(event,'$.rev')=?3
                     ORDER BY id DESC LIMIT 1",
                    params![s, tid, r["rev"]],
                    |row| row.get(0),
                )
                .optional()?
            } else if def.workspace != TaskWorkspace::Canvas {
                db.query_row(
                    "SELECT event FROM timeline WHERE requirement=? AND task=?
                     AND json_extract(event,'$.kind')='verification_repair' AND json_extract(event,'$.rev')=?",
                    params![s, tid, r["rev"]],
                    |row| row.get(0),
                )
                .optional()?
            } else {
                None
            };
            let base = if def.workspace != TaskWorkspace::Canvas
                && let Some(failure) = &repair
            {
                inputs.clear();
                field(failure, "candidate")?.to_owned()
            } else {
                field(&r, "base")?.to_owned()
            };
            let previous_run = if def.workspace == TaskWorkspace::Direct {
                direct_previous_run
            } else {
                fork::resolve_previous_run(
                    db,
                    s,
                    &tid,
                    task,
                    &def.reuse_paths,
                    def.reuse_attempt.as_deref(),
                )?
            };
            let carry_forward_source = if def.workspace == TaskWorkspace::Worktree
                && task["fresh_session"] == 0
            {
                if let Some(current) = task["current_attempt"].as_str().filter(|a| !a.is_empty())
                    && lifecycle::has_attempt_files_event(db, s, &tid, current)?
                {
                    Some((tid.clone(), current.to_owned()))
                } else if let Some((ref previous, ref run)) = previous_run {
                    let src_task = run["task"]
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .unwrap_or(&tid)
                        .to_owned();
                    Some((src_task, previous.clone()))
                } else if let Some(current) =
                    task["current_attempt"].as_str().filter(|a| !a.is_empty())
                {
                    Some((tid.clone(), current.to_owned()))
                } else if def.reuse_paths.is_empty()
                    && let Some(reuse) = def.reuse_attempt.as_deref().filter(|a| !a.is_empty())
                {
                    fork::resolve_attempt_task(db, s, reuse)?
                        .map(|src_task| (src_task, reuse.to_owned()))
                } else {
                    None
                }
            } else {
                None
            };
            let Some((dir, session_plan)) = resolve_scheduled_session_plan(
                st,
                db,
                root,
                s,
                &tid,
                &attempt,
                &base,
                task,
                &def,
                &inputs,
                previous_run,
                &worker,
                cli,
            )?
            else {
                released_unused_slot |= active_slot.release_quietly();
                continue;
            };
            let initial_stage = match def.workspace {
                TaskWorkspace::Readonly => "只读分析中",
                TaskWorkspace::Direct => "捕获主工作区快照",
                TaskWorkspace::Worktree => "准备工作区",
                TaskWorkspace::Canvas if repair.is_some() => "画布自检返修中",
                TaskWorkspace::Canvas => "画布构建中",
            };
            db.execute(
                "UPDATE tasks SET state='running',stage=?,current_attempt=?,dir=?,fresh_session=0,error=NULL WHERE id=?",
                params![initial_stage, attempt, dir.to_str(), tid],
            )?;
            let carry_source = if def.workspace == TaskWorkspace::Direct {
                direct_baseline
                    .as_ref()
                    .and(direct_baseline_source.as_ref())
            } else {
                carry_forward_source.as_ref()
            };
            if let Some((src_task, src_attempt)) = carry_source {
                lifecycle::carry_forward_changed_files(
                    db,
                    s,
                    src_task,
                    src_attempt,
                    &tid,
                    &attempt,
                )?;
            }
            if let Some(scope) = direct_scope {
                scopes.running.push(scope);
            }
            let checkpoint = task["artifact"].as_str().map(str::to_owned);
            picked.push(ScheduledTask {
                tid,
                attempt,
                dir,
                spec: def,
                inputs,
                base,
                repair,
                session_plan,
                checkpoint,
                direct_baseline,
                worker: worker.clone(),
                slot: active_slot,
            });
        }
    }
    if !throttled_by_global {
        st.remove_waiting_session(root, s);
    }
    let all_ready = !tasks.is_empty() && tasks.iter().all(|t| t["state"] == "artifact_ready");
    let rev = r["rev"].as_i64().context("缺少会话版本")?;
    let has_worktree_artifact = tasks
        .iter()
        .any(|t| t["artifact"].as_str().is_some_and(|sha| !sha.is_empty()));
    let has_retained_checkpoint = if all_ready && !has_worktree_artifact {
        delivery::simplification_checkpoint(db, s, rev)?.is_some()
    } else {
        false
    };
    let has_sleeping = tasks.iter().any(|t| t["state"] == "sleeping");
    let build = all_ready && (has_worktree_artifact || has_retained_checkpoint);
    let mut canvas_verify = None;
    let mut completed = all_ready && !build;
    if completed {
        let canvas_slugs = collect_canvas_verify_slugs(db, s, &tasks)?;
        if !canvas_slugs.is_empty() {
            completed = false;
            if !st.is_busy(s, CANVAS_VERIFY_JOB_KEY) {
                for task in &tasks {
                    let is_canvas = task["definition"]
                        .as_str()
                        .and_then(|raw| serde_json::from_str::<TaskSpec>(raw).ok())
                        .is_some_and(|spec| spec.workspace == TaskWorkspace::Canvas);
                    if is_canvas {
                        let tid = field(task, "id")?;
                        db.execute(
                            "UPDATE tasks SET stage='画布自检中' WHERE id=?1 AND state='artifact_ready'",
                            [tid],
                        )?;
                    }
                }
                log(
                    db,
                    s,
                    None,
                    None,
                    &json!({
                        "kind": "canvas_verify_started",
                        "rev": rev,
                        "slugs": canvas_slugs,
                    }),
                )?;
                canvas_verify = Some(CanvasVerifyPlan {
                    rev,
                    slugs: canvas_slugs,
                });
            }
        }
    }
    if completed {
        db.execute(
            "UPDATE sessions SET state='completed',candidate=NULL,candidate_run=NULL,dir=NULL,error=NULL WHERE id=? AND state='running'",
            [s],
        )?;
    } else if !all_ready
        && picked.is_empty()
        && !throttled_by_global
        && !blocked_by_direct
        && !has_sleeping
        && running_count == 0
    {
        let failed = tasks.iter().any(|t| t["state"] == "failed");
        let resume_error: Option<String> = db
            .query_row(
                "SELECT coalesce(error,'原任务会话需要恢复') FROM tasks WHERE requirement=? AND enabled=1 AND state='resume_failed' ORDER BY ordinal,rowid LIMIT 1",
                [s],
                |row| row.get(0),
            )
            .optional()?;
        let state = if resume_error.is_some() {
            "paused"
        } else if failed {
            "failed"
        } else {
            "stopped"
        };
        db.execute(
            "UPDATE sessions SET state=?,error=coalesce(?,error) WHERE id=? AND state='running'",
            params![state, resume_error, s],
        )?;
        return Ok(SchedulePlan {
            selected: picked,
            build,
            canvas_verify: None,
            completed: false,
            failed: state == "failed",
            wake_others: released_unused_slot,
            check_watchdog: false,
            board_events,
        });
    }
    let check_watchdog =
        !completed && !build && canvas_verify.is_none() && (has_sleeping || st.watchdog.has_incident(s));
    Ok(SchedulePlan {
        selected: picked,
        build,
        canvas_verify,
        completed,
        failed: false,
        wake_others: released_unused_slot,
        check_watchdog,
        board_events,
    })
}

fn collect_canvas_verify_slugs(
    db: &Connection,
    s: &str,
    tasks: &[Value],
) -> Result<Vec<String>> {
    let mut has_canvas_task = false;
    let mut has_unspecified_slug = false;
    let mut slugs = Vec::new();
    for task in tasks {
        let Some(raw) = task["definition"].as_str() else {
            continue;
        };
        let Ok(spec) = serde_json::from_str::<TaskSpec>(raw) else {
            continue;
        };
        if spec.workspace != TaskWorkspace::Canvas {
            continue;
        }
        has_canvas_task = true;
        if let Some(slug) = spec
            .canvas_slug
            .as_deref()
            .map(str::trim)
            .filter(|slug| !slug.is_empty())
        {
            if !slugs.iter().any(|existing: &String| existing == slug) {
                slugs.push(slug.to_owned());
            }
        } else {
            has_unspecified_slug = true;
        }
    }
    if !has_canvas_task {
        return Ok(Vec::new());
    }
    if has_unspecified_slug && slugs.is_empty() {
        let active = canvas::list_active_index_for_prompt(db, s, 4)?;
        if let Some(first) = active.first() {
            slugs.push(first.slug.clone());
        }
    }
    Ok(slugs)
}

fn select_canvas_repair_tasks(
    tasks: &[(String, String, TaskSpec)],
    failed: &canvas::CanvasZeroTokenVerifyResult,
) -> Vec<usize> {
    let candidates: Vec<usize> = tasks
        .iter()
        .enumerate()
        .filter(|(_, (_, _, spec))| {
            spec.workspace == TaskWorkspace::Canvas
                && spec
                    .canvas_slug
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_none_or(|slug| slug == failed.slug)
        })
        .map(|(idx, _)| idx)
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }

    let normalized_error_files: HashSet<String> = failed
        .error_files
        .iter()
        .filter_map(|p| {
            avaloon_canvas::normalize_canvas_virtual_path(p.trim())
                .ok()
                .or_else(|| {
                    let s = p.trim().replace('\\', "/").trim_start_matches("./").to_owned();
                    (!s.is_empty()).then_some(s)
                })
        })
        .collect();
    let task_norm_paths = |spec: &TaskSpec| -> Vec<String> {
        spec.paths
            .iter()
            .filter_map(|p| {
                avaloon_canvas::normalize_canvas_virtual_path(p.trim())
                    .ok()
                    .or_else(|| {
                        let s = p.trim().replace('\\', "/").trim_start_matches("./").to_owned();
                        (!s.is_empty()).then_some(s)
                    })
            })
            .collect()
    };

    // Tier 1: exact virtual path match against reported error_files.
    if !normalized_error_files.is_empty() {
        let exact: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&idx| {
                task_norm_paths(&tasks[idx].2)
                    .iter()
                    .any(|path| normalized_error_files.contains(path))
            })
            .collect();
        if !exact.is_empty() {
            return exact;
        }
    }

    // Tier 2: diagnostic/error text mentions a task's virtual path or filename.
    let mut error_blobs: Vec<&str> = Vec::new();
    if let Some(err) = failed.compile_error.as_deref() {
        error_blobs.push(err);
    }
    if let Some(summary) = failed.summary.as_deref() {
        error_blobs.push(summary);
    }
    for err in &failed.runtime_errors {
        error_blobs.push(err.as_str());
    }
    for diag in &failed.diagnostics {
        error_blobs.push(diag.message.as_str());
        if let Some(fp) = diag.file_path.as_deref() {
            error_blobs.push(fp);
        }
    }
    if !error_blobs.is_empty() {
        let mentioned: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&idx| {
                task_norm_paths(&tasks[idx].2).iter().any(|path| {
                    let basename = path.rsplit('/').next().unwrap_or(path.as_str());
                    error_blobs
                        .iter()
                        .any(|blob| blob.contains(path.as_str()) || blob.contains(basename))
                })
            })
            .collect();
        if !mentioned.is_empty() {
            return mentioned;
        }
    }

    // Tier 3: task explicitly owning entry_file.
    if let Some(entry) = failed
        .entry_file
        .as_deref()
        .and_then(|p| avaloon_canvas::normalize_canvas_virtual_path(p.trim()).ok())
    {
        let entry_owners: Vec<usize> = candidates
            .iter()
            .copied()
            .filter(|&idx| task_norm_paths(&tasks[idx].2).iter().any(|p| p == &entry))
            .collect();
        if !entry_owners.is_empty() {
            return entry_owners;
        }
    }

    // Tier 4: fallback to the last enabled canvas task for this slug (1 task only to cap token spend).
    vec![*candidates.last().expect("non-empty canvas candidates")]
}

enum CanvasVerifyCompletion {
    Noop,
    Completed,
    RepairScheduled,
    Failed(String),
}

fn finish_canvas_verify(
    db: &Connection,
    s: &str,
    rev: i64,
    results: &[canvas::CanvasZeroTokenVerifyResult],
) -> Result<CanvasVerifyCompletion> {
    let r = session(db, s)?;
    if r["state"] != "running" || r["rev"].as_i64() != Some(rev) {
        return Ok(CanvasVerifyCompletion::Noop);
    }
    let task_rows = rows(
        db,
        "SELECT id, plan_key, state, definition FROM tasks WHERE requirement=?1 AND enabled=1 ORDER BY ordinal, rowid",
        [s],
    )?;
    if task_rows.is_empty() || !task_rows.iter().all(|t| t["state"] == "artifact_ready") {
        return Ok(CanvasVerifyCompletion::Noop);
    }
    let mut parsed_tasks: Vec<(String, String, TaskSpec)> = Vec::with_capacity(task_rows.len());
    for row in &task_rows {
        let tid = field(row, "id")?.to_owned();
        let key = field(row, "plan_key")?.to_owned();
        let spec: TaskSpec = serde_json::from_str(field(row, "definition")?)?;
        parsed_tasks.push((tid, key, spec));
    }

    let failed: Vec<&canvas::CanvasZeroTokenVerifyResult> =
        results.iter().filter(|res| !res.ok).collect();
    if failed.is_empty() {
        for (tid, _, spec) in &parsed_tasks {
            if spec.workspace == TaskWorkspace::Canvas {
                db.execute(
                    "UPDATE tasks SET stage='已完成' WHERE id=?1 AND state='artifact_ready'",
                    [tid],
                )?;
            }
        }
        log(
            db,
            s,
            None,
            None,
            &json!({
                "kind": "canvas_verify",
                "rev": rev,
                "ok": true,
                "results": results,
            }),
        )?;
        db.execute(
            "UPDATE sessions SET state='completed',candidate=NULL,candidate_run=NULL,dir=NULL,error=NULL WHERE id=?1 AND state='running'",
            [s],
        )?;
        return Ok(CanvasVerifyCompletion::Completed);
    }

    let prior_rounds: i64 = db.query_row(
        "SELECT count(*) FROM timeline
         WHERE requirement=?1 AND task IS NULL
           AND json_extract(event,'$.kind')='canvas_verify_repair_round'
           AND json_extract(event,'$.rev')=?2",
        params![s, rev],
        |row| row.get(0),
    )?;
    let prior_rounds = usize::try_from(prior_rounds).unwrap_or(0);

    let mut repair_targets: HashMap<usize, Vec<&canvas::CanvasZeroTokenVerifyResult>> =
        HashMap::new();
    for res in &failed {
        for idx in select_canvas_repair_tasks(&parsed_tasks, res) {
            repair_targets.entry(idx).or_default().push(*res);
        }
    }

    if prior_rounds < MAX_CANVAS_AUTO_REPAIR_ROUNDS && !repair_targets.is_empty() {
        let next_round = prior_rounds + 1;
        let mut target_indices: Vec<usize> = repair_targets.keys().copied().collect();
        target_indices.sort_unstable();
        let target_set: HashSet<usize> = target_indices.iter().copied().collect();
        let mut target_task_ids = Vec::with_capacity(target_indices.len());
        let mut target_task_keys = Vec::with_capacity(target_indices.len());

        for &idx in &target_indices {
            let (tid, key, _) = &parsed_tasks[idx];
            let failures = &repair_targets[&idx];
            let primary = failures[0];
            let repair_event = json!({
                "kind": "canvas_verify_repair",
                "rev": rev,
                "round": next_round,
                "maxRounds": MAX_CANVAS_AUTO_REPAIR_ROUNDS,
                "slug": primary.slug,
                "canvasId": primary.canvas_id,
                "version": primary.version,
                "entryFile": primary.entry_file,
                "summary": primary.summary,
                "errorFiles": primary.error_files,
                "compileError": primary.compile_error,
                "runtimeErrors": primary.runtime_errors,
                "blankScreen": primary.blank_screen,
                "failedResources": primary.failed_resources,
                "diagnostics": primary.diagnostics,
                "allFailures": failures,
                "instruction": format!(
                    "画布 `{}` 零 Token 自动自检未通过（第 {next_round}/{MAX_CANVAS_AUTO_REPAIR_ROUNDS} 轮自动修复）。请依据结构化诊断定位并修复报错虚拟文件（若报错源自入口文件导入/导出不匹配，可一并修正），不要重写无关同伴文件。",
                    primary.slug
                ),
            });
            log(db, s, Some(tid), None, &repair_event)?;
            db.execute(
                "UPDATE tasks SET state='waiting',stage='等待画布自检返修',error=NULL WHERE id=?1 AND enabled=1",
                [tid],
            )?;
            target_task_ids.push(tid.clone());
            target_task_keys.push(key.clone());
        }

        for (idx, (tid, _, spec)) in parsed_tasks.iter().enumerate() {
            if spec.workspace == TaskWorkspace::Canvas && !target_set.contains(&idx) {
                db.execute(
                    "UPDATE tasks SET stage='已完成' WHERE id=?1 AND state='artifact_ready'",
                    [tid],
                )?;
            }
        }

        log(
            db,
            s,
            None,
            None,
            &json!({
                "kind": "canvas_verify",
                "rev": rev,
                "round": next_round,
                "ok": false,
                "autoRepair": true,
                "targetTaskKeys": target_task_keys,
                "results": results,
            }),
        )?;
        log(
            db,
            s,
            None,
            None,
            &json!({
                "kind": "canvas_verify_repair_round",
                "rev": rev,
                "round": next_round,
                "targetTaskIds": target_task_ids,
                "targetTaskKeys": target_task_keys,
            }),
        )?;
        return Ok(CanvasVerifyCompletion::RepairScheduled);
    }

    // Circuit breaker: max auto-repair rounds reached (or no responsible canvas task found).
    let failure_lines: Vec<String> = failed
        .iter()
        .map(|res| {
            let summary = res
                .summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("画布自检未通过");
            format!("- {}: {summary}", res.slug)
        })
        .collect();
    let session_error = format!(
        "画布自检未通过（已达自动修复上限 {MAX_CANVAS_AUTO_REPAIR_ROUNDS} 次，停止自动重试）：\n{}",
        failure_lines.join("\n")
    );
    let target_set: HashSet<usize> = repair_targets.keys().copied().collect();
    for (idx, (tid, _, spec)) in parsed_tasks.iter().enumerate() {
        if spec.workspace != TaskWorkspace::Canvas {
            continue;
        }
        if let Some(failures) = repair_targets.get(&idx) {
            let task_err = failures
                .iter()
                .filter_map(|res| res.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()))
                .collect::<Vec<_>>()
                .join(" | ");
            let task_err = if task_err.is_empty() {
                "画布自检未通过".to_owned()
            } else {
                task_err
            };
            db.execute(
                "UPDATE tasks SET state='failed',stage='画布自检失败',error=?2 WHERE id=?1 AND enabled=1",
                params![tid, &task_err],
            )?;
            lifecycle::record_worker_error_observation(db, s, tid, None, &task_err);
        } else if !target_set.contains(&idx) {
            db.execute(
                "UPDATE tasks SET stage='已完成' WHERE id=?1 AND state='artifact_ready'",
                [tid],
            )?;
        }
    }
    log(
        db,
        s,
        None,
        None,
        &json!({
            "kind": "canvas_verify",
            "rev": rev,
            "ok": false,
            "circuitBroken": true,
            "rounds": prior_rounds,
            "error": &session_error,
            "results": results,
        }),
    )?;
    db.execute(
        "UPDATE sessions SET state='failed',error=?1 WHERE id=?2 AND state='running'",
        params![&session_error, s],
    )?;
    Ok(CanvasVerifyCompletion::Failed(session_error))
}

fn spawn_canvas_verify(
    st: &Arc<State>,
    runtime: &tokio::runtime::Handle,
    root: &str,
    s: &str,
    plan: CanvasVerifyPlan,
) {
    let job = st.register_job(s, CANVAS_VERIFY_JOB_KEY);
    let cancel = job.cancellation();
    let st_run = Arc::clone(st);
    let root = root.to_owned();
    let s = s.to_owned();
    runtime.spawn(async move {
        let mut results = Vec::with_capacity(plan.slugs.len());
        for slug in &plan.slugs {
            if cancel.is_cancelled() {
                drop(job);
                return;
            }
            let report = match canvas::verify_canvas_bundle_zero_token(&st_run, &root, &s, slug)
                .await
            {
                Ok(report) => report,
                Err(err) => canvas::CanvasZeroTokenVerifyResult {
                    ok: false,
                    canvas_id: String::new(),
                    slug: slug.clone(),
                    version: 0,
                    entry_file: None,
                    browser_checked: false,
                    browser_skip_reason: Some("读取目标画布失败".to_owned()),
                    summary: Some(format!("画布 `{slug}` 自检失败: {err:#}")),
                    diagnostics: Vec::new(),
                    warnings: Vec::new(),
                    error_files: Vec::new(),
                    compile_error: Some(format!("{err:#}")),
                    runtime_errors: Vec::new(),
                    blank_screen: false,
                    failed_resources: 0,
                    render_diagnostics: None,
                },
            };
            results.push(report);
        }
        if cancel.is_cancelled() {
            drop(job);
            return;
        }
        let st_finish = Arc::clone(&st_run);
        let root_finish = root.clone();
        let s_finish = s.clone();
        let rev = plan.rev;
        let outcome = tokio::task::spawn_blocking(move || -> Result<CanvasVerifyCompletion> {
            let gate = st_finish.gate("session", &s_finish);
            let _guard = gate.lock().expect("session lock poisoned");
            st_finish.write(&root_finish, |db| {
                finish_canvas_verify(db, &s_finish, rev, &results)
            })
        })
        .await;

        match outcome {
            Ok(Ok(CanvasVerifyCompletion::Completed)) => {
                drop(job);
                st_run.notify("attention");
                crate::gateway::repo_notice(&root, &s, "画布构建并自检完成", None);
            }
            Ok(Ok(CanvasVerifyCompletion::Failed(err_msg))) => {
                drop(job);
                st_run.notify("attention");
                crate::gateway::repo_notice(&root, &s, "画布自检未通过", Some(err_msg));
            }
            Ok(Ok(CanvasVerifyCompletion::RepairScheduled)) => {
                // Keep session job list non-empty across handoff while clearing CANVAS_VERIFY_JOB_KEY
                // before the repair worker starts so a fast completion can immediately re-verify.
                let handoff = st_run.register_job(&s, CANVAS_VERIFY_HANDOFF_JOB_KEY);
                drop(job);
                if !cancel.is_cancelled() {
                    let st_sched = Arc::clone(&st_run);
                    let root_sched = root.clone();
                    let s_sched = s.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Err(err) = schedule(&st_sched, &root_sched, &s_sched) {
                            log::error!("画布自检返修调度失败: {err:#}");
                        }
                    })
                    .await;
                }
                drop(handoff);
            }
            Ok(Ok(CanvasVerifyCompletion::Noop)) => {
                drop(job);
            }
            Ok(Err(err)) => {
                log::error!("落库画布自检结果失败: {err:#}");
                drop(job);
            }
            Err(err) => {
                log::error!("画布自检收尾任务异常退出: {err:#}");
                drop(job);
            }
        }
    });
}

pub(crate) fn schedule(st: &Arc<State>, root: &str, s: &str) -> Result<()> {
    let runtime = process::runtime()?;
    let gate = st.gate("session", s);
    let _guard = gate.lock().expect("session lock poisoned");
    let mut rechecks = Vec::new();
    let SchedulePlan {
        selected,
        build,
        canvas_verify,
        completed,
        failed,
        wake_others,
        check_watchdog,
        board_events,
    } = st.write(root, |db| plan_schedule(st, db, root, s, &mut rechecks))?;
    for (task, attempt, worktree) in rechecks {
        let job = st.register_job(s, &attempt);
        let (root, s) = (root.to_owned(), s.to_owned());
        job.start_async(&runtime, move |st, cancel| {
            lifecycle::recheck_stop(st, root, s, task, attempt, worktree, cancel)
        });
    }
    if completed {
        st.notify("attention");
        crate::gateway::repo_notice(root, s, "仓库任务已完成", None);
    }
    if failed {
        crate::gateway::repo_notice(root, s, "仓库任务执行失败", None);
    }
    for task in selected {
        spawn_scheduled_task(st, &runtime, root, s, task);
    }
    if let Some(verify_plan) = canvas_verify {
        spawn_canvas_verify(st, &runtime, root, s, verify_plan);
    }
    if build {
        candidate(st, root, s, CandidateAction::Merge)?;
    }
    drop(_guard);
    for event in board_events {
        st.emit_board_event(event);
    }
    if check_watchdog {
        watchdog::on_transition(st, root, s);
    }
    if wake_others {
        wake_waiting_sessions(st);
    }
    Ok(())
}

struct PreparedTaskInputs {
    message: Value,
    image_dir: tempfile::TempDir,
    has_inputs: bool,
    effective_skills: Vec<String>,
    has_handoff_from: bool,
    allowed_user_skills: HashSet<String>,
    attempt_start_board_watermark: i64,
}

#[expect(
    clippy::too_many_arguments,
    reason = "claims queued task inputs, prepares attachment temp dir, resolves skills, and validates reuse session"
)]
async fn prepare_task_inputs(
    st: &Arc<State>,
    s: &str,
    tid: &str,
    attempt: &str,
    spec: &TaskSpec,
    repair: Option<&Value>,
    is_fresh: bool,
    same_task_resume: bool,
) -> Result<PreparedTaskInputs> {
    let prepared = {
        let st = Arc::clone(st);
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let spec_skills = spec.skills.clone();
        let repair = repair.cloned();
        tokio::task::spawn_blocking(move || -> Result<PreparedTaskInputs> {
            let (
                mut message,
                additions,
                previous_inputs,
                allowed_user_skills,
                has_handoff_from,
                attempt_start_board_watermark,
            ) = st.write_silent(|db| {
                let sess = session(db, &s)?;
                let has_handoff_from = sess["handoff_from_pc"].is_string();
                let message = one(
                    db,
                    "SELECT m.id,m.content,m.attachments AS 'attachments:json' FROM tasks t JOIN messages m ON m.id=t.source WHERE t.id=?",
                    [&tid],
                )?;
                let additions = lifecycle::claim_task_inputs(db, &s, &tid, &attempt)?;
                let previous_inputs =
                    lifecycle::received_task_inputs(db, &s, &tid, same_task_resume)?;
                let texts: Vec<String> = db
                    .prepare(
                        "SELECT content FROM messages WHERE requirement=? AND role='user'
                         AND (target_task_id IS NULL OR target_task_id=?) ORDER BY id",
                    )?
                    .query_map(params![s, tid], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                let mut allowed = HashSet::new();
                for text in texts {
                    for name in crate::skills::mentioned_names(&text) {
                        if crate::skills::is_task_skill(&name) {
                            allowed.insert(name);
                        }
                    }
                }
                let attempt_start_board_watermark = lifecycle::board_delivery_watermark(db, &s, &tid)?;
                Ok((
                    message,
                    additions,
                    previous_inputs,
                    allowed,
                    has_handoff_from,
                    attempt_start_board_watermark,
                ))
            })?;
            let mut source_mentions = message["content"]
                .as_str()
                .map(crate::skills::mentioned_names)
                .unwrap_or_default();
            let image_dir = tempfile::tempdir()?;
            let round_dir = image_dir.path().join("round-0");
            fs::create_dir(&round_dir)?;
            let has_inputs = !additions.is_empty();
            let correction_ids: Vec<_> = additions
                .iter()
                .filter(|m| m["correction"].is_object())
                .map(|m| m["id"].clone())
                .collect();
            if !correction_ids.is_empty() {
                message["correctionIds"] = Value::Array(correction_ids);
            }
            if same_task_resume {
                for prev in &previous_inputs {
                    if let Some(text) = prev["content"].as_str() {
                        source_mentions.extend(crate::skills::mentioned_names(text));
                    }
                }
            } else {
                lifecycle::append_task_inputs(
                    &st,
                    &mut message,
                    "priorTaskInputs",
                    previous_inputs,
                    &round_dir,
                    &mut source_mentions,
                )?;
            }
            lifecycle::append_task_inputs(
                &st,
                &mut message,
                "taskInputs",
                additions,
                &round_dir,
                &mut source_mentions,
            )?;
            let effective_skills =
                lifecycle::effective_task_skills(&spec_skills, &source_mentions, &allowed_user_skills);
            if let Some(repair) = repair {
                let key = if repair["kind"] == "canvas_verify_repair" {
                    "canvasVerifyRepair"
                } else {
                    "verificationRepair"
                };
                message[key] = repair;
            }
            Ok(PreparedTaskInputs {
                message,
                image_dir,
                has_inputs,
                effective_skills,
                has_handoff_from,
                allowed_user_skills,
                attempt_start_board_watermark,
            })
        })
        .await
        .context("准备任务输入任务异常退出")??
    };
    if is_fresh && spec.workspace != TaskWorkspace::Worktree {
        spec.validate()?;
        if !prepared.has_handoff_from
            && let Some(reuse) = spec.reuse_attempt.as_deref()
        {
            let saved_session = {
                let st = Arc::clone(st);
                let s = s.to_owned();
                let reuse = reuse.to_owned();
                tokio::task::spawn_blocking(move || {
                    st.read(|db| -> Result<bool> {
                        Ok(db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM task_runs c JOIN tasks t ON t.id=c.task WHERE c.attempt=?1 AND t.requirement=?2)",
                            params![reuse, s],
                            |r| r.get(0),
                        )?)
                    })
                })
                .await
                .context("校验复用任务会话任务异常退出")??
            };
            ensure!(saved_session, "原任务没有可复用的本地会话");
        }
    }
    Ok(prepared)
}

#[expect(
    clippy::too_many_arguments,
    reason = "worktree preparation creates or verifies worktree, integrates dependencies, restores reused paths, and captures baseline files"
)]
async fn prepare_worktree_workspace(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    spec: &TaskSpec,
    inputs: &[String],
    base: &str,
    checkpoint: Option<&str>,
    worker: &crate::AgentConfig,
    active_session_plan: &fork::TaskSessionPlan,
    is_fresh: bool,
    resuming: bool,
    is_cross_task_fork: bool,
    fresh_without_reuse: bool,
    has_handoff_from: bool,
    cancel: &Cancellation,
) -> Result<WorkerWorkspace> {
    let mut fresh_inputs = inputs.to_vec();
    if let Some(sha) = checkpoint
        && !fresh_inputs.iter().any(|existing| existing == sha)
    {
        fresh_inputs.push(sha.to_owned());
    }

    lifecycle::set_task_stage_async(st, root, s, tid, attempt, "准备工作区").await?;
    if let fork::TaskSessionPlan::Resume(run) = active_session_plan {
        let st = Arc::clone(st);
        let root = PathBuf::from(root);
        let dir = dir.to_path_buf();
        let checkpoint = run["checkpoint"].as_str().map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            lifecycle::check_resume_dir(&st, &root, &dir, checkpoint.as_deref())
        })
        .await
        .context("检查恢复工作区任务异常退出")??;
    } else {
        let parent = dir.parent().expect("worktrees parent").to_path_buf();
        tokio::task::spawn_blocking(move || fs::create_dir_all(parent))
            .await
            .context("创建工作区目录任务异常退出")??;
        let path = dir.to_str().context("工作区路径无效")?;
        project::git_cancellable_async(
            Path::new(root),
            &["worktree", "add", "--detach", path, base],
            cancel,
        )
        .await?;
        if let fork::TaskSessionPlan::Fork {
            source_artifact: Some(sha),
            ..
        } = active_session_plan
            && !fresh_inputs.iter().any(|existing| existing == sha)
        {
            fresh_inputs.push(sha.clone());
        }
    }
    let mut restore = None;
    if is_fresh
        && (worker.provider != "codex" || checkpoint.is_none())
        && let Some(reuse) = &spec.reuse_attempt
    {
        let (sha, saved_session) = {
            let st = Arc::clone(st);
            let s = s.to_owned();
            let reuse = reuse.clone();
            tokio::task::spawn_blocking(move || {
                st.read(|db| {
                    let sha = fork::resolve_attempt_artifact(db, &s, &reuse)?;
                    let saved_session: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM task_runs c JOIN tasks t ON t.id=c.task WHERE attempt=?1 AND t.requirement=?2)",
                        params![reuse, s],
                        |r| r.get(0),
                    )?;
                    Ok((sha, saved_session))
                })
            })
            .await
            .context("解析复用任务产物任务异常退出")??
        };
        if !spec.reuse_paths.is_empty() {
            restore = Some(sha.context("原任务没有可恢复文件的提交")?);
        } else {
            ensure!(
                saved_session || has_handoff_from || sha.is_some(),
                "原任务产物不存在"
            );
            if (saved_session || has_handoff_from || worker.provider == "codex")
                && let Some(sha) = sha
                && !fresh_inputs.iter().any(|existing| existing == &sha)
            {
                fresh_inputs.push(sha);
            }
        }
    }
    if !matches!(active_session_plan, fork::TaskSessionPlan::Resume(_)) && !fresh_inputs.is_empty()
    {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let dir = dir.to_path_buf();
        let spec = spec.clone();
        let worker = worker.clone();
        let fresh_inputs = fresh_inputs.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let stage = |label: &str| {
                st.write(&root, |db| {
                    lifecycle::set_task_stage(db, &s, &tid, &attempt, label)
                })
            };
            let contracts = merge::contracts(&st, &s, &fresh_inputs, Some(&spec))?;
            let resolver = merge::Resolver {
                st: &st,
                worker: &worker,
                contracts: &contracts,
                candidate: None,
                stage: &stage,
                event: &|event| {
                    if let Some(cleaned) = sanitize_agent_event(&event) {
                        let write =
                            |db: &Connection| log(db, &s, Some(&tid), Some(&attempt), &cleaned);
                        let _ = if cleaned["kind"] == "usage" {
                            st.write_silent(write)
                        } else {
                            st.write(&root, write)
                        };
                    }
                },
            };
            let integration = merge::Integration {
                st: &st,
                worktree: Some(&attempt),
                stage: &stage,
            };
            merge::ordered(
                integration,
                &dir,
                &fresh_inputs,
                &cancel,
                |i| {
                    stage(&format!(
                        "正在变基工作区输入 {}/{}",
                        i + 1,
                        fresh_inputs.len()
                    ))
                },
                Some(&resolver),
            )?;
            Ok(())
        })
        .await
        .context("变基工作区输入任务异常退出")??;
    }
    let snapshot_start =
        restore.is_some() || matches!(active_session_plan, fork::TaskSessionPlan::Resume(_));
    if let Some(sha) = restore {
        let mut args = vec![
            "--literal-pathspecs",
            "restore",
            "--staged",
            "--worktree",
            "--source",
            &sha,
            "--",
        ];
        args.extend(spec.reuse_paths.iter().map(String::as_str));
        project::git_cancellable_async(dir, &args, cancel).await?;
    }
    lifecycle::set_task_stage_async(
        st,
        root,
        s,
        tid,
        attempt,
        if resuming {
            "恢复原任务会话"
        } else if is_cross_task_fork {
            "从上游热派生编写"
        } else {
            "子代理编写中"
        },
    )
    .await?;
    let start_head = project::git_cancellable_async(dir, &["rev-parse", "HEAD"], cancel).await?;
    let check_base = if fresh_without_reuse {
        start_head.clone()
    } else {
        base.to_owned()
    };
    let commands = {
        let dir = dir.to_path_buf();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            crate::validation::WorkerCommands::prepare(&dir, &check_base, &cancel)
        })
        .await
        .context("准备任务验证限制任务异常退出")??
    };
    let before = match active_session_plan {
        fork::TaskSessionPlan::Resume(run) if run["checkpoint"].is_null() => {
            field(run, "untracked")?.to_owned()
        }
        _ => {
            project::git_cancellable_async(
                dir,
                &["ls-files", "--others", "--exclude-standard", "-z"],
                cancel,
            )
            .await?
        }
    };
    let (task_base_head, initial_tree) = {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let dir = dir.to_path_buf();
        let base = base.to_owned();
        let inputs = inputs.to_vec();
        let start_head = start_head.clone();
        let before = before.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let task_base_head = merge::inputs_head(&dir, &base, &inputs, &start_head, &cancel)?;
            ensure!(!cancel.is_cancelled(), "任务已停止");
            let raw = project::diff_worktree_name_status(&dir, &task_base_head)?;
            let mut initial_files = lifecycle::parse_name_status(&String::from_utf8_lossy(&raw));
            let pre_untracked: HashSet<String> = before
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(|p| p.replace('\\', "/"))
                .collect();
            if !pre_untracked.is_empty() {
                initial_files.retain(|entry| {
                    entry["path"]
                        .as_str()
                        .is_none_or(|p| !pre_untracked.contains(p))
                });
            }
            // Partial restores and interrupted turns can have changes outside HEAD.
            let initial_tree = if initial_files.is_empty() {
                Some(task_base_head.clone())
            } else if snapshot_start {
                project::snapshot_working_tree(&dir)
                    .inspect_err(|err| log::warn!("无法捕获本轮改动基线: {err:#}"))
                    .ok()
            } else {
                Some(start_head)
            };
            if !initial_files.is_empty()
                || st.read(|db| lifecycle::has_attempt_files_event(db, &s, &tid, &attempt))?
            {
                st.write(&root, |db| {
                    ensure!(!cancel.is_cancelled(), "任务已停止");
                    if !initial_files.is_empty()
                        || lifecycle::has_attempt_files_event(db, &s, &tid, &attempt)?
                    {
                        log(
                            db,
                            &s,
                            Some(&tid),
                            Some(&attempt),
                            &json!({
                                "kind": "files",
                                "files": initial_files,
                                "replace": true,
                                "fileChanges": {"inherited": initial_files.len()},
                            }),
                        )?;
                    }
                    Ok(())
                })?;
            }
            Ok((task_base_head, initial_tree))
        })
        .await
        .context("同步工作区初始改动文件任务异常退出")??
    };
    Ok(WorkerWorkspace::Worktree {
        commands,
        before,
        start_head,
        task_base_head,
        initial_tree,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "dispatches workspace setup across readonly, direct, canvas, and worktree execution modes"
)]
async fn prepare_workspace(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    spec: &TaskSpec,
    inputs: &[String],
    base: &str,
    checkpoint: Option<&str>,
    direct_baseline: Option<direct::DirectBaseline>,
    worker: &crate::AgentConfig,
    active_session_plan: &fork::TaskSessionPlan,
    is_fresh: bool,
    resuming: bool,
    is_cross_task_fork: bool,
    fresh_without_reuse: bool,
    has_handoff_from: bool,
    is_canvas_repair: bool,
    cancel: &Cancellation,
) -> Result<WorkerWorkspace> {
    match spec.workspace {
        TaskWorkspace::Readonly => {
            lifecycle::set_task_stage_async(
                st,
                root,
                s,
                tid,
                attempt,
                if resuming {
                    "恢复原任务会话"
                } else if is_cross_task_fork {
                    "从上游热派生分析"
                } else {
                    "只读分析中"
                },
            )
            .await?;
            Ok(WorkerWorkspace::Readonly)
        }
        TaskWorkspace::Canvas => {
            lifecycle::set_task_stage_async(
                st,
                root,
                s,
                tid,
                attempt,
                if is_canvas_repair {
                    "画布自检返修中"
                } else if resuming {
                    "恢复画布任务会话"
                } else if is_cross_task_fork {
                    "从上游热派生构建画布"
                } else {
                    "画布构建中"
                },
            )
            .await?;
            Ok(WorkerWorkspace::Canvas)
        }
        TaskWorkspace::Direct => {
            let stage_label = if resuming {
                "恢复原任务会话"
            } else if is_cross_task_fork {
                "从上游热派生执行"
            } else {
                "主工作区执行中"
            };
            let baseline = direct::capture_direct_baseline(
                st,
                root,
                s,
                tid,
                attempt,
                &spec.paths,
                direct_baseline,
                stage_label,
                cancel,
            )
            .await?;
            Ok(WorkerWorkspace::Direct(baseline))
        }
        TaskWorkspace::Worktree => {
            prepare_worktree_workspace(
                st,
                root,
                s,
                tid,
                attempt,
                dir,
                spec,
                inputs,
                base,
                checkpoint,
                worker,
                active_session_plan,
                is_fresh,
                resuming,
                is_cross_task_fork,
                fresh_without_reuse,
                has_handoff_from,
                cancel,
            )
            .await
        }
    }
}

fn stamp_worker_metering(
    event: &mut Value,
    provider: &str,
    current_model: Option<&str>,
    thread: Option<&str>,
) {
    if event["thread"].is_null()
        && let Some(thread) = thread
    {
        event["thread"] = json!(thread);
    }
    if event
        .get("provider")
        .and_then(Value::as_str)
        .is_none_or(|p| p.trim().is_empty())
    {
        event["provider"] = json!(provider);
    }
    if let Some(model) = process::trim_explicit_model(event["model"].as_str()) {
        event["model"] = json!(model);
    } else if let Some(model) = current_model {
        event["model"] = json!(model);
    } else if let Some(obj) = event.as_object_mut() {
        obj.remove("model");
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "constructs per-turn SQLite persistence callback capturing task identity, session mode, and override flags"
)]
fn build_worker_event_saver(
    s: &str,
    tid: &str,
    attempt: &str,
    workspace: &WorkerWorkspace,
    provider: &str,
    worker_model: Option<&str>,
    inputs: &[String],
    active_session_plan: &fork::TaskSessionPlan,
    abandoned_codex_threads: &HashSet<String>,
    initial_board_post_id: i64,
    model_override: bool,
    effort_override: bool,
) -> impl FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static {
    let (prev_model_override, prev_effort_override, prev_session_model) = match active_session_plan
    {
        fork::TaskSessionPlan::Fork { run, .. } => (
            run["model_override"] == 1,
            run["effort_override"] == 1,
            run["session_model"].as_str().map(str::to_owned),
        ),
        _ => (false, false, None),
    };
    let resume_session_model = match active_session_plan {
        fork::TaskSessionPlan::Resume(run) => run["session_model"].as_str(),
        _ => None,
    };
    let pending_model_override = model_override || prev_model_override;
    let pending_effort_override = effort_override || prev_effort_override;
    let fork_parent = match active_session_plan {
        fork::TaskSessionPlan::Fork { run, .. } => Some(run),
        _ => None,
    };
    let save_s = s.to_owned();
    let save_tid = tid.to_owned();
    let save_attempt = attempt.to_owned();
    let save_before = match workspace {
        WorkerWorkspace::Worktree { before, .. } => before.clone(),
        WorkerWorkspace::Readonly | WorkerWorkspace::Direct(_) | WorkerWorkspace::Canvas => {
            String::new()
        }
    };
    let save_provider = provider.to_owned();
    let save_is_resume = matches!(active_session_plan, fork::TaskSessionPlan::Resume(_));
    let save_baseline_mode = match active_session_plan {
        fork::TaskSessionPlan::New => process::CodexBaselineMode::Fresh,
        fork::TaskSessionPlan::Resume(_) | fork::TaskSessionPlan::Fork { .. } => {
            process::CodexBaselineMode::Inherited
        }
    };
    let save_is_fresh = save_baseline_mode == process::CodexBaselineMode::Fresh;
    let save_abandoned = abandoned_codex_threads.clone();
    let save_fork_parent_thread =
        fork_parent.and_then(|parent| parent["thread"].as_str().map(str::to_owned));
    let save_codex_fork_usage = fork_parent.filter(|_| provider == "codex").map(|parent| {
        process::CodexUsageCounters::from_json_value(&parent["usage"])
            .map(|counters| counters.to_json().to_string())
    });
    let save_model = if provider == "codex" {
        worker_model.map(str::to_owned)
    } else {
        prev_session_model
    };
    let mut current_model = if model_override {
        process::trim_explicit_model(worker_model)
    } else {
        None
    }
    .or_else(|| process::trim_explicit_model(save_model.as_deref()))
    .or_else(|| process::trim_explicit_model(resume_session_model))
    .or_else(|| process::trim_explicit_model(worker_model))
    .map(str::to_owned);
    let save_inputs = json!(inputs);
    let save_board_post_id = initial_board_post_id;
    let mut current_thread = match active_session_plan {
        fork::TaskSessionPlan::Resume(run) => run["thread"].as_str().map(str::to_owned),
        _ => None,
    };
    let mut context_usage_tracker = timeline::ContextUsageTracker::default();
    let mut codex_turn_baseline: Option<process::CodexBaseline> = None;
    let mut codex_persisted_usage: Option<process::CodexUsageCounters> = None;
    let mut codex_usage_row_synced = false;
    move |db: &Connection, event: &mut Value| -> Result<()> {
        if event["kind"] == "turn_received" {
            lifecycle::acknowledge_task_inputs(db, &save_s, &save_tid, &save_attempt)?;
            board::mark_live_mentions_delivered(
                db,
                &save_s,
                &save_tid,
                &save_attempt,
                save_board_post_id,
            )
        } else if event["kind"] == "thread" {
            let thread = field(event, "thread")?;
            current_thread = Some(thread.to_owned());
            if save_provider == "codex" && !save_is_resume {
                ensure!(
                    !save_abandoned.contains(thread)
                        && save_fork_parent_thread.as_deref() != Some(thread)
                        && !db
                            .prepare("SELECT 1 FROM task_runs WHERE provider='codex' AND thread=?")?
                            .exists([thread])?,
                    "Codex 返回了已被使用的会话标识"
                );
            }
            let inherited = if let Some(usage) = save_codex_fork_usage.as_ref() {
                db.execute(
                    "UPDATE timeline SET event=json_set(event,'$.thread',?,'$.inheritedUsage',json(?))
                     WHERE requirement=? AND attempt=? AND event->>'$.kind'='codex_fork'",
                    params![thread, usage.as_deref(), save_s, save_attempt],
                )?;
                usage.as_deref()
            } else {
                None
            };
            // Until configuration succeeds either the previous or the requested override may be active.
            db.execute(
                "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider,model_override,effort_override,session_model,usage) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                    ON CONFLICT(attempt) DO UPDATE SET
                        thread=CASE WHEN ?11 THEN excluded.thread ELSE thread END,
                        untracked=excluded.untracked,
                        inputs=excluded.inputs,
                        expected_head=NULL,
                        provider=excluded.provider,
                        model_override=CASE WHEN ?11 THEN excluded.model_override ELSE max(model_override,excluded.model_override) END,
                        effort_override=CASE WHEN ?11 THEN excluded.effort_override ELSE max(effort_override,excluded.effort_override) END,
                        session_model=CASE WHEN ?11 OR excluded.provider='codex' THEN excluded.session_model ELSE session_model END,
                        usage=CASE WHEN ?11 AND excluded.thread != thread THEN excluded.usage ELSE coalesce(usage,excluded.usage) END",
                params![
                    save_attempt,
                    save_tid,
                    thread,
                    save_before,
                    save_inputs,
                    save_provider,
                    pending_model_override,
                    pending_effort_override,
                    save_model.as_deref(),
                    inherited,
                    save_is_fresh,
                ],
            )?;
            codex_turn_baseline = None;
            codex_persisted_usage = None;
            codex_usage_row_synced = false;
            Ok(())
        } else if event["kind"] == "session_config" {
            current_model =
                process::trim_explicit_model(event["model"].as_str()).map(str::to_owned);
            if save_provider == "antigravity" {
                db.execute(
                    "UPDATE task_runs SET model_override=?,effort_override=?,session_model=? WHERE attempt=?",
                    params![
                        model_override,
                        effort_override,
                        event["model"].as_str(),
                        save_attempt
                    ],
                )?;
            }
            Ok(())
        } else if event["kind"] == "context_usage" {
            if event["provider"]
                .as_str()
                .is_some_and(|p| p != save_provider)
                || current_thread
                    .as_deref()
                    .zip(event["thread"].as_str())
                    .is_some_and(|(a, b)| a != b)
            {
                return Ok(());
            }
            stamp_worker_metering(
                event,
                &save_provider,
                current_model.as_deref(),
                current_thread.as_deref(),
            );
            if event["sampledAt"].is_null()
                && event
                    .get("source")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
            {
                event["source"] = json!(if save_provider == "codex" {
                    "estimated"
                } else {
                    "reported"
                });
            }
            if save_provider == "codex" && event["threadTotal"].is_object() {
                if let Some(observed) =
                    process::CodexUsageCounters::from_json_value(&event["threadTotal"])
                {
                    let baseline = match codex_turn_baseline {
                        Some(base) => base,
                        None => {
                            let prev = lifecycle::load_codex_attempt_baseline(db, &save_attempt)?;
                            let base = process::CodexBaseline::new(prev, save_baseline_mode);
                            codex_turn_baseline = Some(base);
                            codex_persisted_usage = prev;
                            codex_usage_row_synced = false;
                            base
                        }
                    };
                    if let Some(snapshot) = process::build_codex_usage_snapshot(baseline, observed)
                    {
                        event["usageSnapshot"] = snapshot;
                    }
                    let next = match codex_persisted_usage {
                        Some(prev) => prev.merge_baseline(observed),
                        None => baseline.advance(observed),
                    };
                    let next_json = next.to_json();
                    if !codex_usage_row_synced || codex_persisted_usage != Some(next) {
                        lifecycle::save_codex_usage(db, &save_attempt, &next_json)?;
                        codex_persisted_usage = Some(next);
                        codex_usage_row_synced = true;
                    }
                    event["threadTotal"] = next_json;
                } else if let Some(obj) = event.as_object_mut() {
                    obj.remove("threadTotal");
                }
            }
            log_context_usage(
                db,
                &save_s,
                Some(&save_tid),
                Some(&save_attempt),
                event,
                &mut context_usage_tracker,
            )
        } else {
            if event["kind"] == "usage" {
                if save_provider == "codex" {
                    if lifecycle::is_codex_usage_duplicate(db, &save_s, event)? {
                        return Ok(());
                    }
                    let (baseline, stored_usage) = match codex_turn_baseline.take() {
                        Some(base) => (base, codex_persisted_usage.take()),
                        None => {
                            let prev = lifecycle::load_codex_attempt_baseline(db, &save_attempt)?;
                            (process::CodexBaseline::new(prev, save_baseline_mode), prev)
                        }
                    };
                    codex_usage_row_synced = false;
                    lifecycle::task_usage(db, &save_attempt, event, baseline, stored_usage)?;
                } else if event["total"].is_u64() && event["totalSource"].is_null() {
                    event["totalSource"] = json!("reported");
                }
                stamp_worker_metering(
                    event,
                    &save_provider,
                    current_model.as_deref(),
                    current_thread.as_deref(),
                );
                if event["tokenSource"].is_null() {
                    event["tokenSource"] = json!(if save_provider == "codex" {
                        "thread_delta"
                    } else {
                        "response"
                    });
                }
            }
            log(db, &save_s, Some(&save_tid), Some(&save_attempt), event)
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "downgrades failed cross-task fork to a fresh session, cleans orphaned threads, and rebuilds prompt bundle"
)]
async fn handle_cross_task_fork_fallback(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    image_dir: &Path,
    spec: &TaskSpec,
    provider: &str,
    nsh_restrictions: bool,
    has_handoff_from: bool,
    allowed_user_skills: &HashSet<String>,
    repair: Option<&Value>,
    parent_run: &Value,
    origin: &fork::CrossTaskFork,
    local_err: &anyhow::Error,
    active_session_plan: &mut fork::TaskSessionPlan,
    is_fresh: &mut bool,
    resuming: &mut bool,
    abandoned_codex_threads: &mut HashSet<String>,
    prompt_state: &mut rollover::ActivePromptState,
) -> Result<process::TaskControl> {
    let parent_thread = parent_run["thread"].as_str().map(str::to_owned);
    let err_text = format!("{local_err:#}");
    let (clipped_err, _) = crate::prompts::truncate_chars_counted(&err_text, 400);
    let fallback = fork::CrossTaskForkFallback {
        from: origin.from.clone(),
        source_kind: origin.source_kind,
        reason: "fork_runtime_failed",
        worker_provider: provider.to_owned(),
        source_provider: parent_run["provider"].as_str().map(str::to_owned),
        source_task_id: origin.source_task_id.clone(),
        source_attempt: origin.source_attempt.clone(),
        detail: format!("跨任务热 fork 运行时失败，已降级为新开会话：{clipped_err}"),
    };
    let mut rebound = st
        .rebind_task_control(s, tid, attempt)
        .ok_or_else(|| anyhow::anyhow!("任务已停止"))?;
    lifecycle::attach_stop_recorder(&mut rebound, st, tid, attempt, provider);
    let fallback_stage = match spec.workspace {
        TaskWorkspace::Readonly => "降级新开只读分析",
        TaskWorkspace::Direct => "降级新开主工作区执行",
        TaskWorkspace::Worktree => "降级新开会话编写",
        TaskWorkspace::Canvas => "降级新开画布构建",
    };
    let orphaned_agy = {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        tokio::task::spawn_blocking(move || -> Result<Option<String>> {
            st.write(&root, |db| {
                let (_, orphaned_agy) = rollover::clear_attempt_task_run(db, &attempt)?;
                fork::log_cross_task_fork_fallback(db, &s, &tid, &attempt, &fallback)?;
                lifecycle::set_task_stage(db, &s, &tid, &attempt, fallback_stage)?;
                Ok(orphaned_agy)
            })
        })
        .await
        .context("记录跨任务热 fork 降级事件任务异常退出")??
    };
    if let Some(agy_thread) = orphaned_agy {
        st.agent.clean_agy_conversations(&[agy_thread]);
    }
    if provider == "codex"
        && let Some(th) = parent_thread
    {
        abandoned_codex_threads.insert(th);
    }
    *active_session_plan = fork::TaskSessionPlan::New;
    *is_fresh = true;
    *resuming = false;
    let rebuilt = rollover::rebuild_fresh_prompt_bundle(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        image_dir.join("fork-fallback"),
        spec,
        provider,
        nsh_restrictions,
        has_handoff_from,
        allowed_user_skills,
        repair,
        crate::prompts::WorkerBudgetMode::Normal,
        prompt_state.rebuilt_budget,
        "",
        "重建降级新会话提示词任务异常退出",
    )
    .await?;
    prompt_state.apply_rebuilt(rebuilt);
    Ok(rebound)
}

enum TurnLoopOutcome {
    Reply {
        reply: String,
        received: bool,
        initial_board_post_id: i64,
    },
    Ended(lifecycle::AttemptEnd),
}

#[expect(
    clippy::too_many_arguments,
    reason = "turn execution loop coordinates agent RPC, live signal watcher, cross-task fork fallback, and compact overflow recovery"
)]
async fn execute_worker_turns(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    base: &str,
    image_dir: &Path,
    spec: &TaskSpec,
    inputs: &[String],
    worker: &crate::AgentConfig,
    provider: &str,
    nsh_restrictions: bool,
    has_handoff_from: bool,
    allowed_user_skills: &HashSet<String>,
    repair: Option<&Value>,
    attempt_start_board_watermark: i64,
    origin_prev_task: Option<&str>,
    origin_prev_attempt: Option<&str>,
    workspace: &WorkerWorkspace,
    active_session_plan: &mut fork::TaskSessionPlan,
    is_fresh: &mut bool,
    resuming: &mut bool,
    abandoned_codex_threads: &mut HashSet<String>,
    prompt_state: &mut rollover::ActivePromptState,
    active_slot: &mut ActiveWorkerSlot,
    mut topics: tokio::sync::broadcast::Receiver<String>,
    control: process::TaskControl,
    cancel: &Cancellation,
) -> Result<TurnLoopOutcome> {
    let explicit = |value: &Option<String>| {
        provider == "antigravity" && value.as_deref().is_some_and(|v| v != "default")
    };
    let model_override = explicit(&worker.model);
    let effort_override = explicit(&worker.effort);
    let mut compact_recoveries: usize = 0;
    let mut current_control = Some(control);
    loop {
        let control = current_control.take().context("任务控制通道不可用")?;
        let purpose =
            lifecycle::worker_session_purpose(spec.workspace, &prompt_state.effective_skills);
        let mut received = false;
        let fork_turn = match &*active_session_plan {
            fork::TaskSessionPlan::Fork { run, .. } => run["last_turn"].as_str(),
            _ => None,
        };
        let save = build_worker_event_saver(
            s,
            tid,
            attempt,
            workspace,
            provider,
            worker.model.as_deref(),
            inputs,
            active_session_plan,
            abandoned_codex_threads,
            prompt_state.initial_board_post_id,
            model_override,
            effort_override,
        );
        let mode = match &*active_session_plan {
            fork::TaskSessionPlan::Resume(run) => process::AgentSession::Resume {
                thread: field(run, "thread")?,
                session_model: run["session_model"].as_str(),
                model_override: run["model_override"] == 1,
                effort_override: run["effort_override"] == 1,
            },
            fork::TaskSessionPlan::Fork { run, .. } => process::AgentSession::Fork {
                thread: field(run, "thread")?,
                session_model: run["session_model"].as_str(),
                model_override: run["model_override"] == 1,
                effort_override: run["effort_override"] == 1,
            },
            fork::TaskSessionPlan::New => process::AgentSession::New,
        };
        let (board_endpoint, board_token_guard) = st.register_board_token(
            crate::board_mcp::BoardTokenSpec::worker(
                root.to_owned(),
                s.to_owned(),
                tid.to_owned(),
                spec.key.clone(),
                attempt.to_owned(),
                spec.workspace,
            )
            .with_limits(st.board_limits()),
        )?;
        let (event_tx, event_writer) = events::WorkerEvents::spawn(
            Arc::clone(st),
            root.to_owned(),
            (provider == "codex").then(|| cancel.clone()),
            save,
        );
        let (finished, done) = tokio::sync::oneshot::channel();
        let initial_board_post_id = prompt_state.initial_board_post_id;
        let has_inputs = prompt_state.has_inputs;
        let run = async {
            let (reply, write_result) =
                events::run_with_worker_events(event_tx, event_writer, |event_tx| {
                    let received = &mut received;
                    let mut observed_model: Option<String> = None;
                    let mut current_turn: Option<String> = None;
                    let report = move |mut event: Value| {
                        if matches!(
                            event["kind"].as_str(),
                            Some("usage_request" | "session_config")
                        ) && let Some(model) = process::trim_explicit_model(event["model"].as_str())
                            && observed_model.as_deref() != Some(model)
                        {
                            observed_model = Some(model.to_owned());
                        }
                        if provider == "codex" && event["kind"] == "usage_partial" {
                            event["kind"] = json!("usage");
                        }
                        if matches!(event["kind"].as_str(), Some("usage" | "context_usage"))
                            && process::trim_explicit_model(event["model"].as_str()).is_none()
                            && let Some(model) = observed_model.as_deref()
                        {
                            event["model"] = json!(model);
                        }
                        if event["kind"] == "turn_received" {
                            *received = true;
                            current_turn = event["turnId"].as_str().map(str::to_owned);
                            if !has_inputs && initial_board_post_id == 0 {
                                return;
                            }
                        } else if event["kind"] == "context_usage"
                            && current_turn
                                .as_deref()
                                .zip(event["turnId"].as_str())
                                .is_some_and(|(a, b)| a != b)
                        {
                            return;
                        }
                        event_tx.push(event);
                    };
                    let worker_commands = match workspace {
                        WorkerWorkspace::Worktree { commands, .. } => Some(commands),
                        WorkerWorkspace::Readonly
                        | WorkerWorkspace::Direct(_)
                        | WorkerWorkspace::Canvas => None,
                    };
                    st.agent.run_session_with_board_async(
                        worker.clone(),
                        process::Invocation {
                            dir,
                            system_prompt: prompt_state.system_prompt.as_deref(),
                            prompt: &prompt_state.prompt,
                            schema: None,
                            images: &prompt_state.images,
                        },
                        mode,
                        worker_commands,
                        Some(&board_endpoint),
                        purpose,
                        fork_turn,
                        Some(control),
                        cancel,
                        report,
                    )
                })
                .await;
            drop(finished);
            (reply, write_result)
        };
        let ((reply, write_result), intervention) = tokio::join!(
            run,
            lifecycle::watch_task_signals(
                st,
                root,
                s,
                tid,
                &spec.key,
                provider,
                attempt,
                image_dir,
                initial_board_post_id,
                active_slot,
                topics,
                done,
            )
        );
        drop(board_token_guard);
        write_result?;
        ensure!(!cancel.is_cancelled(), "任务已停止");
        let run_error = reply
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<process::TaskRunError>())
            .copied();
        if run_error == Some(process::TaskRunError::RecheckStop) {
            return Ok(TurnLoopOutcome::Ended(lifecycle::AttemptEnd::RecheckStop));
        }
        if let Some(end) = intervention? {
            return Ok(TurnLoopOutcome::Ended(end));
        }
        match reply {
            Ok(reply) => {
                return Ok(TurnLoopOutcome::Reply {
                    reply,
                    received,
                    initial_board_post_id,
                });
            }
            Err(local_err) => {
                let next_topics = st.events.subscribe();
                let has_queued_correction = {
                    let st = Arc::clone(st);
                    let s = s.to_owned();
                    let tid = tid.to_owned();
                    let attempt = attempt.to_owned();
                    tokio::task::spawn_blocking(move || {
                        st.read(|db| {
                            Ok(db
                                .prepare(
                                    "SELECT 1 FROM messages WHERE requirement=? AND target_task_id=?
                                     AND correction IS NOT NULL AND delivery_status='queuedForNextRun'
                                     AND delivery_attempt IS NOT ?",
                                )?
                                .exists(params![s, tid, attempt])?)
                        })
                    })
                    .await
                    .context("检查排队修正任务异常退出")??
                };
                if has_queued_correction {
                    return Ok(TurnLoopOutcome::Ended(
                        if run_error == Some(process::TaskRunError::NotStarted) {
                            lifecycle::AttemptEnd::Retry
                        } else {
                            lifecycle::AttemptEnd::RecheckStop
                        },
                    ));
                }
                let cross_task_parent = match active_session_plan {
                    fork::TaskSessionPlan::Fork {
                        run,
                        cross_task: Some(origin),
                        ..
                    } if !received && !coordinator::is_context_overflow_error(&local_err) => {
                        Some((run.clone(), origin.clone()))
                    }
                    _ => None,
                };
                if let Some((parent_run, origin)) = cross_task_parent {
                    let rebound = handle_cross_task_fork_fallback(
                        st,
                        root,
                        s,
                        tid,
                        attempt,
                        dir,
                        image_dir,
                        spec,
                        provider,
                        nsh_restrictions,
                        has_handoff_from,
                        allowed_user_skills,
                        repair,
                        &parent_run,
                        &origin,
                        &local_err,
                        active_session_plan,
                        is_fresh,
                        resuming,
                        abandoned_codex_threads,
                        prompt_state,
                    )
                    .await?;
                    topics = next_topics;
                    current_control = Some(rebound);
                    continue;
                }
                if coordinator::is_context_overflow_error(&local_err)
                    && compact_recoveries < rollover::MAX_WORKER_COMPACT_RECOVERIES
                {
                    compact_recoveries += 1;
                    let rebound = rollover::run_compact_recovery(
                        st,
                        root,
                        s,
                        tid,
                        attempt,
                        dir,
                        base,
                        image_dir,
                        spec,
                        provider,
                        nsh_restrictions,
                        has_handoff_from,
                        allowed_user_skills,
                        repair,
                        attempt_start_board_watermark,
                        origin_prev_task,
                        origin_prev_attempt,
                        workspace,
                        compact_recoveries,
                        &local_err,
                        active_session_plan,
                        is_fresh,
                        resuming,
                        abandoned_codex_threads,
                        prompt_state,
                        cancel,
                    )
                    .await?;
                    topics = next_topics;
                    current_control = Some(rebound);
                    continue;
                }
                if run_error == Some(process::TaskRunError::NotStarted) {
                    bail!("{local_err:#}");
                }
                return Err(local_err);
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "commits worktree output, checks history lineage, runs tsc checks, and logs changed files and summary"
)]
async fn finalize_worktree_attempt(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    base: &str,
    before: String,
    start_head: String,
    task_base_head: String,
    initial_tree: Option<String>,
    fresh_without_reuse: bool,
    reply: String,
    cancel: &Cancellation,
) -> Result<String> {
    let check_base = if fresh_without_reuse {
        start_head.as_str()
    } else {
        base
    };
    let (summary, before) = {
        let dir = dir.to_path_buf();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            commit::finish_task(&dir, &before, &reply, &cancel).map(|summary| (summary, before))
        })
        .await
        .context("提交任务改动任务异常退出")??
    };
    let sha = project::git_cancellable_async(dir, &["rev-parse", "HEAD"], cancel).await?;
    {
        let dir = dir.to_path_buf();
        let base = base.to_owned();
        let start_head = start_head.clone();
        let sha = sha.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            merge::check_history(
                &dir,
                &base,
                std::slice::from_ref(&start_head),
                &sha,
                &cancel,
            )
            .context("任务提交未包含派工基线或工作区集成结果")
        })
        .await
        .context("校验任务提交历史任务异常退出")??;
    }
    let changed_files = if task_base_head == sha {
        Vec::new()
    } else {
        lifecycle::parse_name_status(
            &project::git_cancellable_async(
                dir,
                &[
                    "diff",
                    "--name-status",
                    "-z",
                    "--no-renames",
                    &task_base_head,
                    &sha,
                    "--",
                ],
                cancel,
            )
            .await?,
        )
    };
    let check_files = if check_base == task_base_head {
        None
    } else if check_base == sha {
        Some(Vec::new())
    } else {
        Some(lifecycle::parse_name_status(
            &project::git_cancellable_async(
                dir,
                &[
                    "diff",
                    "--name-status",
                    "-z",
                    "--no-renames",
                    check_base,
                    &sha,
                    "--",
                ],
                cancel,
            )
            .await?,
        ))
    };
    {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let dir = dir.to_path_buf();
        let sha = sha.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let file_changes = initial_tree.as_deref().and_then(|start| {
                lifecycle::file_changes(
                    &dir,
                    &task_base_head,
                    start,
                    &sha,
                    None,
                    &before,
                    changed_files.iter().filter_map(|file| file["path"].as_str()),
                )
            });
            let check_slice = check_files.as_deref().unwrap_or(&changed_files);
            let mut cache = typecheck::DeclarationCache::new(&dir, &cancel);
            for app in typecheck::projects(&dir, check_slice)? {
                let passed = cache.check(&app)?;
                let text = if passed {
                    "tsc 类型检查通过"
                } else {
                    "类型检查待候选验证"
                };
                st.write(&root, |db| {
                    log(
                        db,
                        &s,
                        Some(&tid),
                        Some(&attempt),
                        &json!({"kind":"stage","text":text,"typecheck":if passed {"passed"} else {"deferred"},"app":app,"artifact":sha}),
                    )
                })?;
            }
            st.write(&root, |db| {
                if !changed_files.is_empty()
                    || lifecycle::has_attempt_files_event(db, &s, &tid, &attempt)?
                {
                    log(
                        db,
                        &s,
                        Some(&tid),
                        Some(&attempt),
                        &json!({"kind":"files","files":changed_files,"replace":true}),
                    )?;
                }
                log(
                    db,
                    &s,
                    Some(&tid),
                    Some(&attempt),
                    &json!({"kind":"summary","text":summary,"fileChanges":file_changes}),
                )?;
                Ok(())
            })
        })
        .await
        .context("记录任务交付结果任务异常退出")??;
    }
    Ok(sha)
}

#[expect(
    clippy::too_many_arguments,
    reason = "verifies post-turn correction reports and sleep state, then dispatches workspace-specific output finalization"
)]
async fn finalize_attempt_output(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    base: &str,
    spec_workspace: TaskWorkspace,
    workspace: WorkerWorkspace,
    fresh_without_reuse: bool,
    has_inputs: bool,
    received: bool,
    initial_board_post_id: i64,
    reply: String,
    cancel: &Cancellation,
) -> Result<lifecycle::AttemptEnd> {
    let (decision, reply) = {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let cancel = cancel.clone();
        let post_stage = match spec_workspace {
            TaskWorkspace::Readonly => "整理摘要",
            TaskWorkspace::Direct => "整理变更快照",
            TaskWorkspace::Worktree => "整理提交",
            TaskWorkspace::Canvas => "整理画布交付",
        };
        tokio::task::spawn_blocking(move || -> Result<_> {
            let mut reply = reply;
            let decision = st.write(&root, |db| {
                ensure!(!cancel.is_cancelled(), "任务已停止");
                if has_inputs && !received {
                    lifecycle::acknowledge_task_inputs(db, &s, &tid, &attempt)?;
                }
                if !received {
                    board::mark_live_mentions_delivered(
                        db,
                        &s,
                        &tid,
                        &attempt,
                        initial_board_post_id,
                    )?;
                }
                let decision = lifecycle::check_reports(db, &s, &tid, &attempt, &mut reply)?;
                if decision.is_some() {
                    board::clear_sleep_state(db, &s, &tid)?;
                    return Ok(decision);
                }
                let sleep_after = board::cursor(db, &s, &tid)?.and_then(|c| c.sleep_after_post_id);
                // A paginated read can leave pending posts at or below the sleep watermark.
                if let Some(post_id) = board::pending_important(db, &s, &tid)?
                    && sleep_after.is_none_or(|watermark| post_id <= watermark)
                {
                    return Ok(Some(lifecycle::AttemptEnd::RetryBoard(post_id)));
                }
                if sleep_after.is_some() {
                    return Ok(Some(lifecycle::AttemptEnd::Sleeping));
                }
                lifecycle::set_task_stage(db, &s, &tid, &attempt, post_stage)?;
                Ok(None)
            })?;
            Ok((decision, reply))
        })
        .await
        .context("核对任务修正回报任务异常退出")??
    };
    if let Some(end) = decision {
        return Ok(end);
    }
    match workspace {
        WorkerWorkspace::Readonly | WorkerWorkspace::Canvas => {
            let summary = reply.replace("\r\n", "\n").trim().to_owned();
            let st = Arc::clone(st);
            let root = root.to_owned();
            let s = s.to_owned();
            let tid = tid.to_owned();
            let attempt = attempt.to_owned();
            tokio::task::spawn_blocking(move || {
                st.write(&root, |db| {
                    log(
                        db,
                        &s,
                        Some(&tid),
                        Some(&attempt),
                        &json!({"kind": "summary", "text": summary}),
                    )?;
                    Ok(())
                })
            })
            .await
            .context("记录只读任务摘要任务异常退出")??;
            Ok(lifecycle::AttemptEnd::Completed(None))
        }
        WorkerWorkspace::Direct(baseline) => {
            let summary = reply.replace("\r\n", "\n").trim().to_owned();
            direct::finalize_direct_attempt(st, root, s, tid, attempt, baseline, summary, cancel)
                .await?;
            Ok(lifecycle::AttemptEnd::Completed(None))
        }
        WorkerWorkspace::Worktree {
            commands: _commands,
            before,
            start_head,
            task_base_head,
            initial_tree,
        } => {
            let sha = finalize_worktree_attempt(
                st,
                root,
                s,
                tid,
                attempt,
                dir,
                base,
                before,
                start_head,
                task_base_head,
                initial_tree,
                fresh_without_reuse,
                reply,
                cancel,
            )
            .await?;
            Ok(lifecycle::AttemptEnd::Completed(Some(sha)))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "orchestrates full worker attempt lifecycle across input prep, workspace prep, prompt/rollover, turn loop, and finalization"
)]
async fn run_scheduled_task(
    st: &Arc<State>,
    root: &str,
    s: &str,
    tid: &str,
    attempt: &str,
    dir: &Path,
    spec: &TaskSpec,
    inputs: &[String],
    base: &str,
    repair: Option<&Value>,
    mut active_session_plan: fork::TaskSessionPlan,
    checkpoint: Option<&str>,
    direct_baseline: Option<direct::DirectBaseline>,
    worker: &crate::AgentConfig,
    active_slot: &mut ActiveWorkerSlot,
    control: process::TaskControl,
    resuming: &mut bool,
    image_dir: &mut Option<tempfile::TempDir>,
    cancel: &Cancellation,
) -> Result<lifecycle::AttemptEnd> {
    let topics = st.events.subscribe();
    let mut is_fresh = matches!(active_session_plan, fork::TaskSessionPlan::New);
    let is_cross_task_fork = matches!(
        active_session_plan,
        fork::TaskSessionPlan::Fork {
            cross_task: Some(_),
            ..
        }
    );
    let fresh_without_reuse =
        (is_fresh || is_cross_task_fork) && spec.reuse_attempt.is_none() && checkpoint.is_none();
    let same_task_resume = match &active_session_plan {
        fork::TaskSessionPlan::Resume(run)
        | fork::TaskSessionPlan::Fork {
            run,
            cross_task: None,
            ..
        } => run["task"].as_str() == Some(tid),
        fork::TaskSessionPlan::New
        | fork::TaskSessionPlan::Fork {
            cross_task: Some(_),
            ..
        } => false,
    };

    let prepared = prepare_task_inputs(
        st,
        s,
        tid,
        attempt,
        spec,
        repair,
        is_fresh,
        same_task_resume,
    )
    .await?;
    let PreparedTaskInputs {
        message,
        image_dir: created_image_dir,
        has_inputs,
        effective_skills,
        has_handoff_from,
        allowed_user_skills,
        attempt_start_board_watermark,
    } = prepared;
    *image_dir = Some(created_image_dir);
    let image_path = image_dir.as_ref().expect("image dir").path();

    let is_canvas_repair = spec.workspace == TaskWorkspace::Canvas && repair.is_some();
    let workspace = prepare_workspace(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        spec,
        inputs,
        base,
        checkpoint,
        direct_baseline,
        worker,
        &active_session_plan,
        is_fresh,
        *resuming,
        is_cross_task_fork,
        fresh_without_reuse,
        has_handoff_from,
        is_canvas_repair,
        cancel,
    )
    .await?;
    let nsh_restrictions = match &workspace {
        WorkerWorkspace::Worktree { commands, .. } => commands.nsh_restrictions,
        WorkerWorkspace::Readonly | WorkerWorkspace::Direct(_) | WorkerWorkspace::Canvas => false,
    };
    let provider = worker.provider.clone();
    let cross_task_fork_header = match &active_session_plan {
        fork::TaskSessionPlan::Fork {
            cross_task: Some(origin),
            ..
        } => crate::prompts::format_cross_task_fork_header(
            &origin.source_label,
            &spec.key,
            &spec.title,
            spec.workspace,
        ),
        _ => String::new(),
    };
    let window = match &active_session_plan {
        fork::TaskSessionPlan::Resume(run) | fork::TaskSessionPlan::Fork { run, .. } => {
            rollover::run_context_window_for(run, worker.model.as_deref())
        }
        fork::TaskSessionPlan::New => Default::default(),
    };
    let initial_budget = (!window.known()).then(|| RequestBudget::for_window(window));
    let (images, system_prompt, prompt, initial_board_post_id) = {
        let st = Arc::clone(st);
        let root = root.to_owned();
        let s = s.to_owned();
        let tid = tid.to_owned();
        let attempt = attempt.to_owned();
        let dir = dir.to_path_buf();
        let round_dir = image_path.join("round-0");
        let spec = spec.clone();
        let provider = provider.clone();
        let allowed_user_skills = allowed_user_skills.clone();
        let repair = repair.cloned();
        let existing_skills = effective_skills.clone();
        let session_mode = if same_task_resume {
            crate::prompts::WorkerSessionMode::Resume
        } else {
            crate::prompts::WorkerSessionMode::Fresh
        };
        tokio::task::spawn_blocking(move || -> Result<_> {
            let (images, system_prompt, prompt, initial_board_post_id, _, _) =
                rollover::build_worker_prompt_bundle(
                    &st,
                    &root,
                    &s,
                    &tid,
                    &attempt,
                    &dir,
                    &round_dir,
                    &spec,
                    &provider,
                    nsh_restrictions,
                    has_handoff_from,
                    &allowed_user_skills,
                    repair.as_ref(),
                    Some(message),
                    Some(existing_skills),
                    session_mode,
                    crate::prompts::WorkerBudgetMode::Normal,
                    initial_budget,
                    is_fresh,
                    "",
                    &cross_task_fork_header,
                )?;
            Ok((images, system_prompt, prompt, initial_board_post_id))
        })
        .await
        .context("构建任务提示词任务异常退出")??
    };
    let mut prompt_state = rollover::ActivePromptState {
        rebuilt_budget: RequestBudget::rebuilt(window),
        images,
        system_prompt,
        prompt,
        initial_board_post_id,
        effective_skills,
        has_inputs,
    };
    let (origin_prev_task, origin_prev_attempt) = match &active_session_plan {
        fork::TaskSessionPlan::Resume(run) | fork::TaskSessionPlan::Fork { run, .. } => (
            run["task"].as_str().map(str::to_owned),
            run["attempt"].as_str().map(str::to_owned),
        ),
        fork::TaskSessionPlan::New => (None, None),
    };
    let mut abandoned_codex_threads: HashSet<String> = HashSet::new();
    rollover::maybe_run_proactive_rollover(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        base,
        image_path,
        spec,
        worker,
        &provider,
        nsh_restrictions,
        has_handoff_from,
        &allowed_user_skills,
        repair,
        attempt_start_board_watermark,
        &workspace,
        &mut active_session_plan,
        &mut is_fresh,
        resuming,
        &mut abandoned_codex_threads,
        &mut prompt_state,
        cancel,
    )
    .await?;

    let (reply, received, final_initial_board_post_id) = match execute_worker_turns(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        base,
        image_path,
        spec,
        inputs,
        worker,
        &provider,
        nsh_restrictions,
        has_handoff_from,
        &allowed_user_skills,
        repair,
        attempt_start_board_watermark,
        origin_prev_task.as_deref(),
        origin_prev_attempt.as_deref(),
        &workspace,
        &mut active_session_plan,
        &mut is_fresh,
        resuming,
        &mut abandoned_codex_threads,
        &mut prompt_state,
        active_slot,
        topics,
        control,
        cancel,
    )
    .await?
    {
        TurnLoopOutcome::Ended(end) => return Ok(end),
        TurnLoopOutcome::Reply {
            reply,
            received,
            initial_board_post_id,
        } => (reply, received, initial_board_post_id),
    };
    *resuming = false;
    finalize_attempt_output(
        st,
        root,
        s,
        tid,
        attempt,
        dir,
        base,
        spec.workspace,
        workspace,
        fresh_without_reuse,
        prompt_state.has_inputs,
        received,
        final_initial_board_post_id,
        reply,
        cancel,
    )
    .await
}

fn spawn_scheduled_task(
    st: &Arc<State>,
    runtime: &tokio::runtime::Handle,
    root: &str,
    s: &str,
    task: ScheduledTask,
) {
    let ScheduledTask {
        tid,
        attempt,
        dir,
        spec,
        inputs,
        base,
        repair,
        session_plan,
        checkpoint,
        direct_baseline,
        worker,
        slot: mut active_slot,
    } = task;
    let (root, s) = (root.to_owned(), s.to_owned());
    let (job, mut control) = st.register_task(&s, &tid, &attempt);
    lifecycle::attach_stop_recorder(&mut control, st, &tid, &attempt, &worker.provider);
    job.start_async(runtime, move |st, cancel| async move {
        let tree_guard = if spec.workspace == TaskWorkspace::Worktree {
            Some(st.worktree_gate(&dir).lock_owned().await)
        } else {
            None
        };
        let mut resuming = !matches!(
            session_plan,
            fork::TaskSessionPlan::New
                | fork::TaskSessionPlan::Fork {
                    cross_task: Some(_),
                    ..
                }
        );
        let mut image_dir: Option<tempfile::TempDir> = None;
        let result = run_scheduled_task(
            &st,
            &root,
            &s,
            &tid,
            &attempt,
            &dir,
            &spec,
            &inputs,
            &base,
            repair.as_ref(),
            session_plan,
            checkpoint.as_deref(),
            direct_baseline,
            &worker,
            &mut active_slot,
            control,
            &mut resuming,
            &mut image_dir,
            &cancel,
        )
        .await;
        drop(tree_guard);
        let _ = tokio::task::spawn_blocking(move || {
            drop(image_dir);
            let finish_outcome = st.write(&root, |db| {
                lifecycle::finish_task_attempt_detailed(db, &s, &tid, &attempt, resuming, result)
            });
            let _ = active_slot.release_quietly();
            if let Ok(outcome) = finish_outcome {
                if let Some(reason) = outcome.pause_notice {
                    st.notify("attention");
                    crate::gateway::repo_notice(&root, &s, "仓库任务修正已暂停", Some(reason));
                }
                if let Some(post) = outcome.auto_handoff {
                    st.emit_board_event(board::BoardEvent::PostCreated {
                        root: root.clone(),
                        post,
                    });
                }
            }
            let _ = schedule(&st, &root, &s);
            if spec.workspace == TaskWorkspace::Direct {
                direct::wake_repo_direct_waiters(&st, &root, Some(&s));
            }
            wake_waiting_sessions(&st);
        })
        .await;
    });
}
