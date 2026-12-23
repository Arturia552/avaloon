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
fn prompt_watchdog_for_session_disables_silence_for_simplify_and_candidate_review() {
    use crate::process::{DEFAULT_AGENT_SILENCE_TIMEOUT, DEFAULT_AGENT_TOTAL_TIMEOUT, Subagents};

    let defaults = ExecutionTimeouts::agent_defaults();
    for purpose in [SessionPurpose::Simplify, SessionPurpose::CandidateReview] {
        let watchdog = PromptWatchdog::for_session_with_timeouts(purpose, defaults);
        assert_eq!(watchdog.timeouts.silence, None);
        assert_eq!(watchdog.timeouts.total, Some(DEFAULT_AGENT_TOTAL_TIMEOUT));
        assert_eq!(watchdog.stop_confirm, STOP_CONFIRM_TIMEOUT);
    }

    for policy in [
        CodexPolicy::Worker(Subagents::Disabled),
        CodexPolicy::ReadOnly,
        CodexPolicy::Coordinator,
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
    for purpose in [SessionPurpose::Simplify, SessionPurpose::CandidateReview] {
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
    for purpose in [SessionPurpose::Simplify, SessionPurpose::CandidateReview] {
        assert_eq!(
            PromptWatchdog::for_session_with_timeouts(purpose, disabled_total).timeouts,
            ExecutionTimeouts::new(None, None)
        );
    }

    let base = ExecutionTimeouts::agent();
    assert_eq!(
        PromptWatchdog::for_session(SessionPurpose::Simplify).timeouts,
        ExecutionTimeouts::new(None, base.total)
    );
    assert_eq!(
        PromptWatchdog::for_session(SessionPurpose::CandidateReview).timeouts,
        ExecutionTimeouts::new(None, base.total)
    );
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
