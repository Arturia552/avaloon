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
