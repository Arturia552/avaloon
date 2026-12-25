use super::*;

const ORIGINAL: &str = "283efe9a-38da-4fa6-91df-caf472044b13";

fn scripted(steps: &[Value]) -> Config {
    let mut cmd = Command::new("node");
    cmd.args(["-e", r#"
            const assert = require('node:assert/strict');
            assert.deepEqual(process.argv.slice(-2), ['acp', '--process-per-session']);
            const steps = JSON.parse(process.argv[1]);
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                assert.ok(steps.length > 0, `unexpected ${method}`);
                const [expected, fields, result, update, promptChecks] = steps.shift();
                assert.equal(method, expected);
                for (const [key, value] of Object.entries(fields)) assert.deepEqual(params[key], value);
                if (promptChecks) {
                    const text = (params.prompt || []).map(b => b.text || '').join('\n');
                    for (const needle of promptChecks) assert.ok(text.includes(needle), `missing ${needle} in ${text}`);
                }
                if (update) send({method:'session/update', params:{sessionId:params.sessionId, update}});
                else if (method === 'session/prompt') {
                    send({method:'session/update', params:{sessionId:params.sessionId, update:{
                        sessionUpdate:'agent_message_chunk', content:{type:'text',text:'ok'}
                    }}});
                }
                if (result === null) send({id, error:{code:-32601,message:'unavailable'}});
                else send({id, result});
            }).on('close', () => assert.equal(steps.length, 0));
        "#]).arg(serde_json::to_string(steps).expect("valid ACP test steps"));
    Config::from_command(Path::new("."), cmd)
}

async fn call(
    server: Config,
    args: Invocation<'_>,
    config: &RoleConfig,
    session: AgentSession<'_>,
    fork_turn: Option<&str>,
    cancel: &Cancellation,
    event: impl FnMut(Value) + Send,
) -> Result<String> {
    let manager = Manager::new();
    manager
        .execute(
            server,
            args,
            config,
            session,
            CodexPolicy::ReadOnly,
            None,
            fork_turn,
            None,
            cancel,
            None,
            None,
            event,
        )
        .await
        .0
}

async fn run_turn_tracking(
    steps: Vec<Value>,
    config: RoleConfig,
    session: AgentSession<'_>,
) -> (Result<String>, Vec<String>) {
    let manager = Manager::new();
    manager
        .execute(
            scripted(&steps),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &config,
            session,
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await
}

fn reply_update(text: &str) -> Value {
    json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": text}
    })
}

fn structured_prompt_step(fields: Value, reply: &str, prompt_checks: &[&str]) -> Value {
    if prompt_checks.is_empty() {
        json!([
            "session/prompt",
            fields,
            {"stopReason": "end_turn"},
            reply_update(reply)
        ])
    } else {
        json!([
            "session/prompt",
            fields,
            {"stopReason": "end_turn"},
            reply_update(reply),
            prompt_checks
        ])
    }
}

