use super::{
    Client, Config, Error, IO_TIMEOUT, LifecyclePolicy, Manager, Route, STOP_CONFIRM_TIMEOUT,
    partial::{TurnWatchdog, read_terminal_status},
};
use crate::process::{
    AgentSession, Cancellation, CodexPolicy, ExecutionTimeouts, NativeNextTurn, NativeTurnControl,
    NativeTurnOutcome, NativeTurnRequest, SessionPurpose, TaskControl, TaskControlEvent,
    TaskInstruction, TaskRunError, codex_events::CodexTurn, codex_policy::CodexRequest,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::oneshot, time::timeout};

fn server(body: &str) -> Config {
    let script = r#"
        const assert = require('node:assert/strict');
        const send = frame => console.log(JSON.stringify(frame));
        assert.equal(process.argv[1], 'app-server');
        let phase = 0, saved;
        require('node:readline').createInterface({input: process.stdin}).on('line', line => {
            const frame = JSON.parse(line);
            const {id, method, params} = frame;
            if (phase === 0) {
                assert.equal(method, 'initialize');
                assert.ok(params.clientInfo.name);
                phase++;
                return send({id, result: {userAgent: 'mock'}});
            }
            if (phase === 1) {
                assert.deepEqual(frame, {method:'initialized'});
                phase++;
                return;
            }
            assert.notEqual(method, 'initialize');
            assert.notEqual(method, 'initialized');
            BODY
        });
    "#
    .replace("BODY", body);
    Config {
        program: "node".into(),
        args: vec!["-e".into(), script.into()],
        cwd: std::env::current_dir().unwrap(),
        env: BTreeMap::new(),
    }
}

#[tokio::test]
async fn worker_rejects_unconfirmed_resume_and_fork_before_turn() -> anyhow::Result<()> {
    use crate::process::{AgentSession, Invocation, RoleConfig, Subagents};
    let config = server(
        r#"
        if (method === 'thread/unsubscribe') return send({id,result:{}});
        assert.ok(method === 'thread/resume' || method === 'thread/fork');
        const parent = params.threadId, child = '57aa4bf8-c7c5-453d-8017-8b504ba87113';
        const thread = {id:child, forkedFromId:parent, cwd:params.cwd};
        switch (params.model) {
            case 'same': thread.id = parent; break;
            case 'wrong-parent': thread.forkedFromId = child; break;
            case 'missing-parent': delete thread.forkedFromId; break;
            case 'wrong-dir': thread.cwd = require('node:path').dirname(params.cwd); break;
            case 'missing': return send({id,error:{code:-32602,message:'thread not found'}});
        }
        send({id,result:{cwd:params.cwd,thread}});
        "#,
    );
    let manager = Manager::default();
    let policy = CodexPolicy::Worker(Subagents::Disabled);
    let args = Invocation {
        dir: &config.cwd,
        system_prompt: None,
        prompt: "repair",
        schema: None,
        images: &[],
    };
    let thread = "283efe9a-38da-4fa6-91df-caf472044b13";
    let resume = AgentSession::Resume {
        thread,
        session_model: None,
        model_override: false,
        effort_override: false,
    };
    let fork = AgentSession::Fork {
        thread,
        session_model: None,
        model_override: false,
        effort_override: false,
    };
    for (mode, case, expected) in [
        (resume, "wrong-id", "未确认原任务会话"),
        (resume, "missing", "thread not found"),
        (fork, "same", "派生"),
        (fork, "wrong-parent", "派生"),
        (fork, "missing-parent", "派生"),
        (fork, "wrong-dir", "工作目录"),
    ] {
        let mut request = policy.request(&RoleConfig::default(), &args, mode, None, None)?;
        request.thread["model"] = json!(case);
        let error = manager
            .execute(
                config.clone(),
                policy,
                request,
                None,
                &Cancellation::default(),
                |_| panic!("unexpected turn for {case}"),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{case}: {error}");
    }
    Ok(())
}

#[tokio::test]
async fn disconnect_fails_all_calls_without_replay_and_next_connect_rebuilds() {
    let manager = Manager::default();
    let config = server(
        r#"
        if (method === 'broken') return send({id});
        if (!saved) { saved = id; return; }
        process.exit(0);
    "#,
    );
    let client = manager.connect(config.clone()).await.unwrap();
    let (a, b) = tokio::join!(
        client.request("one", json!({}), IO_TIMEOUT),
        client.request("two", json!({}), IO_TIMEOUT)
    );
    for result in [a, b] {
        assert!(
            matches!(result, Err(Error::OutcomeUnknown { cause, .. }) if matches!(*cause, Error::Disconnected(_)))
        );
    }
    let rebuilt = manager.connect(config).await.unwrap();
    let error = rebuilt
        .request("broken", json!({}), IO_TIMEOUT)
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::OutcomeUnknown {cause, ..} if matches!(*cause, Error::Protocol(_)))
    );
}

fn worker_new_request(dir: &Path) -> anyhow::Result<(CodexPolicy, CodexRequest)> {
    use crate::process::{AgentSession, Invocation, RoleConfig, Subagents};
    let policy = CodexPolicy::Worker(Subagents::Disabled);
    let args = Invocation {
        dir,
        system_prompt: None,
        prompt: "go",
        schema: None,
        images: &[],
    };
    let request = policy.request(&RoleConfig::default(), &args, AgentSession::New, None, None)?;
    Ok((policy, request))
}

#[tokio::test]
async fn task_setup_failure_preserves_the_cause_and_allows_retry() -> anyhow::Result<()> {
    let config = server(
        r#"
        assert.equal(method, 'thread/start');
        send({id, error: {code: -32603, message: 'setup failed'}});
        "#,
    );
    let (policy, request) = worker_new_request(&config.cwd)?;
    let cancel = Cancellation::default();
    let (_sender, control) = TaskControl::channel(&cancel);
    let error = Manager::default()
        .execute(config, policy, request, Some(control), &cancel, |_| {})
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<TaskRunError>(),
        Some(&TaskRunError::NotStarted)
    );
    assert!(matches!(error.downcast_ref::<Error>(), Some(Error::Rpc(_))));
    Ok(())
}

