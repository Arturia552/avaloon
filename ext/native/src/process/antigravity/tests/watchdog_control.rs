use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn open_failure_is_not_started_but_lost_prompt_response_is_unknown() {
    let manager = Manager::new();
    let cancel = Cancellation::default();
    let (_, control) = TaskControl::channel(&cancel);
    let server = scripted(&[
        json!(["initialize", {}, {"protocolVersion": 1}]),
        json!(["session/new", {}, null]),
    ]);
    let err = controlled_prompt(&manager, server, control, &cancel, |_| {})
        .await
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<TaskRunError>(),
        Some(&TaskRunError::NotStarted)
    );
    assert!(is_rpc_error(&err));

    let (_, control) = TaskControl::channel(&cancel);
    let server = acp_server("if (method === 'session/prompt') process.exit(1);");
    let err = controlled_prompt(&manager, server, control, &cancel, |_| {})
        .await
        .unwrap_err();
    assert!(err.downcast_ref::<TaskRunError>().is_none());
    assert!(matches!(
        err.downcast_ref::<Error>(),
        Some(Error::OutcomeUnknown { .. })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_board_append_is_deferred_until_first_prompt_update() -> Result<()> {
    let server = acp_server(
        r#"
        if (method === 'release') {
            assert.ok(state.original);
            state.released = true;
            return send({method:'session/update', params:{sessionId:state.sessionId,
                update:{sessionUpdate:'agent_thought_chunk', content:{type:'text', text:'working'}}}});
        }
        assert.equal(method, 'session/prompt');
        if (!state.original) {
            state.original = id;
            state.sessionId = params.sessionId;
            return;
        }
        assert.equal(state.released, true, 'second prompt before first response');
        assert.equal(params.sessionId, state.sessionId);
        assert.equal(params.prompt[0].text, 'mention');
        send({id, result:{stopReason:'end_turn'}});
        send({method:'session/update', params:{sessionId:state.sessionId,
            update:{sessionUpdate:'agent_message_chunk', content:{type:'text', text:'original'}}}});
        send({id:state.original, result:{stopReason:'end_turn'}});
        "#,
    );
    let manager = Manager::new();
    let peer = manager.connect_session(server.clone()).await?;
    let cancel = Cancellation::default();
    let (sender, control) = TaskControl::channel(&cancel);
    let mention = || TaskInstruction::AppendBoard {
        prompt: "mention".into(),
    };
    let mut first = sender.notify(mention(), &cancel).expect("active task");
    let started = tokio::sync::Notify::new();
    let execute = controlled_prompt(&manager, server, control, &cancel, signal_start(&started));
    let deliver = async {
        assert_eq!(first.recv().await, Some(TaskControlEvent::Deferred));
        assert_eq!(first.recv().await, None);
        peer.client().notify("release", json!({})).await?;
        started.notified().await;
        let mut retry = sender.notify(mention(), &cancel).expect("active task");
        assert_eq!(retry.recv().await, Some(TaskControlEvent::Appended));
        assert_eq!(retry.recv().await, None);
        Ok(())
    };
    let (reply, ()) = timeout(Duration::from_secs(5), async {
        tokio::try_join!(execute, deliver)
    })
    .await??;
    assert_eq!(reply, "original");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn board_failure_preserves_prompt_and_control() -> Result<()> {
    let server = acp_server(
        r#"
        assert.equal(method, 'session/prompt');
        if (!state.original) {
            state.original = id;
            return send({method:'session/update', params:{sessionId:params.sessionId,
                update:{sessionUpdate:'agent_message_chunk', content:{type:'text', text:'original'}}}});
        }
        switch (params.prompt[0].text) {
            case 'reject': return send({id, error:{code:-32601, message:'unavailable'}});
            case 'timeout': state.late = id; return;
            case 'mention': return send({id, result:{stopReason:'end_turn'}});
            case 'correction':
                send({id:state.late, result:{stopReason:'end_turn'}});
                return send({id, result:{stopReason:'end_turn'}});
            case 'finish':
                send({id:state.original, result:{stopReason:'end_turn'}});
                return send({id, result:{stopReason:'end_turn'}});
            default: assert.fail('unexpected prompt');
        }
        "#,
    );
    let cancel = Cancellation::default();
    let (sender, control) = TaskControl::channel(&cancel);
    let manager = Manager::new();
    let started = tokio::sync::Notify::new();
    let execute = controlled_prompt(&manager, server, control, &cancel, signal_start(&started));
    let deliver = async {
        started.notified().await;
        for (text, expected) in [
            ("reject", TaskControlEvent::Deferred),
            ("timeout", TaskControlEvent::Deferred),
            ("mention", TaskControlEvent::Appended),
            ("correction", TaskControlEvent::Appended),
            ("finish", TaskControlEvent::Deferred),
        ] {
            let instruction = if text == "correction" {
                TaskInstruction::Append {
                    prompt: text.into(),
                    images: vec![],
                }
            } else {
                TaskInstruction::AppendBoard {
                    prompt: text.into(),
                }
            };
            let mut receipt = sender.notify(instruction, &cancel).expect("control open");
            assert_eq!(receipt.recv().await, Some(expected), "{text}");
            assert_eq!(receipt.recv().await, None, "{text}");
        }
    };
    let (result, ()) = timeout(Duration::from_secs(8), async {
        tokio::join!(execute, deliver)
    })
    .await?;
    assert_eq!(result?, "original");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn late_terminal_does_not_clear_an_earlier_timed_out_board_append() -> Result<()> {
    let server = configured_acp_server(
        "delete initResult.agentCapabilities.sessionCapabilities.close;",
        r#"
        assert.equal(method, 'session/prompt');
        if (!state.original) {
            state.original = id;
            return send({method:'session/update', params:{sessionId:params.sessionId,
                update:{sessionUpdate:'agent_message_chunk', content:{type:'text', text:'original'}}}});
        }
        if (params.prompt[0].text === 'timeout') return;
        send({id:state.original, result:{stopReason:'end_turn'}});
        send({id, result:{stopReason:'end_turn'}});
        "#,
    );
    let manager = Manager::new();
    let cancel = Cancellation::default();
    let (sender, control) = TaskControl::channel(&cancel);
    let started = tokio::sync::Notify::new();
    let execute = controlled_prompt(&manager, server, control, &cancel, signal_start(&started));
    let deliver = async {
        started.notified().await;
        for text in ["timeout", "late"] {
            let mut receipt = sender
                .notify(
                    TaskInstruction::AppendBoard {
                        prompt: text.into(),
                    },
                    &cancel,
                )
                .expect("active task");
            assert_eq!(receipt.recv().await, Some(TaskControlEvent::Deferred));
            assert_eq!(receipt.recv().await, None);
        }
    };
    let (result, ()) = timeout(Duration::from_secs(8), async {
        tokio::join!(execute, deliver)
    })
    .await?;
    assert_eq!(
        result.unwrap_err().downcast_ref::<TaskRunError>(),
        Some(&TaskRunError::RecheckStop)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn original_finishes_before_board_append_requires_terminal_or_close() -> Result<()> {
    for (setup, confirmed) in [
        ("", true),
        (
            "delete initResult.agentCapabilities.sessionCapabilities.close;",
            false,
        ),
        (
            "state.close = id => send({id, error:{code:-32601,message:'failed'}});",
            false,
        ),
        (
            r#"
            state.close = id => {
                send({id, error:{code:-32601,message:'failed'}});
                send({id:state.append, result:{stopReason:'end_turn'}});
            };
        "#,
            true,
        ),
    ] {
        let server = configured_acp_server(
            setup,
            r#"
            if (method === 'peer') return send({id, result:{alive:true}});
            assert.equal(method, 'session/prompt');
            if (!state.original) {
                state.original = id;
                return send({method:'session/update', params:{sessionId:params.sessionId,
                    update:{sessionUpdate:'agent_message_chunk', content:{type:'text', text:'original'}}}});
            }
            state.append = id;
            send({id:state.original, result:{stopReason:'end_turn'}});
        "#,
        );
        let manager = Manager::new();
        let peer = manager.connect_session(server.clone()).await?;
        let cancel = Cancellation::default();
        let (sender, mut control) = TaskControl::channel(&cancel);
        let (tx, mut targets) = tokio::sync::mpsc::unbounded_channel();
        control.record_stops(Box::new(move |target, event| {
            tx.send((target.clone(), event))?;
            Ok(())
        }));
        let mut receipt = None;
        let mut published = false;
        let result = timeout(
            Duration::from_secs(5),
            controlled_prompt(&manager, server, control, &cancel, |event| {
                if event["kind"] == "turn_received" {
                    receipt = sender.notify(
                        TaskInstruction::AppendBoard {
                            prompt: "mention".into(),
                        },
                        &cancel,
                    );
                }
                published |= event["kind"] == "final_answer";
            }),
        )
        .await?;
        let mut receipt = receipt.expect("active task");
        assert_eq!(receipt.recv().await, Some(TaskControlEvent::Deferred));
        assert_eq!(receipt.recv().await, None);
        let (target, event) = targets.try_recv()?;
        assert_eq!(target.thread, ORIGINAL);
        assert_eq!(target.instance, peer.client().instance());
        assert_eq!(event, None);
        assert!(targets.try_recv().is_err());
        assert_eq!(published, confirmed, "{setup}");
        if confirmed {
            assert_eq!(result?, "original");
        } else {
            assert_eq!(
                result.unwrap_err().downcast_ref::<TaskRunError>(),
                Some(&TaskRunError::RecheckStop)
            );
        }
        let reply = peer
            .client()
            .request("peer", json!({}), CONTROL_TIMEOUT)
            .await?;
        assert_eq!(reply["alive"], true);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_confirm_timeout_alignment_and_intervene_confirmation() -> Result<()> {
    assert_eq!(STOP_CONFIRM_TIMEOUT, Duration::from_secs(5));
    assert!(STOP_CONFIRM_TIMEOUT > CONTROL_TIMEOUT);

    let confirmed_server = configured_acp_server(
        "initResult.agentInfo.version = '1.4.0'; delete initResult.agentCapabilities.sessionCapabilities.close;",
        r#"
        if (method === 'session/prompt') {
            state.promptId = id;
            return send({
                method: 'session/update',
                params: {
                    sessionId: params.sessionId,
                    update: { sessionUpdate: 'agent_thought_chunk', content: { type: 'text', text: 'working' } }
                }
            });
        }
        if (method === 'session/cancel') {
            return send({ id: state.promptId, result: { stopReason: 'cancelled' } });
        }
        "#,
    );
    let manager = Manager::new();
    let cancel = Cancellation::default();
    let role_config = RoleConfig::default();
    let (sender, control) = TaskControl::channel(&cancel);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let mut started_tx = Some(started_tx);
    let ((exec_res, _), (first, second)) = tokio::join!(
        manager.execute_with_watchdog(
            confirmed_server,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &role_config,
            AgentSession::New,
            CodexPolicy::ReadOnly,
            None,
            None,
            Some(control),
            &cancel,
            None,
            None,
            PromptWatchdog {
                timeouts: ExecutionTimeouts::none(),
                stop_confirm: Duration::from_millis(500),
            },
            |event| {
                if event["kind"] == "turn_received"
                    && let Some(tx) = started_tx.take()
                {
                    let _ = tx.send(());
                }
            },
        ),
        async {
            timeout(Duration::from_secs(5), started_rx)
                .await
                .expect("turn should start")
                .expect("turn_received signal");
            let mut board = sender
                .notify(
                    TaskInstruction::AppendBoard {
                        prompt: "mention".into(),
                    },
                    &cancel,
                )
                .expect("active task control");
            assert_eq!(board.recv().await, Some(TaskControlEvent::Deferred));
            assert_eq!(board.recv().await, None);
            let mut receipt = sender
                .notify(TaskInstruction::Interrupt, &cancel)
                .expect("active task control");
            let first = timeout(Duration::from_secs(5), receipt.recv())
                .await
                .expect("WaitingForStop timeout");
            let second = timeout(Duration::from_secs(5), receipt.recv())
                .await
                .expect("StopConfirmed timeout");
            (first, second)
        }
    );
    assert_eq!(first, Some(TaskControlEvent::WaitingForStop));
    assert_eq!(second, Some(TaskControlEvent::StopConfirmed));
    assert_eq!(exec_res.unwrap_err().to_string(), "已停止");

    let unconfirmed_server = configured_acp_server(
        "delete initResult.agentCapabilities.sessionCapabilities.close;",
        r#"
        if (method === 'peer') return send({id, result: {alive: state.cancelled}});
        if (method === 'session/prompt') {
            state.promptId = id;
            return send({
                method: 'session/update',
                params: {
                    sessionId: params.sessionId,
                    update: { sessionUpdate: 'agent_thought_chunk', content: { type: 'text', text: 'working' } }
                }
            });
        }
        if (method === 'session/cancel') {
            state.cancelled = params.sessionId;
            return;
        }
        "#,
    );
    let manager = Manager::new();
    let peer = manager.connect_session(unconfirmed_server.clone()).await?;
    let target = StopTarget {
        thread: ORIGINAL.into(),
        turn_id: None,
        instance: peer.client().instance(),
    };
    assert!(!manager.recheck_stop(&target).await);
    let cancel = Cancellation::default();
    let role_config = RoleConfig::default();
    let (sender, control) = TaskControl::channel(&cancel);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let mut started_tx = Some(started_tx);
    let ((exec_res, _), (first, second, stop_elapsed)) = tokio::join!(
        manager.execute_with_watchdog(
            unconfirmed_server,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &role_config,
            AgentSession::New,
            CodexPolicy::ReadOnly,
            None,
            None,
            Some(control),
            &cancel,
            None,
            None,
            PromptWatchdog {
                timeouts: ExecutionTimeouts::none(),
                stop_confirm: Duration::from_millis(250),
            },
            |event| {
                if event["kind"] == "turn_received"
                    && let Some(tx) = started_tx.take()
                {
                    let _ = tx.send(());
                }
            },
        ),
        async {
            timeout(Duration::from_secs(5), started_rx)
                .await
                .expect("turn should start")
                .expect("turn_received signal");
            let interrupt_started = Instant::now();
            let mut receipt = sender
                .notify(TaskInstruction::Interrupt, &cancel)
                .expect("active task control");
            let first = timeout(Duration::from_secs(5), receipt.recv())
                .await
                .expect("WaitingForStop timeout");
            let second = timeout(Duration::from_secs(5), receipt.recv())
                .await
                .expect("StopUnconfirmed timeout");
            assert_eq!(receipt.recv().await, None);
            (first, second, interrupt_started.elapsed())
        }
    );
    assert_eq!(first, Some(TaskControlEvent::WaitingForStop));
    assert_eq!(second, Some(TaskControlEvent::StopUnconfirmed));
    assert!(
        exec_res
            .unwrap_err()
            .to_string()
            .contains("未能确认 Antigravity 轮次已停止")
    );
    assert!(
        stop_elapsed < CONTROL_TIMEOUT,
        "stop confirm should follow dedicated stop_confirm timeout instead of CONTROL_TIMEOUT: {stop_elapsed:?}"
    );
    let reply = peer
        .client()
        .request("peer", json!({}), CONTROL_TIMEOUT)
        .await?;
    assert_eq!(reply["alive"], ORIGINAL);
    assert!(!manager.recheck_stop(&target).await);
    drop(peer);
    if target.instance.is_some() {
        let restarted = Manager::new();
        timeout(Duration::from_secs(5), async {
            while !restarted.recheck_stop(&target).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_watchdog_silence_timeout_cleans_append_pending_and_sends_session_cancel()
-> Result<()> {
    check_pending_append_stop("").await
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_close_accepts_late_append_terminal() -> Result<()> {
    check_pending_append_stop(
        r#"
        state.close = id => {
            send({id, error:{code:-32601, message:'unavailable'}});
            send({id:state.appendId, result:{stopReason:'cancelled'}});
        };
    "#,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_watchdog_total_timeout_resets_silence_on_updates_and_cancels() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let marker = dir.path().join("cancel-marker.txt");
    let mut server = acp_server(
        r#"
        const fs = require('node:fs');
        if (method === 'session/prompt') {
            state.promptId = id;
            const tick = () => send({
                method: 'session/update',
                params: {
                    sessionId: params.sessionId,
                    update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'x' } }
                }
            });
            tick();
            state.timer = setInterval(tick, 80);
            return;
        }
        if (method === 'session/cancel') {
            if (state.timer) clearInterval(state.timer);
            fs.writeFileSync(process.env.ACP_CANCEL_MARKER, params.sessionId);
            return;
        }
        "#,
    );
    server.env.insert(
        "ACP_CANCEL_MARKER".into(),
        Some(marker.as_os_str().to_owned()),
    );
    let manager = Manager::new();
    let (exec_res, _) = manager
        .execute_with_watchdog(
            server,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            PromptWatchdog {
                timeouts: ExecutionTimeouts::new(
                    Some(Duration::from_millis(450)),
                    Some(Duration::from_millis(950)),
                ),
                stop_confirm: Duration::from_millis(250),
            },
            |_| {},
        )
        .await;
    let err = exec_res.unwrap_err().to_string();
    assert!(err.contains("总时长超时"), "expected total timeout: {err}");
    assert!(
        !err.contains("静默超时"),
        "unexpected silence timeout: {err}"
    );
    assert!(
        err.contains("未能确认 Antigravity 轮次已停止"),
        "expected unconfirmed stop detail: {err}"
    );
    assert_ne!(err, "已停止");
    assert_eq!(std::fs::read_to_string(&marker)?, ORIGINAL);
    Ok(())
}

#[test]
fn prompt_watchdog_disables_silence_for_coordinator_simplify_and_candidate_review() {
    use crate::process::{DEFAULT_AGENT_SILENCE_TIMEOUT, DEFAULT_AGENT_TOTAL_TIMEOUT, Subagents};

    let without_silence = [
        SessionPurpose::Standard(CodexPolicy::Coordinator),
        SessionPurpose::Simplify,
        SessionPurpose::CandidateReview,
    ];
    let defaults = ExecutionTimeouts::agent_defaults();
    for purpose in without_silence {
        let watchdog = PromptWatchdog::for_session_with_timeouts(purpose, defaults);
        assert_eq!(watchdog.timeouts.silence, None);
        assert_eq!(watchdog.timeouts.total, Some(DEFAULT_AGENT_TOTAL_TIMEOUT));
        assert_eq!(watchdog.stop_confirm, STOP_CONFIRM_TIMEOUT);
    }

    for policy in [
        CodexPolicy::Worker(Subagents::Disabled),
        CodexPolicy::Worker(Subagents::Enabled),
        CodexPolicy::ReadOnly,
        CodexPolicy::NativeDirect,
        CodexPolicy::SourceQuestion,
        CodexPolicy::ComposerPredict,
    ] {
        let watchdog = PromptWatchdog::for_session_with_timeouts(policy.into(), defaults);
        assert_eq!(
            watchdog.timeouts.silence,
            Some(DEFAULT_AGENT_SILENCE_TIMEOUT)
        );
        assert_eq!(watchdog.timeouts.total, Some(DEFAULT_AGENT_TOTAL_TIMEOUT));
    }

    let env_timeouts = ExecutionTimeouts::agent_with_env(|key| match key {
        "WORKBENCH_AGENT_SILENCE_TIMEOUT_SECS" => Some("120".into()),
        "WORKBENCH_AGENT_TOTAL_TIMEOUT_SECS" => Some("1800".into()),
        _ => None,
    });
    for purpose in without_silence {
        let watchdog = PromptWatchdog::for_session_with_timeouts(purpose, env_timeouts);
        assert_eq!(watchdog.timeouts.silence, None);
        assert_eq!(watchdog.timeouts.total, Some(Duration::from_secs(1800)));
    }
    assert_eq!(
        PromptWatchdog::for_session_with_timeouts(
            CodexPolicy::Worker(Subagents::Disabled).into(),
            env_timeouts,
        )
        .timeouts,
        ExecutionTimeouts::new(
            Some(Duration::from_secs(120)),
            Some(Duration::from_secs(1800)),
        )
    );

    let disabled_total = ExecutionTimeouts::agent_with_env(|key| match key {
        "WORKBENCH_AGENT_TOTAL_TIMEOUT_SECS" => Some("0".into()),
        _ => None,
    });
    for purpose in without_silence {
        assert_eq!(
            PromptWatchdog::for_session_with_timeouts(purpose, disabled_total).timeouts,
            ExecutionTimeouts::new(None, None)
        );
    }

    let base = ExecutionTimeouts::agent();
    for purpose in without_silence {
        assert_eq!(
            PromptWatchdog::for_session(purpose).timeouts,
            ExecutionTimeouts::new(None, base.total)
        );
    }
    assert_eq!(
        PromptWatchdog::for_session(CodexPolicy::Worker(Subagents::Disabled).into()).timeouts,
        base
    );
}

#[test]
fn sanitize_session_title_trims_collapses_newlines_filters_controls_and_truncates() {
    assert_eq!(parse_session_title(&json!({})), None);
    assert_eq!(parse_session_title(&json!({"title": null})), None);
    assert_eq!(parse_session_title(&json!({"title": 123})), None);
    assert_eq!(parse_session_title(&json!({"title": ""})), None);
    assert_eq!(parse_session_title(&json!({"title": "   \r\n\t  "})), None);
    assert_eq!(
        parse_session_title(
            &json!({"title": "\u{0000}\u{0007}\u{001b}\u{007f}\u{0080}\u{0085}\u{009b}\u{009f}"})
        ),
        None
    );

    assert_eq!(
        parse_session_title(&json!({"title": "  修复登录问题  "})),
        Some("修复登录问题".into())
    );
    assert_eq!(
        parse_session_title(&json!({"title": "  第一行\r\n第二行\n\n\t第三行\u{2028}第四行  "})),
        Some("第一行 第二行 第三行 第四行".into())
    );
    assert_eq!(
        parse_session_title(
            &json!({"title": "Fix\u{0000}\u{0007}\u{000b}\u{000c}\u{001b}\u{007f}\u{0080}\u{0085}\u{009b}\u{009f} ACP\nTitle"})
        ),
        Some("Fix ACP Title".into())
    );

    let exact = "测".repeat(SESSION_TITLE_MAX_CHARS);
    assert_eq!(
        parse_session_title(&json!({"title": exact})),
        Some(exact.clone())
    );

    let over = "测".repeat(SESSION_TITLE_MAX_CHARS + 25);
    let truncated =
        parse_session_title(&json!({"title": over})).expect("non-empty truncated title");
    assert_eq!(truncated.chars().count(), SESSION_TITLE_MAX_CHARS);
    assert_eq!(truncated, exact);

    let boundary_space = format!("{} world", "a".repeat(SESSION_TITLE_MAX_CHARS - 1));
    let clipped = parse_session_title(&json!({"title": boundary_space})).expect("clipped");
    assert_eq!(clipped, "a".repeat(SESSION_TITLE_MAX_CHARS - 1));
    assert!(!clipped.ends_with(' '));
}

#[test]
fn prompt_and_open_meta_handlers_sanitize_dedup_and_ignore_empty_session_info_update() {
    let mut early = EarlySessionUpdates::default();
    let mut config = Value::Null;
    apply_open_event(
        &mut early,
        &mut config,
        SessionEvent::Update(json!({
            "sessionUpdate": "session_info_update",
            "title": "  Early\r\nTitle\u{0007}  "
        })),
    );
    apply_open_event(
        &mut early,
        &mut config,
        SessionEvent::Update(json!({
            "sessionUpdate": "session_info_update",
            "title": "   \u{009b}  "
        })),
    );
    apply_open_event(
        &mut early,
        &mut config,
        SessionEvent::Update(json!({
            "sessionUpdate": "session_info_update",
            "updatedAt": "2026-01-01T00:00:00Z"
        })),
    );
    assert_eq!(early.session_titles, vec!["Early Title".to_owned()]);

    let mut events = Vec::new();
    let mut emit = |value: Value| events.push(value);
    let mut meta = SessionMeta::default();
    for title in early.session_titles {
        meta.emit_session_title(&mut emit, title);
    }

    let mut state = PromptEventState {
        cwd: Path::new("."),
        structured: false,
        auto_review_supported: false,
        reply: String::new(),
        commentary: Vec::new(),
        message_id: None,
        received: false,
        calls: HashMap::new(),
        reasoning: ReasoningAccumulator::default(),
    };
    for update in [
        json!({"sessionUpdate": "session_info_update", "title": "Early Title"}),
        json!({"sessionUpdate": "session_info_update", "title": "  \n\t\u{0000} "}),
        json!({"sessionUpdate": "session_info_update"}),
        json!({"sessionUpdate": "session_info_update", "title": "Next\nTitle\u{0080}"}),
        json!({"sessionUpdate": "session_info_update", "title": "  Next   Title  "}),
        json!({"sessionUpdate": "session_info_update", "title": "Early Title"}),
    ] {
        state.handle(&mut emit, &mut meta, SessionEvent::Update(update));
    }
    assert!(!state.received);
    assert_eq!(
        events,
        vec![
            json!({"kind": "session_title", "title": "Early Title"}),
            json!({"kind": "session_title", "title": "Next Title"}),
            json!({"kind": "session_title", "title": "Early Title"}),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_info_update_emits_deduped_titles_across_open_stream_drain_and_restore()
-> Result<()> {
    let script = r#"
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const initResult = {
                protocolVersion: 1,
                agentInfo: { name: 'Antigravity ACP Server', version: '1.6.2' },
                agentCapabilities: {
                    sessionCapabilities: { close: {}, resume: {} },
                }
            };
            const SID = '283efe9a-38da-4fa6-91df-caf472044b13';
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: initResult});
                if (method === 'session/new') {
                    send({method:'session/update', params:{sessionId:SID, update:{sessionUpdate:'session_info_update', title:'  Early\nTitle\u0007  '}}});
                    send({method:'session/update', params:{sessionId:SID, update:{sessionUpdate:'session_info_update', title:'Early Title'}}});
                    send({method:'session/update', params:{sessionId:SID, update:{sessionUpdate:'session_info_update', title:'  \u009b  '}}});
                    return send({id, result:{sessionId:SID}});
                }
                if (method === 'session/resume') {
                    send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update', title:'Restored\r\nTitle\u0000'}}});
                    return send({id, result:{sessionId:params.sessionId}});
                }
                if (method === 'session/prompt') {
                    const text = (params.prompt || []).map(b => b.text || '').join('');
                    if (text === 'new-turn') {
                        send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update', title:'Early Title'}}});
                        send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update'}}});
                        send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update', title:'Streamed\nTitle\u0085'}}});
                        send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update', title:'Streamed Title'}}});
                        send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'agent_message_chunk', content:{type:'text', text:'ok-new'}}}});
                        send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update', title:'  Drained\r\nTitle  '}}});
                        send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update', title:'Drained Title'}}});
                        return send({id, result:{stopReason:'end_turn'}});
                    }
                    send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update', title:'Restored Title'}}});
                    send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'session_info_update', title:'Updated Restore Title'}}});
                    send({method:'session/update', params:{sessionId:params.sessionId, update:{sessionUpdate:'agent_message_chunk', content:{type:'text', text:'ok-resume'}}}});
                    return send({id, result:{stopReason:'end_turn'}});
                }
                if (method === 'session/close') return send({id, result:{}});
            });
        "#;
    let make_server = || {
        let mut cmd = Command::new("node");
        cmd.args(["-e", script]);
        Config::from_command(Path::new("."), cmd)
    };

    let mut new_events = Vec::new();
    let reply = call(
        make_server(),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "new-turn",
            schema: None,
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::New,
        None,
        &Cancellation::default(),
        |event| new_events.push(event),
    )
    .await?;
    assert_eq!(reply, "ok-new");
    let new_titles: Vec<&str> = new_events
        .iter()
        .filter(|e| e["kind"] == "session_title")
        .filter_map(|e| e["title"].as_str())
        .collect();
    assert_eq!(
        new_titles,
        vec!["Early Title", "Streamed Title", "Drained Title"]
    );
    assert!(
        !new_events.iter().any(|e| {
            e["kind"] == "acp" && e["update"]["sessionUpdate"] == "session_info_update"
        }),
        "session_info_update must not leak as raw acp event: {new_events:?}"
    );

    let mut resume_events = Vec::new();
    let reply = call(
        make_server(),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "resume-turn",
            schema: None,
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::Resume {
            thread: ORIGINAL,
            session_model: None,
            model_override: false,
            effort_override: false,
        },
        None,
        &Cancellation::default(),
        |event| resume_events.push(event),
    )
    .await?;
    assert_eq!(reply, "ok-resume");
    let resume_titles: Vec<&str> = resume_events
        .iter()
        .filter(|e| e["kind"] == "session_title")
        .filter_map(|e| e["title"].as_str())
        .collect();
    assert_eq!(
        resume_titles,
        vec!["Restored Title", "Updated Restore Title"]
    );
    Ok(())
}