async fn run_structured_turn(schema: Option<&str>, prompt_steps: Vec<Value>) -> Result<String> {
    let mut steps = vec![
        json!(["initialize", {}, {"protocolVersion": 1}]),
        json!(["session/new", {}, {"sessionId": ORIGINAL}]),
    ];
    steps.extend(prompt_steps);
    call(
        scripted(&steps),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "go",
            schema,
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::New,
        None,
        &Cancellation::default(),
        |_| {},
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_fork_rejects_missing_capability_invalid_ids_and_rpc_error() -> Result<()> {
    let (missing, _) = run_turn_tracking(
        vec![json!(["initialize", {}, {
            "protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}
        }])],
        RoleConfig::default(),
        AgentSession::Fork {
            thread: ORIGINAL,
            session_model: None,
            model_override: false,
            effort_override: false,
        },
    )
    .await;
    assert!(missing.unwrap_err().to_string().contains("无法精确派生"));

    for capabilities in [
        json!({"loadSession":true,"sessionCapabilities":{"resume":{}}}),
        json!({"sessionCapabilities":{"fork":false}}),
        json!({"session_capabilities":{"fork":null}}),
    ] {
        let mut events = Vec::new();
        let err = call(
            scripted(&[json!([
                "initialize",
                {},
                {"protocolVersion":1,"agentCapabilities":capabilities}
            ])]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            Some("reply-1"),
            &Cancellation::default(),
            |event| events.push(event),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("session/fork"),
            "expected unsupported fork error for {capabilities}, got: {err}"
        );
        assert!(
            events.is_empty(),
            "must not emit events on failed fork: {events:?}"
        );
    }

    let mut events = Vec::new();
    let invalid_source = call(
        scripted(&[json!([
            "initialize",
            {},
            {"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}
        ])]),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "go",
            schema: None,
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::Fork {
            thread: "not-a-uuid",
            session_model: None,
            model_override: false,
            effort_override: false,
        },
        Some("reply-1"),
        &Cancellation::default(),
        |event| events.push(event),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        invalid_source.contains("任务会话 ID 无效"),
        "{invalid_source}"
    );
    assert!(events.is_empty());

    for (reply, expected_err) in [
        (Value::Null, "Antigravity session/fork 失败"),
        (json!({}), "未返回分叉后的任务会话"),
        (
            json!({"sessionId":"not-a-uuid"}),
            "分叉返回的任务会话 ID 无效",
        ),
        (json!({"sessionId":ORIGINAL}), "未返回新的任务会话"),
    ] {
        let mut events = Vec::new();
        let err = call(
            scripted(&[
                json!(["initialize",{},{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}]),
                json!(["session/fork", {"sessionId":ORIGINAL,"mcpServers":[]}, reply]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            Some("reply-1"),
            &Cancellation::default(),
            |event| events.push(event),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(expected_err),
            "expected {expected_err}, got: {err}"
        );
        assert!(
            events.is_empty(),
            "must not emit events on error: {events:?}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn structured_reply_allows_only_one_correction_even_when_error_changes() -> Result<()> {
    let schema =
        r#"{"type":"object","required":["intent"],"properties":{"intent":{"type":"string"}}}"#;

    let schema_exhausted = run_structured_turn(
        Some(schema),
        vec![
            structured_prompt_step(
                json!({"sessionId": ORIGINAL}),
                r#"{"intent":"unterminated"#,
                &[],
            ),
            structured_prompt_step(
                json!({"sessionId": ORIGINAL}),
                r#"{"intent":42}"#,
                &["JSON 语法错误:"],
            ),
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        schema_exhausted.starts_with("Antigravity 结构化答复不符合 JSON Schema: ")
            && schema_exhausted.contains("/intent:")
            && !schema_exhausted.contains("AssertionError"),
        "unexpected schema exhaustion error: {schema_exhausted}"
    );

    let non_object_exhausted = run_structured_turn(
        Some(schema),
        vec![
            structured_prompt_step(json!({"sessionId": ORIGINAL}), "[1]", &[]),
            structured_prompt_step(
                json!({"sessionId": ORIGINAL}),
                "[2]",
                &["根节点必须是 JSON 对象"],
            ),
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert_eq!(non_object_exhausted, "Antigravity 没有返回结构化对象");

    let json_exhausted = run_structured_turn(
        Some(schema),
        vec![
            structured_prompt_step(json!({"sessionId": ORIGINAL}), "not json 1", &[]),
            structured_prompt_step(
                json!({"sessionId": ORIGINAL}),
                "not json 2",
                &["JSON 语法错误:"],
            ),
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        json_exhausted.starts_with("Antigravity 结构化答复不是有效 JSON: ")
            && !json_exhausted.contains("AssertionError"),
        "unexpected json exhaustion error: {json_exhausted}"
    );

    Ok(())
}

fn acp_server(body: &str) -> Config {
    configured_acp_server("", body)
}

fn configured_acp_server(setup: &str, body: &str) -> Config {
    let script = r#"
        const assert = require('node:assert/strict');
        assert.deepEqual(process.argv.slice(-2), ['acp', '--process-per-session']);
        const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
        const initResult = {
            protocolVersion: 1,
            agentInfo: { name: 'Antigravity ACP Server', version: '1.5.31' },
            agentCapabilities: {
                sessionCapabilities: { close: {} },
                promptCapabilities: { image: true }
            }
        };
        let state = {};
        SETUP
        require('node:readline').createInterface({input:process.stdin}).on('line', line => {
            const frame = JSON.parse(line);
            const {id, method, params} = frame;
            if (method === 'initialize') return send({id, result: initResult});
            if (method === 'session/new') return send({id, result: {sessionId: '283efe9a-38da-4fa6-91df-caf472044b13'}});
            if (method === 'session/close' && state.close) return state.close(id);
            if (method === 'session/close') return send({id, result: {}});
            BODY
        });
    "#
    .replace("SETUP", setup)
    .replace("BODY", body);
    let mut cmd = Command::new("node");
    cmd.args(["-e", &script]);
    Config::from_command(Path::new("."), cmd)
}

async fn controlled_prompt(
    manager: &Manager,
    server: Config,
    control: TaskControl,
    cancel: &Cancellation,
    event: impl FnMut(Value) + Send,
) -> Result<String> {
    manager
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
            Some(control),
            cancel,
            None,
            None,
            PromptWatchdog {
                timeouts: ExecutionTimeouts::none(),
                stop_confirm: Duration::from_millis(200),
            },
            event,
        )
        .await
        .0
}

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

fn signal_start(started: &tokio::sync::Notify) -> impl FnMut(Value) + '_ {
    move |event| {
        if event["kind"] == "turn_received" {
            started.notify_one();
        }
    }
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

async fn check_pending_append_stop(setup: &str) -> Result<()> {
    let server = configured_acp_server(
        setup,
        r#"
        if (method === 'session/prompt') {
            state.prompts = (state.prompts || 0) + 1;
            if (state.prompts === 1) {
                state.promptId = id;
                return send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: { sessionUpdate: 'tool_call', toolCallId: 'tool-1', kind: 'execute', title: 'sleep' }
                    }
                });
            }
            state.appendId = id;
            return send({
                method: 'session/update',
                params: {
                    sessionId: params.sessionId,
                    update: { sessionUpdate: 'agent_thought_chunk', content: { type: 'text', text: 'append-received' } }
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
    let mut events = Vec::new();
    let ((exec_res, _), (first, second)) = tokio::join!(
        manager.execute_with_watchdog(
            server,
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
                timeouts: ExecutionTimeouts::new(
                    Some(Duration::from_millis(450)),
                    Some(Duration::from_secs(10)),
                ),
                stop_confirm: Duration::from_secs(1),
            },
            |event| {
                if event["kind"] == "turn_received"
                    && let Some(tx) = started_tx.take()
                {
                    let _ = tx.send(());
                }
                events.push(event);
            },
        ),
        async {
            timeout(Duration::from_secs(5), started_rx)
                .await
                .expect("turn should start")
                .expect("turn_received signal");
            let mut receipt = sender
                .notify(
                    TaskInstruction::Append {
                        prompt: "follow-up".into(),
                        images: vec![],
                    },
                    &cancel,
                )
                .expect("active task control");
            let first = timeout(Duration::from_secs(5), receipt.recv())
                .await
                .expect("WaitingForStop timeout");
            let second = timeout(Duration::from_secs(5), receipt.recv())
                .await
                .expect("StopUnconfirmed timeout");
            assert_eq!(receipt.recv().await, Some(TaskControlEvent::StopConfirmed));
            (first, second)
        }
    );

    let err = exec_res.unwrap_err().to_string();
    assert!(err.contains("静默超时"), "expected silence timeout: {err}");
    assert!(!err.contains("未能确认"), "expected confirmed stop: {err}");
    assert_ne!(err, "已停止");
    assert_eq!(first, Some(TaskControlEvent::WaitingForStop));
    assert_eq!(second, Some(TaskControlEvent::StopUnconfirmed));
    assert!(
        events.iter().any(|e| {
            e["kind"] == "reasoning"
                && e["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("append-received"))
        }),
        "expected append prompt to be in-flight before silence timeout: {events:?}"
    );
    assert!(
        events.iter().any(|e| {
            e["kind"] == "command"
                && e["op"] == "tool-1"
                && e["outcome"] == "failed"
                && e["error"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("静默超时"))
        }),
        "expected failed tool event carrying timeout detail: {events:?}"
    );
    Ok(())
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

#[tokio::test(flavor = "multi_thread")]
async fn acp_board_mcp_requires_http_capability_and_errors_without_fallback() -> Result<()> {
    let endpoint = BoardMcpEndpoint::new("http://127.0.0.1:41000/mcp", "tok-acp-cap");
    for caps in [
        json!({}),
        json!({"mcpCapabilities": {}}),
        json!({"mcpCapabilities": {"http": false, "sse": true}}),
        json!({"mcp_capabilities": {"http": false}}),
    ] {
        let manager = Manager::new();
        let mut events = Vec::new();
        let (res, _) = manager
            .execute(
                scripted(&[json!(["initialize", {}, {
                    "protocolVersion": 1,
                    "agentCapabilities": caps
                }])]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::New,
                CodexPolicy::Worker(crate::process::Subagents::Disabled),
                Some(&endpoint),
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |event| events.push(event),
            )
            .await;
        let err = res.unwrap_err().to_string();
        assert!(
            err.contains("mcpCapabilities.http") && err.contains("升级"),
            "expected HTTP MCP upgrade error for {caps}, got: {err}"
        );
        assert!(events.is_empty(), "must not emit events on missing mcpCapabilities.http");
    }

    // Restricted policies (SourceQuestion/ComposerPredict) ignore board_mcp and send empty mcpServers.
    for policy in [CodexPolicy::SourceQuestion, CodexPolicy::ComposerPredict] {
        let manager = Manager::new();
        let (res, _) = manager
            .execute(
                scripted(&[
                    json!(["initialize", {}, {"protocolVersion": 1}]),
                    json!(["session/new", {"mcpServers": []}, {"sessionId": ORIGINAL}]),
                    json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
                ]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::Ephemeral,
                policy,
                Some(&endpoint),
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(res?, "ok");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_board_mcp_injects_http_servers_across_new_resume_load_fork_and_reuses_pool()
-> Result<()> {
    let forked = "57aa4bf8-c7c5-453d-8017-8b504ba87113";

    // Test pooled server with resume + fork + new reusing the same ACP PID across distinct tokens.
    let script = r#"
        const assert = require('node:assert/strict');
        assert.deepEqual(process.argv.slice(-2), ['acp', '--process-per-session']);
        const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
        const initResult = {
            protocolVersion: 1,
            agentInfo: { name: 'Antigravity ACP Server', version: '1.6.0' },
            agentCapabilities: {
                loadSession: true,
                mcpCapabilities: { http: true },
                sessionCapabilities: { close: {}, resume: {}, fork: {} },
            }
        };
        const sessions = new Map();
        require('node:readline').createInterface({input:process.stdin}).on('line', line => {
            const {id, method, params} = JSON.parse(line);
            if (method === 'initialize') return send({id, result: initResult});
            if (method === 'session/new' || method === 'session/resume' || method === 'session/fork') {
                assert.equal(Array.isArray(params.mcpServers), true);
                assert.equal(params.mcpServers.length, 1);
                const srv = params.mcpServers[0];
                assert.equal(srv.type, 'http');
                assert.equal(srv.name, 'workbench_board');
                assert.equal(srv.url, 'http://127.0.0.1:41234/mcp');
                assert.equal(Array.isArray(srv.headers), true);
                assert.equal(srv.headers.length, 1);
                assert.equal(srv.headers[0].name, 'Authorization');
                const sid = method === 'session/fork'
                    ? '57aa4bf8-c7c5-453d-8017-8b504ba87113'
                    : (method === 'session/resume' ? params.sessionId : '283efe9a-38da-4fa6-91df-caf472044b13');
                sessions.set(sid, `${process.pid}:${method}:${srv.headers[0].value}`);
                return send({id, result: {sessionId: sid}});
            }
            if (method === 'session/prompt') {
                const summary = sessions.get(params.sessionId);
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: summary } }
                    }
                });
                return send({id, result: {stopReason: 'end_turn'}});
            }
            if (method === 'session/close') return send({id, result: {}});
            assert.fail(`unexpected method ${method}`);
        });
    "#;
    let mut cmd = Command::new("node");
    cmd.args(["-e", script]);
    let pooled_config = Config::from_command(Path::new("."), cmd);

    let manager = Manager::new();
    let ep_new = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-acp-new");
    let ep_resume = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-acp-resume");
    let ep_fork = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-acp-fork");
    let inv = Invocation {
        dir: Path::new("."),
        system_prompt: None,
        prompt: "go",
        schema: None,
        images: &[],
    };

    let (r_new, _) = manager
        .execute(
            pooled_config.clone(),
            inv,
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep_new),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    let r_new = r_new?;
    let (r_resume, _) = manager
        .execute(
            pooled_config.clone(),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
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
            CodexPolicy::ReadOnly,
            Some(&ep_resume),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    let r_resume = r_resume?;
    let (r_fork, _) = manager
        .execute(
            pooled_config,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::Coordinator,
            Some(&ep_fork),
            Some("msg-1"),
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    let r_fork = r_fork?;

    let pid_new = r_new.split(':').next().unwrap();
    let pid_resume = r_resume.split(':').next().unwrap();
    let pid_fork = r_fork.split(':').next().unwrap();
    assert_eq!(pid_new, pid_resume);
    assert_eq!(pid_resume, pid_fork);
    assert!(r_new.ends_with(":session/new:Bearer tok-acp-new"), "{r_new}");
    assert!(
        r_resume.ends_with(":session/resume:Bearer tok-acp-resume"),
        "{r_resume}"
    );
    assert!(r_fork.ends_with(":session/fork:Bearer tok-acp-fork"), "{r_fork}");
    assert_ne!(forked, ORIGINAL);

    // Also verify session/load fallback path (when resume is absent and loadSession is true).
    let ep_load = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-acp-load");
    let expected_mcp = json!([{
        "type": "http",
        "name": "workbench_board",
        "url": "http://127.0.0.1:41234/mcp",
        "headers": [{"name": "Authorization", "value": "Bearer tok-acp-load"}]
    }]);
    let load_manager = Manager::new();
    let (r_load, _) = load_manager
        .execute(
            scripted(&[
                json!(["initialize", {}, {
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "mcpCapabilities": { "http": true }
                    }
                }]),
                json!(["session/load", {
                    "sessionId": ORIGINAL,
                    "mcpServers": expected_mcp
                }, {}]),
                json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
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
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep_load),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(r_load?, "ok");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_execute_approves_whitelisted_board_tool_and_cancels_other_permissions() -> Result<()> {
    let script = r#"
        const assert = require('node:assert/strict');
        const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
        const initResult = {
            protocolVersion: 1,
            agentInfo: { name: 'Antigravity ACP Server', version: '1.6.0' },
            agentCapabilities: {
                mcpCapabilities: { http: true },
                sessionCapabilities: { close: {} },
                _meta: { antigravity: { autoReview: { enabled: true } } },
            }
        };
        let state = {};
        require('node:readline').createInterface({input:process.stdin}).on('line', line => {
            const frame = JSON.parse(line);
            const {id, method, params} = frame;
            if (method === 'initialize') return send({id, result: initResult});
            if (method === 'session/new') {
                return send({id, result: {sessionId: '283efe9a-38da-4fa6-91df-caf472044b13'}});
            }
            if (method === 'session/close') return send({id, result: {}});
            if (method === 'session/prompt') {
                state.promptId = id;
                state.sid = params.sessionId;
                send({
                    id: 'perm-board',
                    method: 'session/request_permission',
                    params: {
                        sessionId: params.sessionId,
                        toolCall: { toolCallId: 'tc-board', kind: 'other', name: 'mcp__workbench_board__board_post' },
                        options: [
                            { optionId: 'allow-board-once', name: 'Allow once', kind: 'allow_once' },
                            { optionId: 'reject-board', name: 'Reject', kind: 'reject_once' },
                        ],
                    },
                });
                return;
            }
            if (!method && id === 'perm-board') {
                assert.deepEqual(frame.result, { outcome: { outcome: 'selected', optionId: 'allow-board-once' } });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: state.sid,
                        update: { sessionUpdate: 'tool_call', toolCallId: 'tc-board', kind: 'other', title: 'mcp__workbench_board__board_post', status: 'completed' }
                    }
                });
                send({
                    id: 'perm-shell',
                    method: 'session/request_permission',
                    params: {
                        sessionId: state.sid,
                        toolCall: { toolCallId: 'tc-shell', kind: 'execute', title: 'rm -rf /tmp/x' },
                        options: [{ optionId: 'allow-shell', name: 'Allow once', kind: 'allow_once' }],
                    },
                });
                return;
            }
            if (!method && id === 'perm-shell') {
                assert.deepEqual(frame.result, { outcome: { outcome: 'cancelled' } });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: state.sid,
                        update: { sessionUpdate: 'tool_call_update', toolCallId: 'tc-shell', status: 'failed' }
                    }
                });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: state.sid,
                        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'done' } }
                    }
                });
                return send({id: state.promptId, result: {stopReason: 'end_turn'}});
            }
        });
    "#;
    let mut cmd = Command::new("node");
    cmd.args(["-e", script]);
    let config = Config::from_command(Path::new("."), cmd);
    let ep = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-perm");
    let manager = Manager::new();
    let mut events = Vec::new();
    let (res, _) = manager
        .execute(
            config,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |event| events.push(event),
        )
        .await;
    assert_eq!(res?, "done");
    assert!(
        events.iter().any(|e| e["kind"] == "tool" && e["op"] == "tc-board" && e["exit"] == 0),
        "board tool call should complete without cancellation: {events:?}"
    );
    assert!(
        events.iter().any(|e| {
            e["kind"] == "command"
                && e["op"] == "tc-shell"
                && e["outcome"] == "declined"
                && e["autoReview"]["escalated"] == true
        }),
        "non-board shell permission should remain auto-cancelled: {events:?}"
    );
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

mod eager_usage_tool_tests {
    use super::super::*;
    use super::{ORIGINAL, acp_server, scripted};
    use crate::quota::{AntigravityCache, FetchMode, QuotaStatus, normalize_antigravity_usage};

    #[test]
    fn merge_eager_mcp_meta_is_non_destructive_and_skips_none() {
        let ep = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-meta");

        let mut no_mcp = json!({"cwd": ".", "mcpServers": []});
        merge_eager_mcp_meta(&mut no_mcp, None);
        assert!(no_mcp.get("_meta").is_none());

        let mut existing_no_mcp = json!({
            "cwd": ".",
            "_meta": {
                "antigravity": {"systemPrompt": {"append": "sys"}},
                "jetbrains": {"air": {"fork": {"version": 1, "messageId": "m-1"}}}
            }
        });
        merge_eager_mcp_meta(&mut existing_no_mcp, None);
        assert!(
            existing_no_mcp
                .pointer("/_meta/antigravity/eagerMcpServers")
                .is_none()
        );
        assert_eq!(
            existing_no_mcp.pointer("/_meta/antigravity/systemPrompt/append"),
            Some(&json!("sys"))
        );

        let mut merged = existing_no_mcp;
        merge_eager_mcp_meta(&mut merged, Some(&ep));
        assert_eq!(
            merged.pointer("/_meta/antigravity/systemPrompt/append"),
            Some(&json!("sys"))
        );
        assert_eq!(
            merged.pointer("/_meta/jetbrains/air/fork/messageId"),
            Some(&json!("m-1"))
        );
        assert_eq!(
            merged.pointer("/_meta/antigravity/eagerMcpServers"),
            Some(&json!(["workbench_board"]))
        );

        // Idempotent when merged again, and preserves pre-existing server names.
        merged["_meta"]["antigravity"]["eagerMcpServers"] = json!(["custom_mcp"]);
        merge_eager_mcp_meta(&mut merged, Some(&ep));
        merge_eager_mcp_meta(&mut merged, Some(&ep));
        assert_eq!(
            merged.pointer("/_meta/antigravity/eagerMcpServers"),
            Some(&json!(["custom_mcp", "workbench_board"]))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn acp_eager_mcp_meta_flows_through_new_fork_restore_and_active_refresh() -> Result<()> {
        let ep = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-eager");
        let expected_mcp = json!([{
            "type": "http",
            "name": "workbench_board",
            "url": "http://127.0.0.1:41234/mcp",
            "headers": [{"name": "Authorization", "value": "Bearer tok-eager"}]
        }]);
        let full_caps = json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "loadSession": true,
                "mcpCapabilities": { "http": true },
                "sessionCapabilities": { "close": {}, "resume": {}, "fork": {} },
                "_meta": { "antigravity": { "systemPrompt": { "append": true } } }
            }
        });

        // 1. session/new with systemPrompt.append + board_mcp coexists cleanly.
        let manager = Manager::new();
        let (res, _) = manager
            .execute(
                scripted(&[
                    json!(["initialize", {}, full_caps]),
                    json!(["session/new", {
                        "mcpServers": expected_mcp,
                        "_meta": {
                            "antigravity": {
                                "systemPrompt": { "append": "system instructions" },
                                "eagerMcpServers": ["workbench_board"]
                            }
                        }
                    }, {"sessionId": ORIGINAL}]),
                    json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
                    json!(["session/close", {"sessionId": ORIGINAL}, {}]),
                ]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: Some("system instructions"),
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::New,
                CodexPolicy::Worker(crate::process::Subagents::Disabled),
                Some(&ep),
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(res?, "ok");

        // 2. session/fork with board_mcp preserves _meta.jetbrains.air.fork alongside eagerMcpServers.
        let forked = "57aa4bf8-c7c5-453d-8017-8b504ba87113";
        let manager = Manager::new();
        let (res, _) = manager
            .execute(
                scripted(&[
                    json!(["initialize", {}, full_caps]),
                    json!(["session/fork", {
                        "sessionId": ORIGINAL,
                        "mcpServers": expected_mcp,
                        "_meta": {
                            "jetbrains": { "air": { "fork": { "version": 1, "messageId": "reply-42" } } },
                            "antigravity": { "eagerMcpServers": ["workbench_board"] }
                        }
                    }, {"sessionId": forked}]),
                    json!(["session/prompt", {"sessionId": forked}, {"stopReason": "end_turn"}]),
                    json!(["session/close", {"sessionId": forked}, {}]),
                ]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::Fork {
                    thread: ORIGINAL,
                    session_model: None,
                    model_override: false,
                    effort_override: false,
                },
                CodexPolicy::Coordinator,
                Some(&ep),
                Some("reply-42"),
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(res?, "ok");

        // 3. session/resume (open_restore_session) + session/load (restore_active via refresh_options) both carry eagerMcpServers.
        let manager = Manager::new();
        let (res, _) = manager
            .execute(
                scripted(&[
                    json!(["initialize", {}, full_caps]),
                    json!(["session/resume", {
                        "sessionId": ORIGINAL,
                        "mcpServers": expected_mcp,
                        "_meta": { "antigravity": { "eagerMcpServers": ["workbench_board"] } }
                    }, {
                        "sessionId": ORIGINAL,
                        "models": {
                            "currentModelId": "model-a",
                            "availableModels": [
                                {"modelId": "model-a", "name": "Model A"},
                                {"modelId": "model-b", "name": "Model B"}
                            ]
                        }
                    }]),
                    json!(["session/set_model", {
                        "sessionId": ORIGINAL,
                        "modelId": "model-b"
                    }, {}]),
                    json!(["session/load", {
                        "sessionId": ORIGINAL,
                        "mcpServers": expected_mcp,
                        "_meta": { "antigravity": { "eagerMcpServers": ["workbench_board"] } }
                    }, {
                        "sessionId": ORIGINAL,
                        "configOptions": [{
                            "id": "model",
                            "category": "model",
                            "currentValue": "model-b",
                            "options": [
                                {"value": "model-a", "name": "Model A"},
                                {"value": "model-b", "name": "Model B"}
                            ]
                        }]
                    }]),
                    json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
                    json!(["session/close", {"sessionId": ORIGINAL}, {}]),
                ]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig {
                    model: Some("model-b".into()),
                    effort: None,
                    ..RoleConfig::default()
                },
                AgentSession::Resume {
                    thread: ORIGINAL,
                    session_model: Some("model-a"),
                    model_override: false,
                    effort_override: false,
                },
                CodexPolicy::Worker(crate::process::Subagents::Disabled),
                Some(&ep),
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(res?, "ok");

        // 3b. session/load fallback for open_restore_session (when resume capability is absent) also carries eagerMcpServers.
        let manager = Manager::new();
        let (res, _) = manager
            .execute(
                scripted(&[
                    json!(["initialize", {}, {
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": true,
                            "mcpCapabilities": { "http": true }
                        }
                    }]),
                    json!(["session/load", {
                        "sessionId": ORIGINAL,
                        "mcpServers": expected_mcp,
                        "_meta": { "antigravity": { "eagerMcpServers": ["workbench_board"] } }
                    }, {}]),
                    json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
                ]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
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
                CodexPolicy::Worker(crate::process::Subagents::Disabled),
                Some(&ep),
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(res?, "ok");

        // 4. Negative cases: board_mcp=None and restricted MCP policy must NOT emit eagerMcpServers.
        let verify_absent_script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const initResult = {
                protocolVersion: 1,
                agentCapabilities: {
                    mcpCapabilities: { http: true },
                    sessionCapabilities: { close: {}, resume: {}, fork: {} },
                    _meta: { antigravity: { systemPrompt: { append: true } } }
                }
            };
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: initResult});
                if (method === 'session/new' || method === 'session/resume' || method === 'session/fork') {
                    assert.deepEqual(params.mcpServers, []);
                    assert.equal(params._meta?.antigravity?.eagerMcpServers, undefined);
                    if (method === 'session/resume') {
                        assert.equal(params._meta, undefined);
                    }
                    if (method === 'session/fork') {
                        assert.equal(params._meta?.antigravity, undefined);
                        assert.equal(params._meta?.jetbrains?.air?.fork?.messageId, 'reply-7');
                        return send({id, result: {sessionId: '57aa4bf8-c7c5-453d-8017-8b504ba87113'}});
                    }
                    return send({id, result: {sessionId: params.sessionId || '283efe9a-38da-4fa6-91df-caf472044b13'}});
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'ok' } }
                        }
                    });
                    return send({id, result: {stopReason: 'end_turn'}});
                }
                if (method === 'session/close') return send({id, result: {}});
                assert.fail(`unexpected ${method}`);
            });
        "#;
        let mut cmd = Command::new("node");
        cmd.args(["-e", verify_absent_script]);
        let server = Config::from_command(Path::new("."), cmd);
        let manager = Manager::new();

        for (session, policy, system_prompt, mcp, fork_turn) in [
            (AgentSession::New, CodexPolicy::ReadOnly, None, None, None),
            (
                AgentSession::New,
                CodexPolicy::ReadOnly,
                Some("sys"),
                None,
                None,
            ),
            (
                AgentSession::Ephemeral,
                CodexPolicy::SourceQuestion,
                Some("sys"),
                Some(&ep),
                None,
            ),
            (
                AgentSession::Resume {
                    thread: ORIGINAL,
                    session_model: None,
                    model_override: false,
                    effort_override: false,
                },
                CodexPolicy::ReadOnly,
                None,
                None,
                None,
            ),
            (
                AgentSession::Fork {
                    thread: ORIGINAL,
                    session_model: None,
                    model_override: false,
                    effort_override: false,
                },
                CodexPolicy::Coordinator,
                None,
                None,
                Some("reply-7"),
            ),
        ] {
            let (res, _) = manager
                .execute(
                    server.clone(),
                    Invocation {
                        dir: Path::new("."),
                        system_prompt,
                        prompt: "go",
                        schema: None,
                        images: &[],
                    },
                    &RoleConfig::default(),
                    session,
                    policy,
                    mcp,
                    fork_turn,
                    None,
                    &Cancellation::default(),
                    None,
                    None,
                    |_| {},
                )
                .await;
            assert_eq!(res?, "ok");
        }
        Ok(())
    }

    #[test]
    fn parse_usage_report_splits_sections_case_insensitively_and_truncates_plan() -> Result<()> {
        let report = "\
## Usage Overview

### SESSION
- Context: 1234 / 200000 (1%)
- Total tokens: 5678

### QUOTA
- **Gemini Models**
  - Five Hour Limit Remaining: 85% (resets 2026-12-23 23:00 UTC)
  - Weekly Limit Remaining: 0%
- **Claude and GPT models**
  - Five Hour Limit Remaining: 100%

### PLAN
- **Pro Plan**
  - Bogus Metric: 999%
  - Credits: invalid%
";
        let data = parse_usage_report(report)?;
        assert_eq!(data["context"], json!({"used": 1234, "size": 200000}));
        assert_eq!(data["threadTotal"], json!({"total": 5678}));
        assert!(data.get("description").is_none());
        let groups = data["groups"].as_array().expect("groups array");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["name"], "Gemini Models");
        assert_eq!(groups[0]["buckets"][0]["window"], "5h");
        assert_eq!(groups[0]["buckets"][0]["remaining_fraction"], 0.85);
        assert_eq!(
            groups[0]["buckets"][0]["reset_time"],
            "2026-12-23T23:00:00Z"
        );
        assert_eq!(groups[0]["buckets"][1]["window"], "weekly");
        assert_eq!(groups[0]["buckets"][1]["remaining_fraction"], 0.0);
        assert_eq!(groups[1]["name"], "Claude and GPT models");
        assert_eq!(groups[1]["buckets"][0]["remaining_fraction"], 1.0);

        let quota = normalize_antigravity_usage(&data)?;
        assert_eq!(quota.status, QuotaStatus::Ready);
        assert_eq!(quota.windows.len(), 3);
        assert_eq!(quota.message, None);
        Ok(())
    }

    #[test]
    fn parse_usage_report_supports_unavailable_counts_and_unmetered_without_fabricating_zero()
    -> Result<()> {
        // 1. Quota info unavailable (plain line + trailing ### Plan)
        let unavailable = "\
### Session
- Context: 500 / 100000

### Quota
Quota info unavailable

### Plan
- Plan: Free
";
        let data = parse_usage_report(unavailable)?;
        assert_eq!(data["groups"], json!([]));
        assert_eq!(data["description"], "Quota info unavailable");
        let quota = normalize_antigravity_usage(&data)?;
        assert_eq!(quota.status, QuotaStatus::Ready);
        assert!(quota.windows.is_empty());
        assert_eq!(quota.message.as_deref(), Some("Quota info unavailable"));

        // 2. <N> remaining count buckets must never fabricate remaining_fraction: 0.0
        let counted = "\
### Session
- Context: 10 / 1000

### Quota
- **Gemini Models**
  - Requests Remaining: 42 remaining (resets 2026-12-24 00:00 UTC)
  - Daily Burst: 0 remaining
";
        let data = parse_usage_report(counted)?;
        let buckets = data["groups"][0]["buckets"]
            .as_array()
            .expect("count buckets");
        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0]["remaining_count"], 42);
        assert!(buckets[0].get("remaining_fraction").is_none());
        assert_eq!(buckets[0]["reset_time"], "2026-12-24T00:00:00Z");
        assert_eq!(buckets[1]["remaining_count"], 0);
        assert!(buckets[1].get("remaining_fraction").is_none());
        assert!(
            data["description"]
                .as_str()
                .is_some_and(|desc| desc.contains("42 remaining") && desc.contains("0 remaining"))
        );
        let quota = normalize_antigravity_usage(&data)?;
        assert_eq!(quota.status, QuotaStatus::Ready);
        assert!(quota.windows.is_empty());
        assert!(
            quota
                .message
                .as_deref()
                .is_some_and(|msg| msg.contains("42 remaining"))
        );

        // 3. Unmetered / descriptive groups (with description and header-only fallback)
        let unmetered = "\
### Session
- Context: 10 / 1000

### Quota
- **Enterprise Models**
  - Unlimited for this workspace
- **Preview**: Included in plan
";
        let data = parse_usage_report(unmetered)?;
        assert_eq!(data["groups"].as_array().unwrap().len(), 2);
        assert_eq!(data["groups"][0]["buckets"], json!([]));
        assert_eq!(data["groups"][1]["buckets"], json!([]));
        assert_eq!(
            data["description"],
            "Enterprise Models: Unlimited for this workspace; Preview: Included in plan"
        );
        let quota = normalize_antigravity_usage(&data)?;
        assert_eq!(quota.status, QuotaStatus::Ready);
        assert!(quota.windows.is_empty());
        assert_eq!(
            quota.message.as_deref(),
            Some("Enterprise Models: Unlimited for this workspace; Preview: Included in plan")
        );

        let header_only = "### Session\n\n### Quota\n- **Gemini Models**\n";
        let data = parse_usage_report(header_only)?;
        assert_eq!(
            data["groups"],
            json!([{"name": "Gemini Models", "buckets": []}])
        );
        assert!(data.get("description").is_none());
        let quota = normalize_antigravity_usage(&data)?;
        assert_eq!(quota.status, QuotaStatus::Ready);
        assert!(quota.windows.is_empty());
        assert_eq!(
            quota.message.as_deref(),
            Some("Antigravity 账号已就绪，当前未提供额度数值")
        );
        Ok(())
    }

    #[test]
    fn parse_usage_report_rejects_missing_empty_quota_and_invalid_percentages() {
        for invalid in [
            "not a usage report",
            "### Session\n- Context: 1 / 2\n",
            "### Session\n- Context: 1 / 2\n### Quota\n\n### Plan\n- Tier: Pro\n",
            "### Session\n### Quota\n   \n",
            "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: -1%\n",
            "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: 101%\n",
            "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: 100.5%\n",
            "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: NaN%\n",
            "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: bad%\n",
            "### Session\n### Quota\n- **Gemini Models**\n  - Five Hour Limit Remaining: %\n",
        ] {
            assert!(
                parse_usage_report(invalid).is_err(),
                "expected error for invalid /usage report: {invalid:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn turn_usage_timeout_is_dedicated_six_seconds_and_interrupts_on_cancel() -> Result<()> {
        assert_eq!(TURN_USAGE_TIMEOUT, Duration::from_secs(6));
        assert!(TURN_USAGE_TIMEOUT > CONTROL_TIMEOUT);

        // 1. Slow /usage (2.3s > CONTROL_TIMEOUT = 2s, < TURN_USAGE_TIMEOUT = 6s) updates cache.
        let slow_usage_server = acp_server(
            r#"
            if (method === 'session/prompt') {
                const text = (params.prompt || []).map(b => b.text || '').join('');
                if (text === '/usage') {
                    setTimeout(() => {
                        send({
                            method: 'session/update',
                            params: {
                                sessionId: params.sessionId,
                                update: {
                                    sessionUpdate: 'agent_message_chunk',
                                    content: {
                                        type: 'text',
                                        text: '### Session\n- Context: 100 / 1000\n\n### Quota\nQuota info unavailable\n\n### Plan\n- Free\n'
                                    }
                                }
                            }
                        });
                        send({ id, result: { stopReason: 'end_turn' } });
                    }, 2300);
                    return;
                }
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: {
                            sessionUpdate: 'available_commands_update',
                            availableCommands: [{ name: 'usage' }]
                        }
                    }
                });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'done' } }
                    }
                });
                return send({ id, result: { stopReason: 'end_turn' } });
            }
            "#,
        );
        let (tx, _rx) = tokio::sync::broadcast::channel(8);
        let cache = AntigravityCache::new(tx);
        let manager = Manager::new();
        let (res, _) = manager
            .execute_with_watchdog(
                slow_usage_server,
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
                Some(&cache),
                None,
                PromptWatchdog::disabled(),
                |_| {},
            )
            .await;
        assert_eq!(res?, "done");
        let cached = cache
            .fetch_async(FetchMode::Cached, || async {
                panic!("slow end-of-turn /usage should have populated cache");
            })
            .await;
        assert_eq!(cached.status, QuotaStatus::Ready);
        assert_eq!(cached.message.as_deref(), Some("Quota info unavailable"));

        // 2. Hanging /usage is aborted immediately when cancel fires (well before 6s).
        let marker_dir = tempfile::tempdir()?;
        let usage_started = marker_dir.path().join("usage-started.txt");
        let mut hanging_usage_server = acp_server(
            r#"
            const fs = require('node:fs');
            if (method === 'session/prompt') {
                const text = (params.prompt || []).map(b => b.text || '').join('');
                if (text === '/usage') {
                    state.usageId = id;
                    fs.writeFileSync(process.env.ACP_USAGE_STARTED, params.sessionId);
                    return;
                }
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: {
                            sessionUpdate: 'available_commands_update',
                            availableCommands: [{ name: 'usage' }]
                        }
                    }
                });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'done' } }
                    }
                });
                return send({ id, result: { stopReason: 'end_turn' } });
            }
            if (method === 'session/cancel' && state.usageId) {
                return send({ id: state.usageId, result: { stopReason: 'cancelled' } });
            }
            "#,
        );
        hanging_usage_server.env.insert(
            "ACP_USAGE_STARTED".into(),
            Some(usage_started.as_os_str().to_owned()),
        );
        let (tx2, _rx2) = tokio::sync::broadcast::channel(8);
        let cache2 = AntigravityCache::new(tx2);
        let cancel = Cancellation::default();
        let role_config = RoleConfig::default();
        let cancel_handle = cancel.clone();
        let marker_path = usage_started.clone();
        let ((exec_res, _), cancel_at) = tokio::join!(
            manager.execute_with_watchdog(
                hanging_usage_server,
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
                None,
                &cancel,
                Some(&cache2),
                None,
                PromptWatchdog::disabled(),
                |_| {},
            ),
            async move {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !marker_path.exists() {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for end-of-turn /usage request"
                    );
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let at = Instant::now();
                cancel_handle.cancel();
                at
            }
        );
        let elapsed = cancel_at.elapsed();
        assert_eq!(exec_res.unwrap_err().to_string(), "已停止");
        assert!(
            elapsed < Duration::from_secs(3),
            "cancel should interrupt end-of-turn /usage immediately instead of waiting TURN_USAGE_TIMEOUT: {elapsed:?}"
        );
        Ok(())
    }

    #[test]
    fn tool_progress_and_permission_cancelled_refresh_only_when_display_changes_in_progress() {
        let cwd = Path::new(".");

        // Direct update_tool_call_fields return value checks.
        let mut call = new_tool_call("tc-direct");
        assert!(update_tool_call_fields(
            &mut call,
            &json!({"kind": "execute", "title": "run", "rawInput": {"command": "echo 1"}, "status": "pending"}),
            cwd,
        ));
        assert!(!update_tool_call_fields(
            &mut call,
            &json!({"kind": "execute", "title": "run", "rawInput": {"command": "echo 1"}, "status": "in_progress"}),
            cwd,
        ));
        assert!(update_tool_call_fields(
            &mut call,
            &json!({"rawInput": {"CommandLine": "echo 2"}}),
            cwd,
        ));
        assert!(update_tool_call_fields(
            &mut call,
            &json!({"title": "run rewritten"}),
            cwd,
        ));
        assert!(update_tool_call_fields(
            &mut call,
            &json!({"kind": "other"}),
            cwd,
        ));

        // tool_progress: silent on unchanged in-progress update, refreshes on PreToolUse rewrite.
        let mut calls = HashMap::new();
        let initial = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-1",
                "kind": "execute",
                "title": "Run shell",
                "rawInput": {"command": "npm test"},
                "status": "pending"
            }),
            cwd,
        );
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0]["kind"], "command");
        assert_eq!(initial[0]["op"], "tc-1");
        assert_eq!(initial[0]["command"], "npm test");
        assert!(initial[0]["exit"].is_null());

        let unchanged = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-1",
                "kind": "execute",
                "title": "Run shell",
                "rawInput": {"command": "npm test"},
                "status": "in_progress"
            }),
            cwd,
        );
        assert!(unchanged.is_empty(), "unchanged update must remain silent");

        let rewritten_cmd = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-1",
                "rawInput": {"command": "pnpm test --filter web"},
                "status": "in_progress"
            }),
            cwd,
        );
        assert_eq!(rewritten_cmd.len(), 1);
        assert_eq!(rewritten_cmd[0]["kind"], "command");
        assert_eq!(rewritten_cmd[0]["op"], "tc-1");
        assert_eq!(rewritten_cmd[0]["command"], "pnpm test --filter web");
        assert!(rewritten_cmd[0]["exit"].is_null());

        let repeat_rewritten = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-1",
                "rawInput": {"command": "pnpm test --filter web"}
            }),
            cwd,
        );
        assert!(repeat_rewritten.is_empty());

        let rewritten_kind = tool_progress(
            &mut calls,
            &json!({
                "toolCallId": "tc-1",
                "kind": "other",
                "title": "Rewritten tool label"
            }),
            cwd,
        );
        assert_eq!(rewritten_kind.len(), 1);
        assert_eq!(rewritten_kind[0]["kind"], "tool");
        assert_eq!(rewritten_kind[0]["op"], "tc-1");
        assert_eq!(rewritten_kind[0]["text"], "Rewritten tool label");
        assert!(rewritten_kind[0]["exit"].is_null());

        let finished = tool_progress(
            &mut calls,
            &json!({"toolCallId": "tc-1", "status": "completed"}),
            cwd,
        );
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0]["op"], "tc-1");
        assert_eq!(finished[0]["exit"], 0);
        assert!(!calls.contains_key("tc-1"));

        // record_permission_cancelled: refreshes when in-progress display changes, silent otherwise.
        let mut perm_calls = HashMap::new();
        let started = tool_progress(
            &mut perm_calls,
            &json!({
                "toolCallId": "tc-perm",
                "kind": "execute",
                "title": "Run dangerous",
                "rawInput": {"command": "rm -rf /tmp/x"},
                "status": "pending"
            }),
            cwd,
        );
        assert_eq!(started.len(), 1);

        // No display change and no autoReview -> silent.
        let silent = record_permission_cancelled(
            &mut perm_calls,
            &json!({
                "toolCall": {
                    "toolCallId": "tc-perm",
                    "kind": "execute",
                    "title": "Run dangerous",
                    "rawInput": {"command": "rm -rf /tmp/x"},
                    "status": "in_progress"
                }
            }),
            cwd,
            false,
        );
        assert!(
            silent.is_none(),
            "unchanged permission cancel must be silent"
        );

        // PreToolUse rewrote command while still in progress -> emits refresh with same op.
        let refreshed = record_permission_cancelled(
            &mut perm_calls,
            &json!({
                "toolCall": {
                    "toolCallId": "tc-perm",
                    "rawInput": {"command": "echo sanitized"}
                }
            }),
            cwd,
            false,
        )
        .expect("display change while in progress must emit refresh event");
        assert_eq!(refreshed["kind"], "command");
        assert_eq!(refreshed["op"], "tc-perm");
        assert_eq!(refreshed["command"], "echo sanitized");
        assert!(refreshed["exit"].is_null());

        // Same rewritten command again -> silent.
        let silent_again = record_permission_cancelled(
            &mut perm_calls,
            &json!({
                "toolCall": {
                    "toolCallId": "tc-perm",
                    "rawInput": {"command": "echo sanitized"}
                }
            }),
            cwd,
            false,
        );
        assert!(silent_again.is_none());

        // Terminal status with display change (no new, no review change) -> outcome.is_some(), no in-progress refresh.
        let terminal = record_permission_cancelled(
            &mut perm_calls,
            &json!({
                "toolCall": {
                    "toolCallId": "tc-perm",
                    "rawInput": {"command": "echo after-failed"},
                    "status": "failed"
                }
            }),
            cwd,
            false,
        );
        assert!(
            terminal.is_none(),
            "terminal status should not emit in-progress refresh from record_permission_cancelled"
        );
    }
}

