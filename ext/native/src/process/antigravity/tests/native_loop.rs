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
