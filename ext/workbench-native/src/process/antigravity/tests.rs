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
        require('node:readline').createInterface({input:process.stdin}).on('line', line => {
            const frame = JSON.parse(line);
            const {id, method, params} = frame;
            if (method === 'initialize') return send({id, result: initResult});
            if (method === 'session/new') return send({id, result: {sessionId: '283efe9a-38da-4fa6-91df-caf472044b13'}});
            if (method === 'session/close') return send({id, result: {}});
            BODY
        });
    "#
    .replace("BODY", body);
    let mut cmd = Command::new("node");
    cmd.args(["-e", &script]);
    Config::from_command(Path::new("."), cmd)
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_confirm_timeout_alignment_and_intervene_confirmation() -> Result<()> {
    assert_eq!(STOP_CONFIRM_TIMEOUT, Duration::from_secs(5));
    assert!(STOP_CONFIRM_TIMEOUT > CONTROL_TIMEOUT);

    let confirmed_server = acp_server(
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

    let unconfirmed_server = acp_server(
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
            return;
        }
        "#,
    );
    let manager = Manager::new();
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
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn prompt_watchdog_silence_timeout_cleans_append_pending_and_sends_session_cancel()
-> Result<()> {
    let server = acp_server(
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
            (first, second)
        }
    );

    let err = exec_res.unwrap_err().to_string();
    assert!(err.contains("静默超时"), "expected silence timeout: {err}");
    assert!(
        !err.contains("未能确认"),
        "expected session/cancel confirmation: {err}"
    );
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