#[tokio::test]
async fn turn_start_distinguishes_rejection_unknown_outcome_and_recovered_target()
-> anyhow::Result<()> {
    let config = server(
        r#"
        assert.equal(method, 'turn/start');
        const threadId = params.threadId;
        const turn = {id: 'turn-1', status: 'inProgress'};
        switch (params.scenario) {
            case 'reject': return send({id, error: {code: -32602, message: 'invalid input'}});
            case 'internal': return send({id, error: {code: -32603, message: 'internal'}});
            case 'wrong': return send({id, result: {threadId: 'other', turn}});
            case 'missing': return send({id, result: {threadId, turn: {}}});
            case 'conflict':
                send({method: 'turn/started', params: {threadId, turn}});
                return send({id, result: {threadId, turn: {...turn, id: 'other'}}});
            case 'failed':
                return send({id, result: {threadId, turn: {...turn, status: 'failed'}}});
            case 'recover':
                send({method: 'turn/started', params: {threadId, turn}});
                return send({method: 'turn/completed', params: {
                    threadId, turn: {...turn, status: 'interrupted'}
                }});
            case 'lost': return process.exit(0);
            default: assert.fail(params.scenario);
        }
        "#,
    );
    let manager = Manager::default();
    let client = manager.connect(config).await?;
    let cancel = Cancellation::default();
    for scenario in [
        "cwd", "reject", "internal", "wrong", "missing", "conflict", "failed", "recover", "lost",
    ] {
        let (_sender, mut control) = TaskControl::channel(&cancel);
        let (tx, rx) = std::sync::mpsc::channel();
        control.record_stops(Box::new(move |target, _| {
            tx.send(target.clone()).unwrap();
            Ok(())
        }));
        let mut params = json!({"scenario":scenario, "cwd":"."});
        if scenario == "cwd" {
            params["cwd"] = Value::Null;
        }
        let error = client
            .run_turn(
                "thread",
                params,
                Duration::from_secs(1),
                TurnWatchdog::for_session(SessionPurpose::Simplify),
                Some(control),
                &cancel,
                &mut |_| {},
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<TaskRunError>().copied(),
            matches!(scenario, "cwd" | "reject").then_some(TaskRunError::NotStarted),
            "{scenario}: {error:#}"
        );
        if matches!(scenario, "failed" | "recover") {
            let target = rx.try_recv()?;
            assert_eq!(target.thread, "thread");
            assert_eq!(target.turn_id.as_deref(), Some("turn-1"));
        } else {
            assert!(rx.try_recv().is_err(), "{scenario}");
        }
        if scenario == "lost" {
            assert!(matches!(
                error.downcast_ref::<Error>(),
                Some(Error::OutcomeUnknown { .. })
            ));
        }
    }
    Ok(())
}

#[tokio::test]
async fn deferred_board_messages_keep_the_turn_and_control_channel_alive() -> anyhow::Result<()> {
    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        const turnId = 'turn-1';
        if (method === 'thread/start') {
            return send({id, result: {thread: {id: threadId, ephemeral: false}}});
        }
        if (method === 'turn/start') {
            assert.equal(saved, undefined);
            saved = true;
            return send({id, result: {threadId, turn: {id: turnId, status: 'inProgress'}}});
        }
        if (method === 'turn/steer') {
            assert.equal(params.threadId, threadId);
            assert.equal(params.expectedTurnId, turnId);
            assert.equal(params.input.length, 1);
            switch (params.input[0].text) {
                case 'reject': return send({id, error: {code: -32000, message: 'busy'}});
                case 'wrong turn': return send({id, result: {turnId: 'other'}});
                case 'wrong thread': return send({id, result: {threadId: 'other', turnId}});
                case 'timeout': return;
                case 'accepted':
                    send({id, result: {threadId, turnId}});
                    return send({method: 'turn/completed', params: {threadId, turn: {
                        id: turnId, status: 'completed', items: [
                            {id: 'answer', type: 'agentMessage', phase: 'final_answer', text: 'ok'}
                        ]
                    }}});
            }
        }
        if (method === 'thread/unsubscribe') return send({id, result: {}});
        assert.fail(method);
        "#,
    );
    let manager = Manager::default();
    let (policy, request) = worker_new_request(&config.cwd)?;
    let cancel = Cancellation::default();
    let (sender, control) = TaskControl::channel(&cancel);
    let (result, ()) = tokio::join!(
        manager.execute(config, policy, request, Some(control), &cancel, |_| {}),
        async {
            for prompt in [
                "reject",
                "wrong turn",
                "wrong thread",
                "timeout",
                "accepted",
            ] {
                let mut receipt = sender
                    .notify(
                        TaskInstruction::AppendBoard {
                            prompt: prompt.into(),
                        },
                        &cancel,
                    )
                    .expect("control still open");
                let expected = if prompt == "accepted" {
                    TaskControlEvent::Appended
                } else {
                    TaskControlEvent::Deferred
                };
                assert_eq!(receipt.recv().await, Some(expected), "{prompt}");
                assert_eq!(receipt.recv().await, None);
            }
        }
    );
    assert_eq!(result?, "ok");
    assert!(!cancel.is_cancelled());
    Ok(())
}

#[tokio::test]
async fn interrupt_accepts_late_evidence_but_user_cancellation_wins() -> anyhow::Result<()> {
    for mode in ["event", "query", "cancel"] {
        let config = server(
            &r#"
            const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
            const turnId = 'turn-1';
            if (method === 'thread/start') {
                return send({id, result: {thread: {id: threadId, ephemeral: false}}});
            }
            if (method === 'turn/start') {
                return send({id, result: {threadId, turn: {id: turnId, status: 'inProgress'}}});
            }
            if (method === 'turn/interrupt') {
                assert.deepEqual(params, {threadId, turnId});
                assert.equal(saved, undefined);
                saved = true;
                send({method: 'thread/closed', params: {threadId}});
                return send({method: 'turn/completed', params: {
                    threadId, turnId, turn: {id: 'other', status: 'interrupted'}
                }});
            }
            if (method === 'thread/read') {
                assert.equal(saved, true);
                assert.deepEqual(params, {threadId, includeTurns: true});
                if ('MODE' === 'query') {
                    return send({id, result: {thread: {
                        id: threadId, turns: [{id: turnId, status: 'failed'}]
                    }}});
                }
                return send({method: 'turn/completed', params: {
                    threadId, turn: {id: turnId, status: 'interrupted'}
                }});
            }
            if (method === 'thread/unsubscribe') return send({id, result: {}});
            assert.fail(method);
        "#
            .replace("MODE", mode),
        );
        let manager = Manager::default();
        let (policy, request) = worker_new_request(&config.cwd)?;
        let cancel = Cancellation::default();
        let (sender, control) = TaskControl::channel(&cancel);
        let mut receipt = sender.notify(TaskInstruction::Interrupt, &cancel).unwrap();
        let mut events = Vec::new();
        let (result, ()) = tokio::join!(
            manager.execute_with_watchdog(
                config,
                policy,
                request,
                TurnWatchdog {
                    timeouts: ExecutionTimeouts::none(),
                    stop_confirm: Duration::from_millis(500),
                },
                Some(control),
                &cancel,
                |event| events.push(event),
            ),
            async {
                assert_eq!(receipt.recv().await, Some(TaskControlEvent::WaitingForStop));
                assert_eq!(
                    receipt.recv().await,
                    Some(TaskControlEvent::StopUnconfirmed)
                );
                if mode == "cancel" {
                    cancel.cancel();
                    assert_eq!(receipt.recv().await, None);
                } else {
                    assert_eq!(receipt.recv().await, Some(TaskControlEvent::StopConfirmed));
                }
            }
        );
        assert_eq!(result.unwrap_err().to_string(), "已停止");
        let expected = if mode == "query" {
            "failed"
        } else {
            "interrupted"
        };
        assert!(
            events
                .iter()
                .any(|e| e["kind"] == "turn_status" && e["status"] == expected)
        );
    }
    Ok(())
}

