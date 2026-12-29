//! Unit tests consolidated from `process.rs`.

use super::*;
use anyhow::{Context, Result};
use serde_json::json;
use std::{
    process::Command,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    runtime::Handle,
};

#[test]
fn capture_keeps_prior_totals_and_ignores_late_turn_invalidation() {
    let mut capture = UsageCapture::from_agent_config(&crate::AgentConfig {
        provider: "codex".into(),
        model: Some("gpt".into()),
        effort: None,
    });
    capture.observe_raw(json!({"kind":"turn_received","thread":"t","turnId":"new"}));
    capture.observe_raw(json!({"kind":"context_usage","thread":"t","turnId":"new",
        "sampledAt":20,"used":0,"size":100,"source":"estimated","origin":"thread_token_usage",
        "threadTotal":{"input":9,"output":1,"total":10}}));
    for turn in ["old", "new"] {
        capture.observe_raw(json!({"kind":"context_usage","thread":"t","turnId":turn,
            "sampledAt":21,"source":"unknown","origin":"thread_token_usage"}));
    }
    let events = capture.events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["sampledAt"], 20);
    assert_eq!(events[0]["threadTotal"]["total"], 10);
    assert_eq!(events[1]["turnId"], "new");
    assert_eq!(events[1]["source"], "unknown");
}

mod watchdog_tests {
    use super::*;

    #[tokio::test]
    async fn deferred_board_receipt_releases_control_and_late_stop_confirms_once() {
        use TaskControlEvent::*;
        let cancel = Cancellation::default();
        let (sender, mut control) = TaskControl::channel(&cancel);
        let mut board = sender
            .notify(
                TaskInstruction::AppendBoard {
                    prompt: "notice".into(),
                },
                &cancel,
            )
            .unwrap();
        let mut stop = sender.notify(TaskInstruction::Interrupt, &cancel).unwrap();
        assert!(matches!(
            control.recv().await,
            Some(TaskInstruction::AppendBoard { .. })
        ));
        control.report(Deferred);
        control.report(Appended);
        assert_eq!(board.recv().await, Some(Deferred));
        assert_eq!(board.recv().await, None);
        assert_eq!(control.recv().await, Some(TaskInstruction::Interrupt));
        control.report(WaitingForStop);
        control.report(StopUnconfirmed);
        assert!(sender.notify(TaskInstruction::Interrupt, &cancel).is_none());
        assert_eq!(stop.recv().await, Some(WaitingForStop));
        assert_eq!(stop.recv().await, Some(StopUnconfirmed));
        control.report(StopConfirmed);
        control.report(StopConfirmed);
        assert_eq!(stop.recv().await, Some(StopConfirmed));
        assert_eq!(stop.recv().await, None);
    }

    #[tokio::test]
    async fn run_piped_watchdog_silence_timeout_kills_process_tree_and_returns_tail_log()
    -> Result<()> {
        const SCRIPT: &str = r#"
            const { spawn } = require('node:child_process');
            const port = process.argv[1];
            const grandchildCode = [
                "const net = require('node:net');",
                "const sock = net.createConnection({ host: '127.0.0.1', port: Number(process.argv[1]) }, () => {",
                "  sock.write('ready\\n', () => { if (process.send) process.send('ready'); });",
                "});",
                "setInterval(() => {}, 60000);",
            ].join('\n');
            const child = spawn(process.execPath, ['-e', grandchildCode, port], {
                stdio: ['ignore', 'ignore', 'ignore', 'ipc'],
            });
            const keepalive = setInterval(() => process.stdout.write('booting\n'), 150);
            child.once('message', () => {
                clearInterval(keepalive);
                process.stdout.write('tail-before-hang\n');
            });
            setInterval(() => {}, 60000);
        "#;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let mut cmd = Command::new("node");
        cmd.args(["-e", SCRIPT, &port.to_string()]);

        let accept = async {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .context("grandchild did not connect")??;
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
                .await
                .context("grandchild did not report ready")??;
            assert_eq!(line.trim(), "ready");
            anyhow::Ok(reader)
        };

        let cancel = Cancellation::default();
        let timeouts = ExecutionTimeouts::new(
            Some(Duration::from_millis(800)),
            Some(Duration::from_secs(10)),
        );
        let (peer, run_res) = tokio::join!(
            accept,
            run_piped_with_timeouts_async(cmd, None, &cancel, None, None, timeouts)
        );
        let mut peer = peer?;
        let err = run_res.unwrap_err().to_string();
        assert!(err.contains("静默超时"), "expected silence timeout: {err}");
        assert!(err.contains("tail-before-hang"), "missing tail log: {err}");
        assert_ne!(err, "已停止");

        let mut buf = [0u8; 16];
        let closed = tokio::time::timeout(Duration::from_secs(2), peer.read(&mut buf))
            .await
            .context("grandchild connection remained open after ProcessTree kill")?;
        assert!(
            matches!(closed, Ok(0) | Err(_)),
            "expected grandchild socket closed, got {closed:?}"
        );
        Ok(())
    }
}

