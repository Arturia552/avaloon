use super::{Config, Error, Manager, partial::TurnWatchdog};
use crate::process::{
    AgentSession, Cancellation, CodexPolicy, ExecutionTimeouts, NativeNextTurn, NativeTurnControl,
    NativeTurnOutcome, NativeTurnRequest, SessionPurpose, TaskControl, TaskRunError,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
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
async fn usage_queued_before_turn_start_keeps_model_and_last_trusted_counts() -> anyhow::Result<()>
{
    use crate::process::{Invocation, RoleConfig, Subagents};

    let config = server(
        r#"
        const threadId = '283efe9a-38da-4fa6-91df-caf472044b13', turnId = 'turn-1';
        if (method === 'thread/start') return send({id,result:{thread:{id:threadId},model:'model-a'}});
        if (method === 'thread/unsubscribe') return send({id,result:{}});
        assert.equal(method, 'turn/start');
        const sample = (total, used) => send({method:'thread/tokenUsage/updated',params:{
            threadId, turnId, tokenUsage:{modelContextWindow:100, total,last:{totalTokens:used}}
        }});
        sample({totalTokens:30}, 20);
        sample({totalTokens:100,inputTokens:0,cachedInputTokens:0,outputTokens:0,reasoningOutputTokens:0}, 70);
        send({id,result:{threadId,turn:{id:turnId,status:'inProgress'}}});
        send({method:'error',params:{threadId,turnId,willRetry:false,error:{codexErrorInfo:'contextWindowExceeded'}}});
        "#,
    );
    let policy = CodexPolicy::Worker(Subagents::Disabled);
    let request = policy.request(
        &RoleConfig::default(),
        &Invocation {
            dir: &config.cwd,
            system_prompt: None,
            prompt: "run",
            schema: None,
            images: &[],
        },
        AgentSession::New,
        None,
        None,
    )?;
    let mut events = Vec::new();
    let error = Manager::default()
        .execute(
            config,
            policy,
            request,
            None,
            &Cancellation::default(),
            |event| {
                if matches!(
                    event["kind"].as_str(),
                    Some("usage" | "usage_partial" | "context_usage")
                ) {
                    events.push(event);
                }
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("contextWindowExceeded"));
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["used"], 20);
    assert_eq!(events[1]["source"], "unknown");
    assert_eq!(events[2]["kind"], "usage_partial");
    assert_eq!(events[2]["total"], 30);
    assert_eq!(events[2]["sampledAt"], events[0]["sampledAt"]);
    for event in events {
        assert_eq!(event["model"], "model-a");
        assert_eq!(event["turnId"], "turn-1");
        assert_eq!(event["thread"], "283efe9a-38da-4fa6-91df-caf472044b13");
        assert!(event["sampledAt"].is_i64());
    }
    Ok(())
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