#[tokio::test]
async fn disconnect_without_instance_evidence_cannot_confirm_stop() {
    let (client, _rx) = Client::new(LifecyclePolicy::default());
    let mut events = client.subscribe(Route::Thread("thread".into()));
    let mut turn = CodexTurn::new("thread", "turn", None);
    client.close(Error::Disconnected("lost".into()));
    assert_eq!(
        client
            .interrupt("thread", "turn", &mut events, &mut turn, &mut |_| {})
            .await,
        None
    );
}

#[test]
fn stop_query_requires_an_unambiguous_terminal_turn_on_the_original_thread() {
    let mut reply = json!({"thread":{"id":"thread","turns":[
        {"id":"target","status":"inProgress"}, {"id":"other","status":"completed"}
    ]}});
    assert_eq!(read_terminal_status(&reply, "thread", "target"), None);
    assert_eq!(read_terminal_status(&reply, "wrong", "other"), None);
    assert_eq!(read_terminal_status(&reply, "thread", "missing"), None);
    reply["thread"]["turns"][0]["status"] = json!("completed");
    assert_eq!(
        read_terminal_status(&reply, "thread", "target"),
        Some("completed")
    );
    reply["thread"]["turns"][0]["threadId"] = json!("wrong");
    assert_eq!(read_terminal_status(&reply, "thread", "target"), None);
    reply["thread"]["turns"][1]["id"] = json!("target");
    assert_eq!(read_terminal_status(&reply, "thread", "target"), None);
}

#[tokio::test]
async fn intervene_without_turn_completed_times_out_and_reports_stop_unconfirmed()
-> anyhow::Result<()> {
    assert_eq!(STOP_CONFIRM_TIMEOUT, Duration::from_secs(5));
    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        if (method === 'thread/start') {
            return send({id, result: {cwd: params.cwd, thread: {id: threadId, cwd: params.cwd, ephemeral: false}}});
        }
        if (method === 'turn/start') {
            const turn = {id: 'turn-1', status: 'inProgress', error: null};
            send({id, result: {threadId, turn}});
            return send({method: 'turn/started', params: {threadId, turn}});
        }
        if (method === 'turn/interrupt' || method === 'thread/unsubscribe' || method === 'ping') {
            return send({id, result: {}});
        }
        "#,
    );
    let manager = Manager::default();
    let (policy, request) = worker_new_request(&config.cwd)?;
    let (other, _lease) = manager
        .connect_session(config.clone(), Some(policy))
        .await?;
    let cancel = Cancellation::default();
    let (sender, control) = TaskControl::channel(&cancel);
    let (started_tx, started_rx) = oneshot::channel::<()>();
    let mut started_tx = Some(started_tx);
    let mut events = Vec::new();
    let watchdog = TurnWatchdog {
        timeouts: ExecutionTimeouts::none(),
        stop_confirm: Duration::from_millis(250),
    };

    let (exec_res, (first, second)) = tokio::join!(
        manager.execute_with_watchdog(
            config,
            policy,
            request,
            watchdog,
            Some(control),
            &cancel,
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
                .notify(TaskInstruction::Interrupt, &cancel)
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

    assert!(!cancel.is_cancelled());
    assert_eq!(first, Some(TaskControlEvent::WaitingForStop));
    assert_eq!(second, Some(TaskControlEvent::StopUnconfirmed));
    assert!(other.request("ping", json!({}), IO_TIMEOUT).await.is_ok());
    let err = exec_res.unwrap_err().to_string();
    assert!(err.contains("未能确认 Codex 轮次已停止"), "{err}");
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "turn_status" && e["status"] == "unknown"),
        "{events:?}"
    );
    Ok(())
}

#[tokio::test]
async fn intervene_with_turn_completed_reports_stop_confirmed() -> anyhow::Result<()> {
    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        if (method === 'thread/start') {
            return send({id, result: {cwd: params.cwd, thread: {id: threadId, cwd: params.cwd, ephemeral: false}}});
        }
        if (method === 'turn/start') {
            const turn = {id: 'turn-1', status: 'inProgress', error: null};
            send({id, result: {threadId, turn}});
            return send({method: 'turn/started', params: {threadId, turn}});
        }
        if (method === 'turn/interrupt') {
            send({id, result: {}});
            return send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    turn: {id: 'turn-1', status: 'interrupted', error: null, items: []},
                },
            });
        }
        if (method === 'thread/unsubscribe') {
            return send({id, result: {}});
        }
        "#,
    );
    let manager = Manager::default();
    let (policy, request) = worker_new_request(&config.cwd)?;
    let cancel = Cancellation::default();
    let (sender, control) = TaskControl::channel(&cancel);
    let (started_tx, started_rx) = oneshot::channel::<()>();
    let mut started_tx = Some(started_tx);
    let mut events = Vec::new();
    let watchdog = TurnWatchdog {
        timeouts: ExecutionTimeouts::none(),
        stop_confirm: Duration::from_secs(1),
    };

    let (exec_res, (first, second)) = tokio::join!(
        manager.execute_with_watchdog(
            config,
            policy,
            request,
            watchdog,
            Some(control),
            &cancel,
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
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "turn_status" && e["status"] == "interrupted"),
        "{events:?}"
    );
    Ok(())
}

