//! Thin facade and core turn lifecycle for the read-only repository coordinator.
//!
//! Splits board escalation, native direct-conversation handling, protocol, provider, session,
//! storage, usage, and tests into `coordinator/*` while preserving all existing exports.

mod escalation;
mod native;
mod orchestration;
mod protocol;
mod provider;
mod router;
mod session;
pub(crate) mod storage;
pub(crate) mod usage;

#[cfg(test)]
mod tests;

#[cfg(test)]
use super::next_pending_analysis;
use super::{
    AnalysisKind, CandidateAction, Decision, DiscussionStatus, Intent, ReviewRepair,
    ScheduleDependencyConflicts, analysis_session, awaiting_merge_command, board,
    board_escalation_eligible, build_coordinator_context, candidate, canvas, capsule,
    coordinator_skill_references, delivery, insert_analysis_reply, insert_interrupted_reply,
    insert_native_input_to_message, install_with_posts, log, log_agent_event, memory, native_queue,
    next_pending_analysis_with_native_queue, pending_plan, prepare_attachments,
    publish_decision_board_posts, push_front_native_queue,
    record_confirmed_discussion_observation, record_plan_observation, repair_dependencies,
    reply_excerpt, route_escalation_task_message, route_task_message_returning_reply_id, schedule,
    validate_decision_board_posts_in_db, validate_merge_request, validate_schedule,
};
use crate::{
    AgentConfig, State,
    board_mcp::BoardTokenSpec,
    process::{AgentSession, Cancellation, CodexPolicy, Invocation, NativeTurnControl},
    prompts::{
        CoordinatorPrompt, RequestBudget,
        context::{ContextSnapshot, ContextWindow},
        coordinator_model_context, request_tokens,
    },
    state::NativeInterruptTarget,
};
use anyhow::{Context, Result, ensure};
#[cfg(test)]
use escalation::BOARD_ESCALATION_COOLDOWN_MS;
pub(crate) use escalation::enqueue_board_escalation;
pub(super) use escalation::next_board_escalation;
use protocol::DecisionProtocol;
pub(crate) use protocol::PROTOCOL_VERSION;
pub(crate) use provider::is_context_overflow_error;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use session::Session;
pub(crate) use session::cleanup;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

#[derive(Default)]
pub(super) struct RunOutcome {
    pub(super) pure_stopped: bool,
    pub(super) usage_recorded: bool,
}

pub(super) enum PreTurnThreadPolicy {
    KeepExisting,
    DiscardActive { lead_provider: Option<String> },
}

pub(super) enum PreTurnInterruptAction {
    Stop { pure_stopped: bool },
    Continue { next_source: i64, next_token: String },
}

pub(super) struct ControlInterruptGuard {
    child_cancel: Cancellation,
    interrupted: Arc<AtomicBool>,
    done_tx: Option<tokio::sync::oneshot::Sender<()>>,
    watcher: Option<tokio::task::JoinHandle<Option<NativeTurnControl>>>,
}

impl ControlInterruptGuard {
    pub(super) fn arm(
        parent_cancel: &Cancellation,
        mut control: Option<NativeTurnControl>,
    ) -> std::result::Result<Self, Option<NativeTurnControl>> {
        if control
            .as_mut()
            .and_then(NativeTurnControl::take_pending)
            .is_some()
        {
            return Err(control);
        }
        let child_cancel = Cancellation::default();
        let interrupted = Arc::new(AtomicBool::new(false));
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
        let parent = parent_cancel.clone();
        let child = child_cancel.clone();
        let flag = Arc::clone(&interrupted);
        let watcher = tokio::spawn(async move {
            match &mut control {
                Some(ctrl) => {
                    tokio::select! {
                        biased;
                        _ = &mut done_rx => {}
                        _ = parent.cancelled() => {
                            child.cancel();
                        }
                        cmd = ctrl.recv() => {
                            if cmd.is_some() {
                                flag.store(true, Ordering::SeqCst);
                                child.cancel();
                            }
                        }
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        _ = &mut done_rx => {}
                        _ = parent.cancelled() => {
                            child.cancel();
                        }
                    }
                }
            }
            control
        });
        Ok(Self {
            child_cancel,
            interrupted,
            done_tx: Some(done_tx),
            watcher: Some(watcher),
        })
    }

    pub(super) fn cancellation(&self) -> &Cancellation {
        &self.child_cancel
    }

    pub(super) async fn finish(mut self) -> (Option<NativeTurnControl>, bool) {
        if let Some(tx) = self.done_tx.take() {
            let _ = tx.send(());
        }
        let control = match self.watcher.take() {
            Some(handle) => handle.await.ok().flatten(),
            None => None,
        };
        let interrupted = self.interrupted.load(Ordering::SeqCst);
        (control, interrupted)
    }
}

impl Drop for ControlInterruptGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.done_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub(super) fn promote_interrupt_target_gated(
    db: &Connection,
    r: &Value,
    session_id: &str,
    target: NativeInterruptTarget,
) -> Result<Option<i64>> {
    match target {
        NativeInterruptTarget::PureStop => Ok(None),
        NativeInterruptTarget::Direct(input) => {
            if super::session_closed_for_tasks(r)
                || super::routes::orchestration_message_paused(
                    db,
                    r,
                    session_id,
                    input.target_task_id.as_deref(),
                )?
            {
                push_front_native_queue(db, &input, None)?;
                return Ok(None);
            }
            Ok(Some(insert_native_input_to_message(
                db,
                &input,
                native_queue::PromotedAnalysisState::Running,
            )?))
        }
        NativeInterruptTarget::Queued(queue_id) => {
            let Some(queued_target) =
                super::routes::queued_message_target(db, session_id, queue_id)?
            else {
                return Ok(None);
            };
            if super::session_closed_for_tasks(r)
                || super::routes::orchestration_message_paused(
                    db,
                    r,
                    session_id,
                    queued_target.as_deref(),
                )?
            {
                return Ok(None);
            }
            Ok(native_queue::promote_to_message(
                db,
                session_id,
                queue_id,
                native_queue::PromotedAnalysisState::Running,
            )?
            .map(|p| p.message_id))
        }
    }
}

pub(super) fn close_native_analysis_preserving_direct(
    st: &State,
    db: &Connection,
    session_id: &str,
    cancel: &Cancellation,
) -> Result<()> {
    if let Some(NativeInterruptTarget::Direct(input)) =
        st.close_native_analysis(session_id, cancel)
    {
        push_front_native_queue(db, &input, None)?;
    }
    Ok(())
}

struct Analysis {
    st: Arc<State>,
    session: String,
    root: String,
    token: String,
    source: i64,
    kind: Arc<AnalysisKind>,
    cancel: Cancellation,
    provider_session: Session,
    repair_conflicts: Option<String>,
}

struct PreparedCoordinator {
    context: Value,
    session_task_skills: Vec<String>,
    grill_active: bool,
    protocol: DecisionProtocol,
    snapshot: ContextSnapshot,
    sync_mode: &'static str,
    system_prompt: Option<String>,
    prompt: String,
    prompt_bytes: Value,
}

enum PreparedMode {
    Coordinator(Box<PreparedCoordinator>),
    NativeDirect {
        prompt: String,
        sync_mode: &'static str,
    },
}

struct Prepared {
    _attachments: tempfile::TempDir,
    images: Vec<String>,
    lead: AgentConfig,
    mode: PreparedMode,
}

struct HotCapsulePlan {
    lead: AgentConfig,
    policy: CodexPolicy,
    native: bool,
    hot_session: Session,
    allow_llm_extract: bool,
    hot_watermarks: capsule::CapsuleWatermarks,
    seen_capsule_version: i64,
    seen_observation_ids: Vec<i64>,
}