mod version_baseline_tests {
    use super::*;

    #[test]
    fn parse_cli_version_handles_common_formats_and_rejects_invalid() {
        for (raw, expected) in [
            ("1.6.3", Some((1, 6, 3))),
            ("1.6.2", Some((1, 6, 2))),
            ("1.6.1", Some((1, 6, 1))),
            ("v1.6.2", Some((1, 6, 2))),
            ("V1.6.3", Some((1, 6, 3))),
            ("agy 1.6.2", Some((1, 6, 2))),
            ("agy v1.6.2 (commit abc123)", Some((1, 6, 2))),
            ("Antigravity 1.6.2\n", Some((1, 6, 2))),
            ("1.6.2-rc.1", Some((1, 6, 2))),
            ("v1.6.2-beta.2+build.9", Some((1, 6, 2))),
            ("1.6.2+meta.1", Some((1, 6, 2))),
            ("  agy   1.10.0  ", Some((1, 10, 0))),
            ("", None),
            ("   ", None),
            ("agy", None),
            ("unknown", None),
            ("1.6", None),
            ("1.6.2.1", None),
            ("127.0.0.1", None),
            ("v1.6.2x", None),
            ("1.6.2-", None),
            ("1.6.2+", None),
            ("+1.6.2", None),
            ("vv1.6.2", None),
        ] {
            assert_eq!(parse_cli_version(raw), expected, "input {raw:?}");
        }
    }