#[tokio::test]
async fn run_turn_watchdog_silence_and_total_timeout() -> anyhow::Result<()> {
    let silent_config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        if (method === 'thread/start') {
            return send({id, result: {cwd: params.cwd, thread: {id: threadId, cwd: params.cwd, ephemeral: false}}});
        }
        if (method === 'turn/start') {
            const turn = {id: 'turn-1', status: 'inProgress', error: null};
            send({id, result: {threadId, turn}});
            return send({method: 'turn/started', params: {threadId, turn}});
        }
        if (method === 'turn/interrupt') {
            send({id, result: {}});
            return send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    turn: {id: 'turn-1', status: 'interrupted', error: null, items: []},
                },
            });
        }
        if (method === 'thread/unsubscribe') {
            return send({id, result: {}});
        }
        "#,
    );
    let manager = Manager::default();
    let (policy, request) = worker_new_request(&silent_config.cwd)?;
    let mut events = Vec::new();
    let err = manager
        .execute_with_watchdog(
            silent_config,
            policy,
            request,
            TurnWatchdog {
                timeouts: ExecutionTimeouts::new(
                    Some(Duration::from_millis(350)),
                    Some(Duration::from_secs(10)),
                ),
                stop_confirm: Duration::from_secs(1),
            },
            None,
            &Cancellation::default(),
            |event| events.push(event),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("静默超时"), "expected silence timeout: {err}");
    assert!(!err.contains("未能确认"), "interrupt should confirm: {err}");
    assert_ne!(err, "已停止");
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "turn_status" && e["status"] == "interrupted"),
        "{events:?}"
    );

    let total_config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        if (method === 'thread/start') {
            return send({id, result: {cwd: params.cwd, thread: {id: threadId, cwd: params.cwd, ephemeral: false}}});
        }
        if (method === 'turn/start') {
            const turn = {id: 'turn-1', status: 'inProgress', error: null};
            send({id, result: {threadId, turn}});
            send({method: 'turn/started', params: {threadId, turn}});
            saved = setInterval(() => {
                send({
                    method: 'item/agentMessage/delta',
                    params: {threadId, turnId: 'turn-1', itemId: 'msg-1', delta: 'x'},
                });
            }, 80);
            return;
        }
        if (method === 'turn/interrupt') {
            if (saved) clearInterval(saved);
            return send({id, result: {}});
        }
        if (method === 'thread/unsubscribe') {
            return send({id, result: {}});
        }
        "#,
    );
    let manager = Manager::default();
    let (policy, request) = worker_new_request(&total_config.cwd)?;
    let mut events = Vec::new();
    let err = manager
        .execute_with_watchdog(
            total_config,
            policy,
            request,
            TurnWatchdog {
                timeouts: ExecutionTimeouts::new(
                    Some(Duration::from_millis(450)),
                    Some(Duration::from_millis(950)),
                ),
                stop_confirm: Duration::from_millis(250),
            },
            None,
            &Cancellation::default(),
            |event| events.push(event),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("总时长超时"), "expected total timeout: {err}");
    assert!(
        !err.contains("静默超时"),
        "unexpected silence timeout: {err}"
    );
    assert!(
        err.contains("未能确认 Codex 轮次已停止"),
        "expected unconfirmed stop detail: {err}"
    );
    assert_ne!(err, "已停止");
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "turn_status" && e["status"] == "unknown"),
        "{events:?}"
    );
    Ok(())
}

#[tokio::test]
async fn board_mcp_injected_across_start_resume_fork_while_reusing_app_server_pool()
-> anyhow::Result<()> {
    use crate::process::{AgentSession, BoardMcpEndpoint, Invocation, RoleConfig, Subagents};

    let config = server(
        r#"
        const firstId = '283efe9a-38da-4fa6-91df-caf472044b13';
        const forkedId = '57aa4bf8-c7c5-453d-8017-8b504ba87113';
        saved ??= { seq: 0, threads: new Map() };
        if (method === 'thread/start' || method === 'thread/resume' || method === 'thread/fork') {
            const board = params.config?.mcp_servers?.workbench_board;
            assert.ok(board, `missing workbench_board in ${method}`);
            assert.equal(board.enabled, true);
            assert.equal(board.required, true);
            assert.ok(board.url.endsWith('/mcp'));
            const auth = board.http_headers?.Authorization;
            assert.ok(auth && auth.startsWith('Bearer '), `bad auth header: ${auth}`);
            const threadId = method === 'thread/fork'
                ? forkedId
                : (method === 'thread/resume' ? params.threadId : firstId);
            saved.threads.set(threadId, `${process.pid}:${method}:${auth}`);
            const thread = { id: threadId, cwd: params.cwd, ephemeral: false };
            if (method === 'thread/fork') thread.forkedFromId = params.threadId;
            assert.equal(params.sandbox, undefined, `unexpected sandbox override in ${method}`);
            assert.equal(params.approvalPolicy, undefined, `unexpected approvalPolicy override in ${method}`);
            const result = {
                cwd: params.cwd,
                approvalPolicy: 'on-request',
                sandbox: { type: 'workspaceWrite', networkAccess: true },
                thread,
            };
            return send({ id, result });
        }
        if (method === 'turn/start') {
            assert.equal(params.approvalPolicy, undefined, 'unexpected turn approvalPolicy override');
            assert.equal(params.sandboxPolicy, undefined, 'unexpected turn sandboxPolicy override');
            saved.seq += 1;
            const turnId = `turn-${saved.seq}`;
            const summary = saved.threads.get(params.threadId);
            const turn = { id: turnId, status: 'inProgress', error: null };
            send({ id, result: { threadId: params.threadId, turn } });
            send({ method: 'turn/started', params: { threadId: params.threadId, turn } });
            send({
                method: 'item/completed',
                params: {
                    threadId: params.threadId,
                    turnId,
                    item: { id: `msg-${saved.seq}`, type: 'agentMessage', phase: 'final_answer', text: summary },
                },
            });
            return send({
                method: 'turn/completed',
                params: {
                    threadId: params.threadId,
                    turnId,
                    turn: { id: turnId, status: 'completed', error: null, items: [] },
                },
            });
        }
        if (method === 'thread/unsubscribe') {
            return send({ id, result: {} });
        }
        "#,
    );
    let manager = Manager::default();
    let args = Invocation {
        dir: &config.cwd,
        system_prompt: None,
        prompt: "go",
        schema: None,
        images: &[],
    };
    let ep1 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-worker-1");
    let ep2 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-worker-2");
    let ep3 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-worker-3");
    let thread_id = "283efe9a-38da-4fa6-91df-caf472044b13";

    // Worker start, resume, and fork with distinct tokens all reuse one app-server process.
    let worker_policy = CodexPolicy::Worker(Subagents::Disabled);
    let r_start = manager
        .execute(
            config.clone(),
            worker_policy,
            worker_policy.request(
                &RoleConfig::default(),
                &args,
                AgentSession::New,
                None,
                Some(&ep1),
            )?,
            None,
            &Cancellation::default(),
            |_| {},
        )
        .await?;
    let r_resume = manager
        .execute(
            config.clone(),
            worker_policy,
            worker_policy.request(
                &RoleConfig::default(),
                &args,
                AgentSession::Resume {
                    thread: thread_id,
                    session_model: None,
                    model_override: false,
                    effort_override: false,
                },
                None,
                Some(&ep2),
            )?,
            None,
            &Cancellation::default(),
            |_| {},
        )
        .await?;
    let r_fork = manager
        .execute(
            config.clone(),
            worker_policy,
            worker_policy.request(
                &RoleConfig::default(),
                &args,
                AgentSession::Fork {
                    thread: thread_id,
                    session_model: None,
                    model_override: false,
                    effort_override: false,
                },
                None,
                Some(&ep3),
            )?,
            None,
            &Cancellation::default(),
            |_| {},
        )
        .await?;

    let pid_start = r_start.split(':').next().unwrap();
    let pid_resume = r_resume.split(':').next().unwrap();
    let pid_fork = r_fork.split(':').next().unwrap();
    assert_eq!(pid_start, pid_resume);
    assert_eq!(pid_resume, pid_fork);
    assert!(
        r_start.ends_with(":thread/start:Bearer tok-worker-1"),
        "{r_start}"
    );
    assert!(
        r_resume.ends_with(":thread/resume:Bearer tok-worker-2"),
        "{r_resume}"
    );
    assert!(
        r_fork.ends_with(":thread/fork:Bearer tok-worker-3"),
        "{r_fork}"
    );

    // ReadOnly policy also injects workbench_board and reuses its own pooled app-server across tokens.
    let ro_policy = CodexPolicy::ReadOnly;
    let ro_ep1 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-ro-1");
    let ro_ep2 = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-ro-2");
    let ro1 = manager
        .execute(
            config.clone(),
            ro_policy,
            ro_policy.request(
                &RoleConfig::default(),
                &args,
                AgentSession::New,
                None,
                Some(&ro_ep1),
            )?,
            None,
            &Cancellation::default(),
            |_| {},
        )
        .await?;
    let ro2_request = ro_policy.request(
        &RoleConfig::default(),
        &args,
        AgentSession::New,
        None,
        Some(&ro_ep2),
    )?;
    let ro2 = manager
        .execute(
            config,
            ro_policy,
            ro2_request,
            None,
            &Cancellation::default(),
            |_| {},
        )
        .await?;
    assert_eq!(
        ro1.split(':').next().unwrap(),
        ro2.split(':').next().unwrap()
    );
    assert!(ro1.ends_with(":thread/start:Bearer tok-ro-1"), "{ro1}");
    assert!(ro2.ends_with(":thread/start:Bearer tok-ro-2"), "{ro2}");
    Ok(())
}