enum PrepareStep {
    Ready(Prepared),
    RebuildCapsule(Box<HotCapsulePlan>),
}

enum AskSession<'a> {
    Main(&'a Prepared),
    Capsule {
        lead: &'a AgentConfig,
        hot_session: &'a Session,
        native: bool,
    },
}

fn parse_extracted_capsule(raw: &str) -> Result<capsule::SessionCapsule> {
    let parsed: capsule::SessionCapsule = serde_json::from_str(raw.trim())?;
    let has_content = !parsed.goal.trim().is_empty()
        || !parsed.decisions.is_empty()
        || !parsed.constraints.is_empty()
        || !parsed.verified_facts.is_empty()
        || !parsed.acceptance_criteria.is_empty()
        || !parsed.progress.is_empty()
        || !parsed.pitfalls.is_empty()
        || !parsed.open_items.is_empty();
    ensure!(has_content, "提取的会话胶囊为空");
    Ok(parsed)
}

fn compact_repo_memory_item(item: &memory::ContextMemoryItem) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".into(), json!(item.id));
    map.insert("kind".into(), json!(item.kind));
    map.insert("title".into(), json!(item.title));
    map.insert("body".into(), json!(item.body));
    if !item.tags.is_empty() {
        map.insert("tags".into(), json!(item.tags));
    }
    if item.pinned {
        map.insert("pinned".into(), json!(true));
    }
    if item.truncated {
        map.insert("truncated".into(), json!(true));
    }
    map.insert("updatedAt".into(), json!(item.updated_at));
    Value::Object(map)
}

const COORDINATOR_CANVAS_INDEX_MAX_ITEMS: usize = 16;
const COORDINATOR_CANVAS_FILES_PREVIEW_LIMIT: usize = 16;

fn compact_canvas_index_item(item: &canvas::CanvasSummary) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".into(), json!(item.id));
    map.insert("slug".into(), json!(item.slug));
    map.insert("title".into(), json!(item.title));
    map.insert("kind".into(), json!(item.kind));
    if let Some(language) = item.language.as_deref() {
        map.insert("language".into(), json!(language));
    }
    if let Some(entry_file) = item.entry_file.as_deref() {
        map.insert("entryFile".into(), json!(entry_file));
    }
    if let Some(file_count) = item.file_count.filter(|&n| n > 0) {
        map.insert("fileCount".into(), json!(file_count));
    }
    map.insert("currentVersion".into(), json!(item.current_version));
    if item.pinned {
        map.insert("pinned".into(), json!(true));
    }
    Value::Object(map)
}

fn build_coordinator_canvases_context(
    db: &Connection,
    requirement: &str,
) -> Result<Option<Value>> {
    let items =
        canvas::list_active_index_for_prompt(db, requirement, COORDINATOR_CANVAS_INDEX_MAX_ITEMS)?;
    if items.is_empty() {
        return Ok(None);
    }
    let mut file_stmt = db.prepare_cached(
        "SELECT path, is_stub FROM session_canvas_version_files
         WHERE canvas_id = ?1 AND version = ?2",
    )?;
    let mut out = Vec::with_capacity(items.len());
    for item in &items {
        let mut entry = compact_canvas_index_item(item);
        if item.file_count.is_some_and(|n| n > 1)
            && let Some(obj) = entry.as_object_mut()
        {
            let mut files: Vec<(String, bool)> = file_stmt
                .query_map(params![&item.id, item.current_version], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0))
                })?
                .collect::<rusqlite::Result<_>>()?;
            files.sort_by(|(a, _), (b, _)| {
                avaloon_canvas::compare_canvas_file_paths(a, b, item.entry_file.as_deref())
            });
            let stub_count = files.iter().filter(|(_, is_stub)| *is_stub).count();
            if stub_count > 0 {
                obj.insert("stubCount".into(), json!(stub_count));
            }
            let total_files = files.len();
            if total_files > 0 {
                let preview: Vec<Value> = files
                    .into_iter()
                    .take(COORDINATOR_CANVAS_FILES_PREVIEW_LIMIT)
                    .map(|(path, is_stub)| {
                        if is_stub {
                            Value::String(format!("{path} (stub)"))
                        } else {
                            Value::String(path)
                        }
                    })
                    .collect();
                obj.insert("files".into(), Value::Array(preview));
                if total_files > COORDINATOR_CANVAS_FILES_PREVIEW_LIMIT {
                    obj.insert(
                        "omittedFileCount".into(),
                        json!(total_files - COORDINATOR_CANVAS_FILES_PREVIEW_LIMIT),
                    );
                }
            }
        }
        out.push(entry);
    }
    Ok(Some(Value::Array(out)))
}

fn is_completed_or_inactive_task(task: &Value) -> bool {
    matches!(
        task["state"].as_str(),
        Some("artifact_ready" | "merged" | "applied" | "superseded")
    )
}

fn collect_coordinator_memory_query<'a>(context: &'a Value) -> memory::MemoryRecallQuery<'a> {
    let mut query = memory::MemoryRecallQuery::default();
    if let Some(messages) = context["messages"].as_array() {
        let current = messages
            .iter()
            .rev()
            .find(|m| m["role"] == "user")
            .or_else(|| messages.last());
        if let Some(content) = current.and_then(|m| m["content"].as_str()) {
            query.push_text(content);
        }
    }
    if let Some(body) = context
        .pointer("/escalation/post/body")
        .and_then(Value::as_str)
    {
        query.push_text(body);
    }
    let mut push_task_def = |def: &'a Value| {
        if let Some(title) = def["title"].as_str() {
            query.push_text(title);
        }
        if let Some(paths) = def["paths"].as_array() {
            for path in paths.iter().filter_map(Value::as_str) {
                query.push_path(path);
            }
        }
    };
    if let Some(target_def) = context.pointer("/targetTask/definition")
        && target_def.is_object()
    {
        push_task_def(target_def);
        return query;
    }
    let mut has_incomplete_tasks = false;
    if let Some(tasks) = context["tasks"].as_array() {
        for task in tasks {
            if is_completed_or_inactive_task(task) {
                continue;
            }
            has_incomplete_tasks = true;
            if task["definition"].is_object() {
                push_task_def(&task["definition"]);
            }
        }
    }
    if !has_incomplete_tasks
        && let Some(plan_tasks) = context
            .pointer("/session/plan/tasks")
            .and_then(Value::as_array)
    {
        for task in plan_tasks {
            push_task_def(task);
        }
    }
    query
}

fn build_coordinator_repo_memory_context(
    db: &Connection,
    root: &str,
    context: &Value,
) -> Result<Option<Value>> {
    let active_ids = memory::active_memory_ids(db, root)?;
    if active_ids.is_empty() {
        return Ok(None);
    }
    let query = collect_coordinator_memory_query(context);
    let slice = memory::relevant_memories_for_context(
        db,
        root,
        &query,
        memory::DEFAULT_CONTEXT_MAX_ITEMS,
        memory::DEFAULT_CONTEXT_MAX_CHARS,
    )?;
    let items: Vec<Value> = slice.items.iter().map(compact_repo_memory_item).collect();
    let mut active_id_list: Vec<String> = active_ids.into_iter().collect();
    active_id_list.sort();
    let mut map = serde_json::Map::new();
    map.insert("items".into(), Value::Array(items));
    map.insert("totalMatching".into(), json!(slice.total_matching));
    if slice.omitted_count > 0 {
        map.insert("omittedCount".into(), json!(slice.omitted_count));
    }
    map.insert("__activeIds".into(), json!(active_id_list));
    Ok(Some(Value::Object(map)))
}

