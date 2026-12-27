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
        schema: None,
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
                                transmitted: true,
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
        methods
            .iter()
            .filter(|m| m.as_str() == "session/new")
            .count(),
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
                            transmitted: true,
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
            e["kind"] == "tool" && e["op"] == "tc-tool" && e["exit"] == 1 && e["error"] == "已停止"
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
    assert_eq!(
        first_pid, last_pid,
        "confirmed pure stop must not drain server"
    );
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
                                transmitted: true,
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
                            transmitted: true,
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
                Ok(NativeNextTurn::Continue(agy_req(
                    "should-not-run",
                    None,
                    None,
                )))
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