#[tokio::test]
async fn restricted_codex_policies_disable_board_mcp_even_when_endpoint_supplied()
-> anyhow::Result<()> {
    use crate::process::{AgentSession, BoardMcpEndpoint, Invocation, RoleConfig};

    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        if (method === 'config/read') {
            return send({ id, result: { config: { mcp_servers: { workbench_board: { url: 'http://127.0.0.1:1/mcp' }, docs: {} } } } });
        }
        if (method === 'thread/start') {
            assert.equal(params.sandbox, undefined, 'unexpected sandbox override');
            assert.equal(params.approvalPolicy, undefined, 'unexpected approvalPolicy override');
            assert.deepEqual(params.config.mcp_servers, {
                workbench_board: { enabled: false },
                docs: { enabled: false },
            });
            return send({
                id,
                result: {
                    cwd: params.cwd,
                    approvalPolicy: 'on-request',
                    sandbox: { type: 'workspaceWrite', networkAccess: true },
                    thread: { id: threadId, cwd: params.cwd, ephemeral: true },
                },
            });
        }
        if (method === 'turn/start') {
            assert.equal(params.approvalPolicy, undefined, 'unexpected turn approvalPolicy override');
            assert.equal(params.sandboxPolicy, undefined, 'unexpected turn sandboxPolicy override');
            const turn = { id: 'turn-1', status: 'inProgress', error: null };
            send({ id, result: { threadId, turn } });
            send({ method: 'turn/started', params: { threadId, turn } });
            send({
                method: 'item/completed',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    item: { id: 'msg-1', type: 'agentMessage', phase: 'final_answer', text: 'isolated' },
                },
            });
            return send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    turn: { id: 'turn-1', status: 'completed', error: null, items: [] },
                },
            });
        }
        if (method === 'thread/unsubscribe') {
            return send({ id, result: {} });
        }
        "#,
    );
    let manager = Manager::default();
    let args = Invocation {
        dir: &config.cwd,
        system_prompt: None,
        prompt: "question",
        schema: None,
        images: &[],
    };
    let ep = BoardMcpEndpoint::new("http://127.0.0.1:40001/mcp", "tok-blocked");
    for policy in [CodexPolicy::SourceQuestion, CodexPolicy::ComposerPredict] {
        let reply = manager
            .execute(
                config.clone(),
                policy,
                policy.request(
                    &RoleConfig::default(),
                    &args,
                    AgentSession::Ephemeral,
                    None,
                    Some(&ep),
                )?,
                None,
                &Cancellation::default(),
                |_| {},
            )
            .await?;
        assert_eq!(reply, "isolated");
    }
    Ok(())
}

