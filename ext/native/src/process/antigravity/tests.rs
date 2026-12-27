use super::*;

mod command_output;
mod native_loop;
mod options_usage;
mod session_mcp;
mod watchdog_control;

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

fn signal_start(started: &tokio::sync::Notify) -> impl FnMut(Value) + '_ {
    move |event| {
        if event["kind"] == "turn_received" {
            started.notify_one();
        }
    }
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