pub(super) fn analyze(
    st: &Arc<State>,
    runtime: &tokio::runtime::Handle,
    session: String,
    root: String,
    token: String,
    source: i64,
    kind: AnalysisKind,
) {
    let job = st.register_job(&session, "analysis");
    let initial_control = st.activate_native_analysis(&session, &job.cancellation(), &token);
    if initial_control.is_some() {
        st.notify(&root);
    }
    job.start_async(runtime, move |st, cancel| async move {
        let mut analysis = Analysis {
            st,
            session,
            root,
            token,
            source,
            kind: Arc::new(kind),
            cancel,
            provider_session: Session::default(),
            repair_conflicts: None,
        };
        let mut started = Instant::now();
        let mut run_outcome = RunOutcome::default();
        let result = analysis
            .run(initial_control, &mut started, &mut run_outcome)
            .await;
        let drain_native_queue = result.is_ok() && !run_outcome.pure_stopped;
        let _ = tokio::task::spawn_blocking(move || {
            let displaced_direct = match analysis
                .st
                .close_native_analysis(&analysis.session, &analysis.cancel)
            {
                Some(crate::state::NativeInterruptTarget::Direct(input)) => Some(input),
                _ => None,
            };
            if !run_outcome.usage_recorded
                && let Err(e) = analysis.st.write_silent(|db| {
                    usage::record_analysis(
                        db,
                        &analysis.session,
                        &analysis.token,
                        analysis.source,
                        started.elapsed().as_millis(),
                        usage::outcome(&result, &analysis.cancel),
                    )
                })
            {
                log::warn!("无法记录协调员分析用量: {e}");
            }
            if let Err(error) = result {
                analysis.fail_with_displaced(error, displaced_direct);
            } else {
                analysis.st.live_streams.clear(
                    &analysis.root,
                    &analysis.session,
                    &analysis.token,
                );
                if let Some(input) = displaced_direct {
                    let gate = analysis.st.gate("session", &analysis.session);
                    let _guard = gate.lock().expect("session lock poisoned");
                    if let Err(e) = analysis.st.write(&analysis.root, |db| {
                        push_front_native_queue(db, &input, None)?;
                        Ok(())
                    }) {
                        log::error!("回压未启动的直发消息到队首失败: {e}");
                    }
                }
            }
            if !run_outcome.pure_stopped
                && let Err(e) = next_pending_analysis_with_native_queue(
                    &analysis.st,
                    &analysis.session,
                    &analysis.root,
                    drain_native_queue,
                )
            {
                log::error!("无法处理排队的协调员消息: {e}");
            }
        })
        .await;
    });
}

impl Analysis {
    fn clone_for_blocking(&self) -> Self {
        Self {
            st: Arc::clone(&self.st),
            session: self.session.clone(),
            root: self.root.clone(),
            token: self.token.clone(),
            source: self.source,
            kind: Arc::clone(&self.kind),
            cancel: self.cancel.clone(),
            provider_session: Session::default(),
            repair_conflicts: self.repair_conflicts.clone(),
        }
    }

    pub(super) async fn handle_interrupted_turn(
        &mut self,
        turn_duration_ms: u128,
        thread_policy: PreTurnThreadPolicy,
        written_canvas_ids: Vec<String>,
    ) -> Result<PreTurnInterruptAction> {
        let st = Arc::clone(&self.st);
        let root = self.root.clone();
        let session = self.session.clone();
        let token = self.token.clone();
        let source = self.source;
        let kind = Arc::clone(&self.kind);
        let cancel = self.cancel.clone();
        let mut active_thread = match &thread_policy {
            PreTurnThreadPolicy::KeepExisting => None,
            PreTurnThreadPolicy::DiscardActive { .. } => self.provider_session.thread.take(),
        };
        tokio::task::spawn_blocking(move || -> Result<PreTurnInterruptAction> {
            st.live_streams.clear(&root, &session, &token);
            let gate = st.gate("session", &session);
            let _guard = gate.lock().expect("session lock poisoned");
            let (action, removed_thread) = st.write(&root, |db| {
                let r = analysis_session(db, &session, &token, &kind)?;
                ensure!(!cancel.is_cancelled(), "已停止");
                if let Err(e) = usage::record_analysis(
                    db,
                    &session,
                    &token,
                    source,
                    turn_duration_ms,
                    "interrupted",
                ) {
                    log::warn!("无法记录协调员中断分析用量: {e}");
                }
                let interrupted_reply_id = insert_interrupted_reply(db, &r, "")?;
                if let Some(msg_id) = interrupted_reply_id {
                    canvas::bind_canvases_source_message(
                        db,
                        &session,
                        &written_canvas_ids,
                        msg_id,
                    )?;
                }
                if !kind.is_board_escalation() {
                    db.execute(
                        "UPDATE messages SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence)
                         WHERE id=? AND analysis_state='running'",
                        [source],
                    )?;
                }
                if let Some(version) = kind.review_version() {
                    db.execute(
                        "UPDATE candidate_reviews SET submission=json_set(submission,'$.status','failed')
                         WHERE version=? AND json_extract(submission,'$.sourceMessage')=?
                           AND json_extract(submission,'$.status')='pending'",
                        params![version, source],
                    )?;
                }
                if let Some(event_id) = kind.escalation_event_id() {
                    db.execute(
                        "UPDATE timeline SET event = json_set(event, '$.status', 'cancelled') WHERE id = ?",
                        [event_id],
                    )?;
                }
                let removed_thread = match &thread_policy {
                    PreTurnThreadPolicy::KeepExisting => None,
                    PreTurnThreadPolicy::DiscardActive { lead_provider } => {
                        if kind.is_board_escalation() {
                            None
                        } else {
                            let removed = storage::delete(db, &session, Some(&token))?;
                            let fallback = active_thread
                                .take()
                                .zip(lead_provider.as_ref())
                                .map(|(thread, provider)| (provider.clone(), thread));
                            removed.or(fallback)
                        }
                    }
                };
                let pending_target = st.consume_native_interrupt_target(&session, &cancel);
                let is_pure_stop = matches!(pending_target, Some(NativeInterruptTarget::PureStop));
                let next_source = match pending_target {
                    Some(target) => promote_interrupt_target_gated(db, &r, &session, target)?,
                    None => None,
                };
                if let Some(next_source) = next_source {
                    let next_token = crate::state::id();
                    db.execute(
                        "UPDATE sessions
                         SET analyzing=1,analysis=?1,analysis_started_at=?2,error=NULL
                         WHERE id=?3",
                        params![next_token, crate::state::now(), session],
                    )?;
                    st.set_native_analysis_token(&session, &cancel, &next_token);
                    Ok((
                        PreTurnInterruptAction::Continue {
                            next_source,
                            next_token,
                        },
                        removed_thread,
                    ))
                } else {
                    db.execute(
                        "UPDATE sessions
                         SET analyzing=0,analysis=NULL,analysis_started_at=NULL,error=NULL
                         WHERE id=?1 AND analyzing=1 AND analysis=?2",
                        params![session, token],
                    )?;
                    close_native_analysis_preserving_direct(&st, db, &session, &cancel)?;
                    Ok((
                        PreTurnInterruptAction::Stop {
                            pure_stopped: is_pure_stop,
                        },
                        removed_thread,
                    ))
                }
            })?;
            cleanup(&st, removed_thread);
            if kind.is_board_escalation() {
                super::watchdog::on_transition(&st, &root, &session);
            }
            Ok(action)
        })
        .await
        .context("提交协调员中断轮次任务异常退出")?
    }