mod agy_probe_pool_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn agy_options_ttl_cache_force_refresh_and_auth_invalidation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let st = crate::state::State::open(tmp.path())?;
        st.agent
            .skip_agy_cleanup_override
            .store(true, Ordering::Relaxed);

        let counter_path = tmp.path().join("agy-probe-counter.txt");
        let script = r#"
            const assert = require('node:assert/strict');
            const fs = require('node:fs');
            assert.deepEqual(process.argv.slice(1), ['acp']);
            const counterFile = process.env.ACP_COUNTER_FILE;
            const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
            const uuids = [
                '11111111-1111-4111-8111-111111111111',
                '22222222-2222-4222-8222-222222222222',
                '33333333-3333-4333-8333-333333333333',
                '44444444-4444-4444-8444-444444444444',
                '55555555-5555-4555-8555-555555555555',
                '66666666-6666-4666-8666-666666666666',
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
                    const efforts = next % 2 === 1
                        ? [{ value: 'low', name: 'Low' }, { value: 'medium', name: 'Medium' }]
                        : [{ value: 'minimal', name: 'Minimal' }, { value: 'high', name: 'High' }];
                    return send({
                        id,
                        result: {
                            sessionId: uuids[(next - 1) % uuids.length],
                            configOptions: [
                                {
                                    id: 'model',
                                    category: 'model',
                                    currentValue: `model-v${next}`,
                                    options: [{ value: `model-v${next}`, name: `Model v${next}` }],
                                },
                                {
                                    id: 'thought_level',
                                    category: 'thought_level',
                                    currentValue: efforts[0].value,
                                    options: efforts,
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
        let mut cmd = Command::new("node");
        cmd.args(["-e", script])
            .env("ACP_COUNTER_FILE", &counter_path);
        let server = st.agent.acp_probe_config(cmd);
        assert_eq!(server.process_mode, antigravity::ProcessMode::SingleProcess);

        let read_count = || -> usize {
            std::fs::read_to_string(&counter_path)
                .ok()
                .and_then(|raw| raw.trim().parse().ok())
                .unwrap_or(0)
        };

        // 1. Cold query populates cache and lowest effort cache.
        let opts_1 = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 1);
        assert_eq!(
            serde_json::to_value(&opts_1)?["models"][0]["id"],
            "model-v1"
        );
        assert_eq!(
            st.agent.cached_agy_lowest_effort(None),
            Some(Some("low".to_owned()))
        );

        // 2. Repeated query hits TTL cache without opening another probe session.
        let opts_1_cached = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 1);
        assert_eq!(opts_1_cached, opts_1);

        // 3. force_refresh bypasses both Agent and Manager caches.
        let opts_2 = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, true)
            .await?;
        assert_eq!(read_count(), 2);
        assert_eq!(
            serde_json::to_value(&opts_2)?["models"][0]["id"],
            "model-v2"
        );
        assert_eq!(
            st.agent.cached_agy_lowest_effort(None),
            Some(Some("minimal".to_owned()))
        );

        // 4. TTL expiration triggers fresh probe.
        st.agent.agy_options.set_ttl(Duration::ZERO);
        st.acp_servers.set_default_options_ttl(Duration::ZERO);
        let opts_3 = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 3);
        assert_eq!(
            serde_json::to_value(&opts_3)?["models"][0]["id"],
            "model-v3"
        );
        st.agent.agy_options.set_ttl(AGY_OPTIONS_TTL);
        st.acp_servers.set_default_options_ttl(AGY_OPTIONS_TTL);

        // 5. Explicit clear_agy_options_cache clears options, lowest effort, and manager snapshot.
        st.agent.clear_agy_options_cache();
        assert_eq!(st.agent.cached_agy_lowest_effort(None), None);
        let opts_4 = st
            .agent
            .agy_options_with_server_async(server.clone(), tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 4);
        assert_eq!(
            serde_json::to_value(&opts_4)?["models"][0]["id"],
            "model-v4"
        );

        // 6. Auth change invalidates caches and restarts idle ACP pool.
        crate::auth::on_auth_changed(&st, crate::auth::AuthProvider::Antigravity);
        assert_eq!(st.agent.cached_agy_lowest_effort(None), None);
        let opts_5 = st
            .agent
            .agy_options_with_server_async(server, tmp.path(), None, false)
            .await?;
        assert_eq!(read_count(), 5);
        assert_eq!(
            serde_json::to_value(&opts_5)?["models"][0]["id"],
            "model-v5"
        );

        st.acp_servers.close_all();
        Ok(())
    }
}