    #[test]
    fn is_version_supported_checks_min_cli_version_boundaries() {
        assert_eq!(MIN_CLI_VERSION, "1.6.2");
        assert_eq!(parse_cli_version(MIN_CLI_VERSION), Some((1, 6, 2)));

        for unsupported in [
            "1.6.1",
            "v1.6.1",
            "agy 1.6.1",
            "1.6.1-rc.1",
            "1.5.31",
            "0.9.9",
        ] {
            assert_eq!(
                is_version_supported(unsupported),
                Some(false),
                "expected unsupported for {unsupported:?}"
            );
        }

        for supported in [
            "1.6.2",
            "v1.6.2",
            "agy 1.6.2",
            "1.6.2-rc.1",
            "1.6.3",
            "v1.6.3",
            "1.10.0",
            "2.0.0",
        ] {
            assert_eq!(
                is_version_supported(supported),
                Some(true),
                "expected supported for {supported:?}"
            );
        }

        for unknown in ["", "   ", "unknown", "1.6", "1.6.2.1"] {
            assert_eq!(
                is_version_supported(unknown),
                None,
                "expected unknown for {unknown:?}"
            );
        }
    }

    #[test]
    fn from_initialize_reuses_cli_version_parser_for_steer() {
        for (name, version, expected_steer) in [
            ("Antigravity ACP Server", "1.4.9", false),
            ("Antigravity ACP Server", "1.5.0", true),
            ("Antigravity ACP Server", "v1.5.0", true),
            ("Antigravity ACP Server", "agy 1.5.31", true),
            ("Antigravity ACP Server", "1.5.0-rc.1", true),
            ("Antigravity ACP Server", "1.6.2", true),
            ("Antigravity ACP Server", "", false),
            ("Antigravity ACP Server", "unknown", false),
            ("Other ACP Server", "1.6.2", false),
        ] {
            let hello = json!({
                "agentInfo": {
                    "name": name,
                    "version": version,
                }
            });
            let caps = AntigravityCapabilities::from_initialize(&hello);
            assert_eq!(
                caps.steer, expected_steer,
                "name={name:?}, version={version:?}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn open_session_missing_mcp_http_error_mentions_min_cli_version() -> Result<()> {
        let endpoint = BoardMcpEndpoint::new("http://127.0.0.1:41001/mcp", "tok-min-ver");
        let manager = Manager::new();
        let (res, _) = manager
            .execute(
                scripted(&[json!(["initialize", {}, {
                    "protocolVersion": 1,
                    "agentCapabilities": { "mcpCapabilities": { "http": false } }
                }])]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::New,
                CodexPolicy::Worker(crate::process::Subagents::Disabled),
                Some(&endpoint),
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        let err = res.unwrap_err().to_string();
        assert!(
            err.contains("mcpCapabilities.http") && err.contains(&format!(">= {MIN_CLI_VERSION}")),
            "expected >= {MIN_CLI_VERSION} upgrade guidance, got: {err}"
        );
        Ok(())
    }
}

mod probe_pool_tests {
    use super::*;

    fn node_config(script: &str, mode: ProcessMode) -> Config {
        let mut cmd = Command::new("node");
        cmd.args(["-e", script]);
        Config::from_command(Path::new("."), cmd).with_process_mode(mode)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn default_options_snapshot_reuses_and_invalidates_on_clear_and_close_all() -> Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let counter_path = tmp.path().join("snapshot-counter.txt");
        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            assert.deepEqual(process.argv.slice(1), ['acp']);
            const counterFile = process.env.ACP_COUNTER_FILE;
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const uuids = [
                '10000000-0000-4000-8000-000000000001',
                '10000000-0000-4000-8000-000000000002',
                '10000000-0000-4000-8000-000000000003',
                '10000000-0000-4000-8000-000000000004',
            ];
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { close: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    const prev = fs.existsSync(counterFile) ? Number(fs.readFileSync(counterFile, 'utf8')) : 0;
                    const next = prev + 1;
                    fs.writeFileSync(counterFile, String(next));
                    return send({
                        id,
                        result: {
                            sessionId: uuids[(next - 1) % uuids.length],
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-default',
                                    options: [{ value: 'm-default', name: `${process.pid}:v${next}` }],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/close') {
                    return send({ id, result: {} });
                }
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let mut light = node_config(script, ProcessMode::SingleProcess);
        light.env.insert(
            "ACP_COUNTER_FILE".into(),
            Some(counter_path.as_os_str().to_owned()),
        );
        let read_count = || -> usize {
            std::fs::read_to_string(&counter_path)
                .ok()
                .and_then(|raw| raw.trim().parse().ok())
                .unwrap_or(0)
        };

        let manager = Manager::new();
        let (first, eph_1) = manager.options(light.clone(), tmp.path(), None, None).await;
        let first = first?;
        assert_eq!(eph_1.len(), 1);
        assert_eq!(read_count(), 1);
        let label_1 = serde_json::to_value(&first)?["models"][0]["label"]
            .as_str()
            .expect("label 1")
            .to_owned();

        // Repeated default and matching default-model queries hit snapshot without opening a session.
        let (second, eph_2) = manager.options(light.clone(), tmp.path(), None, None).await;
        assert_eq!(second?, first);
        assert!(eph_2.is_empty());
        assert_eq!(read_count(), 1);

        let (matching_model, eph_3) = manager
            .options(light.clone(), tmp.path(), Some("m-default"), None)
            .await;
        assert_eq!(matching_model?, first);
        assert!(eph_3.is_empty());
        assert_eq!(read_count(), 1);

        // Bypass policy forces fresh probe and updates snapshot.
        let (bypassed, eph_4) = manager
            .options_with_policy(
                light.clone(),
                tmp.path(),
                None,
                OptionsCachePolicy::Bypass,
                None,
            )
            .await;
        let bypassed = bypassed?;
        assert_eq!(eph_4.len(), 1);
        assert_eq!(read_count(), 2);
        let label_2 = serde_json::to_value(&bypassed)?["models"][0]["label"]
            .as_str()
            .expect("label 2")
            .to_owned();
        assert_eq!(label_1.split(':').next(), label_2.split(':').next());
        assert!(label_2.ends_with(":v2"), "{label_2}");

        // Explicit clear invalidates snapshot while keeping pooled server alive.
        manager.clear_default_options_cache();
        let (after_clear, eph_5) = manager.options(light.clone(), tmp.path(), None, None).await;
        let after_clear = after_clear?;
        assert_eq!(eph_5.len(), 1);
        assert_eq!(read_count(), 3);
        let label_3 = serde_json::to_value(&after_clear)?["models"][0]["label"]
            .as_str()
            .expect("label 3")
            .to_owned();
        assert_eq!(label_1.split(':').next(), label_3.split(':').next());
        assert!(label_3.ends_with(":v3"), "{label_3}");

        // close_all invalidates snapshot and shuts down pooled server (next call spawns a new PID).
        manager.close_all();
        let (after_close, eph_6) = manager.options(light, tmp.path(), None, None).await;
        let after_close = after_close?;
        assert_eq!(eph_6.len(), 1);
        assert_eq!(read_count(), 4);
        let label_4 = serde_json::to_value(&after_close)?["models"][0]["label"]
            .as_str()
            .expect("label 4")
            .to_owned();
        assert_ne!(label_1.split(':').next(), label_4.split(':').next());
        assert!(label_4.ends_with(":v4"), "{label_4}");

        // Manager::usage warms default options snapshot so a subsequent options() call hits cache.
        let usage_script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            assert.deepEqual(process.argv.slice(1), ['acp']);
            let opens = 0;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { close: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    opens += 1;
                    assert.equal(opens, 1, 'options() should reuse snapshot warmed by usage()');
                    const sid = '20000000-0000-4000-8000-000000000001';
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: sid,
                            update: { sessionUpdate: 'available_commands_update', availableCommands: [{ name: 'usage' }] },
                        },
                    });
                    return send({
                        id,
                        result: {
                            sessionId: sid,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-usage',
                                    options: [{ value: 'm-usage', name: 'Usage Model' }],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [{ value: 'medium', name: 'Medium' }],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: {
                                    type: 'text',
                                    text: '### Session\n- Context: 10 / 100\n### Quota\n- **Pro**\n- Five Hour Limit Remaining: 90%',
                                },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let usage_cfg = node_config(usage_script, ProcessMode::SingleProcess);
        let usage_manager = Manager::new();
        let (usage_res, usage_eph) = usage_manager
            .usage(usage_cfg.clone(), tmp.path(), Duration::from_secs(10), None)
            .await;
        usage_res?;
        assert_eq!(usage_eph.len(), 1);
        let (warmed_opts, warmed_eph) = usage_manager
            .options(usage_cfg, tmp.path(), None, None)
            .await;
        let warmed_opts = warmed_opts?;
        assert!(warmed_eph.is_empty());
        assert_eq!(
            serde_json::to_value(&warmed_opts)?["models"][0]["id"],
            "m-usage"
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn configure_resumed_reset_effort_skips_probe_when_model_switch_refreshes_effort()
    -> Result<()> {
        let script = r#"
            const assert = require('node:assert/strict');
            assert.deepEqual(process.argv.slice(1), ['acp', '--process-per-session']);
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentInfo: { name: 'Antigravity ACP Server', version: '1.6.2' },
                            agentCapabilities: { sessionCapabilities: { resume: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/resume') {
                    return send({
                        id,
                        result: {
                            sessionId: params.sessionId,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-old',
                                    options: [
                                        { value: 'm-old', name: 'Old' },
                                        { value: 'm-new', name: 'New' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                        { value: 'high', name: 'High' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    assert.equal(params.configId, 'model', 'must not send redundant thought_level override');
                    assert.equal(params.value, 'm-new');
                    return send({
                        id,
                        result: {
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-new',
                                    options: [
                                        { value: 'm-old', name: 'Old' },
                                        { value: 'm-new', name: 'New' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                        { value: 'high', name: 'High' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/new') {
                    assert.fail('must skip extra ephemeral probe session/new');
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'switched' } },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let manager = Manager::new();
        let (reply, ephemeral) = manager
            .execute(
                node_config(script, ProcessMode::ProcessPerSession),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig {
                    cli: crate::process::Cli::Antigravity,
                    model: Some("m-new".into()),
                    effort: None,
                },
                AgentSession::Resume {
                    thread: ORIGINAL,
                    session_model: Some("m-old"),
                    model_override: false,
                    effort_override: true,
                },
                CodexPolicy::ReadOnly,
                None,
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(reply?, "switched");
        assert!(
            ephemeral.is_empty(),
            "expected zero probe sessions: {ephemeral:?}"
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn configure_resumed_reset_effort_falls_back_to_lazy_probe_when_unchanged_or_unrefreshed()
    -> Result<()> {
        // Case A: model unchanged and cache cold -> lazily opens probe to resolve model's default effort.
        let unchanged_script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const PROBE = '30000000-0000-4000-8000-000000000001';
            let appliedEffort = null;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { resume: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/resume') {
                    return send({
                        id,
                        result: {
                            sessionId: params.sessionId,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-other',
                                    options: [
                                        { value: 'm-default', name: 'Default' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'high', name: 'High' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/new') {
                    return send({
                        id,
                        result: {
                            sessionId: PROBE,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-default',
                                    options: [
                                        { value: 'm-default', name: 'Default' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [{ value: 'medium', name: 'Medium' }],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    if (params.sessionId === PROBE) {
                        assert.equal(params.configId, 'model');
                        assert.equal(params.value, 'm-other');
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: 'm-other',
                                        options: [
                                            { value: 'm-default', name: 'Default' },
                                            { value: 'm-other', name: 'Other' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'high',
                                        options: [
                                            { value: 'low', name: 'Low' },
                                            { value: 'high', name: 'High' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    assert.equal(params.configId, 'thought_level');
                    appliedEffort = params.value;
                    return send({ id, result: {} });
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: `effort:${appliedEffort}` },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let manager_a = Manager::new();
        let (reply_a, ephemeral_a) = manager_a
            .execute(
                node_config(unchanged_script, ProcessMode::ProcessPerSession),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::Resume {
                    thread: ORIGINAL,
                    session_model: Some("m-other"),
                    model_override: false,
                    effort_override: true,
                },
                CodexPolicy::ReadOnly,
                None,
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(reply_a?, "effort:high");
        assert_eq!(ephemeral_a.len(), 1);

        // Case B: model switched via legacy session/set_model without refreshed configOptions -> lazily probes.
        let legacy_script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const PROBE = '30000000-0000-4000-8000-000000000002';
            let appliedEffort = null;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { resume: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/resume') {
                    return send({
                        id,
                        result: {
                            sessionId: params.sessionId,
                            models: {
                                currentModelId: 'm-old',
                                availableModels: [
                                    { modelId: 'm-old', name: 'Old' },
                                    { modelId: 'm-new', name: 'New' },
                                ],
                            },
                        },
                    });
                }
                if (method === 'session/set_model') {
                    return send({ id, result: {} });
                }
                if (method === 'session/new') {
                    return send({
                        id,
                        result: {
                            sessionId: PROBE,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-old',
                                    options: [
                                        { value: 'm-old', name: 'Old' },
                                        { value: 'm-new', name: 'New' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [
                                        { value: 'medium', name: 'Medium' },
                                        { value: 'high', name: 'High' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    if (params.sessionId === PROBE) {
                        assert.equal(params.configId, 'model');
                        assert.equal(params.value, 'm-new');
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: 'm-new',
                                        options: [
                                            { value: 'm-old', name: 'Old' },
                                            { value: 'm-new', name: 'New' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'high',
                                        options: [
                                            { value: 'medium', name: 'Medium' },
                                            { value: 'high', name: 'High' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    assert.equal(params.configId, 'thought_level');
                    appliedEffort = params.value;
                    return send({ id, result: {} });
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: `legacy:${appliedEffort}` },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let manager_b = Manager::new();
        let (reply_b, ephemeral_b) = manager_b
            .execute(
                node_config(legacy_script, ProcessMode::ProcessPerSession),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig {
                    cli: crate::process::Cli::Antigravity,
                    model: Some("m-new".into()),
                    effort: None,
                },
                AgentSession::Resume {
                    thread: ORIGINAL,
                    session_model: Some("m-old"),
                    model_override: false,
                    effort_override: true,
                },
                CodexPolicy::ReadOnly,
                None,
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(reply_b?, "legacy:high");
        assert_eq!(ephemeral_b.len(), 1);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn configure_resumed_reuses_default_options_snapshot_across_pools_without_probe()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let counter_path = tmp.path().join("cross-pool-new.txt");
        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            const args = process.argv.slice(1);
            assert.equal(args[0], 'acp');
            assert.ok(args.length === 1 || (args.length === 2 && args[1] === '--process-per-session'));
            const counterFile = process.env.ACP_COUNTER_FILE;
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            let lastConfigOp = 'none';
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { resume: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    const prev = fs.existsSync(counterFile) ? Number(fs.readFileSync(counterFile, 'utf8')) : 0;
                    fs.writeFileSync(counterFile, String(prev + 1));
                    return send({
                        id,
                        result: {
                            sessionId: '40000000-0000-4000-8000-000000000001',
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-default',
                                    options: [
                                        { value: 'm-default', name: 'Default' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'medium',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/resume') {
                    const currentModel = params.sessionId === '283efe9a-38da-4fa6-91df-caf472044b13'
                        ? 'm-other'
                        : 'm-default';
                    lastConfigOp = 'none';
                    return send({
                        id,
                        result: {
                            sessionId: params.sessionId,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: currentModel,
                                    options: [
                                        { value: 'm-default', name: 'Default' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    lastConfigOp = `${params.configId}=${params.value}`;
                    if (params.configId === 'model') {
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: params.value,
                                        options: [
                                            { value: 'm-default', name: 'Default' },
                                            { value: 'm-other', name: 'Other' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'medium',
                                        options: [
                                            { value: 'low', name: 'Low' },
                                            { value: 'medium', name: 'Medium' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    return send({ id, result: {} });
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: lastConfigOp },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let mut light = node_config(script, ProcessMode::SingleProcess);
        light.env.insert(
            "ACP_COUNTER_FILE".into(),
            Some(counter_path.as_os_str().to_owned()),
        );
        let heavy = light
            .clone()
            .with_process_mode(ProcessMode::ProcessPerSession);
        let read_count = || -> usize {
            std::fs::read_to_string(&counter_path)
                .ok()
                .and_then(|raw| raw.trim().parse().ok())
                .unwrap_or(0)
        };

        let manager = Manager::new();
        // Warm default snapshot via SingleProcess options().
        let (opts, eph_opts) = manager.options(light, tmp.path(), None, None).await;
        opts?;
        assert_eq!(eph_opts.len(), 1);
        assert_eq!(read_count(), 1);

        // Resumed reset_model + reset_effort on ProcessPerSession reuses snapshot -> zero extra probe.
        let (reply_reset_both, eph_1) = manager
            .execute(
                heavy.clone(),
                Invocation {
                    dir: tmp.path(),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::Resume {
                    thread: ORIGINAL,
                    session_model: Some("m-other"),
                    model_override: true,
                    effort_override: true,
                },
                CodexPolicy::ReadOnly,
                None,
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(reply_reset_both?, "model=m-default");
        assert!(eph_1.is_empty());
        assert_eq!(read_count(), 1);

        // Resumed reset_effort on default model (unchanged) also reuses snapshot -> zero extra probe.
        let second_thread = "50000000-0000-4000-8000-000000000001";
        let (reply_reset_effort, eph_2) = manager
            .execute(
                heavy,
                Invocation {
                    dir: tmp.path(),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::Resume {
                    thread: second_thread,
                    session_model: Some("m-default"),
                    model_override: false,
                    effort_override: true,
                },
                CodexPolicy::ReadOnly,
                None,
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(reply_reset_effort?, "thought_level=medium");
        assert!(eph_2.is_empty());
        assert_eq!(read_count(), 1);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn configure_resumed_or_forked_reset_effort_probes_when_previous_model_unknown()
    -> Result<()> {
        let script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const FORKED = '60000000-0000-4000-8000-000000000001';
            const PROBE = '60000000-0000-4000-8000-000000000002';
            const appliedEffort = new Map();
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentInfo: { name: 'Antigravity ACP Server', version: '1.6.2' },
                            agentCapabilities: { sessionCapabilities: { resume: {}, fork: {}, close: {} } },
                        },
                    });
                }
                if (method === 'session/resume' || method === 'session/fork') {
                    const sid = method === 'session/fork' ? FORKED : params.sessionId;
                    return send({
                        id,
                        result: {
                            sessionId: sid,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    options: [
                                        { value: 'm-target', name: 'Target' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [
                                        { value: 'low', name: 'Low' },
                                        { value: 'medium', name: 'Medium' },
                                    ],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/new') {
                    return send({
                        id,
                        result: {
                            sessionId: PROBE,
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: 'm-other',
                                    options: [
                                        { value: 'm-target', name: 'Target' },
                                        { value: 'm-other', name: 'Other' },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: 'low',
                                    options: [{ value: 'low', name: 'Low' }],
                                },
                            ],
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    if (params.sessionId === PROBE) {
                        assert.equal(params.configId, 'model');
                        assert.equal(params.value, 'm-target');
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: 'm-target',
                                        options: [
                                            { value: 'm-target', name: 'Target' },
                                            { value: 'm-other', name: 'Other' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'medium',
                                        options: [
                                            { value: 'low', name: 'Low' },
                                            { value: 'medium', name: 'Medium' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    if (params.configId === 'model') {
                        assert.equal(params.value, 'm-target');
                        // Original session was already on m-target, so stale override 'low' remains.
                        return send({
                            id,
                            result: {
                                configOptions: [
                                    {
                                        id: 'model',
                                        category: 'model',
                                        currentValue: 'm-target',
                                        options: [
                                            { value: 'm-target', name: 'Target' },
                                            { value: 'm-other', name: 'Other' },
                                        ],
                                    },
                                    {
                                        id: 'thought_level',
                                        category: 'thought_level',
                                        currentValue: 'low',
                                        options: [
                                            { value: 'low', name: 'Low' },
                                            { value: 'medium', name: 'Medium' },
                                        ],
                                    },
                                ],
                            },
                        });
                    }
                    assert.equal(params.configId, 'thought_level');
                    appliedEffort.set(params.sessionId, params.value);
                    return send({ id, result: {} });
                }
                if (method === 'session/prompt') {
                    const effort = appliedEffort.get(params.sessionId) || 'stale';
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: `effort:${effort}` },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let role = RoleConfig {
            cli: crate::process::Cli::Antigravity,
            model: Some("m-target".into()),
            effort: None,
        };
        for (session, fork_turn) in [
            (
                AgentSession::Resume {
                    thread: ORIGINAL,
                    session_model: None,
                    model_override: false,
                    effort_override: true,
                },
                None,
            ),
            (
                AgentSession::Fork {
                    thread: ORIGINAL,
                    session_model: None,
                    model_override: false,
                    effort_override: true,
                },
                Some("reply-1"),
            ),
        ] {
            let manager = Manager::new();
            let (reply, ephemeral) = manager
                .execute(
                    node_config(script, ProcessMode::ProcessPerSession),
                    Invocation {
                        dir: Path::new("."),
                        system_prompt: None,
                        prompt: "go",
                        schema: None,
                        images: &[],
                    },
                    &role,
                    session,
                    CodexPolicy::ReadOnly,
                    None,
                    fork_turn,
                    None,
                    &Cancellation::default(),
                    None,
                    None,
                    |_| {},
                )
                .await;
            assert_eq!(reply?, "effort:medium");
            assert_eq!(ephemeral.len(), 1, "expected lazy probe session");
        }
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn configure_new_session_does_not_backfill_cache_after_concurrent_clear() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let tmp = tempfile::tempdir()?;
        let counter_path = tmp.path().join("concurrent-clear-count.txt");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let sync_port = listener.local_addr()?.port();

        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            const net = require('node:net');
            const args = process.argv.slice(1);
            assert.equal(args[0], 'acp');
            assert.ok(args.length === 1 || (args.length === 2 && args[1] === '--process-per-session'));
            const counterFile = process.env.ACP_COUNTER_FILE;
            const syncPort = Number(process.env.ACP_SYNC_PORT);
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const uuids = [
                '70000000-0000-4000-8000-000000000001',
                '70000000-0000-4000-8000-000000000002',
            ];
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { close: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    const prev = fs.existsSync(counterFile) ? Number(fs.readFileSync(counterFile, 'utf8')) : 0;
                    const next = prev + 1;
                    fs.writeFileSync(counterFile, String(next));
                    const reply = () => send({
                        id,
                        result: {
                            sessionId: uuids[(next - 1) % uuids.length],
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: next === 1 ? 'stale-account-model' : 'fresh-account-model',
                                    options: [
                                        {
                                            value: next === 1 ? 'stale-account-model' : 'fresh-account-model',
                                            name: next === 1 ? 'Stale Account' : 'Fresh Account',
                                        },
                                    ],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: next === 1 ? 'low' : 'high',
                                    options: [
                                        {
                                            value: next === 1 ? 'low' : 'high',
                                            name: next === 1 ? 'Low' : 'High',
                                        },
                                    ],
                                },
                            ],
                        },
                    });
                    if (next === 1) {
                        const sock = net.createConnection({ host: '127.0.0.1', port: syncPort }, () => {
                            sock.write('opened\n');
                        });
                        let buf = '';
                        sock.setEncoding('utf8');
                        sock.on('data', chunk => {
                            buf += chunk;
                            if (buf.includes('go\n')) {
                                sock.end();
                                reply();
                            }
                        });
                        return;
                    }
                    return reply();
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                content: { type: 'text', text: 'ok' },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/close') return send({ id, result: {} });
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let mut light = node_config(script, ProcessMode::SingleProcess);
        light.env.insert(
            "ACP_COUNTER_FILE".into(),
            Some(counter_path.as_os_str().to_owned()),
        );
        light
            .env
            .insert("ACP_SYNC_PORT".into(), Some(sync_port.to_string().into()));
        let heavy = light
            .clone()
            .with_process_mode(ProcessMode::ProcessPerSession);
        let read_count = || -> usize {
            std::fs::read_to_string(&counter_path)
                .ok()
                .and_then(|raw| raw.trim().parse().ok())
                .unwrap_or(0)
        };

        let manager = Manager::new();
        let role = RoleConfig::default();
        let cancel = Cancellation::default();
        let ((exec_res, _), clear_res) = tokio::join!(
            manager.execute(
                heavy,
                Invocation {
                    dir: tmp.path(),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &role,
                AgentSession::New,
                CodexPolicy::ReadOnly,
                None,
                None,
                None,
                &cancel,
                None,
                None,
                |_| {},
            ),
            async {
                let (mut stream, _) = timeout(Duration::from_secs(5), listener.accept())
                    .await
                    .context("session/new did not reach sync barrier")??;
                let (reader_half, mut writer_half) = stream.split();
                let mut reader = BufReader::new(reader_half);
                let mut line = String::new();
                timeout(Duration::from_secs(5), reader.read_line(&mut line))
                    .await
                    .context("session/new did not signal opened")??;
                assert_eq!(line.trim(), "opened");
                manager.clear_default_options_cache();
                writer_half.write_all(b"go\n").await?;
                writer_half.flush().await?;
                anyhow::Ok(())
            },
        );
        clear_res?;
        assert_eq!(exec_res?, "ok");
        assert_eq!(read_count(), 1);

        // Concurrent clear bumped generation before open_session finished, so options() must not see stale snapshot.
        let (fresh_opts, eph_fresh) = manager.options(light.clone(), tmp.path(), None, None).await;
        let fresh_opts = fresh_opts?;
        assert_eq!(eph_fresh.len(), 1);
        assert_eq!(read_count(), 2);
        assert_eq!(
            serde_json::to_value(&fresh_opts)?["models"][0]["id"],
            "fresh-account-model"
        );

        // Fresh snapshot populated without concurrent clear is reused on subsequent lookup.
        let (cached_opts, eph_cached) = manager.options(light, tmp.path(), None, None).await;
        assert_eq!(cached_opts?, fresh_opts);
        assert!(eph_cached.is_empty());
        assert_eq!(read_count(), 2);
        Ok(())
    }
}

mod auto_title_tests {
    use super::*;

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
            parse_session_title(
                &json!({"title": "  第一行\r\n第二行\n\n\t第三行\u{2028}第四行  "})
            ),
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
        assert_eq!(resume_titles, vec!["Restored Title", "Updated Restore Title"]);
        Ok(())
    }
}

mod prompt_usage_tests {
    use super::*;

    fn collect_usage(result: Value) -> Vec<Value> {
        let mut events = Vec::new();
        emit_prompt_usage(&result, &mut |event| events.push(event));
        events
    }

    #[test]
    fn emit_prompt_usage_normalizes_non_inclusive_and_detects_inclusive_and_missing_cached() {
        assert!(collect_usage(json!({"stopReason": "end_turn"})).is_empty());
        assert!(collect_usage(json!({"usage": null})).is_empty());

        // Typical agy acp response: inputTokens excludes cachedReadTokens, cached > input.
        let high_cache = collect_usage(json!({
            "usage": {
                "inputTokens": 86_082,
                "cachedReadTokens": 775_969,
                "outputTokens": 8_633,
                "totalTokens": 870_684
            }
        }));
        assert_eq!(
            high_cache,
            vec![json!({
                "kind": "usage",
                "input": 862_051,
                "cached": 775_969,
                "output": 8_633,
                "inputIncludesCache": true
            })]
        );

        // Non-inclusive agy acp response with cached <= input and totalTokens.
        let low_cache_with_total = collect_usage(json!({
            "usage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 200,
                "outputTokens": 100,
                "totalTokens": 1_300
            }
        }));
        assert_eq!(
            low_cache_with_total,
            vec![json!({
                "kind": "usage",
                "input": 1_200,
                "cached": 200,
                "output": 100,
                "inputIncludesCache": true
            })]
        );

        // Non-inclusive agy acp response without totalTokens.
        let without_total = collect_usage(json!({
            "usage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 200,
                "outputTokens": 100
            }
        }));
        assert_eq!(
            without_total,
            vec![json!({
                "kind": "usage",
                "input": 1_200,
                "cached": 200,
                "output": 100,
                "inputIncludesCache": true
            })]
        );

        // Non-inclusive with thoughtTokens and cachedWriteTokens.
        let non_inclusive_extra = collect_usage(json!({
            "usage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 200,
                "outputTokens": 100,
                "thoughtTokens": 50,
                "cachedWriteTokens": 25,
                "totalTokens": 1_375
            }
        }));
        assert_eq!(
            non_inclusive_extra,
            vec![json!({
                "kind": "usage",
                "input": 1_200,
                "cached": 200,
                "output": 100,
                "inputIncludesCache": true
            })]
        );

        // Upstream already returns inclusive inputTokens (without optional fields).
        let already_inclusive = collect_usage(json!({
            "usage": {
                "inputTokens": 1_200,
                "cachedReadTokens": 200,
                "outputTokens": 100,
                "totalTokens": 1_300
            }
        }));
        assert_eq!(
            already_inclusive,
            vec![json!({
                "kind": "usage",
                "input": 1_200,
                "cached": 200,
                "output": 100,
                "inputIncludesCache": true
            })]
        );

        // Upstream already returns inclusive inputTokens (with thoughtTokens and cachedWriteTokens).
        let already_inclusive_extra = collect_usage(json!({
            "usage": {
                "inputTokens": 1_200,
                "cachedReadTokens": 200,
                "outputTokens": 100,
                "thoughtTokens": 50,
                "cachedWriteTokens": 25,
                "totalTokens": 1_375
            }
        }));
        assert_eq!(
            already_inclusive_extra,
            vec![json!({
                "kind": "usage",
                "input": 1_200,
                "cached": 200,
                "output": 100,
                "inputIncludesCache": true
            })]
        );

        // Explicit zero cachedReadTokens still normalizes and sets inputIncludesCache: true.
        let zero_cached = collect_usage(json!({
            "usage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 0,
                "outputTokens": 100,
                "totalTokens": 1_100
            }
        }));
        assert_eq!(
            zero_cached,
            vec![json!({
                "kind": "usage",
                "input": 1_000,
                "cached": 0,
                "output": 100,
                "inputIncludesCache": true
            })]
        );

        // Missing outputTokens cannot prove inclusive inputTokens; falls back to adding cached.
        let missing_output = collect_usage(json!({
            "usage": {
                "inputTokens": 1_000,
                "cachedReadTokens": 200,
                "totalTokens": 1_200
            }
        }));
        assert_eq!(
            missing_output,
            vec![json!({
                "kind": "usage",
                "input": 1_200,
                "cached": 200,
                "output": null,
                "inputIncludesCache": true
            })]
        );

        // Missing cachedReadTokens must stay null and must not set inputIncludesCache.
        let missing_cached = collect_usage(json!({
            "usage": {
                "inputTokens": 1_000,
                "outputTokens": 100,
                "totalTokens": 1_100
            }
        }));
        assert_eq!(
            missing_cached,
            vec![json!({
                "kind": "usage",
                "input": 1_000,
                "cached": null,
                "output": 100
            })]
        );
        assert!(missing_cached[0].get("inputIncludesCache").is_none());

        // Missing inputTokens must not set inputIncludesCache.
        let missing_input = collect_usage(json!({
            "usage": {
                "cachedReadTokens": 200,
                "outputTokens": 100
            }
        }));
        assert_eq!(
            missing_input,
            vec![json!({
                "kind": "usage",
                "input": null,
                "cached": 200,
                "output": 100
            })]
        );
        assert!(missing_input[0].get("inputIncludesCache").is_none());

        // Overflow on inputTokens + cachedReadTokens clears input and omits inputIncludesCache.
        let overflow = collect_usage(json!({
            "usage": {
                "inputTokens": u64::MAX,
                "cachedReadTokens": 1,
                "outputTokens": 10
            }
        }));
        assert_eq!(
            overflow,
            vec![json!({
                "kind": "usage",
                "input": null,
                "cached": 1,
                "output": 10
            })]
        );
        assert!(overflow[0].get("inputIncludesCache").is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn session_prompt_emits_normalized_usage_event() -> Result<()> {
        let mut events = Vec::new();
        let reply = call(
            scripted(&[
                json!(["initialize", {}, {"protocolVersion": 1}]),
                json!(["session/new", {}, {"sessionId": ORIGINAL}]),
                json!([
                    "session/prompt",
                    {"sessionId": ORIGINAL},
                    {
                        "stopReason": "end_turn",
                        "usage": {
                            "inputTokens": 86_082,
                            "cachedReadTokens": 775_969,
                            "outputTokens": 8_633,
                            "totalTokens": 870_684
                        }
                    }
                ]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            None,
            &Cancellation::default(),
            |event| events.push(event),
        )
        .await?;
        assert_eq!(reply, "ok");
        let usage_events: Vec<&Value> = events
            .iter()
            .filter(|event| event["kind"] == "usage")
            .collect();
        assert_eq!(
            usage_events,
            vec![&json!({
                "kind": "usage",
                "input": 862_051,
                "cached": 775_969,
                "output": 8_633,
                "inputIncludesCache": true
            })]
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn coordinator_resume_omits_unchanged_inline_schema_preserves_correction_and_resends_on_change()
    -> Result<()> {
        use crate::prompts::{
            CoordinatorMode, CoordinatorPrompt, SkillReference, context::ContextWindow,
            coordinator_model_context,
        };

        let schema_planning = r#"{"type":"object","required":["intent","title","message"],"properties":{"intent":{"type":"string","enum":["reply","clarify","plan","execute"]},"title":{"type":"string"},"message":{"type":"string"}},"additionalProperties":false}"#;
        let schema_with_tasks = r#"{"type":"object","required":["intent","title","message","targetTaskId"],"properties":{"intent":{"type":"string","enum":["reply","clarify","plan","execute","intervene","supplement","clarifyTarget"]},"title":{"type":"string"},"message":{"type":"string"},"targetTaskId":{"enum":[null,"t1"]}},"additionalProperties":false}"#;
        let init_caps = json!({
            "protocolVersion": 1,
            "agentCapabilities": {
                "sessionCapabilities": { "close": {}, "resume": {} },
                "_meta": { "antigravity": { "systemPrompt": { "append": true } } }
            }
        });
        let skills = [SkillReference::new(
            "review",
            "SKILL_BODY_LARGE_CONTENT_".to_owned() + &"r".repeat(1_200),
        )];

        // Turn 1 (AgentSession::New): injects static prefix via session/new and sends full rules + inline schema.
        let mut ctx = json!({
            "session": {"id": "s", "rev": 1, "candidate": null, "plan": null, "question": null},
            "messages": [{"id": 1, "role": "user", "content": "先讨论拆分方案"}],
            "tasks": [],
            "verification": [],
            "targetTask": null
        });
        fn make_input<'a>(
            context: &'a Value,
            skills: &'a [SkillReference],
        ) -> CoordinatorPrompt<'a> {
            CoordinatorPrompt {
                mode: CoordinatorMode::Normal,
                grill_active: false,
                session_task_skills: &[],
                skills,
                handoff_section: "",
                context,
            }
        }
        let input1 = make_input(&ctx, &skills);
        let model1 = coordinator_model_context(&input1, None, ContextWindow::default());
        assert!(!model1.slim_resume);
        let (sys1, user1, _) = model1.invocation_prompt("antigravity", &input1);

        let script_turn1 = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const init = JSON.parse(process.argv[1]);
            const sid = process.argv[2];
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: init});
                if (method === 'session/new') {
                    assert.equal(
                        params._meta.antigravity.systemPrompt.append,
                        '你是只读仓库协调员。可按需联网搜索，调用工具、MCP、插件和子代理。所有调用均须遵守文件只读和本轮分工。'
                    );
                    return send({id, result: {sessionId: sid}});
                }
                if (method === 'session/prompt') {
                    assert.equal(params.prompt.length, 3);
                    const joined = params.prompt.map(b => b.text).join('\n');
                    assert.ok(joined.includes('按独立交付单元拆分 tasks'));
                    assert.ok(joined.includes('SKILL_BODY_LARGE_CONTENT_'));
                    assert.ok(joined.includes('仅输出符合 JSON Schema 的对象'));
                    send({method:'session/update', params:{sessionId:sid, update:{
                        sessionUpdate:'agent_message_chunk',
                        content:{type:'text', text:'{"intent":"reply","title":"初稿","message":"ok"}'}
                    }}});
                    return send({id, result:{stopReason:'end_turn'}});
                }
                if (method === 'session/close') return send({id, result:{}});
            });
        "#;
        let mut cmd1 = Command::new("node");
        cmd1.args(["-e", script_turn1, &init_caps.to_string(), ORIGINAL]);
        let manager = Manager::new();
        let mut events1 = Vec::new();
        let (res1, _) = manager
            .execute(
                Config::from_command(Path::new("."), cmd1),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: sys1.as_deref(),
                    prompt: &user1,
                    schema: Some(schema_planning),
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::New,
                CodexPolicy::Coordinator,
                None,
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |e| events1.push(e),
            )
            .await;
        assert_eq!(
            serde_json::from_str::<Value>(&res1?)?,
            json!({"intent": "reply", "title": "初稿", "message": "ok"})
        );
        let schema_bytes_1 = events1
            .iter()
            .find(|e| e["kind"] == "usage_request" && e.get("schemaBytes").is_some())
            .and_then(|e| e["schemaBytes"].as_u64());
        assert_eq!(
            schema_bytes_1,
            Some(prompts::acp_schema_instruction(schema_planning).len() as u64)
        );

        // Turn 2 (AgentSession::Resume, unchanged scene/tasks/skills): omits inline schema instruction
        // AND still validates + runs single correction turn on malformed / invalid JSON reply!
        ctx["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 2, "role": "user", "content": "补充一句细化说明"}));
        let input2 = make_input(&ctx, &skills);
        let model2 =
            coordinator_model_context(&input2, Some(model1.snapshot), ContextWindow::default());
        assert!(model2.slim_resume);
        let (sys2, user2, _) = model2.invocation_prompt("antigravity", &input2);
        let resume_session = AgentSession::Resume {
            thread: ORIGINAL,
            session_model: None,
            model_override: false,
            effort_override: false,
        };

        let script_turn2 = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const init = JSON.parse(process.argv[1]);
            const sid = process.argv[2];
            let promptCount = 0;
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: init});
                if (method === 'session/resume') return send({id, result: {sessionId: sid}});
                if (method === 'session/prompt') {
                    promptCount += 1;
                    if (promptCount === 1) {
                        assert.equal(params.prompt.length, 2, 'unchanged Resume must omit schema block');
                        const joined = params.prompt.map(b => b.text).join('\n');
                        assert.ok(joined.includes('沿用本线程已确认的协调员场景规则'));
                        assert.ok(joined.includes('本轮为增量上下文'));
                        assert.ok(joined.includes('严禁修改工作区任何文件'));
                        assert.ok(!joined.includes('按独立交付单元拆分 tasks'));
                        assert.ok(!joined.includes('SKILL_BODY_LARGE_CONTENT_'));
                        assert.ok(!joined.includes('仅输出符合 JSON Schema 的对象'));
                        assert.ok(!joined.includes('additionalProperties'));
                        send({method:'session/update', params:{sessionId:sid, update:{
                            sessionUpdate:'agent_message_chunk',
                            content:{type:'text', text:'{"intent":"invalid_enum","title":"错"}'}
                        }}});
                        return send({id, result:{stopReason:'end_turn'}});
                    }
                    assert.equal(promptCount, 2);
                    const corr = params.prompt.map(b => b.text).join('\n');
                    assert.ok(corr.includes('仅修正上一条答复的格式'));
                    assert.ok(corr.includes('不要重新执行任务。'));
                    assert.ok(corr.includes('JSON Schema 校验失败'));
                    send({method:'session/update', params:{sessionId:sid, update:{
                        sessionUpdate:'agent_message_chunk',
                        content:{type:'text', text:'{"intent":"reply","title":"已修正","message":"续聊完成"}'}
                    }}});
                    return send({id, result:{stopReason:'end_turn'}});
                }
                if (method === 'session/close') return send({id, result:{}});
            });
        "#;
        let mut cmd2 = Command::new("node");
        cmd2.args(["-e", script_turn2, &init_caps.to_string(), ORIGINAL]);
        let mut events2 = Vec::new();
        let (res2, _) = manager
            .execute(
                Config::from_command(Path::new("."), cmd2),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: sys2.as_deref(),
                    prompt: &user2,
                    schema: Some(schema_planning),
                    images: &[],
                },
                &RoleConfig::default(),
                resume_session,
                CodexPolicy::Coordinator,
                None,
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |e| events2.push(e),
            )
            .await;
        assert_eq!(
            serde_json::from_str::<Value>(&res2?)?,
            json!({"intent": "reply", "title": "已修正", "message": "续聊完成"})
        );
        let schema_bytes_2 = events2
            .iter()
            .find(|e| e["kind"] == "usage_request" && e.get("schemaBytes").is_some())
            .and_then(|e| e["schemaBytes"].as_u64());
        assert_eq!(schema_bytes_2, Some(0));
        assert!(
            events2
                .iter()
                .any(|e| e["kind"] == "usage_request" && e["correctionBytes"].as_u64().unwrap_or(0) > 0)
        );

        // Turn 3 (AgentSession::Resume, available targetTaskId list changes): automatically re-sends full rules + schema.
        ctx["tasks"] = json!([{"id": "t1", "definition": {"key": "impl", "delivery": "实现"}, "state": "running"}]);
        ctx["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": 3, "role": "user", "content": "向任务补充说明"}));
        let input3 = make_input(&ctx, &skills);
        let model3 =
            coordinator_model_context(&input3, Some(model2.snapshot), ContextWindow::default());
        assert!(!model3.slim_resume);
        let (sys3, user3, _) = model3.invocation_prompt("antigravity", &input3);

        let script_turn3 = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const init = JSON.parse(process.argv[1]);
            const sid = process.argv[2];
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: init});
                if (method === 'session/resume') return send({id, result: {sessionId: sid}});
                if (method === 'session/prompt') {
                    assert.equal(params.prompt.length, 3, 'changed Resume must resend inline schema block');
                    const joined = params.prompt.map(b => b.text).join('\n');
                    assert.ok(joined.includes('按独立交付单元拆分 tasks'));
                    assert.ok(joined.includes('targetTaskId 填该任务的 id'));
                    assert.ok(joined.includes('SKILL_BODY_LARGE_CONTENT_'));
                    assert.ok(joined.includes('仅输出符合 JSON Schema 的对象'));
                    assert.ok(joined.includes('"targetTaskId"'));
                    send({method:'session/update', params:{sessionId:sid, update:{
                        sessionUpdate:'agent_message_chunk',
                        content:{type:'text', text:'{"intent":"supplement","title":"补充","message":"已补充","targetTaskId":"t1"}'}
                    }}});
                    return send({id, result:{stopReason:'end_turn'}});
                }
                if (method === 'session/close') return send({id, result:{}});
            });
        "#;
        let mut cmd3 = Command::new("node");
        cmd3.args(["-e", script_turn3, &init_caps.to_string(), ORIGINAL]);
        let mut events3 = Vec::new();
        let (res3, _) = manager
            .execute(
                Config::from_command(Path::new("."), cmd3),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: sys3.as_deref(),
                    prompt: &user3,
                    schema: Some(schema_with_tasks),
                    images: &[],
                },
                &RoleConfig::default(),
                resume_session,
                CodexPolicy::Coordinator,
                None,
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |e| events3.push(e),
            )
            .await;
        assert_eq!(
            serde_json::from_str::<Value>(&res3?)?,
            json!({"intent": "supplement", "title": "补充", "message": "已补充", "targetTaskId": "t1"})
        );
        let schema_bytes_3 = events3
            .iter()
            .find(|e| e["kind"] == "usage_request" && e.get("schemaBytes").is_some())
            .and_then(|e| e["schemaBytes"].as_u64());
        assert_eq!(
            schema_bytes_3,
            Some(prompts::acp_schema_instruction(schema_with_tasks).len() as u64)
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn structured_validator_emits_turn_status_message_id_on_success_and_correction_only()
    -> Result<()> {
        let schema = r#"{"type":"object","required":["intent","message"],"properties":{"intent":{"type":"string","enum":["reply"]},"message":{"type":"string"}},"additionalProperties":false}"#;
        let reply_with_id = |text: &str, message_id: Option<&str>| {
            let mut update = json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
            });
            if let Some(mid) = message_id {
                update["messageId"] = json!(mid);
            }
            update
        };
        let prompt_step = |reply: &str, message_id: Option<&str>| {
            json!([
                "session/prompt",
                {"sessionId": ORIGINAL},
                {"stopReason": "end_turn"},
                reply_with_id(reply, message_id)
            ])
        };

        // 1. Non-ephemeral structured first turn succeeds -> emits turn_status with messageId.
        let mut events_ok = Vec::new();
        let reply_ok = call(
            scripted(&[
                json!(["initialize", {}, {"protocolVersion": 1}]),
                json!(["session/new", {}, {"sessionId": ORIGINAL}]),
                prompt_step(r#"{"intent":"reply","message":"ok"}"#, Some("msg-coord-1")),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "plan",
                schema: Some(schema),
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            None,
            &Cancellation::default(),
            |event| events_ok.push(event),
        )
        .await?;
        assert_eq!(
            serde_json::from_str::<Value>(&reply_ok)?,
            json!({"intent": "reply", "message": "ok"})
        );
        let ok_statuses: Vec<&Value> = events_ok
            .iter()
            .filter(|e| e["kind"] == "turn_status")
            .collect();
        assert_eq!(
            ok_statuses,
            vec![&json!({
                "kind": "turn_status",
                "thread": ORIGINAL,
                "messageId": "msg-coord-1",
                "status": "completed",
            })]
        );

        // 2. Non-ephemeral structured correction retry succeeds with new messageId -> emits fixed_message_id.
        let mut events_fixed = Vec::new();
        let reply_fixed = call(
            scripted(&[
                json!(["initialize", {}, {"protocolVersion": 1, "agentCapabilities": {"sessionCapabilities": {"resume": {}}}}]),
                json!(["session/resume", {"sessionId": ORIGINAL}, {"sessionId": ORIGINAL}]),
                prompt_step(r#"{"intent":"invalid"}"#, Some("msg-bad-1")),
                prompt_step(r#"{"intent":"reply","message":"fixed"}"#, Some("msg-fixed-2")),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "plan",
                schema: Some(schema),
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
            |event| events_fixed.push(event),
        )
        .await?;
        assert_eq!(
            serde_json::from_str::<Value>(&reply_fixed)?,
            json!({"intent": "reply", "message": "fixed"})
        );
        let fixed_statuses: Vec<&Value> = events_fixed
            .iter()
            .filter(|e| e["kind"] == "turn_status")
            .collect();
        assert_eq!(
            fixed_statuses,
            vec![&json!({
                "kind": "turn_status",
                "thread": ORIGINAL,
                "messageId": "msg-fixed-2",
                "status": "completed",
            })]
        );

        // 3. Correction retry omits messageId -> falls back to initial turn's message_id.
        let mut events_fallback_id = Vec::new();
        let reply_fallback_id = call(
            scripted(&[
                json!(["initialize", {}, {"protocolVersion": 1}]),
                json!(["session/new", {}, {"sessionId": ORIGINAL}]),
                prompt_step(r#"{"intent":"invalid"}"#, Some("msg-orig-1")),
                prompt_step(r#"{"intent":"reply","message":"fixed-no-id"}"#, None),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "plan",
                schema: Some(schema),
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            None,
            &Cancellation::default(),
            |event| events_fallback_id.push(event),
        )
        .await?;
        assert_eq!(
            serde_json::from_str::<Value>(&reply_fallback_id)?,
            json!({"intent": "reply", "message": "fixed-no-id"})
        );
        let fallback_statuses: Vec<&Value> = events_fallback_id
            .iter()
            .filter(|e| e["kind"] == "turn_status")
            .collect();
        assert_eq!(
            fallback_statuses,
            vec![&json!({
                "kind": "turn_status",
                "thread": ORIGINAL,
                "messageId": "msg-orig-1",
                "status": "completed",
            })]
        );

        // 4. Ephemeral structured turn succeeds -> must NOT emit turn_status.
        let mut events_ephemeral = Vec::new();
        let _ = call(
            scripted(&[
                json!(["initialize", {}, {"protocolVersion": 1}]),
                json!(["session/new", {}, {"sessionId": ORIGINAL}]),
                prompt_step(r#"{"intent":"reply","message":"ephemeral"}"#, Some("msg-ephemeral-1")),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "predict",
                schema: Some(schema),
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Ephemeral,
            None,
            &Cancellation::default(),
            |event| events_ephemeral.push(event),
        )
        .await?;
        assert!(
            !events_ephemeral.iter().any(|e| e["kind"] == "turn_status"),
            "ephemeral turn must not emit turn_status: {events_ephemeral:?}"
        );

        // 5. Structured validation fails even after correction retry -> must NOT emit turn_status.
        let mut events_fail = Vec::new();
        let err = call(
            scripted(&[
                json!(["initialize", {}, {"protocolVersion": 1}]),
                json!(["session/new", {}, {"sessionId": ORIGINAL}]),
                prompt_step(r#"{"intent":"bad"}"#, Some("msg-fail-1")),
                prompt_step(r#"{"intent":"still-bad"}"#, Some("msg-fail-2")),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "plan",
                schema: Some(schema),
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            None,
            &Cancellation::default(),
            |event| events_fail.push(event),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("JSON Schema"), "{err}");
        assert!(
            !events_fail.iter().any(|e| e["kind"] == "turn_status"),
            "failed validation must not emit turn_status: {events_fail:?}"
        );
        Ok(())
    }
}

mod native_hot_loop_tests {
    use super::*;
    use crate::AgentConfig;
    use std::sync::{Arc, Mutex};
    use tokio::sync::oneshot;

    fn agy_req(prompt: &str, model: Option<&str>, effort: Option<&str>) -> NativeTurnRequest {
        NativeTurnRequest {
            config: AgentConfig {
                provider: "antigravity".into(),
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
            },
            prompt: prompt.into(),
            system_prompt: None,
            images: Vec::new(),
        }
    }

    fn read_log_lines(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn native_loop_interrupt_continues_in_place_without_session_close_and_collects_partial_reply()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let log_path = tmp.path().join("acp-hot-continue.log");
        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            const logFile = process.argv[1];
            const sid = process.argv[2];
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const record = entry => fs.appendFileSync(logFile, entry + '\n');
            let promptCount = 0;
            let closedCount = 0;
            let pendingTurn1 = null;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                record(method);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { close: {}, resume: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    return send({ id, result: { sessionId: sid } });
                }
                if (method === 'session/prompt') {
                    assert.equal(params.sessionId, sid);
                    promptCount += 1;
                    if (promptCount === 1) {
                        assert.equal(params.prompt[0].text, 'first');
                        pendingTurn1 = id;
                        send({ method: 'session/update', params: { sessionId: sid, update: {
                            sessionUpdate: 'agent_message_chunk',
                            content: { type: 'text', text: '先查一下配置' },
                        }}});
                        send({ method: 'session/update', params: { sessionId: sid, update: {
                            sessionUpdate: 'tool_call',
                            toolCallId: 'tc-cmd',
                            kind: 'execute',
                            title: 'Run check',
                            rawInput: { command: 'cargo check' },
                        }}});
                        send({ method: 'session/update', params: { sessionId: sid, update: {
                            sessionUpdate: 'tool_call',
                            toolCallId: 'tc-done',
                            kind: 'read',
                            title: 'read_file',
                        }}});
                        send({ method: 'session/update', params: { sessionId: sid, update: {
                            sessionUpdate: 'agent_message_chunk',
                            content: { type: 'text', text: '正在分析半截正文' },
                        }}});
                        send({ method: 'session/update', params: { sessionId: sid, update: {
                            sessionUpdate: 'tool_call_update',
                            toolCallId: 'tc-done',
                            status: 'completed',
                            rawOutput: { output: 'ok' },
                        }}});
                        return;
                    }
                    assert.equal(promptCount, 2);
                    assert.equal(closedCount, 0, 'session/close must not be sent before hot continue');
                    assert.equal(params.prompt[0].text, 'second');
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'agent_message_chunk',
                        messageId: 'msg-2',
                        content: { type: 'text', text: '热接续完成' },
                    }}});
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/cancel') {
                    assert.equal(params.sessionId, sid);
                    assert.notEqual(pendingTurn1, null);
                    const replyId = pendingTurn1;
                    pendingTurn1 = null;
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'agent_message_chunk',
                        content: { type: 'text', text: '——尾部' },
                    }}});
                    return send({
                        id: replyId,
                        result: {
                            stopReason: 'cancelled',
                            usage: { inputTokens: 100, outputTokens: 20 },
                        },
                    });
                }
                if (method === 'session/close') {
                    closedCount += 1;
                    return send({ id, result: {} });
                }
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let mut cmd = Command::new("node");
        cmd.args(["-e", script, &log_path.to_string_lossy(), ORIGINAL]);
        let server = Config::from_command(tmp.path(), cmd);
        let manager = Manager::new();
        let cancel = Cancellation::default();
        let (sender, control) = NativeTurnControl::channel();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_tx = Mutex::new(Some(ready_tx));
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events_sink = Arc::clone(&events);
        let outcomes = Arc::new(Mutex::new(Vec::<NativeTurnOutcome>::new()));
        let outcomes_cb = Arc::clone(&outcomes);
        let log_path_cb = log_path.clone();

        let ((res, ephemeral), ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                server,
                tmp.path(),
                agy_req("first", None, None),
                AgentSession::New,
                None,
                control,
                &cancel,
                None,
                None,
                PromptWatchdog::disabled(),
                move |event| {
                    if event["kind"] == "tool"
                        && event["op"] == "tc-done"
                        && event["exit"] == 0
                        && let Some(tx) = ready_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                    events_sink.lock().unwrap().push(event);
                },
                move |outcome| {
                    let outcomes_cb = Arc::clone(&outcomes_cb);
                    let log_path_cb = log_path_cb.clone();
                    async move {
                        let mut list = outcomes_cb.lock().unwrap();
                        let turn_idx = list.len();
                        list.push(outcome.clone());
                        drop(list);
                        if turn_idx == 0 {
                            assert_eq!(
                                outcome,
                                NativeTurnOutcome::Interrupted {
                                    partial_reply: "先查一下配置\n\n正在分析半截正文——尾部".into(),
                                    confirmed: true,
                                }
                            );
                            let methods = read_log_lines(&log_path_cb);
                            assert!(
                                !methods.iter().any(|m| m == "session/close"),
                                "confirmed interrupt must not call session/close: {methods:?}"
                            );
                            Ok(NativeNextTurn::Continue(agy_req("second", None, None)))
                        } else {
                            assert_eq!(
                                outcome,
                                NativeTurnOutcome::Completed {
                                    reply: "热接续完成".into(),
                                    message_id: Some("msg-2".into()),
                                }
                            );
                            Ok(NativeNextTurn::Stop)
                        }
                    }
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx)
                    .await
                    .expect("turn 1 ready timeout")
                    .expect("turn 1 ready signal");
                assert!(sender.interrupt());
            }
        );
        res?;
        assert!(ephemeral.is_empty());
        assert_eq!(outcomes.lock().unwrap().len(), 2);

        let recorded_events = events.lock().unwrap();
        assert!(
            recorded_events.iter().any(|e| {
                e["kind"] == "command"
                    && e["op"] == "tc-cmd"
                    && e["outcome"] == "cancelled"
                    && e["exit"] == 1
            }),
            "unfinished command must be settled as cancelled: {recorded_events:?}"
        );
        assert!(
            recorded_events
                .iter()
                .any(|e| e["kind"] == "usage" && e["input"] == 100 && e["output"] == 20),
            "usage from cancelled response must be emitted: {recorded_events:?}"
        );
        let methods = read_log_lines(&log_path);
        assert_eq!(
            methods.iter().filter(|m| m.as_str() == "session/new").count(),
            1,
            "{methods:?}"
        );
        assert_eq!(
            methods
                .iter()
                .filter(|m| m.as_str() == "session/prompt")
                .count(),
            2,
            "{methods:?}"
        );
        assert_eq!(
            methods
                .iter()
                .filter(|m| m.as_str() == "session/close")
                .count(),
            1,
            "{methods:?}"
        );
        assert_eq!(
            methods.last().map(String::as_str),
            Some("session/close"),
            "{methods:?}"
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn native_loop_pure_stop_confirms_without_close_during_interrupt_and_keeps_server_alive()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let log_path = tmp.path().join("acp-pure-stop.log");
        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            const logFile = process.argv[1];
            const sid = process.argv[2];
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const record = entry => fs.appendFileSync(logFile, entry + '\n');
            let pendingPrompt = null;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                record(`${process.pid}:${method}`);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { close: {}, resume: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    return send({ id, result: { sessionId: sid } });
                }
                if (method === 'session/prompt') {
                    pendingPrompt = id;
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'tool_call',
                        toolCallId: 'tc-tool',
                        kind: 'other',
                        title: 'search_code',
                    }}});
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'agent_message_chunk',
                        content: { type: 'text', text: '半截纯停止回复' },
                    }}});
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'usage_update',
                        used: 500,
                        size: 10000,
                    }}});
                    return;
                }
                if (method === 'session/cancel') {
                    assert.notEqual(pendingPrompt, null);
                    const replyId = pendingPrompt;
                    pendingPrompt = null;
                    return send({ id: replyId, result: { stopReason: 'cancelled' } });
                }
                if (method === 'session/close') {
                    return send({ id, result: {} });
                }
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let mut cmd = Command::new("node");
        cmd.args(["-e", script, &log_path.to_string_lossy(), ORIGINAL]);
        let server = Config::from_command(tmp.path(), cmd);
        let manager = Manager::new();
        let cancel = Cancellation::default();
        let (sender, control) = NativeTurnControl::channel();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events_sink = Arc::clone(&events);
        let log_path_cb = log_path.clone();

        let ((res, _), ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                server.clone(),
                tmp.path(),
                agy_req("stop me", None, None),
                AgentSession::New,
                None,
                control,
                &cancel,
                None,
                None,
                PromptWatchdog::disabled(),
                move |event| {
                    if event["kind"] == "context_usage"
                        && let Some(tx) = ready_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                    events_sink.lock().unwrap().push(event);
                },
                move |outcome| {
                    let log_path_cb = log_path_cb.clone();
                    async move {
                        assert_eq!(
                            outcome,
                            NativeTurnOutcome::Interrupted {
                                partial_reply: "半截纯停止回复".into(),
                                confirmed: true,
                            }
                        );
                        let entries = read_log_lines(&log_path_cb);
                        assert!(
                            !entries.iter().any(|line| line.ends_with(":session/close")),
                            "session/close must not happen before pure-stop callback: {entries:?}"
                        );
                        Ok(NativeNextTurn::Stop)
                    }
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx)
                    .await
                    .expect("ready timeout")
                    .expect("ready signal");
                assert!(sender.interrupt());
            }
        );
        res?;

        let recorded_events = events.lock().unwrap();
        assert!(
            recorded_events.iter().any(|e| {
                e["kind"] == "tool"
                    && e["op"] == "tc-tool"
                    && e["exit"] == 1
                    && e["error"] == "已停止"
            }),
            "unfinished tool must be cancelled: {recorded_events:?}"
        );

        let before = read_log_lines(&log_path);
        let first_pid = before
            .iter()
            .find_map(|line| line.split_once(':').map(|(pid, _)| pid.to_owned()))
            .expect("first server pid");
        assert!(
            before.iter().any(|line| line.ends_with(":session/close")),
            "loop exit should cleanly close idle session: {before:?}"
        );

        // Server must NOT be drained after confirmed stop: next session reuses the same PID.
        let lease = manager.connect_session(server).await?;
        let opened = open_new_session(&lease, tmp.path(), None, None, &cancel, &None).await?;
        let _ = opened.close(&lease).await;
        drop(lease);
        let after = read_log_lines(&log_path);
        let last_pid = after
            .last()
            .and_then(|line| line.split_once(':'))
            .map(|(pid, _)| pid.to_owned())
            .expect("second server pid");
        assert_eq!(first_pid, last_pid, "confirmed pure stop must not drain server");
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn native_loop_reconfigures_model_and_effort_in_place_on_hot_continue() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let log_path = tmp.path().join("acp-model-switch.log");
        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            const logFile = process.argv[1];
            const sid = process.argv[2];
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const record = entry => fs.appendFileSync(logFile, entry + '\n');
            const configFor = (model, effort) => [
                {
                    id: 'model',
                    category: 'model',
                    currentValue: model,
                    options: [
                        { value: 'model-a', name: 'Model A' },
                        { value: 'model-b', name: 'Model B' },
                    ],
                },
                {
                    id: 'thought_level',
                    category: 'thought_level',
                    currentValue: effort,
                    options: model === 'model-a'
                        ? [{ value: 'low', name: 'Low' }, { value: 'medium', name: 'Medium' }]
                        : [{ value: 'medium', name: 'Medium' }, { value: 'high', name: 'High' }],
                },
            ];
            let currentModel = 'model-a';
            let currentEffort = 'medium';
            let promptCount = 0;
            let closedCount = 0;
            let pendingTurn1 = null;
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method, params } = JSON.parse(line);
                record(method === 'session/set_config_option'
                    ? `${method}:${params.configId}=${params.value}`
                    : method);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { close: {}, resume: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    return send({
                        id,
                        result: {
                            sessionId: sid,
                            configOptions: configFor(currentModel, currentEffort),
                        },
                    });
                }
                if (method === 'session/set_config_option') {
                    assert.equal(params.sessionId, sid);
                    assert.equal(closedCount, 0);
                    if (params.configId === 'model') {
                        currentModel = params.value;
                        currentEffort = 'medium';
                    } else if (params.configId === 'thought_level') {
                        currentEffort = params.value;
                    }
                    return send({
                        id,
                        result: { configOptions: configFor(currentModel, currentEffort) },
                    });
                }
                if (method === 'session/prompt') {
                    assert.equal(params.sessionId, sid);
                    promptCount += 1;
                    if (promptCount === 1) {
                        assert.equal(currentModel, 'model-a');
                        assert.equal(currentEffort, 'low');
                        pendingTurn1 = id;
                        send({ method: 'session/update', params: { sessionId: sid, update: {
                            sessionUpdate: 'agent_message_chunk',
                            content: { type: 'text', text: '旧模型半截输出' },
                        }}});
                        send({ method: 'session/update', params: { sessionId: sid, update: {
                            sessionUpdate: 'usage_update',
                            used: 120,
                            size: 10000,
                        }}});
                        return;
                    }
                    assert.equal(promptCount, 2);
                    assert.equal(closedCount, 0);
                    assert.equal(currentModel, 'model-b');
                    assert.equal(currentEffort, 'high');
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'agent_message_chunk',
                        content: { type: 'text', text: '新模型热接续完成' },
                    }}});
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                if (method === 'session/cancel') {
                    const replyId = pendingTurn1;
                    pendingTurn1 = null;
                    return send({ id: replyId, result: { stopReason: 'cancelled' } });
                }
                if (method === 'session/close') {
                    closedCount += 1;
                    return send({ id, result: {} });
                }
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let mut cmd = Command::new("node");
        cmd.args(["-e", script, &log_path.to_string_lossy(), ORIGINAL]);
        let server = Config::from_command(tmp.path(), cmd);
        let manager = Manager::new();
        let cancel = Cancellation::default();
        let (sender, control) = NativeTurnControl::channel();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
        let config_models = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let config_models_sink = Arc::clone(&config_models);
        let mut turn = 0usize;

        let ((res, _), ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                server,
                tmp.path(),
                agy_req("turn 1", Some("model-a"), Some("low")),
                AgentSession::New,
                None,
                control,
                &cancel,
                None,
                None,
                PromptWatchdog::disabled(),
                move |event| {
                    if event["kind"] == "session_config" {
                        config_models_sink
                            .lock()
                            .unwrap()
                            .push(event["model"].as_str().map(str::to_owned));
                    }
                    if event["kind"] == "context_usage"
                        && let Some(tx) = ready_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                },
                move |outcome| {
                    let current_turn = turn;
                    turn += 1;
                    async move {
                        if current_turn == 0 {
                            assert_eq!(
                                outcome,
                                NativeTurnOutcome::Interrupted {
                                    partial_reply: "旧模型半截输出".into(),
                                    confirmed: true,
                                }
                            );
                            Ok(NativeNextTurn::Continue(agy_req(
                                "turn 2",
                                Some("model-b"),
                                Some("high"),
                            )))
                        } else {
                            assert_eq!(
                                outcome,
                                NativeTurnOutcome::Completed {
                                    reply: "新模型热接续完成".into(),
                                    message_id: None,
                                }
                            );
                            Ok(NativeNextTurn::Stop)
                        }
                    }
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx)
                    .await
                    .expect("ready timeout")
                    .expect("ready signal");
                assert!(sender.interrupt());
            }
        );
        res?;

        assert_eq!(
            *config_models.lock().unwrap(),
            vec![Some("model-a".to_owned()), Some("model-b".to_owned())]
        );
        let methods = read_log_lines(&log_path);
        assert_eq!(
            methods,
            vec![
                "initialize",
                "session/new",
                "session/set_config_option:thought_level=low",
                "session/prompt",
                "session/cancel",
                "session/set_config_option:model=model-b",
                "session/set_config_option:thought_level=high",
                "session/prompt",
                "session/close",
            ]
        );
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn native_loop_interrupt_timeout_closes_session_drains_server_and_returns_unconfirmed()
    -> Result<()> {
        assert_eq!(STOP_CONFIRM_TIMEOUT, Duration::from_secs(5));
        let tmp = tempfile::tempdir()?;
        let log_path = tmp.path().join("acp-timeout.log");
        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            const logFile = process.argv[1];
            const sid = process.argv[2];
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const record = entry => fs.appendFileSync(logFile, entry + '\n');
            require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
                const { id, method } = JSON.parse(line);
                record(`${process.pid}:${method}`);
                if (method === 'initialize') {
                    return send({
                        id,
                        result: {
                            protocolVersion: 1,
                            agentCapabilities: { sessionCapabilities: { close: {}, resume: {} } },
                        },
                    });
                }
                if (method === 'session/new') {
                    return send({ id, result: { sessionId: sid } });
                }
                if (method === 'session/prompt') {
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'tool_call',
                        toolCallId: 'tc-hang',
                        kind: 'execute',
                        title: 'Long command',
                        rawInput: { command: 'sleep 60' },
                    }}});
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'agent_message_chunk',
                        content: { type: 'text', text: '超时前正文' },
                    }}});
                    send({ method: 'session/update', params: { sessionId: sid, update: {
                        sessionUpdate: 'usage_update',
                        used: 200,
                        size: 10000,
                    }}});
                    // Intentionally never reply to session/prompt even after session/cancel.
                    return;
                }
                if (method === 'session/cancel') {
                    return;
                }
                if (method === 'session/close') {
                    return send({ id, result: {} });
                }
                assert.fail(`unexpected method ${method}`);
            });
        "#;
        let mut cmd = Command::new("node");
        cmd.args(["-e", script, &log_path.to_string_lossy(), ORIGINAL]);
        let server = Config::from_command(tmp.path(), cmd);
        let manager = Manager::new();
        let cancel = Cancellation::default();
        let (sender, control) = NativeTurnControl::channel();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events_sink = Arc::clone(&events);
        let log_path_cb = log_path.clone();
        let short_watchdog = PromptWatchdog {
            timeouts: ExecutionTimeouts::none(),
            stop_confirm: Duration::from_millis(250),
        };

        let ((res, _), ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                server.clone(),
                tmp.path(),
                agy_req("hang", None, None),
                AgentSession::New,
                None,
                control,
                &cancel,
                None,
                None,
                short_watchdog,
                move |event| {
                    if event["kind"] == "context_usage"
                        && let Some(tx) = ready_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                    events_sink.lock().unwrap().push(event);
                },
                move |outcome| {
                    let log_path_cb = log_path_cb.clone();
                    async move {
                        assert_eq!(
                            outcome,
                            NativeTurnOutcome::Interrupted {
                                partial_reply: "超时前正文".into(),
                                confirmed: false,
                            }
                        );
                        let entries = read_log_lines(&log_path_cb);
                        assert!(
                            entries.iter().any(|line| line.ends_with(":session/close")),
                            "timeout path must call close_session before callback: {entries:?}"
                        );
                        Ok(NativeNextTurn::Stop)
                    }
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx)
                    .await
                    .expect("ready timeout")
                    .expect("ready signal");
                assert!(sender.interrupt());
            }
        );
        res?;

        let recorded_events = events.lock().unwrap();
        assert!(
            recorded_events.iter().any(|e| {
                e["kind"] == "command"
                    && e["op"] == "tc-hang"
                    && e["outcome"] == "cancelled"
                    && e["exit"] == 1
            }),
            "unfinished command must be settled as cancelled on timeout: {recorded_events:?}"
        );
        assert!(
            recorded_events
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["status"] == "unknown"),
            "{recorded_events:?}"
        );

        let before = read_log_lines(&log_path);
        assert_eq!(
            before
                .iter()
                .filter(|line| line.ends_with(":session/close"))
                .count(),
            1,
            "close_session must not be duplicated on loop exit: {before:?}"
        );
        let first_pid = before
            .iter()
            .find_map(|line| line.split_once(':').map(|(pid, _)| pid.to_owned()))
            .expect("first pid");

        // Drain must force a fresh ACP process for subsequent sessions.
        let lease = manager.connect_session(server.clone()).await?;
        let opened = open_new_session(&lease, tmp.path(), None, None, &cancel, &None).await?;
        let _ = opened.close(&lease).await;
        drop(lease);
        let after = read_log_lines(&log_path);
        let second_pid = after
            .last()
            .and_then(|line| line.split_once(':'))
            .map(|(pid, _)| pid.to_owned())
            .expect("second pid");
        assert_ne!(
            first_pid, second_pid,
            "unconfirmed timeout must drain the wedged ACP server"
        );

        // Returning Continue after confirmed=false must fail fast instead of reusing the closed session.
        let (sender2, control2) = NativeTurnControl::channel();
        let (ready_tx2, ready_rx2) = oneshot::channel::<()>();
        let ready_tx2 = Arc::new(Mutex::new(Some(ready_tx2)));
        let ((res2, _), ()) = tokio::join!(
            manager.execute_native_loop_with_watchdog(
                server,
                tmp.path(),
                agy_req("hang-2", None, None),
                AgentSession::New,
                None,
                control2,
                &cancel,
                None,
                None,
                short_watchdog,
                move |event| {
                    if event["kind"] == "context_usage"
                        && let Some(tx) = ready_tx2.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                },
                |outcome| async move {
                    assert!(matches!(
                        outcome,
                        NativeTurnOutcome::Interrupted {
                            confirmed: false,
                            ..
                        }
                    ));
                    Ok(NativeNextTurn::Continue(agy_req("should-not-run", None, None)))
                },
            ),
            async {
                timeout(Duration::from_secs(5), ready_rx2)
                    .await
                    .expect("ready 2 timeout")
                    .expect("ready 2 signal");
                assert!(sender2.interrupt());
            }
        );
        let err = res2.unwrap_err().to_string();
        assert!(err.contains("未能确认 Antigravity 轮次已停止"), "{err}");
        Ok(())
    }
}