    async fn run(
        &mut self,
        mut native_control: Option<NativeTurnControl>,
        started: &mut Instant,
        run_outcome: &mut RunOutcome,
    ) -> Result<()> {
        loop {
            ensure!(!self.cancel.is_cancelled(), "已停止");
            let control = native_control.take().or_else(|| {
                self.st
                    .rebind_native_analysis_control(&self.session, &self.cancel)
            });
            let (route_res, mut control, interrupted) =
                match ControlInterruptGuard::arm(&self.cancel, control) {
                    Err(control) => (None, control, true),
                    Ok(guard) => {
                        let res = router::route_message(
                            &self.st,
                            &self.root,
                            &self.session,
                            &self.token,
                            self.source,
                            &self.kind,
                            guard.cancellation(),
                        )
                        .await;
                        let (control, interrupted) = guard.finish().await;
                        (Some(res), control, interrupted)
                    }
                };
            ensure!(!self.cancel.is_cancelled(), "已停止");
            let interrupted = interrupted
                || control
                    .as_mut()
                    .and_then(NativeTurnControl::take_pending)
                    .is_some();
            if interrupted {
                let turn_duration_ms = started.elapsed().as_millis();
                match self
                    .handle_interrupted_turn(
                        turn_duration_ms,
                        PreTurnThreadPolicy::KeepExisting,
                        Vec::new(),
                    )
                    .await?
                {
                    PreTurnInterruptAction::Stop { pure_stopped } => {
                        run_outcome.pure_stopped = pure_stopped;
                        run_outcome.usage_recorded = true;
                        return Ok(());
                    }
                    PreTurnInterruptAction::Continue {
                        next_source,
                        next_token,
                    } => {
                        self.source = next_source;
                        self.token = next_token;
                        self.kind = Arc::new(AnalysisKind::Normal);
                        self.provider_session = Session::default();
                        *started = Instant::now();
                        run_outcome.usage_recorded = false;
                        native_control = control;
                        continue;
                    }
                }
            }
            let route = route_res.expect("non-interrupted route_message must return a result")?;
            if route == router::RouteTarget::Native {
                match self.run_native_direct(control).await? {
                    native::NativeRunOutcome::Done { pure_stopped } => {
                        run_outcome.pure_stopped = pure_stopped;
                        return Ok(());
                    }
                    native::NativeRunOutcome::SwitchToCoordinator {
                        next_source,
                        next_token,
                    } => {
                        self.source = next_source;
                        self.token = next_token;
                        self.kind = Arc::new(AnalysisKind::Normal);
                        self.provider_session = Session::default();
                        *started = Instant::now();
                        run_outcome.usage_recorded = false;
                        return self.run_orchestration_loop(None, run_outcome).await;
                    }
                }
            }
            return self.run_orchestration_loop(control, run_outcome).await;
        }
    }