#[test]
fn turn_watchdog_for_session_disables_silence_only_for_simplify() {
    use crate::process::{DEFAULT_AGENT_SILENCE_TIMEOUT, DEFAULT_AGENT_TOTAL_TIMEOUT, Subagents};

    let defaults = ExecutionTimeouts::agent_defaults();
    let simplify = TurnWatchdog::for_session_with_timeouts(SessionPurpose::Simplify, defaults);
    assert_eq!(simplify.timeouts.silence, None);
    assert_eq!(simplify.timeouts.total, Some(DEFAULT_AGENT_TOTAL_TIMEOUT));
    assert_eq!(simplify.stop_confirm, STOP_CONFIRM_TIMEOUT);

    let review = TurnWatchdog::for_session_with_timeouts(SessionPurpose::CandidateReview, defaults);
    assert_eq!(review.timeouts.silence, Some(DEFAULT_AGENT_SILENCE_TIMEOUT));
    assert_eq!(review.timeouts.total, Some(DEFAULT_AGENT_TOTAL_TIMEOUT));

    for policy in [
        CodexPolicy::Worker(Subagents::Disabled),
        CodexPolicy::ReadOnly,
        CodexPolicy::Coordinator,
    ] {
        let standard = TurnWatchdog::for_session_with_timeouts(policy.into(), defaults);
        assert_eq!(standard.timeouts, defaults);
    }

    let env_timeouts = ExecutionTimeouts::agent_with_env(|key| match key {
        "WORKBENCH_AGENT_SILENCE_TIMEOUT_SECS" => Some("120".into()),
        "WORKBENCH_AGENT_TOTAL_TIMEOUT_SECS" => Some("1800".into()),
        _ => None,
    });
    let simplify_env =
        TurnWatchdog::for_session_with_timeouts(SessionPurpose::Simplify, env_timeouts);
    assert_eq!(simplify_env.timeouts.silence, None);
    assert_eq!(simplify_env.timeouts.total, Some(Duration::from_secs(1800)));

    let review_env =
        TurnWatchdog::for_session_with_timeouts(SessionPurpose::CandidateReview, env_timeouts);
    assert_eq!(review_env.timeouts.silence, Some(Duration::from_secs(120)));
    assert_eq!(review_env.timeouts.total, Some(Duration::from_secs(1800)));

    let disabled_total = ExecutionTimeouts::agent_with_env(|key| match key {
        "WORKBENCH_AGENT_TOTAL_TIMEOUT_SECS" => Some("0".into()),
        _ => None,
    });
    assert_eq!(
        TurnWatchdog::for_session_with_timeouts(SessionPurpose::Simplify, disabled_total).timeouts,
        ExecutionTimeouts::new(None, None)
    );

    let base = ExecutionTimeouts::agent();
    assert_eq!(
        TurnWatchdog::for_session(SessionPurpose::Simplify).timeouts,
        ExecutionTimeouts::new(None, base.total)
    );
    assert_eq!(
        TurnWatchdog::for_session(SessionPurpose::CandidateReview).timeouts,
        base
    );
    assert_eq!(
        TurnWatchdog::for_session(CodexPolicy::Worker(Subagents::Disabled).into()).timeouts,
        base
    );
}

fn codex_native_req(prompt: &str, model: Option<&str>, effort: Option<&str>) -> NativeTurnRequest {
    NativeTurnRequest {
        config: crate::AgentConfig {
            provider: "codex".into(),
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        },
        prompt: prompt.into(),
        system_prompt: None,
        schema: None,
        images: Vec::new(),
    }
}

