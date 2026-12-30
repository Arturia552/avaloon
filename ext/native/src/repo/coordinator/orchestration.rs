//! Orchestration-mode coordinator hot-interrupt and in-place continuation loop.

use super::{
    Analysis, CandidateAction, ControlInterruptGuard, Decision, HotCapsulePlan, Intent,
    PreTurnInterruptAction, PreTurnThreadPolicy, PrepareStep, Prepared, PreparedMode, RunOutcome,
    ScheduleDependencyConflicts, analysis_session, board, candidate, canvas, cleanup,
    close_native_analysis_preserving_direct, insert_interrupted_reply, log_agent_event,
    native_queue, promote_interrupt_target_gated, provider, publish_decision_board_posts,
    reply_excerpt, route_escalation_task_message, route_task_message_returning_reply_id, schedule,
    session::Session, storage, usage, validate_schedule,
};
use crate::{
    AgentConfig, State,
    board_mcp::BoardTokenSpec,
    process::{
        AgentSession, CodexPolicy, Invocation, NativeNextTurn, NativeTurnControl,
        NativeTurnOutcome, NativeTurnRequest,
    },
    prompts::RequestBudget,
    repo::{AnalysisKind, session as load_session, session_closed_for_tasks, task_analysis_paused},
    state::NativeInterruptTarget,
};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::Value;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

fn can_auto_dequeue_orchestration(r: &Value) -> bool {
    !task_analysis_paused(r) && !session_closed_for_tasks(r)
}

enum OrchestrationLoopExit {
    Done,
    RepairAndCommit {
        prepared: Box<Prepared>,
        decision: Box<Decision>,
        turn_started: Instant,
        written_canvas_ids: Vec<String>,
    },
    DegradeToNextTurn {
        next_source: i64,
        next_token: String,
    },
    RunPreparedNextTurn {
        next_source: i64,
        next_token: String,
        prepared: Box<Prepared>,
        provider_session: Session,
    },
    RebuildCapsuleForNextTurn {
        next_source: i64,
        next_token: String,
        plan: Box<HotCapsulePlan>,
    },
}

struct OrchestrationLoopShared {
    token: String,
    source: i64,
    kind: Arc<AnalysisKind>,
    lead: AgentConfig,
    call_meta: usage::CallMeta,
    turn_started: Instant,
    record_opened: bool,
    resumed: bool,
    thread_opened: bool,
    provider_session: Session,
    meter: usage::Meter,
    meter_finished: bool,
    extractor: crate::repo::stream::DecisionMessageExtractor,
    no_retry: bool,
    pure_stopped: bool,
    usage_recorded: bool,
    active_prepared: Option<Prepared>,
    exit_action: OrchestrationLoopExit,
}

struct OrchestrationWriterEvent {
    token: String,
    provider: String,
    record_opened: bool,
    call_meta: usage::CallMeta,
    event: Value,
}

enum OrchestrationWriterMsg {
    Event(Box<OrchestrationWriterEvent>),
    Flush(tokio::sync::oneshot::Sender<Result<bool>>),
}

enum OrchestrationTurnDecision {
    Stop {
        pure_stop: bool,
    },
    Next {
        next_source: i64,
        next_token: String,
        next_lead: AgentConfig,
        next_rev: Option<i64>,
    },
}

struct PostCommitEffects {
    verify_res: Option<Result<()>>,
    should_schedule: bool,
}

impl PostCommitEffects {
    fn finish(self, st: &Arc<State>, root: &str, session: &str) -> Result<()> {
        if let Some(res) = self.verify_res {
            return res;
        }
        if self.should_schedule {
            schedule(st, root, session)?;
        }
        Ok(())
    }
}