    async fn extract_and_save_capsule(&mut self, plan: HotCapsulePlan) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "已停止");
        if plan.native && self.provider_session.auto_title.is_none() {
            self.provider_session.auto_title = plan.hot_session.auto_title.clone();
        }

        let mut extracted: Option<capsule::SessionCapsule> = None;
        if plan.allow_llm_extract {
            let schema = capsule::session_capsule_schema()?;
            let prompt =
                crate::prompts::session_capsule_extract_prompt(plan.hot_watermarks, plan.native);
            let outcome = self
                .ask(
                    AskSession::Capsule {
                        lead: &plan.lead,
                        hot_session: &plan.hot_session,
                        native: plan.native,
                    },
                    plan.policy,
                    None,
                    &prompt,
                    Some(&schema),
                )
                .await;
            if self.cancel.is_cancelled() {
                anyhow::bail!("已停止");
            }
            match outcome {
                Ok(outcome) => match outcome.reply {
                    Ok(raw) => match parse_extracted_capsule(&raw) {
                        Ok(cap) => extracted = Some(cap),
                        Err(err) => {
                            log::warn!("热线程胶囊提取解析失败，降级为确定性合成: {err}");
                        }
                    },
                    Err(err) => {
                        log::warn!("热线程胶囊提取失败，降级为确定性合成: {err}");
                    }
                },
                Err(err) => {
                    log::warn!("热线程胶囊提取调用异常，降级为确定性合成: {err}");
                }
            }
        }

        ensure!(!self.cancel.is_cancelled(), "已停止");
        let blocking = self.clone_for_blocking();
        let window = plan.hot_session.window();
        let previous_thread = plan
            .hot_session
            .thread
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let (rollover_source, rollover_reason) = if extracted.is_some() {
            ("hot_extract", "proactive_threshold")
        } else if plan.allow_llm_extract {
            ("deterministic", "proactive_threshold_fallback")
        } else if !window.allows_hot_capsule_extract() {
            ("deterministic", "above_hot_ceiling")
        } else {
            ("deterministic", "cache_ttl_expired")
        };
        let native = plan.native;
        let hot_watermarks = plan.hot_watermarks;
        let seen_capsule_version = plan.seen_capsule_version;
        let seen_obs_ids = plan.seen_observation_ids;
        tokio::task::spawn_blocking(move || {
            let gate = blocking.st.gate("session", &blocking.session);
            let _guard = gate.lock().expect("session lock poisoned");
            let removed = blocking.st.write_silent(|db| {
                let r = blocking.current(db)?;
                ensure!(!blocking.cancel.is_cancelled(), "已停止");
                let prev = capsule::load_capsule(db, &blocking.session)?;
                let prev_wm = prev.as_ref().map(|rec| rec.watermarks).unwrap_or_default();
                if let Some(mut cap) = extracted {
                    if cap.goal.trim().is_empty() {
                        cap.goal = r["goal"]
                            .as_str()
                            .map(str::trim)
                            .filter(|g| !g.is_empty())
                            .map(str::to_owned)
                            .or_else(|| {
                                prev.as_ref()
                                    .map(|rec| rec.capsule.goal.clone())
                                    .filter(|g| !g.trim().is_empty())
                            })
                            .unwrap_or_else(|| "未命名会话".to_owned());
                    }
                    cap.watermarks = prev_wm.max_with(hot_watermarks);
                    let (final_cap, absorbed_ids) = capsule::finalize_extracted_capsule(
                        db,
                        &blocking.session,
                        cap,
                        prev.as_ref(),
                        seen_capsule_version,
                        &seen_obs_ids,
                        capsule::CapsuleBudgetMode::Normal,
                    )?;
                    let saved = capsule::save_capsule(
                        db,
                        &blocking.session,
                        capsule::CapsuleSource::PrefixedHandoff,
                        &final_cap,
                    )?;
                    if !absorbed_ids.is_empty() {
                        capsule::supersede_observations_by_ids(
                            db,
                            &blocking.session,
                            &absorbed_ids,
                            saved.version,
                        )?;
                    }
                } else {
                    let raw_prev = capsule::load_capsule_raw(db, &blocking.session)?;
                    let (mut cap, absorbed_ids) =
                        capsule::synthesize_deterministic_capsule_with_absorbed(
                            db,
                            &blocking.session,
                            capsule::CapsuleBudgetMode::Normal,
                        )?;
                    // Deterministic fallback does not summarize ordinary conversation or non-signal
                    // posts, so watermarks must stay pinned to the previously persisted boundary.
                    cap.watermarks = prev_wm.clamped();
                    let unchanged = raw_prev.as_ref().is_some_and(|p| p.capsule == cap);
                    if !unchanged || !absorbed_ids.is_empty() {
                        let saved = capsule::save_capsule(
                            db,
                            &blocking.session,
                            capsule::CapsuleSource::Deterministic,
                            &cap,
                        )?;
                        if !absorbed_ids.is_empty() {
                            capsule::supersede_observations_by_ids(
                                db,
                                &blocking.session,
                                &absorbed_ids,
                                saved.version,
                            )?;
                        }
                    }
                }
                let mut rollover_event = json!({
                    "kind": "coordinator_context_rollover",
                    "trigger": "proactive",
                    "source": rollover_source,
                    "reason": rollover_reason,
                    "native": native,
                    "used": window.used,
                    "size": window.size,
                });
                if let Some(ref prev_thread) = previous_thread {
                    rollover_event["previousThread"] = json!(prev_thread);
                }
                log(
                    db,
                    &blocking.session,
                    None,
                    Some(&blocking.token),
                    &rollover_event,
                )?;
                storage::delete(db, &blocking.session, Some(&blocking.token))
            })?;
            cleanup(&blocking.st, removed);
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("保存会话交接胶囊任务异常退出")??;
        Ok(())
    }

    async fn synthesize_compact_capsule(
        &mut self,
        native: bool,
        previous_thread: Option<String>,
    ) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "已停止");
        if self.kind.is_board_escalation() {
            return Ok(());
        }
        let blocking = self.clone_for_blocking();
        let previous_thread = previous_thread
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            let gate = blocking.st.gate("session", &blocking.session);
            let _guard = gate.lock().expect("session lock poisoned");
            blocking.st.write_silent(|db| {
                blocking.current(db)?;
                ensure!(!blocking.cancel.is_cancelled(), "已停止");
                // Preserve any persisted capsule in DB so Recovery::Compact renders it compactly
                // in memory without downgrading PrefixedHandoff or Reflector capsules on disk.
                if capsule::load_capsule(db, &blocking.session)?.is_none() {
                    let (mut cap, absorbed_ids) =
                        capsule::synthesize_deterministic_capsule_with_absorbed(
                            db,
                            &blocking.session,
                            capsule::CapsuleBudgetMode::Compact,
                        )?;
                    cap.watermarks = capsule::CapsuleWatermarks::default();
                    let saved = capsule::save_capsule(
                        db,
                        &blocking.session,
                        capsule::CapsuleSource::Deterministic,
                        &cap,
                    )?;
                    if !absorbed_ids.is_empty() {
                        capsule::supersede_observations_by_ids(
                            db,
                            &blocking.session,
                            &absorbed_ids,
                            saved.version,
                        )?;
                    }
                } else {
                    let _ = capsule::prune_superseded_from_persisted_capsule(db, &blocking.session);
                }
                let mut rollover_event = json!({
                    "kind": "coordinator_context_rollover",
                    "trigger": "compact_recovery",
                    "source": "deterministic",
                    "reason": "context_overflow",
                    "native": native,
                });
                if let Some(ref prev_thread) = previous_thread {
                    rollover_event["previousThread"] = json!(prev_thread);
                }
                log(
                    db,
                    &blocking.session,
                    None,
                    Some(&blocking.token),
                    &rollover_event,
                )?;
                Ok(())
            })
        })
        .await
        .context("合成紧凑会话胶囊任务异常退出")??;
        Ok(())
    }

    fn current(&self, db: &Connection) -> Result<Value> {
        analysis_session(db, &self.session, &self.token, &self.kind)
    }

    #[cfg(test)]
    fn prepare(&mut self, recovery: Option<provider::Recovery>) -> Result<Prepared> {
        match self.prepare_step(recovery, None)? {
            PrepareStep::Ready(prepared) => Ok(prepared),
            PrepareStep::RebuildCapsule(_) => {
                unreachable!("test preparation requires a ready request")
            }
        }
    }

    fn prepare_step(
        &mut self,
        recovery: Option<provider::Recovery>,
        rebuilt_budget: Option<RequestBudget>,
    ) -> Result<PrepareStep> {
        let st = &self.st;
        let s = &self.session;
        let source = self.source;
        let compact = recovery == Some(provider::Recovery::Compact);
        ensure!(!self.cancel.is_cancelled(), "已停止");
        let (mut context, session_row, user_texts, has_handoff_from) = st.read(|db| {
            let r = self.current(db)?;
            let has_handoff_from = r["handoff_from_pc"]
                .as_str()
                .is_some_and(|pc| !pc.is_empty());
            let mut context = build_coordinator_context(db, s, &r, source, &self.kind)?;
            if let Some(repo_memory) =
                build_coordinator_repo_memory_context(db, &self.root, &context)?
            {
                context["repoMemory"] = repo_memory;
            }
            if let Some(canvases) = build_coordinator_canvases_context(db, s)? {
                context["canvases"] = canvases;
            }
            let user_texts: Vec<String> = db
                .prepare(
                    "SELECT content FROM messages WHERE requirement=? AND id<=? AND role='user'
                    AND (target_task_id IS NULL OR target_task_id=?) ORDER BY id",
                )?
                .query_map(
                    params![s, source, context["targetTask"]["id"].as_str()],
                    |row| row.get(0),
                )?
                .collect::<rusqlite::Result<_>>()?;
            Ok((context, r, user_texts, has_handoff_from))
        })?;
        let workspace_facts = st.read_snapshot(|db| {
            super::compaction_facts::collect_repo_facts_snapshot(
                db,
                &self.root,
                s,
                &session_row,
                compact,
            )
        })?;
        context["workspaceSnapshot"] =
            super::compaction_facts::repo_facts_to_json(&workspace_facts, compact);
        let image_dir = tempfile::tempdir()?;
        let mut images = vec![];
        for message in context["messages"].as_array_mut().context("缺少仓库消息")? {
            let current = !self.kind.is_board_escalation() && message["id"] == source;
            let prepared = prepare_attachments(st, message, image_dir.path(), current)?;
            if current {
                images = prepared;
            }
        }
        let repo_path = Path::new(&self.root);
        let is_normal = matches!(*self.kind, AnalysisKind::Normal);
        let current_skills = if is_normal {
            user_texts
                .last()
                .map(|text| crate::skills::mentioned_names(text))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut session_task_skills = Vec::new();
        for text in &user_texts {
            for name in crate::skills::mentioned_names(text) {
                if crate::skills::is_task_skill(&name) && !session_task_skills.contains(&name) {
                    session_task_skills.push(name);
                }
            }
        }
        let grill_active = is_normal
            && context["targetTask"].is_null()
            && (current_skills.iter().any(|n| n == "grill-me")
                || context["session"]["plan"]["discussion"].is_object()
                || matches!(
                    context["previousDiscussion"]["status"].as_str(),
                    Some("awaitingAnswer" | "awaitingConfirmation")
                ));
        let skill_refs =
            coordinator_skill_references(st, repo_path, &current_skills, grill_active)?;
        let handoff_section = if has_handoff_from {
            crate::handoff::coordinator_hydration_prompt_section(st, s, &self.root)
                .unwrap_or_default()
        } else {
            String::new()
        };
        let (lead, session, confirmed, prev_wm) = st.read(|db| {
            let lead = crate::SessionRef::Repository(s).read_agents(db)?.lead;
            if recovery.is_some() || self.kind.is_board_escalation() {
                return Ok((
                    lead,
                    Session::default(),
                    None,
                    capsule::CapsuleWatermarks::default(),
                ));
            }
            let (session, confirmed) = Session::load(db, s, source, &lead)?;
            let prev_wm = capsule::load_capsule(db, s)?
                .map(|rec| rec.watermarks)
                .unwrap_or_default();
            Ok((lead, session, confirmed, prev_wm))
        })?;
        let input = CoordinatorPrompt {
            mode: self.kind.coordinator_mode(),
            grill_active,
            session_task_skills: &session_task_skills,
            skills: &skill_refs,
            handoff_section: &handoff_section,
            context: &context,
        };
        let protocol = DecisionProtocol::new(&input)?;
        let window = session.window();
        let budget = RequestBudget::for_turn(
            window,
            rebuilt_budget,
            recovery == Some(provider::Recovery::Compact),
        );
        let confirmed_message_id = confirmed
            .as_ref()
            .map_or(0, ContextSnapshot::max_message_id);
        let confirmed_post_id = confirmed
            .as_ref()
            .map_or(0, ContextSnapshot::board_latest_post_id);
        let confirmed_timeline_id = confirmed
            .as_ref()
            .map_or(0, ContextSnapshot::max_verification_id);
        let seen_capsule_version = confirmed
            .as_ref()
            .map_or(0, ContextSnapshot::session_capsule_version);
        let seen_observation_ids = confirmed
            .as_ref()
            .map_or_else(Vec::new, ContextSnapshot::seen_observation_ids);
        let model = coordinator_model_context(
            &input,
            confirmed,
            window,
            budget,
            &lead.provider,
            &protocol.schema,
            &images,
        )?;
        if model.rebuild {
            let allow_llm_extract = session.allows_hot_capsule_extract(crate::state::now());
            if allow_llm_extract {
                let gate = st.gate("session", s);
                let _guard = gate.lock().expect("session lock poisoned");
                st.write_silent(|db| {
                    self.current(db)?;
                    ensure!(!self.cancel.is_cancelled(), "已停止");
                    ensure!(storage::invalidate(db, s, &self.token)?, "分析已被替换");
                    Ok(())
                })?;
            }
            return Ok(PrepareStep::RebuildCapsule(Box::new(HotCapsulePlan {
                lead,
                policy: CodexPolicy::Coordinator,
                native: false,
                hot_session: session,
                allow_llm_extract,
                hot_watermarks: capsule::CapsuleWatermarks {
                    message_id: prev_wm.message_id.max(confirmed_message_id),
                    post_id: prev_wm.post_id.max(confirmed_post_id),
                    timeline_id: prev_wm.timeline_id.max(confirmed_timeline_id),
                },
                seen_capsule_version,
                seen_observation_ids,
            })));
        }
        log::debug!("协调员上下文字符数 {:?}", model.lengths());
        let (system_prompt, prompt, prompt_bytes) = model.invocation_prompt(&lead.provider, &input);
        let prepared = Prepared {
            _attachments: image_dir,
            images,
            lead,
            mode: PreparedMode::Coordinator(Box::new(PreparedCoordinator {
                context,
                session_task_skills,
                grill_active,
                protocol,
                sync_mode: model.sync_mode(),
                snapshot: model.snapshot,
                system_prompt,
                prompt,
                prompt_bytes,
            })),
        };
        let gate = st.gate("session", s);
        let _guard = gate.lock().expect("session lock poisoned");
        let removed = st.write_silent(|db| {
            self.current(db)?;
            ensure!(!self.cancel.is_cancelled(), "已停止");
            if self.kind.is_board_escalation() {
                return Ok(None);
            }
            if session.thread.is_some() {
                // A resumed turn mutates the provider even if the decision rolls back.
                ensure!(storage::invalidate(db, s, &self.token)?, "分析已被替换");
                Ok(None)
            } else {
                storage::delete(db, s, Some(&self.token))
            }
        })?;
        cleanup(st, removed);
        self.provider_session = session;
        Ok(PrepareStep::Ready(prepared))
    }

    async fn ask(
        &mut self,
        target: AskSession<'_>,
        policy: CodexPolicy,
        system_prompt: Option<&str>,
        prompt: &str,
        schema: Option<&str>,
    ) -> Result<provider::Outcome> {
        let cancel = self.cancel.clone();
        self.ask_with_cancel(target, policy, system_prompt, prompt, schema, &cancel, None)
            .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "coordinator model invocation takes explicit session, prompt, schema, cancellation, and canvas write sink"
    )]
    async fn ask_with_cancel(
        &mut self,
        target: AskSession<'_>,
        policy: CodexPolicy,
        system_prompt: Option<&str>,
        prompt: &str,
        schema: Option<&str>,
        cancel: &Cancellation,
        written_canvas_ids: Option<&mut Vec<String>>,
    ) -> Result<provider::Outcome> {
        let (lead, images, mode, record_opened, call_meta, board_token_spec, update_session) =
            match target {
                AskSession::Main(prepared) => {
                    let mode = if self.kind.is_board_escalation() {
                        AgentSession::Ephemeral
                    } else {
                        self.provider_session.mode()
                    };
                    let (call_meta, board_token_spec) = match &prepared.mode {
                        PreparedMode::Coordinator(coord) => {
                            let call_meta = if self.repair_conflicts.is_none() {
                                usage::CallMeta::Decision {
                                    modules: coord.prompt_bytes.clone(),
                                    sync_mode: coord.sync_mode,
                                }
                            } else {
                                usage::CallMeta::Repair {
                                    sync_mode: Some(coord.sync_mode),
                                }
                            };
                            let mut spec = BoardTokenSpec::orchestrator(&self.root, &self.session)
                                .with_limits(self.st.board_limits());
                            if let Some(rev) = coord.context["session"]["rev"].as_i64() {
                                spec = spec.with_rev(rev);
                            }
                            (call_meta, Some(spec))
                        }
                        PreparedMode::NativeDirect { sync_mode, .. } => (
                            usage::CallMeta::NativeDirect {
                                sync_mode: *sync_mode,
                            },
                            Some(
                                BoardTokenSpec::native_chat(&self.root, &self.session)
                                    .with_limits(self.st.board_limits()),
                            ),
                        ),
                    };
                    (
                        &prepared.lead,
                        prepared.images.as_slice(),
                        mode,
                        matches!(mode, AgentSession::New),
                        call_meta,
                        board_token_spec,
                        true,
                    )
                }
                AskSession::Capsule {
                    lead,
                    hot_session,
                    native,
                } => (
                    lead,
                    &[][..],
                    hot_session.mode(),
                    false,
                    usage::CallMeta::Capsule { native },
                    None,
                    false,
                ),
            };
        let tokens = request_tokens(&lead.provider, system_prompt, prompt, schema, images);
        let budget = match target {
            // Repair runs before the first commit has copied the lead into Session.
            AskSession::Main(_) => RequestBudget::for_window(ContextWindow::read(
                &self.provider_session.usage,
                &lead.provider,
                self.provider_session.thread.as_deref(),
                lead.model.as_deref(),
                crate::state::now(),
            )),
            AskSession::Capsule { hot_session, .. } => {
                let window = hot_session.window();
                // Hot extraction runs above 75%, using the separate 92% headroom policy.
                ensure!(
                    window.allows_hot_capsule_extract(),
                    "热提取窗口已失效或余量不足"
                );
                RequestBudget(window.size.saturating_sub(window.used))
            }
        };
        budget.check(tokens)?;
        let (board_endpoint, _board_guard) = match board_token_spec {
            Some(spec) => {
                let (endpoint, guard) = self.st.register_board_token(spec)?;
                (Some(endpoint), Some(guard))
            }
            None => (None, None),
        };
        let capsule_only = !update_session;
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        let writer_st = Arc::clone(&self.st);
        let writer_root = self.root.clone();
        let writer_session = self.session.clone();
        let writer_token = self.token.clone();
        let writer_provider = lead.provider.clone();
        let writer = tokio::spawn(async move {
            let mut registered: Result<bool> = Ok(true);
            while let Some(event) = event_rx.recv().await {
                let mut batch = vec![event];
                while let Ok(next) = event_rx.try_recv() {
                    batch.push(next);
                }
                let st = Arc::clone(&writer_st);
                let root = writer_root.clone();
                let session = writer_session.clone();
                let token = writer_token.clone();
                let provider = writer_provider.clone();
                let call_meta = call_meta.clone();
                match tokio::task::spawn_blocking(move || {
                    let mut opened = None;
                    for event in &batch {
                        if record_opened
                            && event["kind"] == "thread"
                            && let Some(thread) = event["thread"].as_str()
                        {
                            opened = Some(st.write_silent(|db| {
                                storage::opened(db, &session, &token, &provider, thread)
                            }));
                        }
                        if event["kind"] != "coordinator_call" {
                            let _ = log_agent_event(&st, &root, &session, &token, event);
                            continue;
                        }
                        if let Err(e) = st.write_silent(|db| {
                            usage::record_call(db, &session, &token, event, &call_meta)
                        }) {
                            log::warn!("无法记录协调员调用用量: {e}");
                        }
                    }
                    opened
                })
                .await
                {
                    Ok(Some(res)) => registered = res,
                    Ok(None) => {}
                    Err(join_err) => {
                        registered =
                            Err(anyhow::anyhow!("协调员事件写入任务异常退出: {join_err}"));
                    }
                }
            }
            registered
        });
        let structured_stream = matches!(
            target,
            AskSession::Main(prepared) if matches!(prepared.mode, PreparedMode::Coordinator(_))
        );
        let mut extractor = crate::repo::stream::DecisionMessageExtractor::new();
        let mut outcome = provider::invoke(
            &self.st.agent,
            lead,
            Invocation {
                dir: Path::new(&self.root),
                system_prompt,
                prompt,
                schema,
                images,
            },
            mode,
            policy,
            board_endpoint.as_ref(),
            cancel,
            |event| {
                if capsule_only {
                    if event["kind"] == "coordinator_call" {
                        let _ = event_tx.send(event.clone());
                    }
                    return;
                }
                match event["kind"].as_str() {
                    Some("message_delta") => {
                        if let Some(delta) = event["delta"].as_str() {
                            if structured_stream {
                                let extracted = extractor.push(delta);
                                if !extracted.is_empty() {
                                    self.st.live_streams.push_delta(
                                        &self.root,
                                        &self.session,
                                        &self.token,
                                        &extracted,
                                    );
                                }
                            } else if !delta.is_empty() {
                                self.st.live_streams.push_delta(
                                    &self.root,
                                    &self.session,
                                    &self.token,
                                    delta,
                                );
                            }
                        }
                        return;
                    }
                    Some("message_reset") => {
                        extractor.reset();
                        self.st
                            .live_streams
                            .reset(&self.root, &self.session, &self.token);
                        return;
                    }
                    _ => {}
                }
                if !super::skip_agent_event(event) {
                    let _ = event_tx.send(event.clone());
                }
            },
        )
        .await;
        if let Some(sink) = written_canvas_ids
            && let Some(endpoint) = board_endpoint.as_ref()
        {
            for id in self
                .st
                .board_mcp
                .take_canvas_writes_for_token(endpoint.token())
            {
                if !sink.contains(&id) {
                    sink.push(id);
                }
            }
        }
        drop(_board_guard);
        drop(event_tx);
        let registered = writer
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("协调员事件写入任务异常退出: {e}")));
        if update_session {
            if let Some(thread) = outcome.thread.take() {
                if !self.kind.is_board_escalation() {
                    if !registered? {
                        cleanup(&self.st, Some((lead.provider.clone(), thread)));
                        anyhow::bail!("分析已被替换");
                    }
                    self.provider_session.thread = Some(thread);
                }
            }
            if let Some(model) = outcome.session_model.take() {
                self.provider_session.observed_session_model = Some(model);
            }
            self.provider_session.usage = outcome.context_usage.take();
        }
        ensure!(!cancel.is_cancelled() && !self.cancel.is_cancelled(), "已停止");
        Ok(outcome)
    }

    async fn repair_schedule(
        &mut self,
        prepared: &Prepared,
        d: Decision,
        cancel: &Cancellation,
        written_canvas_ids: &mut Vec<String>,
    ) -> Result<Decision> {
        ensure!(!cancel.is_cancelled() && !self.cancel.is_cancelled(), "已停止");
        let blocking = self.clone_for_blocking();
        let (mut d, conflict) = tokio::task::spawn_blocking(move || {
            let conflict = blocking.st.read(|db| {
                blocking.current(db)?;
                match validate_schedule(db, &blocking.session, &d) {
                    Ok(()) => Ok(None),
                    Err(e) => {
                        let conflicts = e.downcast::<ScheduleDependencyConflicts>()?;
                        let dependencies =
                            repair_dependencies(db, &blocking.session, &d.cancel_tasks)?;
                        Ok(Some((conflicts, dependencies)))
                    }
                }
            });
            (d, conflict)
        })
        .await
        .context("校验协调员调度依赖任务异常退出")?;
        let Some((conflicts, dependencies)) = conflict? else {
            return Ok(d);
        };
        ensure!(!cancel.is_cancelled() && !self.cancel.is_cancelled(), "已停止");
        let conflicts_text = self.repair_conflicts.insert(conflicts.to_string());
        let original_plan = serde_json::to_value(&d)?;
        let prompt = crate::prompts::review_repair_prompt(&crate::prompts::ReviewRepairPrompt {
            original_plan: &original_plan,
            dependencies: &dependencies,
            conflicts: conflicts_text,
        });
        let schema = protocol::review_repair_schema()?;
        self.st
            .live_streams
            .reset(&self.root, &self.session, &self.token);
        let reply = self
            .ask_with_cancel(
                AskSession::Main(prepared),
                CodexPolicy::Coordinator,
                None,
                &prompt,
                Some(&schema),
                cancel,
                Some(written_canvas_ids),
            )
            .await?
            .reply?;
        let repair: ReviewRepair = serde_json::from_str(&reply)?;
        repair.apply(&mut d, &dependencies)?;
        Ok(d)
    }

    fn apply(
        &self,
        db: &Connection,
        r: &Value,
        context: &Value,
        input: &str,
        d: &mut Decision,
    ) -> Result<(
        Vec<String>,
        Option<delivery::Pending>,
        Vec<board::BoardPost>,
        Option<i64>,
    )> {
        let s = &self.session;
        let mut pending = None;
        match d.intent {
            Intent::Merge => validate_merge_request(input, &context["session"], r)?,
            Intent::Execute | Intent::Plan if !d.changes_tasks() => {
                ensure!(d.verify_existing(r), "缺少任务或可验证的现有候选");
            }
            _ => {}
        }
        let mut inserted_reply_id = None;
        let source = if let Some(round) = d.discussion.as_ref().filter(|r| r.started == Some(true))
        {
            let (mut plan, plan_source) = pending_plan(db, r)?;
            ensure!(
                context["session"]["plan"]["sourceMessage"] == plan_source
                    && plan
                        .discussion
                        .as_ref()
                        .is_some_and(|saved| saved.summary == round.summary
                            && saved.confirmed_items == round.confirmed_items),
                "计划已更新，请重新查看"
            );
            plan.intent = Intent::Execute;
            plan.message = std::mem::take(&mut d.message);
            plan.discussion = d.discussion.take();
            plan.board_posts.extend(std::mem::take(&mut d.board_posts));
            *d = plan;
            plan_source
        } else if self.kind.is_board_escalation()
            && matches!(d.intent, Intent::Execute | Intent::Plan)
        {
            let id = insert_analysis_reply(db, r, &d.message, None, None)?;
            inserted_reply_id = Some(id);
            id
        } else {
            self.source
        };
        let mut stopped = vec![];
        let mut created_posts = vec![];
        if r["plan"].is_string()
            && !matches!(d.intent, Intent::Plan)
            && d.discussion
                .as_ref()
                .is_none_or(|round| round.status != DiscussionStatus::Confirmed)
        {
            db.execute("UPDATE sessions SET plan=NULL WHERE id=? AND (? OR json_type(plan,'$.discussion')='object')", params![s, d.discussion.is_some()])?;
        }
        match d.intent {
            Intent::Noop => {
                db.execute(
                    "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL WHERE id=?",
                    [s],
                )?;
                return Ok((stopped, pending, created_posts, None));
            }
            Intent::Reply => {
                created_posts = publish_decision_board_posts(db, s, None, &d.board_posts)?;
            }
            Intent::Intervene | Intent::Supplement => anyhow::bail!("缺少目标任务"),
            Intent::Merge => {
                pending = Some(delivery::reserve(
                    &self.st,
                    db,
                    &self.root,
                    s,
                    r,
                    delivery::Checks::Standard(d.full_test == Some(true)),
                )?);
            }
            Intent::Clarify | Intent::ClarifyTarget => {
                if d.changes_tasks() {
                    let (stop, posts) = install_with_posts(db, s, d, source)?;
                    stopped = stop;
                    created_posts = posts;
                } else {
                    created_posts = publish_decision_board_posts(db, s, None, &d.board_posts)?;
                }
            }
            Intent::Plan => {
                validate_schedule(db, s, d)?;
                validate_decision_board_posts_in_db(db, s, &d.board_posts)?;
                let mut plan = serde_json::to_value(&*d)?;
                plan["sourceMessage"] = json!(source);
                db.execute("UPDATE sessions SET plan=? WHERE id=?", params![plan, s])?;
                record_plan_observation(db, s, source, d);
            }
            Intent::Execute => {
                if matches!(*self.kind, AnalysisKind::Normal) && d.verify_existing(r) {
                    super::review::require_processed(db, r)?;
                }
                let (stop, posts) = install_with_posts(db, s, d, source)?;
                stopped = stop;
                created_posts = posts;
            }
        }
        if let Some(round) = d
            .discussion
            .as_ref()
            .filter(|r| r.status == DiscussionStatus::Confirmed)
        {
            record_confirmed_discussion_observation(
                db,
                s,
                source,
                &round.summary,
                &round.confirmed_items,
            );
        }
        if awaiting_merge_command(r)
            && matches!(
                d.intent,
                Intent::Clarify | Intent::ClarifyTarget | Intent::Plan
            )
            && stopped.is_empty()
        {
            db.execute("UPDATE sessions SET state='artifact_ready' WHERE id=?", [s])?;
        }
        let message = if pending.is_some() {
            "已开始准备候选交付"
        } else {
            &d.message
        };
        let recorded_reply_id =
            self.record_reply(db, r, source, d, message, inserted_reply_id.is_none())?;
        Ok((
            stopped,
            pending,
            created_posts,
            inserted_reply_id.or(recorded_reply_id),
        ))
    }

    fn record_reply(
        &self,
        db: &Connection,
        r: &Value,
        source: i64,
        d: &Decision,
        message: &str,
        insert_message: bool,
    ) -> Result<Option<i64>> {
        let s = &self.session;
        let mut question = d.question.as_ref().map(|q| json!(q));
        if d.intent == Intent::ClarifyTarget
            && let Some(question) = &mut question
        {
            let mut sources = r["question"]["sourceMessages"]
                .as_array()
                .filter(|_| r["question"]["targetTaskId"].is_null())
                .cloned()
                .unwrap_or_default();
            sources.push(json!(source));
            question["sourceMessages"] = Value::Array(sources);
        }
        db.execute(
            "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL,goal=CASE WHEN goal IN ('','新仓库会话') THEN coalesce(nullif(?,''),goal) ELSE goal END,question=CASE WHEN ? THEN question ELSE ? END WHERE id=?",
            params![
                d.title.trim(),
                (awaiting_merge_command(r) || self.kind.is_board_escalation())
                    && matches!(d.intent, Intent::Reply),
                question,
                s
            ],
        )?;
        let reply_id = if insert_message {
            let discussion = d.discussion.as_ref().map(|round| {
                let mut value = json!(round);
                if let Some(question) = &d.question {
                    value["question"] = json!(question.prompt);
                }
                value
            });
            Some(insert_analysis_reply(db, r, message, discussion, None)?)
        } else {
            None
        };
        if let Some(version) = self.kind.review_version() {
            if matches!(d.intent, Intent::Reply) {
                db.execute(
                    "UPDATE candidate_reviews SET submission=NULL
                     WHERE version=? AND json_extract(submission,'$.sourceMessage')=?",
                    params![version, source],
                )?;
            } else {
                let updated = db.execute(
                    "UPDATE candidate_reviews SET submission=json_set(submission,'$.status','submitted')
                     WHERE version=? AND json_extract(submission,'$.sourceMessage')=?",
                    params![version, source],
                )?;
                if updated > 0 {
                    db.execute("UPDATE sessions SET reviewer_enabled=0 WHERE id=?", [s])?;
                }
            }
        }
        Ok(reply_id)
    }

    fn clear_running_message(&self, db: &Connection) -> Result<()> {
        db.execute("UPDATE messages SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence) WHERE id=? AND analysis_state='running'", [self.source])?;
        Ok(())
    }

    fn fail_with_displaced(
        &self,
        e: anyhow::Error,
        displaced_direct: Option<native_queue::EnqueueInput>,
    ) {
        let s = &self.session;
        let root = &self.root;
        self.st.live_streams.clear(root, s, &self.token);
        let error = if let Some(conflicts) = &self.repair_conflicts {
            let message = if matches!(*self.kind, AnalysisKind::ReviewFindings(_)) {
                "审查已完成，返修任务尚未安排"
            } else {
                "任务依赖冲突自动修复失败"
            };
            if e.is::<ScheduleDependencyConflicts>() {
                format!("{message}\n{e}")
            } else {
                format!("{message}\n{conflicts}\n{e}")
            }
        } else if matches!(*self.kind, AnalysisKind::ReviewFindings(_)) {
            format!("协调员未完成审查问题处理\n{e}")
        } else if self.kind.is_board_escalation() {
            format!("公告板升级处理失败\n{e}")
        } else {
            e.to_string()
        };
        let gate = self.st.gate("session", s);
        let _guard = gate.lock().expect("session lock poisoned");
        let changed = self.st.write(root, |db| {
            if let Some(input) = &displaced_direct {
                push_front_native_queue(db, input, None)?;
            }
            let removed = if self.kind.is_board_escalation() {
                None
            } else {
                storage::discard_unconfirmed(db, s, &self.token)?
            };
            let changed = db.execute(
                "UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL,error=?
                 WHERE id=? AND analysis=?",
                params![error, s, self.token],
            )?;
            if let Some(event_id) = self.kind.escalation_event_id() {
                db.execute(
                    "UPDATE timeline SET event = json_set(event, '$.status', 'failed') WHERE id = ?",
                    [event_id],
                )?;
            }
            if changed == 0 {
                return Ok(None);
            }
            if let Some(version) = self.kind.review_version() {
                db.execute("UPDATE candidate_reviews SET submission=json_set(submission,'$.status','failed')
                    WHERE version=? AND json_extract(submission,'$.sourceMessage')=? AND json_extract(submission,'$.status')='pending'", params![version, self.source])?;
            }
            if !self.kind.is_board_escalation() {
                self.clear_running_message(db)?;
            }
            Ok(Some(removed))
        });
        drop(_guard);
        if let Ok(Some(removed)) = changed {
            cleanup(&self.st, removed);
            crate::gateway::repo_notice(root, s, "仓库分析失败", None);
        }
        if self.kind.is_board_escalation() {
            super::watchdog::on_transition(&self.st, root, s);
        }
    }
}