#[tokio::test]
async fn native_loop_interrupt_continues_in_place_on_same_thread_with_partial_reply_and_settled_tools()
-> anyhow::Result<()> {
    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        saved ??= { starts: 0, turns: 0, unsubscribed: 0 };
        if (method === 'thread/start') {
            saved.starts += 1;
            assert.equal(saved.starts, 1, 'thread/start must only be called once');
            return send({ id, result: { cwd: params.cwd, thread: { id: threadId, cwd: params.cwd, ephemeral: false } } });
        }
        if (method === 'thread/resume') {
            assert.fail('hot continue must not call thread/resume');
        }
        if (method === 'turn/start') {
            assert.equal(params.threadId, threadId);
            assert.equal(saved.unsubscribed, 0, 'must not unsubscribe before hot continue');
            saved.turns += 1;
            const turnId = `turn-${saved.turns}`;
            const turn = { id: turnId, status: 'inProgress', error: null };
            send({ id, result: { threadId, turn } });
            send({ method: 'turn/started', params: { threadId, turn } });
            if (saved.turns === 1) {
                assert.equal(params.input[0].text, 'first native turn');
                send({
                    method: 'item/completed',
                    params: {
                        threadId,
                        turnId,
                        item: { id: 'msg-1', type: 'agentMessage', phase: 'commentary', text: '先定位模块' },
                    },
                });
                send({
                    method: 'item/started',
                    params: {
                        threadId,
                        turnId,
                        item: { id: 'cmd-1', type: 'commandExecution', command: 'cargo check', status: 'inProgress' },
                    },
                });
                send({
                    method: 'item/commandExecution/outputDelta',
                    params: { threadId, turnId, itemId: 'cmd-1', delta: 'compiling...' },
                });
                send({
                    method: 'item/started',
                    params: {
                        threadId,
                        turnId,
                        item: { id: 'msg-2', type: 'agentMessage', phase: 'final_answer' },
                    },
                });
                send({
                    method: 'item/agentMessage/delta',
                    params: { threadId, turnId, itemId: 'msg-2', delta: '发现两处问题：' },
                });
                send({
                    method: 'item/started',
                    params: {
                        threadId,
                        turnId,
                        item: { id: 'mcp-1', type: 'mcpToolCall', server: 'workbench_board', tool: 'board_read', status: 'inProgress' },
                    },
                });
                return;
            }
            assert.equal(saved.turns, 2);
            assert.equal(params.input[0].text, 'second native turn');
            send({
                method: 'item/completed',
                params: {
                    threadId,
                    turnId,
                    item: { id: 'msg-3', type: 'agentMessage', phase: 'final_answer', text: '热接续已回答' },
                },
            });
            return send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId,
                    turn: { id: turnId, status: 'completed', error: null, items: [] },
                },
            });
        }
        if (method === 'turn/interrupt') {
            assert.deepEqual(params, { threadId, turnId: 'turn-1' });
            send({ id, result: {} });
            // Mismatched turnId must be ignored.
            send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId: 'other-turn',
                    turn: { id: 'other-turn', status: 'interrupted', error: null, items: [] },
                },
            });
            send({
                method: 'item/agentMessage/delta',
                params: { threadId, turnId: 'turn-1', itemId: 'msg-2', delta: '1. 队列' },
            });
            return send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    turn: { id: 'turn-1', status: 'interrupted', error: null, items: [] },
                },
            });
        }
        if (method === 'thread/unsubscribe') {
            assert.equal(params.threadId, threadId);
            saved.unsubscribed += 1;
            return send({ id, result: {} });
        }
        assert.fail(`unexpected method ${method}`);
        "#,
    );
    let manager = Manager::default();
    let cancel = Cancellation::default();
    let (sender, control) = NativeTurnControl::channel();
    let (ready_tx, ready_rx) = oneshot::channel::<()>();
    let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let events_sink = Arc::clone(&events);
    let outcomes = Arc::new(Mutex::new(Vec::<NativeTurnOutcome>::new()));
    let outcomes_cb = Arc::clone(&outcomes);
    let dir = config.cwd.clone();

    let (res, ()) = tokio::join!(
        manager.execute_native_loop_with_watchdog(
            config,
            &dir,
            codex_native_req("first native turn", None, None),
            AgentSession::New,
            None,
            TurnWatchdog {
                timeouts: ExecutionTimeouts::none(),
                stop_confirm: Duration::from_secs(2),
            },
            control,
            &cancel,
            move |event| {
                if event["kind"] == "tool"
                    && event["op"] == "codex:turn-1:item:mcp-1"
                    && let Some(tx) = ready_tx.lock().unwrap().take()
                {
                    let _ = tx.send(());
                }
                events_sink.lock().unwrap().push(event);
            },
            move |outcome| {
                let outcomes_cb = Arc::clone(&outcomes_cb);
                async move {
                    let mut list = outcomes_cb.lock().unwrap();
                    let idx = list.len();
                    list.push(outcome.clone());
                    drop(list);
                    if idx == 0 {
                        assert_eq!(
                            outcome,
                            NativeTurnOutcome::Interrupted {
                                partial_reply: "先定位模块\n\n发现两处问题：1. 队列".into(),
                                confirmed: true,
                                transmitted: true,
                            }
                        );
                        Ok(NativeNextTurn::Continue(codex_native_req(
                            "second native turn",
                            None,
                            None,
                        )))
                    } else {
                        assert_eq!(
                            outcome,
                            NativeTurnOutcome::Completed {
                                reply: "热接续已回答".into(),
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
    assert_eq!(outcomes.lock().unwrap().len(), 2);

    let recorded = events.lock().unwrap();
    assert!(
        recorded.iter().any(|e| {
            e["kind"] == "command"
                && e["op"] == "codex:turn-1:item:cmd-1"
                && e["outcome"] == "cancelled"
                && e["output"] == "compiling..."
        }),
        "unfinished command must be settled as cancelled: {recorded:?}"
    );
    assert!(
        recorded.iter().any(|e| {
            e["kind"] == "tool"
                && e["op"] == "codex:turn-1:item:mcp-1"
                && e["outcome"] == "cancelled"
                && e["exit"] == 1
        }),
        "unfinished mcp tool must be settled as cancelled: {recorded:?}"
    );
    assert!(
        recorded.iter().any(|e| e["kind"] == "turn_status"
            && e["turnId"] == "turn-1"
            && e["status"] == "interrupted"),
        "{recorded:?}"
    );
    assert!(
        recorded.iter().any(|e| e["kind"] == "turn_status"
            && e["turnId"] == "turn-2"
            && e["status"] == "completed"),
        "{recorded:?}"
    );
    Ok(())
}

#[tokio::test]
async fn native_loop_pure_stop_returns_partial_reply_and_keeps_server_healthy() -> anyhow::Result<()>
{
    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        if (method === 'thread/start') {
            return send({ id, result: { cwd: params.cwd, thread: { id: threadId, cwd: params.cwd, ephemeral: false } } });
        }
        if (method === 'turn/start') {
            const turn = { id: 'turn-1', status: 'inProgress', error: null };
            send({ id, result: { threadId, turn } });
            send({ method: 'turn/started', params: { threadId, turn } });
            send({
                method: 'item/agentMessage/delta',
                params: { threadId, turnId: 'turn-1', itemId: 'msg-1', delta: '纯停止半截文本' },
            });
            send({
                method: 'item/started',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    item: { id: 's-1', type: 'webSearch', query: 'rust' },
                },
            });
            return;
        }
        if (method === 'turn/interrupt') {
            send({ id, result: {} });
            return send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    turn: { id: 'turn-1', status: 'interrupted', error: null, items: [] },
                },
            });
        }
        if (method === 'thread/unsubscribe') {
            return send({ id, result: {} });
        }
        assert.fail(`unexpected method ${method}`);
        "#,
    );
    let manager = Manager::default();
    let (first, first_lease) = manager
        .connect_session(config.clone(), Some(CodexPolicy::NativeDirect))
        .await?;
    drop(first_lease);
    let cancel = Cancellation::default();
    let (sender, control) = NativeTurnControl::channel();
    let (ready_tx, ready_rx) = oneshot::channel::<()>();
    let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
    let dir = config.cwd.clone();

    let (res, ()) = tokio::join!(
        manager.execute_native_loop_with_watchdog(
            config.clone(),
            &dir,
            codex_native_req("stop me", None, None),
            AgentSession::New,
            None,
            TurnWatchdog {
                timeouts: ExecutionTimeouts::none(),
                stop_confirm: Duration::from_secs(2),
            },
            control,
            &cancel,
            move |event| {
                if event["kind"] == "search"
                    && let Some(tx) = ready_tx.lock().unwrap().take()
                {
                    let _ = tx.send(());
                }
            },
            |outcome| async move {
                assert_eq!(
                    outcome,
                    NativeTurnOutcome::Interrupted {
                        partial_reply: "纯停止半截文本".into(),
                        confirmed: true,
                        transmitted: true,
                    }
                );
                Ok(NativeNextTurn::Stop)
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
    let (second, _second_lease) = manager
        .connect_session(config, Some(CodexPolicy::NativeDirect))
        .await?;
    assert!(
        first.same_connection(&second),
        "confirmed pure stop must not mark Codex server draining"
    );
    Ok(())
}

#[tokio::test]
async fn native_loop_updates_model_and_effort_in_place_on_same_thread() -> anyhow::Result<()> {
    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        saved ??= { turns: 0, unsubscribed: 0 };
        if (method === 'thread/start') {
            assert.equal(params.model, 'gpt-5');
            return send({ id, result: { cwd: params.cwd, thread: { id: threadId, cwd: params.cwd, ephemeral: false } } });
        }
        if (method === 'turn/start') {
            assert.equal(params.threadId, threadId);
            assert.equal(saved.unsubscribed, 0);
            saved.turns += 1;
            const turnId = `turn-${saved.turns}`;
            const turn = { id: turnId, status: 'inProgress', error: null };
            send({ id, result: { threadId, turn } });
            send({ method: 'turn/started', params: { threadId, turn } });
            if (saved.turns === 1) {
                assert.equal(params.model, 'gpt-5');
                assert.equal(params.effort, 'low');
                send({
                    method: 'item/agentMessage/delta',
                    params: { threadId, turnId, itemId: 'm-1', delta: '旧模型输出' },
                });
                send({
                    method: 'item/started',
                    params: {
                        threadId,
                        turnId,
                        item: { id: 't-1', type: 'mcpToolCall', server: 'board', tool: 'read' },
                    },
                });
                return;
            }
            assert.equal(saved.turns, 2);
            assert.equal(params.model, 'gpt-5-mini');
            assert.equal(params.effort, 'high');
            send({
                method: 'item/completed',
                params: {
                    threadId,
                    turnId,
                    item: { id: 'm-2', type: 'agentMessage', phase: 'final_answer', text: 'switched-ok' },
                },
            });
            return send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId,
                    turn: { id: turnId, status: 'completed', error: null, items: [] },
                },
            });
        }
        if (method === 'turn/interrupt') {
            send({ id, result: {} });
            return send({
                method: 'turn/completed',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    turn: { id: 'turn-1', status: 'interrupted', error: null, items: [] },
                },
            });
        }
        if (method === 'thread/unsubscribe') {
            saved.unsubscribed += 1;
            return send({ id, result: {} });
        }
        assert.fail(`unexpected method ${method}`);
        "#,
    );
    let manager = Manager::default();
    let cancel = Cancellation::default();
    let (sender, control) = NativeTurnControl::channel();
    let (ready_tx, ready_rx) = oneshot::channel::<()>();
    let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
    let dir = config.cwd.clone();
    let mut turn = 0usize;

    let (res, ()) = tokio::join!(
        manager.execute_native_loop_with_watchdog(
            config,
            &dir,
            codex_native_req("turn 1", Some("gpt-5"), Some("low")),
            AgentSession::New,
            None,
            TurnWatchdog {
                timeouts: ExecutionTimeouts::none(),
                stop_confirm: Duration::from_secs(2),
            },
            control,
            &cancel,
            move |event| {
                if event["kind"] == "tool"
                    && let Some(tx) = ready_tx.lock().unwrap().take()
                {
                    let _ = tx.send(());
                }
            },
            move |outcome| {
                let current = turn;
                turn += 1;
                async move {
                    if current == 0 {
                        assert_eq!(
                            outcome,
                            NativeTurnOutcome::Interrupted {
                                partial_reply: "旧模型输出".into(),
                                confirmed: true,
                                transmitted: true,
                            }
                        );
                        Ok(NativeNextTurn::Continue(codex_native_req(
                            "turn 2",
                            Some("gpt-5-mini"),
                            Some("high"),
                        )))
                    } else {
                        assert_eq!(
                            outcome,
                            NativeTurnOutcome::Completed {
                                reply: "switched-ok".into(),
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
    Ok(())
}

#[tokio::test]
async fn native_loop_interrupt_timeout_marks_draining_and_returns_unconfirmed() -> anyhow::Result<()>
{
    assert_eq!(STOP_CONFIRM_TIMEOUT, Duration::from_secs(5));
    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13';
        if (method === 'thread/start') {
            return send({ id, result: { cwd: params.cwd, thread: { id: threadId, cwd: params.cwd, ephemeral: false } } });
        }
        if (method === 'turn/start') {
            const turn = { id: 'turn-1', status: 'inProgress', error: null };
            send({ id, result: { threadId, turn } });
            send({ method: 'turn/started', params: { threadId, turn } });
            send({
                method: 'item/agentMessage/delta',
                params: { threadId, turnId: 'turn-1', itemId: 'm-1', delta: '超时半截文本' },
            });
            send({
                method: 'item/started',
                params: {
                    threadId,
                    turnId: 'turn-1',
                    item: { id: 'cmd-hang', type: 'commandExecution', command: 'sleep 60', status: 'inProgress' },
                },
            });
            return;
        }
        if (method === 'turn/interrupt') {
            // Ack interrupt RPC only; never send turn/completed.
            return send({ id, result: {} });
        }
        if (method === 'thread/unsubscribe') {
            return send({ id, result: {} });
        }
        assert.fail(`unexpected method ${method}`);
        "#,
    );
    let manager = Manager::default();
    let (first, first_lease) = manager
        .connect_session(config.clone(), Some(CodexPolicy::NativeDirect))
        .await?;
    drop(first_lease);
    let cancel = Cancellation::default();
    let (sender, control) = NativeTurnControl::channel();
    let (ready_tx, ready_rx) = oneshot::channel::<()>();
    let ready_tx = Arc::new(Mutex::new(Some(ready_tx)));
    let events = Arc::new(Mutex::new(Vec::<Value>::new()));
    let events_sink = Arc::clone(&events);
    let dir = config.cwd.clone();
    let short_watchdog = TurnWatchdog {
        timeouts: ExecutionTimeouts::none(),
        stop_confirm: Duration::from_millis(250),
    };

    let (res, ()) = tokio::join!(
        manager.execute_native_loop_with_watchdog(
            config.clone(),
            &dir,
            codex_native_req("hang", None, None),
            AgentSession::New,
            None,
            short_watchdog,
            control,
            &cancel,
            move |event| {
                if event["kind"] == "command"
                    && event["op"] == "codex:turn-1:item:cmd-hang"
                    && event["exit"].is_null()
                    && let Some(tx) = ready_tx.lock().unwrap().take()
                {
                    let _ = tx.send(());
                }
                events_sink.lock().unwrap().push(event);
            },
            |outcome| async move {
                assert_eq!(
                    outcome,
                    NativeTurnOutcome::Interrupted {
                        partial_reply: "超时半截文本".into(),
                        confirmed: false,
                        transmitted: true,
                    }
                );
                Ok(NativeNextTurn::Stop)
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

    let recorded = events.lock().unwrap();
    assert!(
        recorded.iter().any(|e| {
            e["kind"] == "command"
                && e["op"] == "codex:turn-1:item:cmd-hang"
                && e["outcome"] == "cancelled"
                && e["exit"] == 1
        }),
        "unfinished command must be settled as cancelled on timeout: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|e| e["kind"] == "turn_status" && e["status"] == "unknown"),
        "{recorded:?}"
    );

    let (second, _second_lease) = manager
        .connect_session(config.clone(), Some(CodexPolicy::NativeDirect))
        .await?;
    assert!(
        !first.same_connection(&second),
        "timeout must mark server draining so next session rotates to a fresh app-server"
    );

    // Returning Continue after confirmed=false must fail fast instead of reusing the wedged thread.
    let (sender2, control2) = NativeTurnControl::channel();
    let (ready_tx2, ready_rx2) = oneshot::channel::<()>();
    let ready_tx2 = Arc::new(Mutex::new(Some(ready_tx2)));
    let (res2, ()) = tokio::join!(
        manager.execute_native_loop_with_watchdog(
            config,
            &dir,
            codex_native_req("hang-2", None, None),
            AgentSession::New,
            None,
            short_watchdog,
            control2,
            &cancel,
            move |event| {
                if event["kind"] == "command"
                    && event["exit"].is_null()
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
                Ok(NativeNextTurn::Continue(codex_native_req(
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
    assert!(err.contains("未能确认 Codex 轮次已停止"), "{err}");
    Ok(())
}