fn spawn_orchestration_event_writer(
    st: Arc<State>,
    root: String,
    session: String,
) -> (
    tokio::sync::mpsc::UnboundedSender<OrchestrationWriterMsg>,
    tokio::task::JoinHandle<Result<bool>>,
) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<OrchestrationWriterMsg>();
    let handle = tokio::spawn(async move {
        let mut registered: Result<bool> = Ok(true);
        while let Some(msg) = rx.recv().await {
            match msg {
                OrchestrationWriterMsg::Flush(ack) => {
                    let result = std::mem::replace(&mut registered, Ok(true));
                    let _ = ack.send(result);
                }
                OrchestrationWriterMsg::Event(first) => {
                    let mut batch = vec![*first];
                    let mut pending_flush = None;
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            OrchestrationWriterMsg::Event(ev) => batch.push(*ev),
                            OrchestrationWriterMsg::Flush(ack) => {
                                pending_flush = Some(ack);
                                break;
                            }
                        }
                    }
                    let st = Arc::clone(&st);
                    let root = root.clone();
                    let session = session.clone();
                    match tokio::task::spawn_blocking(move || {
                        let mut opened = None;
                        for item in &batch {
                            if item.record_opened
                                && item.event["kind"] == "thread"
                                && let Some(thread) = item.event["thread"].as_str()
                            {
                                opened = Some(st.write_silent(|db| {
                                    storage::opened(
                                        db,
                                        &session,
                                        &item.token,
                                        &item.provider,
                                        thread,
                                    )
                                }));
                            }
                            if item.event["kind"] != "coordinator_call" {
                                let _ = log_agent_event(
                                    &st,
                                    &root,
                                    &session,
                                    &item.token,
                                    &item.event,
                                );
                                continue;
                            }
                            if let Err(e) = st.write_silent(|db| {
                                usage::record_call(
                                    db,
                                    &session,
                                    &item.token,
                                    &item.event,
                                    &item.call_meta,
                                )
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
                    if let Some(ack) = pending_flush {
                        let result = std::mem::replace(&mut registered, Ok(true));
                        let _ = ack.send(result);
                    }
                }
            }
        }
        registered
    });
    (tx, handle)
}

impl Analysis {
    fn commit_orchestration_completed(
        &mut self,
        prepared: &Prepared,
        mut d: Decision,
        turn_duration_ms: u128,
        written_canvas_ids: &[String],
    ) -> Result<(OrchestrationTurnDecision, PostCommitEffects)> {
        let PreparedMode::Coordinator(coord) = &prepared.mode else {
            unreachable!("commit_orchestration_completed requires coordinator mode");
        };
        let context = &coord.context;
        let st = Arc::clone(&self.st);
        let root = self.root.clone();
        let s = self.session.clone();
        let target = context["targetTask"]["id"]
            .as_str()
            .or(d.target_task_id.as_deref())
            .map(str::to_owned);
        let gate = st.gate("session", &s);
        let guard = gate.lock().expect("session lock poisoned");
        let (
            stopped,
            pending,
            verify,
            created_posts,
            intervention_msg_id,
            reply_msg_id,
            turn_decision,
            removed_thread,
        ) = st.write(&root, |db| {
            let r = self.current(db)?;
            ensure!(!self.cancel.is_cancelled(), "已停止");
            if !self.kind.is_board_escalation() {
                self.provider_session.commit_coordinator_turn(
                    db,
                    &s,
                    &self.token,
                    self.source,
                    &prepared.lead,
                    &coord.snapshot,
                )?;
                self.clear_running_message(db)?;
            }
            let (stopped, pending, verify, created_posts, intervention_msg_id, reply_msg_id) =
                if let Some(target) = target.as_deref() {
                    let (stopped, intervention_msg_id, reply_msg_id) =
                        if self.kind.is_board_escalation() {
                            let (stopped, msg_id) =
                                route_escalation_task_message(db, &s, target, &d)?;
                            (stopped, Some(msg_id), Some(msg_id))
                        } else {
                            let (stopped, reply_id) = route_task_message_returning_reply_id(
                                db,
                                &s,
                                self.source,
                                target,
                                &d,
                            )?;
                            (stopped, Some(self.source), Some(reply_id))
                        };
                    let created_posts =
                        publish_decision_board_posts(db, &s, None, &d.board_posts)?;
                    (
                        stopped,
                        None,
                        false,
                        created_posts,
                        intervention_msg_id,
                        reply_msg_id,
                    )
                } else {
                    let raw_input = context["messages"]
                        .as_array()
                        .and_then(|m| m.last())
                        .and_then(|m| m["content"].as_str());
                    let input = if self.kind.is_board_escalation() {
                        raw_input.unwrap_or("")
                    } else {
                        raw_input.context("缺少用户消息")?
                    };
                    let (stopped, pending, created_posts, reply_id) =
                        self.apply(db, &r, context, input, &mut d)?;
                    let verify = !self.kind.is_board_escalation()
                        && matches!(d.intent, Intent::Execute)
                        && d.verify_existing(&r);
                    (stopped, pending, verify, created_posts, None, reply_id)
                };
            if let Some(msg_id) = reply_msg_id {
                canvas::bind_canvases_source_message(db, &s, written_canvas_ids, msg_id)?;
            }
            if let Some(event_id) = self.kind.escalation_event_id() {
                db.execute(
                    "UPDATE timeline SET event = json_set(event, '$.status', 'completed') WHERE id = ?",
                    [event_id],
                )?;
            }
            if matches!(
                *self.kind,
                AnalysisKind::Normal | AnalysisKind::PlanFromDiscussion
            ) && context["targetTask"]["id"].is_null()
            {
                let seen_post_id = coord.snapshot.board_latest_post_id().max(
                    board::cursor(db, &s, board::COORDINATOR_CURSOR_ID)?
                        .map_or(0, |c| c.last_read_post_id),
                );
                if seen_post_id > 0 {
                    db.execute(
                        "UPDATE timeline
                         SET event = json_set(event, '$.status', 'skipped')
                         WHERE requirement = ?1 AND task IS NULL
                           AND json_extract(event, '$.kind') = 'board_escalation'
                           AND json_extract(event, '$.status') = 'queued'
                           AND json_extract(event, '$.trigger') = 'mention'
                           AND json_extract(event, '$.postId') IS NOT NULL
                           AND CAST(json_extract(event, '$.postId') AS INTEGER) <= ?2",
                        params![s, seen_post_id],
                    )?;
                }
            }
            let pending_target = st.consume_native_interrupt_target(&s, &self.cancel);
            if let Err(e) = usage::record_analysis(
                db,
                &s,
                &self.token,
                self.source,
                turn_duration_ms,
                "completed",
            ) {
                log::warn!("无法记录协调员分析用量: {e}");
            }
            let updated_r = load_session(db, &s)?;
            let is_pure_stop = matches!(pending_target, Some(NativeInterruptTarget::PureStop));
            let next_source = match pending_target {
                Some(target) => promote_interrupt_target_gated(db, &updated_r, &s, target)?,
                None if can_auto_dequeue_orchestration(&updated_r) => {
                    native_queue::pop_head_to_message(
                        db,
                        &s,
                        native_queue::PromotedAnalysisState::Running,
                    )?
                    .map(|p| p.message_id)
                }
                None => None,
            };
            let next_lead = next_source
                .map(|_| {
                    crate::SessionRef::Repository(&s)
                        .read_agents(db)
                        .map(|a| a.lead)
                })
                .transpose()?;
            let mut removed_thread = None;
            let turn_decision =
                if let (Some(next_source), Some(next_lead)) = (next_source, next_lead) {
                    let next_token = crate::state::id();
                    db.execute(
                        "UPDATE sessions
                         SET analyzing=1,analysis=?1,analysis_started_at=?2,error=NULL
                         WHERE id=?3",
                        params![next_token, crate::state::now(), s],
                    )?;
                    if !self.kind.is_board_escalation()
                        && (next_lead.provider != prepared.lead.provider
                            || next_lead.model != prepared.lead.model)
                    {
                        let removed = storage::delete(db, &s, Some(&next_token))?;
                        let fallback = self
                            .provider_session
                            .thread
                            .take()
                            .map(|thread| (prepared.lead.provider.clone(), thread));
                        removed_thread = removed.or(fallback);
                    }
                    st.set_native_analysis_token(&s, &self.cancel, &next_token);
                    OrchestrationTurnDecision::Next {
                        next_source,
                        next_token,
                        next_lead,
                        next_rev: updated_r["rev"].as_i64(),
                    }
                } else {
                    close_native_analysis_preserving_direct(&st, db, &s, &self.cancel)?;
                    OrchestrationTurnDecision::Stop {
                        pure_stop: is_pure_stop,
                    }
                };
            Ok((
                stopped,
                pending,
                verify,
                created_posts,
                intervention_msg_id,
                reply_msg_id,
                turn_decision,
                removed_thread,
            ))
        })?;
        if let Some(msg_id) = reply_msg_id {
            st.live_streams.done(&root, &s, &self.token, Some(msg_id));
        } else {
            st.live_streams.clear(&root, &s, &self.token);
        }
        self.repair_conflicts = None;
        if d.intent == Intent::Intervene
            && let (Some(task), Some(msg_id)) = (&target, intervention_msg_id)
        {
            st.notify(&format!("intervention:{task}:{msg_id}"));
        }
        if matches!(d.intent, Intent::Clarify | Intent::ClarifyTarget) {
            st.notify("attention");
            crate::gateway::repo_notice(&root, &s, "仓库会话有待答问题", None);
        } else if matches!(d.intent, Intent::Plan) {
            crate::gateway::repo_notice(&root, &s, "仓库计划待确认", None);
        } else if matches!(d.intent, Intent::Reply) {
            crate::gateway::repo_notice(&root, &s, "协调员已回复", reply_excerpt(&d.message));
        }
        for k in stopped {
            st.cancel(&s, Some(&k));
        }
        if let Some(delivery) = pending {
            delivery.start();
        }
        let verify_res = verify.then(|| candidate(&st, &root, &s, CandidateAction::Verify));
        drop(guard);
        cleanup(&st, removed_thread);
        for post in created_posts {
            st.emit_board_event(board::BoardEvent::PostCreated {
                root: root.clone(),
                post,
            });
        }
        let should_schedule = !(target.is_some() && matches!(d.intent, Intent::Reply | Intent::Clarify));
        Ok((
            turn_decision,
            PostCommitEffects {
                verify_res,
                should_schedule,
            },
        ))
    }

    pub(super) async fn run_orchestration_loop(
        &mut self,
        mut native_control: Option<NativeTurnControl>,
        run_outcome: &mut RunOutcome,
    ) -> Result<()> {
        let mut recovery = None;
        let mut rebuilt_budget = None;
        let mut pre_prepared: Option<Prepared> = None;
        let mut pending_capsule_plan: Option<HotCapsulePlan> = None;
        loop {
            ensure!(!self.cancel.is_cancelled(), "已停止");
            if let Some(plan) = pending_capsule_plan.take() {
                rebuilt_budget = Some(RequestBudget::rebuilt(plan.hot_session.window()));
                self.extract_and_save_capsule(plan).await?;
                continue;
            }
            let prepared = if let Some(ready) = pre_prepared.take() {
                ready
            } else {
                let mut blocking = self.clone_for_blocking();
                blocking.provider_session = std::mem::take(&mut self.provider_session);
                let (step, provider_session) = tokio::task::spawn_blocking(move || {
                    let step = blocking.prepare_step(recovery, rebuilt_budget)?;
                    Ok::<_, anyhow::Error>((step, blocking.provider_session))
                })
                .await
                .context("准备协调员上下文任务异常退出")??;
                self.provider_session = provider_session;
                match step {
                    PrepareStep::Ready(prepared) => prepared,
                    PrepareStep::RebuildCapsule(plan) => {
                        rebuilt_budget = Some(RequestBudget::rebuilt(plan.hot_session.window()));
                        self.extract_and_save_capsule(*plan).await?;
                        continue;
                    }
                }
            };
            let (
                initial_lead,
                initial_images,
                initial_prompt,
                initial_system_prompt,
                initial_schema,
                initial_call_meta,
                board_rev,
            ) = {
                let PreparedMode::Coordinator(coord) = &prepared.mode else {
                    unreachable!("run_orchestration_loop requires coordinator mode");
                };
                (
                    prepared.lead.clone(),
                    prepared.images.clone(),
                    coord.prompt.clone(),
                    coord.system_prompt.clone(),
                    coord.protocol.schema.clone(),
                    usage::CallMeta::Decision {
                        modules: coord.prompt_bytes.clone(),
                        sync_mode: coord.sync_mode,
                    },
                    coord.context["session"]["rev"].as_i64(),
                )
            };

            let control = native_control
                .take()
                .or_else(|| {
                    self.st
                        .rebind_native_analysis_control(&self.session, &self.cancel)
                })
                .unwrap_or_else(|| NativeTurnControl::channel().1);

            let is_escalation = self.kind.is_board_escalation();
            let initial_thread = if is_escalation {
                None
            } else {
                self.provider_session.thread.clone()
            };
            let initial_session_model = self.provider_session.session_model.clone();
            let initial_model_override = self.provider_session.model_override;
            let initial_effort_override = self.provider_session.effort_override;
            let initial_session = if is_escalation {
                AgentSession::Ephemeral
            } else {
                match initial_thread.as_deref() {
                    Some(thread) => AgentSession::Resume {
                        thread,
                        session_model: initial_session_model.as_deref(),
                        model_override: initial_model_override,
                        effort_override: initial_effort_override,
                    },
                    None => AgentSession::New,
                }
            };
            let initial_meter = usage::Meter::new(
                &initial_lead,
                initial_session,
                &Invocation {
                    dir: Path::new(&self.root),
                    system_prompt: initial_system_prompt.as_deref(),
                    prompt: &initial_prompt,
                    schema: Some(&initial_schema),
                    images: &initial_images,
                },
            )
            .with_thread(initial_thread.as_deref());

            let mut board_spec = BoardTokenSpec::orchestrator(&self.root, &self.session)
                .with_limits(self.st.board_limits());
            if let Some(rev) = board_rev {
                board_spec = board_spec.with_rev(rev);
            }
            let (board_endpoint, _board_guard) = self.st.register_board_token(board_spec)?;

            let shared = Arc::new(Mutex::new(OrchestrationLoopShared {
                token: self.token.clone(),
                source: self.source,
                kind: Arc::clone(&self.kind),
                lead: initial_lead.clone(),
                call_meta: initial_call_meta,
                turn_started: Instant::now(),
                record_opened: matches!(initial_session, AgentSession::New),
                resumed: matches!(initial_session, AgentSession::Resume { .. }),
                thread_opened: false,
                provider_session: std::mem::take(&mut self.provider_session),
                meter: initial_meter,
                meter_finished: false,
                extractor: crate::repo::stream::DecisionMessageExtractor::new(),
                no_retry: false,
                pure_stopped: run_outcome.pure_stopped,
                usage_recorded: false,
                active_prepared: Some(prepared),
                exit_action: OrchestrationLoopExit::Done,
            }));

            let (writer_tx, writer) = spawn_orchestration_event_writer(
                Arc::clone(&self.st),
                self.root.clone(),
                self.session.clone(),
            );

            let event_st = Arc::clone(&self.st);
            let event_root = self.root.clone();
            let event_session = self.session.clone();
            let event_shared = Arc::clone(&shared);
            let event_tx = writer_tx.clone();
            let on_event = move |event: Value| {
                let mut guard = event_shared
                    .lock()
                    .expect("orchestration loop state lock poisoned");
                if guard.meter_finished {
                    return;
                }
                match event["kind"].as_str() {
                    Some("message_delta") => {
                        let extracted = event["delta"]
                            .as_str()
                            .map(|delta| guard.extractor.push(delta))
                            .unwrap_or_default();
                        let token = guard.token.clone();
                        drop(guard);
                        if !extracted.is_empty() {
                            event_st.live_streams.push_delta(
                                &event_root,
                                &event_session,
                                &token,
                                &extracted,
                            );
                        }
                        return;
                    }
                    Some("message_reset") => {
                        guard.extractor.reset();
                        let token = guard.token.clone();
                        drop(guard);
                        event_st
                            .live_streams
                            .reset(&event_root, &event_session, &token);
                        return;
                    }
                    _ => {}
                }
                let correction_reset =
                    (event["kind"] == "usage_request" && event["correctionBytes"].is_u64()).then(
                        || {
                            guard.extractor.reset();
                            guard.token.clone()
                        },
                    );
                let mut observed = provider::ObservedEvent::default();
                provider::observe_event(&event, &mut observed);
                if let Some(thread) = observed.thread
                    && !guard.kind.is_board_escalation()
                {
                    guard.thread_opened = true;
                    guard.provider_session.thread = Some(thread);
                }
                if let Some(model) = observed.session_model {
                    guard.provider_session.observed_session_model = Some(model);
                }
                if observed.no_retry {
                    guard.no_retry = true;
                }
                let token = guard.token.clone();
                let provider_name = guard.lead.provider.clone();
                let call_meta = guard.call_meta.clone();
                let record_opened = guard.record_opened && event["kind"] == "thread";
                if record_opened {
                    guard.record_opened = false;
                }
                guard.meter.observe(&event, &mut |emitted| {
                    if !super::super::skip_agent_event(emitted) {
                        let _ = event_tx.send(OrchestrationWriterMsg::Event(Box::new(
                            OrchestrationWriterEvent {
                                token: token.clone(),
                                provider: provider_name.clone(),
                                record_opened: record_opened && emitted["kind"] == "thread",
                                call_meta: call_meta.clone(),
                                event: emitted.clone(),
                            },
                        )));
                    }
                });
                drop(guard);
                if let Some(reset_token) = correction_reset {
                    event_st
                        .live_streams
                        .reset(&event_root, &event_session, &reset_token);
                }
            };

            let cb_st = Arc::clone(&self.st);
            let cb_root = self.root.clone();
            let cb_session = self.session.clone();
            let cb_cancel = self.cancel.clone();
            let cb_shared = Arc::clone(&shared);
            let cb_writer_tx = writer_tx.clone();
            let cb_board_token = board_endpoint.token().to_owned();
            let on_turn_done = move |outcome: NativeTurnOutcome| {
                let st = Arc::clone(&cb_st);
                let root = cb_root.clone();
                let session = cb_session.clone();
                let cancel = cb_cancel.clone();
                let shared = Arc::clone(&cb_shared);
                let writer_tx = cb_writer_tx.clone();
                let board_token = cb_board_token.clone();
                async move {
                    ensure!(!cancel.is_cancelled(), "已停止");
                    if matches!(
                        &outcome,
                        NativeTurnOutcome::Completed { reply, .. } if reply.trim().is_empty()
                    ) {
                        let (token, provider_name, call_meta, call_event) = {
                            let mut guard = shared
                                .lock()
                                .expect("orchestration loop state lock poisoned");
                            guard.meter_finished = true;
                            (
                                guard.token.clone(),
                                guard.lead.provider.clone(),
                                guard.call_meta.clone(),
                                guard.meter.finish("failed"),
                            )
                        };
                        st.live_streams.clear(&root, &session, &token);
                        let _ = writer_tx.send(OrchestrationWriterMsg::Event(Box::new(
                            OrchestrationWriterEvent {
                                token,
                                provider: provider_name,
                                record_opened: false,
                                call_meta,
                                event: call_event,
                            },
                        )));
                        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
                        let _ = writer_tx.send(OrchestrationWriterMsg::Flush(ack_tx));
                        let _ = ack_rx.await;
                        anyhow::bail!("代理没有返回答复");
                    }

                    let meter_outcome = match &outcome {
                        NativeTurnOutcome::Completed { .. } => "completed",
                        NativeTurnOutcome::Interrupted { .. } => "interrupted",
                    };
                    let (
                        turn_token,
                        turn_source,
                        turn_kind,
                        turn_lead,
                        turn_started,
                        mut provider_session,
                        prepared,
                    ) = {
                        let mut guard = shared
                            .lock()
                            .expect("orchestration loop state lock poisoned");
                        guard.meter_finished = true;
                        let call_event = guard.meter.finish(meter_outcome);
                        guard.provider_session.usage = call_event["contextUsage"].clone();
                        let _ = writer_tx.send(OrchestrationWriterMsg::Event(Box::new(
                            OrchestrationWriterEvent {
                                token: guard.token.clone(),
                                provider: guard.lead.provider.clone(),
                                record_opened: false,
                                call_meta: guard.call_meta.clone(),
                                event: call_event,
                            },
                        )));
                        (
                            guard.token.clone(),
                            guard.source,
                            Arc::clone(&guard.kind),
                            guard.lead.clone(),
                            guard.turn_started,
                            std::mem::take(&mut guard.provider_session),
                            guard
                                .active_prepared
                                .take()
                                .context("缺少当前编排轮次上下文")?,
                        )
                    };

                    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
                    let _ = writer_tx.send(OrchestrationWriterMsg::Flush(ack_tx));
                    let registered = ack_rx.await.unwrap_or_else(|e| {
                        Err(anyhow::anyhow!("协调员事件写入任务异常退出: {e}"))
                    })?;
                    if !registered {
                        st.live_streams.clear(&root, &session, &turn_token);
                        if !turn_kind.is_board_escalation()
                            && let Some(thread) = provider_session.thread.take()
                        {
                            cleanup(&st, Some((turn_lead.provider.clone(), thread)));
                        }
                        let _ = tokio::task::spawn_blocking(move || drop(prepared)).await;
                        anyhow::bail!("分析已被替换");
                    }

                    let (confirmed, transmitted) = match &outcome {
                        NativeTurnOutcome::Completed { .. } => (true, true),
                        NativeTurnOutcome::Interrupted {
                            confirmed,
                            transmitted,
                            ..
                        } => (*confirmed, *transmitted),
                    };
                    let turn_duration_ms = turn_started.elapsed().as_millis();
                    let shared_blocking = Arc::clone(&shared);
                    tokio::task::spawn_blocking(move || -> Result<NativeNextTurn> {
                        let decision = match outcome {
                            NativeTurnOutcome::Completed { reply, .. } => {
                                let parsed = {
                                    let PreparedMode::Coordinator(coord) = &prepared.mode else {
                                        unreachable!("orchestration loop requires coordinator mode");
                                    };
                                    let mut d = coord.protocol.parse(&reply)?;
                                    let has_target_task =
                                        coord.context["targetTask"]["id"].as_str().is_some();
                                    if !has_target_task {
                                        d.prepare(
                                            &turn_kind,
                                            &coord.context["previousDiscussion"],
                                            coord.grill_active,
                                        )?;
                                        d.materialize_fan_out()?;
                                    }
                                    for task in &mut d.tasks {
                                        task.skills.retain(|name| {
                                            coord.session_task_skills.contains(name)
                                        });
                                    }
                                    (d, has_target_task)
                                };
                                let needs_repair = if !parsed.1
                                    && !parsed.0.cancel_tasks.is_empty()
                                    && matches!(parsed.0.intent, Intent::Execute | Intent::Plan)
                                {
                                    st.read(|db| {
                                        analysis_session(db, &session, &turn_token, &turn_kind)?;
                                        match validate_schedule(db, &session, &parsed.0) {
                                            Ok(()) => Ok(false),
                                            Err(e) => match e
                                                .downcast::<ScheduleDependencyConflicts>()
                                            {
                                                Ok(_) => Ok(true),
                                                Err(other) => Err(other),
                                            },
                                        }
                                    })?
                                } else {
                                    false
                                };
                                let written_canvas_ids =
                                    st.board_mcp.take_canvas_writes_for_token(&board_token);
                                if needs_repair {
                                    let mut guard = shared_blocking
                                        .lock()
                                        .expect("orchestration loop state lock poisoned");
                                    guard.provider_session = provider_session;
                                    guard.usage_recorded = false;
                                    guard.exit_action = OrchestrationLoopExit::RepairAndCommit {
                                        prepared: Box::new(prepared),
                                        decision: Box::new(parsed.0),
                                        turn_started,
                                        written_canvas_ids,
                                    };
                                    return Ok(NativeNextTurn::Stop);
                                }
                                let mut turn_analysis = Analysis {
                                    st: Arc::clone(&st),
                                    session: session.clone(),
                                    root: root.clone(),
                                    token: turn_token.clone(),
                                    source: turn_source,
                                    kind: Arc::clone(&turn_kind),
                                    cancel: cancel.clone(),
                                    provider_session,
                                    repair_conflicts: None,
                                };
                                let (turn_decision, post_effects) = turn_analysis
                                    .commit_orchestration_completed(
                                        &prepared,
                                        parsed.0,
                                        turn_duration_ms,
                                        &written_canvas_ids,
                                    )?;
                                provider_session = turn_analysis.provider_session;
                                drop(prepared);
                                match &turn_decision {
                                    OrchestrationTurnDecision::Stop { pure_stop } => {
                                        let mut guard = shared_blocking
                                            .lock()
                                            .expect("orchestration loop state lock poisoned");
                                        guard.pure_stopped = *pure_stop;
                                        guard.usage_recorded = true;
                                        guard.provider_session = provider_session;
                                        guard.exit_action = OrchestrationLoopExit::Done;
                                        drop(guard);
                                        post_effects.finish(&st, &root, &session)?;
                                        return Ok(NativeNextTurn::Stop);
                                    }
                                    OrchestrationTurnDecision::Next {
                                        next_source,
                                        next_token,
                                        next_lead,
                                        ..
                                    } => {
                                        {
                                            let mut guard = shared_blocking
                                                .lock()
                                                .expect("orchestration loop state lock poisoned");
                                            guard.source = *next_source;
                                            guard.token = next_token.clone();
                                            guard.kind = Arc::new(AnalysisKind::Normal);
                                            guard.lead = next_lead.clone();
                                            guard.turn_started = Instant::now();
                                            guard.no_retry = false;
                                            guard.usage_recorded = false;
                                        }
                                        post_effects.finish(&st, &root, &session)?;
                                        turn_decision
                                    }
                                }
                            }
                            NativeTurnOutcome::Interrupted { .. } => {
                                st.live_streams.clear(&root, &session, &turn_token);
                                let snapshot = {
                                    let PreparedMode::Coordinator(coord) = &prepared.mode else {
                                        unreachable!("orchestration loop requires coordinator mode");
                                    };
                                    coord.snapshot.clone()
                                };
                                let gate = st.gate("session", &session);
                                let guard = gate.lock().expect("session lock poisoned");
                                let (turn_decision, removed_thread) = st.write(&root, |db| {
                                    let r =
                                        analysis_session(db, &session, &turn_token, &turn_kind)?;
                                    ensure!(!cancel.is_cancelled(), "已停止");
                                    if let Err(e) = usage::record_analysis(
                                        db,
                                        &session,
                                        &turn_token,
                                        turn_source,
                                        turn_duration_ms,
                                        "interrupted",
                                    ) {
                                        log::warn!("无法记录协调员中断分析用量: {e}");
                                    }
                                    let interrupted_reply_id =
                                        insert_interrupted_reply(db, &r, "")?;
                                    let written_canvas_ids = st
                                        .board_mcp
                                        .take_canvas_writes_for_token(&board_token);
                                    if let Some(msg_id) = interrupted_reply_id {
                                        canvas::bind_canvases_source_message(
                                            db,
                                            &session,
                                            &written_canvas_ids,
                                            msg_id,
                                        )?;
                                    }
                                    if !turn_kind.is_board_escalation() {
                                        db.execute(
                                            "UPDATE messages SET analysis_state=NULL,delivery_seq=(SELECT n+1 FROM sequence)
                                             WHERE id=? AND analysis_state='running'",
                                            [turn_source],
                                        )?;
                                    }
                                    if let Some(version) = turn_kind.review_version() {
                                        db.execute(
                                            "UPDATE candidate_reviews SET submission=json_set(submission,'$.status','failed')
                                             WHERE version=? AND json_extract(submission,'$.sourceMessage')=?
                                               AND json_extract(submission,'$.status')='pending'",
                                            params![version, turn_source],
                                        )?;
                                    }
                                    if let Some(event_id) = turn_kind.escalation_event_id() {
                                        db.execute(
                                            "UPDATE timeline SET event = json_set(event, '$.status', 'cancelled') WHERE id = ?",
                                            [event_id],
                                        )?;
                                    }
                                    let pending_target =
                                        st.consume_native_interrupt_target(&session, &cancel);
                                    let is_pure_stop = matches!(
                                        pending_target,
                                        Some(NativeInterruptTarget::PureStop)
                                    );
                                    let next_source = match pending_target {
                                        Some(target) => promote_interrupt_target_gated(
                                            db,
                                            &r,
                                            &session,
                                            target,
                                        )?,
                                        None => None,
                                    };
                                    let next_lead = next_source
                                        .map(|_| {
                                            crate::SessionRef::Repository(&session)
                                                .read_agents(db)
                                                .map(|a| a.lead)
                                        })
                                        .transpose()?;
                                    let can_keep_thread = confirmed
                                        && transmitted
                                        && !turn_kind.is_board_escalation()
                                        && next_lead.as_ref().is_none_or(|lead| {
                                            lead.provider == turn_lead.provider
                                                && lead.model == turn_lead.model
                                        });
                                    let removed_thread = if turn_kind.is_board_escalation() {
                                        None
                                    } else if !can_keep_thread {
                                        let removed =
                                            storage::delete(db, &session, Some(&turn_token))?;
                                        let fallback = provider_session
                                            .thread
                                            .take()
                                            .map(|thread| (turn_lead.provider.clone(), thread));
                                        removed.or(fallback)
                                    } else {
                                        provider_session.commit_coordinator_turn(
                                            db,
                                            &session,
                                            &turn_token,
                                            turn_source,
                                            &turn_lead,
                                            &snapshot,
                                        )?;
                                        None
                                    };
                                    if let (Some(next_source), Some(next_lead)) =
                                        (next_source, next_lead)
                                    {
                                        let next_token = crate::state::id();
                                        db.execute(
                                            "UPDATE sessions
                                             SET analyzing=1,analysis=?1,analysis_started_at=?2,error=NULL
                                             WHERE id=?3",
                                            params![next_token, crate::state::now(), session],
                                        )?;
                                        st.set_native_analysis_token(
                                            &session,
                                            &cancel,
                                            &next_token,
                                        );
                                        Ok((
                                            OrchestrationTurnDecision::Next {
                                                next_source,
                                                next_token,
                                                next_lead,
                                                next_rev: r["rev"].as_i64(),
                                            },
                                            removed_thread,
                                        ))
                                    } else {
                                        db.execute(
                                            "UPDATE sessions
                                             SET analyzing=0,analysis=NULL,analysis_started_at=NULL,error=NULL
                                             WHERE id=?1",
                                            [&session],
                                        )?;
                                        close_native_analysis_preserving_direct(
                                            &st, db, &session, &cancel,
                                        )?;
                                        Ok((
                                            OrchestrationTurnDecision::Stop {
                                                pure_stop: is_pure_stop,
                                            },
                                            removed_thread,
                                        ))
                                    }
                                })?;
                                drop(guard);
                                drop(prepared);
                                cleanup(&st, removed_thread);
                                if turn_kind.is_board_escalation() {
                                    super::super::watchdog::on_transition(&st, &root, &session);
                                }
                                match &turn_decision {
                                    OrchestrationTurnDecision::Stop { pure_stop } => {
                                        let mut guard = shared_blocking
                                            .lock()
                                            .expect("orchestration loop state lock poisoned");
                                        guard.pure_stopped = *pure_stop;
                                        guard.usage_recorded = true;
                                        guard.provider_session = provider_session;
                                        guard.exit_action = OrchestrationLoopExit::Done;
                                        return Ok(NativeNextTurn::Stop);
                                    }
                                    OrchestrationTurnDecision::Next {
                                        next_source,
                                        next_token,
                                        next_lead,
                                        ..
                                    } => {
                                        let mut guard = shared_blocking
                                            .lock()
                                            .expect("orchestration loop state lock poisoned");
                                        guard.source = *next_source;
                                        guard.token = next_token.clone();
                                        guard.kind = Arc::new(AnalysisKind::Normal);
                                        guard.lead = next_lead.clone();
                                        guard.turn_started = Instant::now();
                                        guard.no_retry = false;
                                        guard.usage_recorded = false;
                                        turn_decision
                                    }
                                }
                            }
                        };

                        let OrchestrationTurnDecision::Next {
                            next_source,
                            next_token,
                            next_lead,
                            next_rev,
                        } = decision
                        else {
                            unreachable!("stop cases already returned early");
                        };

                        let same_provider_and_model = next_lead.provider == turn_lead.provider
                            && next_lead.model == turn_lead.model;
                        let same_rev = next_rev == board_rev;
                        let can_prepare_in_place = confirmed
                            && transmitted
                            && !turn_kind.is_board_escalation()
                            && same_provider_and_model
                            && same_rev
                            && provider_session.thread.is_some();
                        if !can_prepare_in_place {
                            let mut guard = shared_blocking
                                .lock()
                                .expect("orchestration loop state lock poisoned");
                            guard.provider_session = Session::default();
                            guard.exit_action = OrchestrationLoopExit::DegradeToNextTurn {
                                next_source,
                                next_token,
                            };
                            return Ok(NativeNextTurn::Stop);
                        }

                        let mut next_analysis = Analysis {
                            st: Arc::clone(&st),
                            session: session.clone(),
                            root: root.clone(),
                            token: next_token.clone(),
                            source: next_source,
                            kind: Arc::new(AnalysisKind::Normal),
                            cancel: cancel.clone(),
                            provider_session: Session::default(),
                            repair_conflicts: None,
                        };
                        match next_analysis.prepare_step(None, None)? {
                            PrepareStep::RebuildCapsule(plan) => {
                                let mut guard = shared_blocking
                                    .lock()
                                    .expect("orchestration loop state lock poisoned");
                                guard.provider_session = Session::default();
                                guard.exit_action =
                                    OrchestrationLoopExit::RebuildCapsuleForNextTurn {
                                        next_source,
                                        next_token,
                                        plan,
                                    };
                                Ok(NativeNextTurn::Stop)
                            }
                            PrepareStep::Ready(next_prepared) => {
                                let next_prepared_rev = match &next_prepared.mode {
                                    PreparedMode::Coordinator(coord) => {
                                        coord.context["session"]["rev"].as_i64()
                                    }
                                    PreparedMode::NativeDirect { .. } => None,
                                };
                                let stays_in_place = matches!(
                                    next_prepared.mode,
                                    PreparedMode::Coordinator(_)
                                ) && next_analysis.provider_session.thread.as_deref()
                                    == provider_session.thread.as_deref()
                                    && next_prepared.lead.provider == turn_lead.provider
                                    && next_prepared.lead.model == turn_lead.model
                                    && next_prepared_rev == board_rev;
                                if !stays_in_place {
                                    let mut guard = shared_blocking
                                        .lock()
                                        .expect("orchestration loop state lock poisoned");
                                    guard.provider_session = Session::default();
                                    guard.exit_action =
                                        OrchestrationLoopExit::RunPreparedNextTurn {
                                            next_source,
                                            next_token,
                                            prepared: Box::new(next_prepared),
                                            provider_session: next_analysis.provider_session,
                                        };
                                    return Ok(NativeNextTurn::Stop);
                                }
                                let (
                                    next_lead_final,
                                    next_images,
                                    next_prompt,
                                    next_system_prompt,
                                    next_schema,
                                    next_call_meta,
                                ) = {
                                    let PreparedMode::Coordinator(coord) = &next_prepared.mode
                                    else {
                                        unreachable!("stays_in_place verified Coordinator mode");
                                    };
                                    (
                                        next_prepared.lead.clone(),
                                        next_prepared.images.clone(),
                                        coord.prompt.clone(),
                                        coord.system_prompt.clone(),
                                        coord.protocol.schema.clone(),
                                        usage::CallMeta::Decision {
                                            modules: coord.prompt_bytes.clone(),
                                            sync_mode: coord.sync_mode,
                                        },
                                    )
                                };
                                let next_meter = usage::Meter::new(
                                    &next_lead_final,
                                    next_analysis.provider_session.mode(),
                                    &Invocation {
                                        dir: Path::new(&root),
                                        system_prompt: next_system_prompt.as_deref(),
                                        prompt: &next_prompt,
                                        schema: Some(&next_schema),
                                        images: &next_images,
                                    },
                                )
                                .with_thread(next_analysis.provider_session.thread.as_deref());
                                {
                                    let mut guard = shared_blocking
                                        .lock()
                                        .expect("orchestration loop state lock poisoned");
                                    guard.lead = next_lead_final.clone();
                                    guard.call_meta = next_call_meta;
                                    guard.record_opened = false;
                                    guard.resumed = true;
                                    guard.thread_opened = false;
                                    guard.meter = next_meter;
                                    guard.meter_finished = false;
                                    guard.extractor.reset();
                                    guard.provider_session = next_analysis.provider_session;
                                    guard.active_prepared = Some(next_prepared);
                                    guard.exit_action = OrchestrationLoopExit::Done;
                                }
                                st.board_mcp.reset_canvas_writes_for_token(&board_token);
                                Ok(NativeNextTurn::Continue(NativeTurnRequest {
                                    config: next_lead_final,
                                    prompt: next_prompt,
                                    system_prompt: next_system_prompt,
                                    schema: Some(next_schema),
                                    images: next_images,
                                }))
                            }
                        }
                    })
                    .await
                    .context("提交编排模式协调员轮次任务异常退出")?
                }
            };

            let loop_result = provider::invoke_turn_loop(
                &self.st.agent,
                Path::new(&self.root),
                NativeTurnRequest {
                    config: initial_lead,
                    prompt: initial_prompt,
                    system_prompt: initial_system_prompt,
                    schema: Some(initial_schema),
                    images: initial_images,
                },
                initial_session,
                CodexPolicy::Coordinator,
                Some(&board_endpoint),
                control,
                &self.cancel,
                on_event,
                on_turn_done,
            )
            .await;

            drop(_board_guard);
            if loop_result.is_err() {
                let pending_call = {
                    let mut guard = shared
                        .lock()
                        .expect("orchestration loop state lock poisoned");
                    if guard.meter_finished {
                        None
                    } else {
                        guard.meter_finished = true;
                        let outcome_str = usage::outcome(&loop_result, &self.cancel);
                        Some((
                            guard.token.clone(),
                            guard.lead.provider.clone(),
                            guard.call_meta.clone(),
                            guard.meter.finish(outcome_str),
                        ))
                    }
                };
                if let Some((token, provider_name, call_meta, call_event)) = pending_call {
                    let _ = writer_tx.send(OrchestrationWriterMsg::Event(Box::new(
                        OrchestrationWriterEvent {
                            token,
                            provider: provider_name,
                            record_opened: false,
                            call_meta,
                            event: call_event,
                        },
                    )));
                }
            }
            drop(writer_tx);
            let registered = writer
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("协调员事件写入任务异常退出: {e}")));

            let (
                final_token,
                final_source,
                final_kind,
                final_lead_provider,
                final_turn_started,
                final_resumed,
                final_thread_opened,
                final_no_retry,
                final_pure_stopped,
                final_usage_recorded,
                final_session,
                final_prepared,
                exit_action,
            ) = {
                let mut guard = shared
                    .lock()
                    .expect("orchestration loop state lock poisoned");
                (
                    guard.token.clone(),
                    guard.source,
                    Arc::clone(&guard.kind),
                    guard.lead.provider.clone(),
                    guard.turn_started,
                    guard.resumed,
                    guard.thread_opened,
                    guard.no_retry,
                    guard.pure_stopped,
                    guard.usage_recorded,
                    std::mem::take(&mut guard.provider_session),
                    guard.active_prepared.take(),
                    std::mem::replace(&mut guard.exit_action, OrchestrationLoopExit::Done),
                )
            };
            let _ = tokio::task::spawn_blocking(move || drop(final_prepared)).await;
            self.token = final_token;
            self.source = final_source;
            self.kind = final_kind;
            self.provider_session = final_session;
            run_outcome.pure_stopped = final_pure_stopped;
            run_outcome.usage_recorded = final_usage_recorded;

            match loop_result {
                Ok(()) => {
                    if final_thread_opened && !self.kind.is_board_escalation() && !registered? {
                        if let Some(thread) = self.provider_session.thread.take() {
                            cleanup(&self.st, Some((final_lead_provider, thread)));
                        }
                        anyhow::bail!("分析已被替换");
                    }
                    ensure!(!self.cancel.is_cancelled(), "已停止");
                    match exit_action {
                        OrchestrationLoopExit::Done => return Ok(()),
                        OrchestrationLoopExit::DegradeToNextTurn {
                            next_source,
                            next_token,
                        } => {
                            self.source = next_source;
                            self.token = next_token;
                            self.kind = Arc::new(AnalysisKind::Normal);
                            self.provider_session = Session::default();
                            run_outcome.usage_recorded = false;
                            recovery = None;
                            rebuilt_budget = None;
                            continue;
                        }
                        OrchestrationLoopExit::RunPreparedNextTurn {
                            next_source,
                            next_token,
                            prepared,
                            provider_session,
                        } => {
                            self.source = next_source;
                            self.token = next_token;
                            self.kind = Arc::new(AnalysisKind::Normal);
                            self.provider_session = provider_session;
                            run_outcome.usage_recorded = false;
                            recovery = None;
                            rebuilt_budget = None;
                            pre_prepared = Some(*prepared);
                            continue;
                        }
                        OrchestrationLoopExit::RebuildCapsuleForNextTurn {
                            next_source,
                            next_token,
                            plan,
                        } => {
                            self.source = next_source;
                            self.token = next_token;
                            self.kind = Arc::new(AnalysisKind::Normal);
                            self.provider_session = Session::default();
                            run_outcome.usage_recorded = false;
                            recovery = None;
                            rebuilt_budget = None;
                            pending_capsule_plan = Some(*plan);
                            continue;
                        }
                        OrchestrationLoopExit::RepairAndCommit {
                            prepared,
                            decision,
                            turn_started,
                            mut written_canvas_ids,
                        } => {
                            let lead_provider = prepared.lead.provider.clone();
                            let repair_control = self
                                .st
                                .rebind_native_analysis_control(&self.session, &self.cancel);
                            let (repair_res, mut repair_control, interrupted) =
                                match ControlInterruptGuard::arm(&self.cancel, repair_control) {
                                    Err(control) => (None, control, true),
                                    Ok(guard) => {
                                        let res = self
                                            .repair_schedule(
                                                &prepared,
                                                *decision,
                                                guard.cancellation(),
                                                &mut written_canvas_ids,
                                            )
                                            .await;
                                        let (control, interrupted) = guard.finish().await;
                                        (Some(res), control, interrupted)
                                    }
                                };
                            if self.cancel.is_cancelled() {
                                let _ =
                                    tokio::task::spawn_blocking(move || drop(prepared)).await;
                                self.record_failed_turn_usage(turn_started, run_outcome)
                                    .await;
                                anyhow::bail!("已停止");
                            }
                            let interrupted = interrupted
                                || repair_control
                                    .as_mut()
                                    .and_then(NativeTurnControl::take_pending)
                                    .is_some();
                            if interrupted {
                                let _ =
                                    tokio::task::spawn_blocking(move || drop(prepared)).await;
                                self.repair_conflicts = None;
                                let turn_duration_ms = turn_started.elapsed().as_millis();
                                match self
                                    .handle_interrupted_turn(
                                        turn_duration_ms,
                                        PreTurnThreadPolicy::DiscardActive {
                                            lead_provider: Some(lead_provider),
                                        },
                                        written_canvas_ids,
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
                                        run_outcome.usage_recorded = false;
                                        recovery = None;
                                        rebuilt_budget = None;
                                        native_control = repair_control;
                                        continue;
                                    }
                                }
                            }
                            let repaired = match repair_res
                                .expect("non-interrupted repair_schedule must return a result")
                            {
                                Ok(repaired) => repaired,
                                Err(error) => {
                                    let _ =
                                        tokio::task::spawn_blocking(move || drop(prepared)).await;
                                    self.record_failed_turn_usage(turn_started, run_outcome)
                                        .await;
                                    return Err(error);
                                }
                            };
                            let turn_duration_ms = turn_started.elapsed().as_millis();
                            let mut blocking = self.clone_for_blocking();
                            blocking.provider_session = std::mem::take(&mut self.provider_session);
                            let (provider_session, repair_conflicts, commit_res) =
                                tokio::task::spawn_blocking(move || {
                                    let res = blocking.commit_orchestration_completed(
                                        &prepared,
                                        repaired,
                                        turn_duration_ms,
                                        &written_canvas_ids,
                                    );
                                    drop(prepared);
                                    (blocking.provider_session, blocking.repair_conflicts, res)
                                })
                                .await
                                .context("提交协调员修复后决策任务异常退出")?;
                            self.provider_session = provider_session;
                            self.repair_conflicts = repair_conflicts;
                            let (turn_decision, post_effects) = match commit_res {
                                Ok(pair) => pair,
                                Err(error) => {
                                    self.record_failed_turn_usage(turn_started, run_outcome)
                                        .await;
                                    return Err(error);
                                }
                            };
                            match turn_decision {
                                OrchestrationTurnDecision::Stop { pure_stop } => {
                                    run_outcome.pure_stopped = pure_stop;
                                    run_outcome.usage_recorded = true;
                                    let st = Arc::clone(&self.st);
                                    let root = self.root.clone();
                                    let session = self.session.clone();
                                    tokio::task::spawn_blocking(move || {
                                        post_effects.finish(&st, &root, &session)
                                    })
                                    .await
                                    .context("执行协调员提交后调度任务异常退出")??;
                                    return Ok(());
                                }
                                OrchestrationTurnDecision::Next {
                                    next_source,
                                    next_token,
                                    ..
                                } => {
                                    self.source = next_source;
                                    self.token = next_token;
                                    self.kind = Arc::new(AnalysisKind::Normal);
                                    self.provider_session = Session::default();
                                    run_outcome.usage_recorded = false;
                                    recovery = None;
                                    rebuilt_budget = None;
                                    native_control = repair_control;
                                    let st = Arc::clone(&self.st);
                                    let root = self.root.clone();
                                    let session = self.session.clone();
                                    tokio::task::spawn_blocking(move || {
                                        post_effects.finish(&st, &root, &session)
                                    })
                                    .await
                                    .context("执行协调员提交后调度任务异常退出")??;
                                    continue;
                                }
                            }
                        }
                    }
                }
                Err(error) => {
                    if final_thread_opened && !self.kind.is_board_escalation() && !registered? {
                        if let Some(thread) = self.provider_session.thread.take() {
                            cleanup(&self.st, Some((final_lead_provider, thread)));
                        }
                        anyhow::bail!("分析已被替换");
                    }
                    if recovery.is_none()
                        && !self.cancel.is_cancelled()
                        && !final_no_retry
                        && let Some(next_recovery) =
                            provider::recovery(&error, final_resumed, final_thread_opened)
                    {
                        recovery = Some(next_recovery);
                        rebuilt_budget.get_or_insert_with(|| {
                            RequestBudget::rebuilt(self.provider_session.window())
                        });
                        let previous_thread = self.provider_session.thread.take();
                        self.provider_session = Session::default();
                        if next_recovery == provider::Recovery::Compact {
                            self.synthesize_compact_capsule(false, previous_thread)
                                .await?;
                        }
                        self.st
                            .live_streams
                            .reset(&self.root, &self.session, &self.token);
                        continue;
                    }
                    self.st
                        .live_streams
                        .clear(&self.root, &self.session, &self.token);
                    if !run_outcome.usage_recorded {
                        self.record_failed_turn_usage(final_turn_started, run_outcome)
                            .await;
                    }
                    return Err(error);
                }
            }
        }
    }

    async fn record_failed_turn_usage(
        &mut self,
        turn_started: Instant,
        run_outcome: &mut RunOutcome,
    ) {
        let st_record = Arc::clone(&self.st);
        let session_record = self.session.clone();
        let token_record = self.token.clone();
        let source_record = self.source;
        let duration_ms = turn_started.elapsed().as_millis();
        let outcome_str = if self.cancel.is_cancelled() {
            "cancelled"
        } else {
            "failed"
        };
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(e) = st_record.write_silent(|db| {
                usage::record_analysis(
                    db,
                    &session_record,
                    &token_record,
                    source_record,
                    duration_ms,
                    outcome_str,
                )
            }) {
                log::warn!("无法记录协调员失败用量: {e}");
            }
        })
        .await;
        run_outcome.usage_recorded = true;
    }
}