mod native_loop_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn agent_run_native_loop_async_supports_mock_native_loop_and_mock_session_fallback()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cancel = Cancellation::default();
        let seen_turns = Arc::new(Mutex::new(Vec::<(
            usize,
            String,
            Option<String>,
            Option<String>,
        )>::new()));
        let seen_mock = Arc::clone(&seen_turns);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<()>();
        let ready_tx = Mutex::new(Some(ready_tx));

        let agent = Arc::new(Agent {
            mock_native_loop: Some(Box::new(
                move |role, inv, session, _, turn_idx, control, _, emit| {
                    let thread = match session {
                        AgentSession::Resume { thread, .. } => Some(thread.to_owned()),
                        _ => None,
                    };
                    seen_mock.lock().unwrap().push((
                        turn_idx,
                        inv.prompt.to_owned(),
                        role.model.clone(),
                        thread,
                    ));
                    if turn_idx == 0 {
                        emit(json!({"kind": "thread", "thread": "mock-thread-1"}));
                        if let Some(tx) = ready_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        let cmd = Handle::current().block_on(tokio::time::timeout(
                            Duration::from_secs(5),
                            control.recv(),
                        ))?;
                        assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                        return Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: "mock-partial".into(),
                            confirmed: true,
                            transmitted: true,
                        });
                    }
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("done:{}", inv.prompt),
                        message_id: Some("m-2".into()),
                    })
                },
            )),
            ..Agent::default()
        });

        let (sender, control) = NativeTurnControl::channel();
        let outcomes = Arc::new(Mutex::new(Vec::<NativeTurnOutcome>::new()));
        let outcomes_cb = Arc::clone(&outcomes);
        let agent_spawn = Arc::clone(&agent);
        let dir_path = dir.path().to_path_buf();
        let cancel_spawn = cancel.clone();

        // Spawn onto tokio runtime to assert Send bound on run_native_loop_async future.
        let handle = tokio::spawn(async move {
            agent_spawn
                .run_native_loop_async(
                    &dir_path,
                    NativeTurnRequest {
                        config: crate::AgentConfig {
                            provider: "antigravity".into(),
                            model: Some("model-a".into()),
                            effort: None,
                        },
                        prompt: "turn-0".into(),
                        system_prompt: None,
                        schema: None,
                        images: Vec::new(),
                    },
                    AgentSession::New,
                    None,
                    control,
                    &cancel_spawn,
                    |_| {},
                    move |outcome| {
                        let outcomes_cb = Arc::clone(&outcomes_cb);
                        async move {
                            let mut guard = outcomes_cb.lock().unwrap();
                            let idx = guard.len();
                            guard.push(outcome);
                            drop(guard);
                            if idx == 0 {
                                Ok(NativeNextTurn::Continue(NativeTurnRequest {
                                    config: crate::AgentConfig {
                                        provider: "antigravity".into(),
                                        model: Some("model-b".into()),
                                        effort: Some("high".into()),
                                    },
                                    prompt: "turn-1".into(),
                                    system_prompt: None,
                                    schema: None,
                                    images: Vec::new(),
                                }))
                            } else {
                                Ok(NativeNextTurn::Stop)
                            }
                        }
                    },
                )
                .await
        });

        tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .expect("mock ready timeout")
            .expect("mock ready signal");
        assert!(sender.interrupt());
        handle.await??;

        assert_eq!(
            *seen_turns.lock().unwrap(),
            vec![
                (0, "turn-0".into(), Some("model-a".into()), None),
                (
                    1,
                    "turn-1".into(),
                    Some("model-b".into()),
                    Some("mock-thread-1".into())
                ),
            ]
        );
        assert_eq!(
            *outcomes.lock().unwrap(),
            vec![
                NativeTurnOutcome::Interrupted {
                    partial_reply: "mock-partial".into(),
                    confirmed: true,
                    transmitted: true,
                },
                NativeTurnOutcome::Completed {
                    reply: "done:turn-1".into(),
                    message_id: Some("m-2".into()),
                },
            ]
        );

        // Fallback compatibility with existing mock_session hooks.
        let fallback_agent = Agent {
            mock_session: Some(Box::new(|_, inv, _, _, _, _, emit| {
                emit(json!({"kind": "thread", "thread": "legacy-thread"}));
                Ok(format!("legacy:{}", inv.prompt))
            })),
            ..Agent::default()
        };
        let (_sender2, control2) = NativeTurnControl::channel();
        let fallback_reply = Arc::new(Mutex::new(None::<NativeTurnOutcome>));
        let fallback_cb = Arc::clone(&fallback_reply);
        fallback_agent
            .run_native_loop_async(
                dir.path(),
                NativeTurnRequest {
                    config: crate::AgentConfig::default(),
                    prompt: "hello".into(),
                    system_prompt: None,
                    schema: None,
                    images: Vec::new(),
                },
                AgentSession::New,
                None,
                control2,
                &cancel,
                |_| {},
                move |outcome| {
                    let fallback_cb = Arc::clone(&fallback_cb);
                    async move {
                        *fallback_cb.lock().unwrap() = Some(outcome);
                        Ok(NativeNextTurn::Stop)
                    }
                },
            )
            .await?;
        assert_eq!(
            *fallback_reply.lock().unwrap(),
            Some(NativeTurnOutcome::Completed {
                reply: "legacy:hello".into(),
                message_id: None,
            })
        );
        Ok(())
    }
}
