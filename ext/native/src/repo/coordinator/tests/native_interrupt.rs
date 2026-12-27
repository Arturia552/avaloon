use super::*;
use crate::{
    process::{NativeTurnCommand, NativeTurnOutcome},
    repo::{request, request_for, snapshot},
};
use std::{
    sync::{Mutex, mpsc},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(10);

fn cli_name(cli: crate::process::Cli) -> &'static str {
    match cli {
        crate::process::Cli::Codex => "codex",
        crate::process::Cli::Antigravity => "antigravity",
    }
}

#[derive(Debug, Clone)]
struct RecordedTurn {
    provider: String,
    turn_idx: usize,
    is_resume: bool,
    thread: Option<String>,
    prompt: String,
}

fn seed_native_repo(st: &Arc<State>, root: &str, sid: &str, provider: &str) -> Result<()> {
    st.repos.lock().expect("repos lock").insert(
        root.to_owned(),
        json!({"root": root, "branch": "main", "head": "base-sha", "changes": []}),
    );
    let lead_cfg = json!({"provider": provider, "model": null, "effort": null}).to_string();
    st.write(root, |db| {
        db.execute("INSERT OR IGNORE INTO projects(root) VALUES(?)", [root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,lead_config,worker_config)
             VALUES(?1,?2,'新仓库会话','draft',1,'main','base-sha',?3,?3)",
            params![sid, root, lead_cfg],
        )?;
        Ok(())
    })
}

fn find_req<'a>(snap: &'a Value, sid: &str) -> &'a Value {
    snap["requirements"]
        .as_array()
        .expect("requirements array")
        .iter()
        .find(|r| r["id"] == sid)
        .expect("session exists in snapshot")
}

fn session_messages(snap: &Value, sid: &str) -> Vec<Value> {
    snap["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .filter(|m| m["requirement"] == sid)
        .cloned()
        .collect()
}

#[test]
fn native_hot_interrupt_both_engines_preserves_order_and_in_place_thread() -> Result<()> {
    for provider in ["codex", "antigravity"] {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = format!("s-hot-{provider}");
        let thread_id = uuid::Uuid::new_v4().to_string();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let recorded = Arc::clone(&recorded);
            let thread_id = thread_id.clone();
            let release_rx = Arc::clone(&release_rx);
            Arc::get_mut(&mut st)
                .expect("fresh state is unique")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, control, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    if turn_idx == 0 {
                        emit(json!({"kind": "thread", "thread": thread_id}));
                        emit(json!({"kind": "reasoning", "text": "先分析用户问题"}));
                        emit(json!({
                            "kind": "tool",
                            "op": "call-1",
                            "text": "读取配置"
                        }));
                        let _ = ready_tx.send(());
                        let cmd = tokio::runtime::Handle::current()
                            .block_on(tokio::time::timeout(WAIT, control.recv()))?;
                        assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                        release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(WAIT)
                            .expect("release turn 0");
                        emit(json!({
                            "kind": "tool",
                            "op": "call-1",
                            "text": "读取配置",
                            "outcome": "cancelled"
                        }));
                        return Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: "Lead1 半截正文".into(),
                            confirmed: true,
                            transmitted: true,
                        });
                    }
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("Lead2 回复：{}", inv.prompt),
                        message_id: Some("msg-2".into()),
                    })
                },
            ));
        }
        seed_native_repo(&st, &root, &sid, provider)?;

        let _ = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": sid,
                "action": "discuss",
                "text": "User1"
            }),
        )?;
        ready_rx.recv_timeout(WAIT).expect("turn 0 started");

        let mid = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": sid,
                "action": "discuss",
                "text": "User2",
                "mode": "interrupt"
            }),
        )?;
        assert_eq!(
            find_req(&mid, &sid)["interrupting"],
            json!(true),
            "{provider}: interrupting flag must be true while awaiting stop confirm"
        );
        let mid_msgs = session_messages(&mid, &sid);
        assert_eq!(
            mid_msgs.len(),
            1,
            "{provider}: User2 must not enter messages before Lead1[interrupted]"
        );
        assert_eq!(mid_msgs[0]["content"], "User1");

        release_tx.send(()).expect("release turn 0");
        assert!(
            st.drain_timeout(&sid, WAIT),
            "{provider}: analysis job should drain cleanly"
        );

        let after = snapshot(&st, &root)?;
        let req = find_req(&after, &sid);
        assert_eq!(req["interrupting"], json!(false));
        assert_eq!(req["queuedMessages"], json!([]));
        assert_ne!(req["state"], "planning");

        let msgs = session_messages(&after, &sid);
        assert_eq!(
            msgs.len(),
            4,
            "{provider}: expected User1 -> Lead1 -> User2 -> Lead2"
        );
        let ids: Vec<i64> = msgs.iter().map(|m| m["id"].as_i64().unwrap()).collect();
        assert!(
            ids.windows(2).all(|w| w[0] < w[1]),
            "{provider}: message ids must strictly increase: {ids:?}"
        );
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"], "User1");
        assert!(msgs[0].get("interrupted").is_none());

        assert_eq!(msgs[1]["role"], "lead");
        assert_eq!(msgs[1]["content"], "Lead1 半截正文");
        assert_eq!(msgs[1]["interrupted"], json!(true));
        let steps = msgs[1]["analysisSteps"]
            .as_array()
            .expect("interrupted message should retain steps");
        assert!(!steps.is_empty());
        assert!(steps.iter().all(|s| s["running"] == json!(false)));

        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"], "User2");
        assert!(msgs[2].get("interrupted").is_none());

        assert_eq!(msgs[3]["role"], "lead");
        assert_eq!(msgs[3]["content"], "Lead2 回复：User2");
        assert!(msgs[3].get("interrupted").is_none());

        st.read(|db| {
            let analysis_states: Vec<Option<String>> = db
                .prepare("SELECT analysis_state FROM messages WHERE requirement=? ORDER BY id")?
                .query_map([&sid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert!(
                analysis_states.iter().all(Option::is_none),
                "{provider}: analysis_state must never contain 'interrupted' or remain stuck: {analysis_states:?}"
            );
            let saved = storage::load(db, &sid)?.context("saved coordinator thread")?;
            assert!(saved.valid, "{provider}: hot thread must remain valid=1");
            assert_eq!(saved.provider, provider);
            assert_eq!(saved.thread, thread_id);
            assert_eq!(saved.protocol_version, session::NATIVE_DIRECT_PROTOCOL_VERSION);
            assert_eq!(saved.last_message_id, ids[2]);
            Ok(())
        })?;

        let turns = recorded.lock().unwrap();
        assert_eq!(
            turns.len(),
            2,
            "{provider}: expected 2 turns in one hot loop"
        );
        assert_eq!(turns[0].turn_idx, 0);
        assert!(!turns[0].is_resume);
        assert_eq!(turns[0].prompt, "User1");
        assert_eq!(turns[1].turn_idx, 1);
        assert!(turns[1].is_resume);
        assert_eq!(turns[1].thread.as_deref(), Some(thread_id.as_str()));
        assert_eq!(turns[1].prompt, "User2");
    }
    Ok(())
}

#[test]
fn native_empty_interrupt_skips_bubble_and_steps_only_interrupt_persists_collapsed() -> Result<()> {
    // Case A: empty interrupt (no partial_reply, no steps) -> no Lead1 bubble.
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-empty-interrupt";
        let thread_id = uuid::Uuid::new_v4().to_string();
        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let thread_id = thread_id.clone();
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop =
                Some(Box::new(move |_, inv, _, _, turn_idx, control, _, emit| {
                    if turn_idx == 0 {
                        emit(json!({"kind": "thread", "thread": thread_id}));
                        let _ = ready_tx.send(());
                        let cmd = tokio::runtime::Handle::current()
                            .block_on(tokio::time::timeout(WAIT, control.recv()))?;
                        assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                        return Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: "   \n ".into(),
                            confirmed: true,
                            transmitted: true,
                        });
                    }
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("答复 {}", inv.prompt),
                        message_id: None,
                    })
                }));
        }
        seed_native_repo(&st, &root, sid, "antigravity")?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
        )?;
        ready_rx.recv_timeout(WAIT).expect("turn 0 ready");
        request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": sid,
                "action": "discuss",
                "text": "User2",
                "mode": "interrupt"
            }),
        )?;
        assert!(st.drain_timeout(sid, WAIT));

        let snap = snapshot(&st, &root)?;
        let msgs = session_messages(&snap, sid);
        assert_eq!(
            msgs.len(),
            3,
            "empty interrupt must not insert empty lead bubble"
        );
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[0]["content"], "User1");
        assert_eq!(msgs[1]["role"], "user");
        assert_eq!(msgs[1]["content"], "User2");
        assert_eq!(msgs[2]["role"], "lead");
        assert_eq!(msgs[2]["content"], "答复 User2");
    }

    // Case B: steps-only interrupt (empty partial_reply, non-empty reasoning/tool step) -> persists interrupted=true with empty content and steps.
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-steps-only-interrupt";
        let thread_id = uuid::Uuid::new_v4().to_string();
        let (ready_tx, ready_rx) = mpsc::channel::<()>();

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let thread_id = thread_id.clone();
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop =
                Some(Box::new(move |_, _, _, _, turn_idx, control, _, emit| {
                    assert_eq!(turn_idx, 0);
                    emit(json!({"kind": "thread", "thread": thread_id}));
                    emit(json!({"kind": "reasoning", "text": "正在排查依赖"}));
                    let _ = ready_tx.send(());
                    let cmd = tokio::runtime::Handle::current()
                        .block_on(tokio::time::timeout(WAIT, control.recv()))?;
                    assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                    Ok(NativeTurnOutcome::Interrupted {
                        partial_reply: String::new(),
                        confirmed: true,
                        transmitted: true,
                    })
                }));
        }
        seed_native_repo(&st, &root, sid, "codex")?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
        )?;
        ready_rx.recv_timeout(WAIT).expect("turn 0 ready");
        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "stop-analysis"}),
        )?;
        assert!(st.drain_timeout(sid, WAIT));

        let snap = snapshot(&st, &root)?;
        let msgs = session_messages(&snap, sid);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1]["role"], "lead");
        assert_eq!(msgs[1]["content"], "");
        assert_eq!(msgs[1]["interrupted"], json!(true));
        assert!(msgs[1]["analysisSteps"].as_array().is_some_and(
            |steps| !steps.is_empty() && steps.iter().all(|s| s["running"] == json!(false))
        ));
    }
    Ok(())
}

#[test]
fn native_pure_stop_preserves_hot_thread_does_not_drain_queue_and_allows_idle_promote() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let sid = "s-pure-stop";
    let thread_id = uuid::Uuid::new_v4().to_string();
    let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let run_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let recorded = Arc::clone(&recorded);
        let thread_id = thread_id.clone();
        let release_rx = Arc::clone(&release_rx);
        let run_count = Arc::clone(&run_count);
        Arc::get_mut(&mut st)
            .expect("fresh state")
            .agent
            .mock_native_loop = Some(Box::new(
            move |role, inv, session, _, turn_idx, control, _, emit| {
                let (is_resume, thread) = match session {
                    AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                    _ => (false, None),
                };
                let idx = run_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                recorded.lock().unwrap().push(RecordedTurn {
                    provider: cli_name(role.cli).to_owned(),
                    turn_idx,
                    is_resume,
                    thread,
                    prompt: inv.prompt.to_owned(),
                });
                if idx == 0 {
                    emit(json!({"kind": "thread", "thread": thread_id}));
                    let _ = ready_tx.send(());
                    let cmd = tokio::runtime::Handle::current()
                        .block_on(tokio::time::timeout(WAIT, control.recv()))?;
                    assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(WAIT)
                        .expect("release pure stop");
                    return Ok(NativeTurnOutcome::Interrupted {
                        partial_reply: "纯停止前输出".into(),
                        confirmed: true,
                        transmitted: true,
                    });
                }
                Ok(NativeTurnOutcome::Completed {
                    reply: format!("完成:{}", inv.prompt),
                    message_id: None,
                })
            },
        ));
    }
    seed_native_repo(&st, &root, sid, "codex")?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
    )?;
    ready_rx.recv_timeout(WAIT).expect("turn 0 ready");

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q1"}),
    )?;
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q2", "mode": "queue"}),
    )?;

    let stopping = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "stop-analysis"}),
    )?;
    assert_eq!(find_req(&stopping, sid)["interrupting"], json!(true));
    release_tx.send(()).expect("release pure stop");
    assert!(st.drain_timeout(sid, WAIT));

    let stopped = snapshot(&st, &root)?;
    let req = find_req(&stopped, sid);
    assert_eq!(req["interrupting"], json!(false));
    assert_ne!(req["state"], "planning");
    let queued = req["queuedMessages"].as_array().expect("queuedMessages");
    assert_eq!(
        queued.len(),
        2,
        "pure stop must NOT consume queued messages"
    );
    assert_eq!(queued[0]["content"], "Q1");
    assert_eq!(queued[1]["content"], "Q2");
    let q2_id = queued[1]["id"].as_i64().unwrap();

    // Preserved hot thread stays valid=1 while queue remains paused.
    st.read(|db| {
        let saved = storage::load(db, sid)?.context("preserved thread")?;
        assert!(saved.valid);
        assert_eq!(saved.thread, thread_id);
        Ok(())
    })?;

    // Idle promote-queued on Q2 resumes the preserved hot thread and then FIFO-drains Q1 in-place.
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "promote-queued", "queueId": q2_id}),
    )?;
    assert!(st.drain_timeout(sid, WAIT));

    let done = snapshot(&st, &root)?;
    assert_eq!(find_req(&done, sid)["queuedMessages"], json!([]));
    let turns = recorded.lock().unwrap();
    assert_eq!(turns.len(), 3);
    assert!(!turns[0].is_resume && turns[0].prompt == "User1");
    assert!(turns[1].is_resume);
    assert_eq!(turns[1].thread.as_deref(), Some(thread_id.as_str()));
    assert_eq!(turns[1].prompt, "Q2");
    assert_eq!(turns[2].turn_idx, 1);
    assert!(turns[2].is_resume);
    assert_eq!(turns[2].thread.as_deref(), Some(thread_id.as_str()));
    assert_eq!(turns[2].prompt, "Q1");
    Ok(())
}

#[test]
fn native_normal_completion_auto_consumes_queue_fifo_with_delete_and_recall() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let sid = "s-fifo";
    let thread_id = uuid::Uuid::new_v4().to_string();
    let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let recorded = Arc::clone(&recorded);
        let thread_id = thread_id.clone();
        let release_rx = Arc::clone(&release_rx);
        Arc::get_mut(&mut st)
            .expect("fresh state")
            .agent
            .mock_native_loop = Some(Box::new(
            move |role, inv, session, _, turn_idx, _, _, emit| {
                let (is_resume, thread) = match session {
                    AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                    _ => (false, None),
                };
                recorded.lock().unwrap().push(RecordedTurn {
                    provider: cli_name(role.cli).to_owned(),
                    turn_idx,
                    is_resume,
                    thread,
                    prompt: inv.prompt.to_owned(),
                });
                if turn_idx == 0 {
                    emit(json!({"kind": "thread", "thread": thread_id}));
                    let _ = ready_tx.send(());
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(WAIT)
                        .expect("release turn 0");
                }
                Ok(NativeTurnOutcome::Completed {
                    reply: format!("回复:{}", inv.prompt),
                    message_id: None,
                })
            },
        ));
    }
    seed_native_repo(&st, &root, sid, "antigravity")?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
    )?;
    ready_rx.recv_timeout(WAIT).expect("turn 0 ready");

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q1"}),
    )?;
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q2"}),
    )?;
    let queued_snap = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q3"}),
    )?;
    let queued = find_req(&queued_snap, sid)["queuedMessages"]
        .as_array()
        .expect("queued");
    assert_eq!(queued.len(), 3);
    let q2_id = queued[1]["id"].as_i64().unwrap();
    let q3_id = queued[2]["id"].as_i64().unwrap();

    // Delete Q2 and recall Q3 (verifying top-level recalled payload), then re-enqueue Q3-edited.
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "delete-queued", "queueId": q2_id}),
    )?;
    let recalled_resp = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "recall-queued", "queueId": q3_id}),
    )?;
    assert_eq!(recalled_resp["recalled"]["id"], json!(q3_id));
    assert_eq!(recalled_resp["recalled"]["content"], "Q3");
    assert_eq!(recalled_resp["recalled"]["attachments"], json!([]));

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q3-edited"}),
    )?;

    release_tx.send(()).expect("release turn 0");
    assert!(st.drain_timeout(sid, WAIT));

    let turns = recorded.lock().unwrap();
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[0].turn_idx, 0);
    assert_eq!(turns[0].prompt, "User1");
    assert_eq!(turns[1].turn_idx, 1);
    assert_eq!(turns[1].thread.as_deref(), Some(thread_id.as_str()));
    assert_eq!(turns[1].prompt, "Q1");
    assert_eq!(turns[2].turn_idx, 2);
    assert_eq!(turns[2].thread.as_deref(), Some(thread_id.as_str()));
    assert_eq!(turns[2].prompt, "Q3-edited");

    let done = snapshot(&st, &root)?;
    let msgs = session_messages(&done, sid);
    let pairs: Vec<(&str, &str)> = msgs
        .iter()
        .map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("user", "User1"),
            ("lead", "回复:User1"),
            ("user", "Q1"),
            ("lead", "回复:Q1"),
            ("user", "Q3-edited"),
            ("lead", "回复:Q3-edited"),
        ]
    );
    Ok(())
}

#[test]
fn native_rapid_fire_interrupt_overwrites_safely_pushing_displaced_direct_to_queue_head()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let sid = "s-rapid-fire";
    let thread_id = uuid::Uuid::new_v4().to_string();
    let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let recorded = Arc::clone(&recorded);
        let thread_id = thread_id.clone();
        let release_rx = Arc::clone(&release_rx);
        Arc::get_mut(&mut st)
            .expect("fresh state")
            .agent
            .mock_native_loop = Some(Box::new(
            move |role, inv, session, _, turn_idx, control, _, emit| {
                let (is_resume, thread) = match session {
                    AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                    _ => (false, None),
                };
                recorded.lock().unwrap().push(RecordedTurn {
                    provider: cli_name(role.cli).to_owned(),
                    turn_idx,
                    is_resume,
                    thread,
                    prompt: inv.prompt.to_owned(),
                });
                if turn_idx == 0 {
                    emit(json!({"kind": "thread", "thread": thread_id}));
                    let _ = ready_tx.send(());
                    let cmd = tokio::runtime::Handle::current()
                        .block_on(tokio::time::timeout(WAIT, control.recv()))?;
                    assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                    release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(WAIT)
                        .expect("release turn 0");
                    return Ok(NativeTurnOutcome::Interrupted {
                        partial_reply: "Lead1 中断".into(),
                        confirmed: true,
                        transmitted: true,
                    });
                }
                Ok(NativeTurnOutcome::Completed {
                    reply: format!("完成:{}", inv.prompt),
                    message_id: None,
                })
            },
        ));
    }
    seed_native_repo(&st, &root, sid, "codex")?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
    )?;
    ready_rx.recv_timeout(WAIT).expect("turn 0 ready");

    // Enqueue Q1 first.
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q1"}),
    )?;
    // Rapid interrupt 1: User2.
    request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": sid,
            "action": "discuss",
            "text": "User2",
            "mode": "interrupt"
        }),
    )?;
    // Rapid interrupt 2 before turn 0 confirms stop: User3 overwrites User2 -> User2 pushed to head before Q1!
    let snap_after_2 = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": sid,
            "action": "discuss",
            "text": "User3",
            "mode": "interrupt"
        }),
    )?;
    let q_after_2: Vec<(i64, String)> = find_req(&snap_after_2, sid)["queuedMessages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| {
            (
                q["id"].as_i64().unwrap(),
                q["content"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        q_after_2
            .iter()
            .map(|(_, c)| c.as_str())
            .collect::<Vec<_>>(),
        vec!["User2", "Q1"],
        "displaced User2 must be pushed to head ahead of Q1"
    );
    let q1_id = q_after_2[1].0;

    // Rapid interrupt 3: promote-queued Q1 overwrites User3 -> User3 pushed to head ahead of User2, Q1 remapped and runs first!
    let snap_after_3 = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": sid,
            "action": "promote-queued",
            "queueId": q1_id
        }),
    )?;
    let q_after_3: Vec<&str> = find_req(&snap_after_3, sid)["queuedMessages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["content"].as_str().unwrap())
        .collect();
    assert_eq!(q_after_3, vec!["User3", "User2", "Q1"]);

    release_tx.send(()).expect("release turn 0");
    assert!(st.drain_timeout(sid, WAIT));

    let turns = recorded.lock().unwrap();
    let prompts: Vec<&str> = turns.iter().map(|t| t.prompt.as_str()).collect();
    assert_eq!(prompts, vec!["User1", "Q1", "User3", "User2"]);
    assert_eq!(
        turns.iter().map(|t| t.turn_idx).collect::<Vec<_>>(),
        vec![0, 1, 2, 3],
        "all 4 turns should stay in a single hot native loop"
    );
    assert!(
        turns[1..]
            .iter()
            .all(|t| t.is_resume && t.thread.as_deref() == Some(thread_id.as_str()))
    );
    Ok(())
}

#[test]
fn native_unconfirmed_timeout_and_engine_switch_degrade_and_continue_next_input() -> Result<()> {
    // Case A: 5s timeout (confirmed = false) deletes old thread and degrades to fresh loop with fallback history.
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-timeout-degrade";
        let thread_1 = uuid::Uuid::new_v4().to_string();
        let thread_2 = uuid::Uuid::new_v4().to_string();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let call_num = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let recorded = Arc::clone(&recorded);
            let thread_1 = thread_1.clone();
            let thread_2 = thread_2.clone();
            let call_num = Arc::clone(&call_num);
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, control, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    let n = call_num.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    if n == 0 {
                        emit(json!({"kind": "thread", "thread": thread_1}));
                        let _ = ready_tx.send(());
                        let cmd = tokio::runtime::Handle::current()
                            .block_on(tokio::time::timeout(WAIT, control.recv()))?;
                        assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                        return Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: "超时前半截".into(),
                            confirmed: false,
                            transmitted: true,
                        });
                    }
                    emit(json!({"kind": "thread", "thread": thread_2}));
                    Ok(NativeTurnOutcome::Completed {
                        reply: "降级续跑成功".into(),
                        message_id: None,
                    })
                },
            ));
        }
        seed_native_repo(&st, &root, sid, "antigravity")?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
        )?;
        ready_rx.recv_timeout(WAIT).expect("turn 0 ready");
        request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": sid,
                "action": "discuss",
                "text": "User2",
                "mode": "interrupt"
            }),
        )?;
        assert!(st.drain_timeout(sid, WAIT));

        let turns = recorded.lock().unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].turn_idx, 0);
        assert!(!turns[0].is_resume);
        assert_eq!(
            turns[1].turn_idx, 0,
            "confirmed=false must start a fresh degraded loop"
        );
        assert!(!turns[1].is_resume);
        assert!(turns[1].prompt.contains("User1"));
        assert!(turns[1].prompt.contains("超时前半截"));
        assert!(turns[1].prompt.contains("User2"));

        let snap = snapshot(&st, &root)?;
        let msgs = session_messages(&snap, sid);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[1]["content"], "超时前半截");
        assert_eq!(msgs[1]["interrupted"], json!(true));
        assert_eq!(msgs[2]["content"], "User2");
        assert_eq!(msgs[3]["content"], "降级续跑成功");

        st.read(|db| {
            let saved = storage::load(db, sid)?.context("new thread committed")?;
            assert!(saved.valid);
            assert_eq!(saved.thread, thread_2);
            Ok(())
        })?;
    }

    // Case B: Engine switch (codex -> antigravity) between turns closes old loop and rebuilds on new engine.
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-engine-switch";
        let codex_thread = uuid::Uuid::new_v4().to_string();
        let agy_thread = uuid::Uuid::new_v4().to_string();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let call_num = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let recorded = Arc::clone(&recorded);
            let codex_thread = codex_thread.clone();
            let agy_thread = agy_thread.clone();
            let release_rx = Arc::clone(&release_rx);
            let call_num = Arc::clone(&call_num);
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, _, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    let n = call_num.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    if n == 0 {
                        emit(json!({"kind": "thread", "thread": codex_thread}));
                        let _ = ready_tx.send(());
                        release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(WAIT)
                            .expect("release codex turn");
                        return Ok(NativeTurnOutcome::Completed {
                            reply: "Codex 首轮回复".into(),
                            message_id: None,
                        });
                    }
                    emit(json!({"kind": "thread", "thread": agy_thread}));
                    Ok(NativeTurnOutcome::Completed {
                        reply: "Antigravity 切换续跑回复".into(),
                        message_id: None,
                    })
                },
            ));
        }
        seed_native_repo(&st, &root, sid, "codex")?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
        )?;
        ready_rx.recv_timeout(WAIT).expect("codex turn ready");
        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q1"}),
        )?;
        // Switch lead_config to antigravity while turn 0 is running.
        st.write(&root, |db| {
            let agy = crate::AgentConfig {
                provider: "antigravity".into(),
                model: None,
                effort: None,
            };
            crate::SessionRef::Repository(sid).write_agents(db, &agy, None)
        })?;
        release_tx.send(()).expect("release codex turn");
        assert!(st.drain_timeout(sid, WAIT));

        let turns = recorded.lock().unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].provider, "codex");
        assert_eq!(turns[0].turn_idx, 0);
        assert_eq!(turns[1].provider, "antigravity");
        assert_eq!(
            turns[1].turn_idx, 0,
            "engine switch must close old loop and open new engine"
        );
        assert!(!turns[1].is_resume);
        assert!(turns[1].prompt.contains("Codex 首轮回复"));
        assert!(turns[1].prompt.contains("Q1"));

        st.read(|db| {
            let saved = storage::load(db, sid)?.context("antigravity thread")?;
            assert!(saved.valid);
            assert_eq!(saved.provider, "antigravity");
            assert_eq!(saved.thread, agy_thread);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn native_queue_routes_reject_non_native_and_mobile_recall_preserves_attachments() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let st = State::open(&tmp.path().join("state"))?;
    seed_native_repo(&st, &root, "s-code", "codex")?;
    seed_native_repo(&st, &root, "s-native", "codex")?;

    // Non-native-live analyzing session ignores stale discuss mode and falls back to normal message queue.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET analyzing=1,analysis='orch-tok' WHERE id='s-code'",
            [],
        )?;
        Ok(())
    })?;
    let non_live = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s-code",
            "action": "discuss",
            "text": "hello",
            "mode": "interrupt"
        }),
    )?;
    assert_eq!(find_req(&non_live, "s-code")["nativeLive"], json!(false));
    assert_eq!(find_req(&non_live, "s-code")["queuedMessages"], json!([]));
    st.read(|db| {
        let state: Option<String> = db.query_row(
            "SELECT analysis_state FROM messages WHERE requirement='s-code' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(state.as_deref(), Some("queued"));
        Ok(())
    })?;
    for action in ["promote-queued", "recall-queued", "delete-queued"] {
        assert!(
            request(
                &st,
                "/coordinator",
                &json!({
                    "root": root,
                    "requirement": "s-code",
                    "action": action,
                    "queueId": 1
                })
            )
            .is_err(),
            "{action} must reject nonexistent queue item"
        );
    }

    // Seed a mobile device, an existing message_files entry, and a live native handle on s-native.
    let reused_fid = crate::state::id();
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO remote_devices(id,name,public_key,created_at,last_seen_at,kind)
             VALUES('dev-phone','Phone','pk-phone',1,1,'mobile')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s-native','user','old')",
            [],
        )?;
        let old_mid = db.last_insert_rowid();
        db.execute(
            "INSERT INTO message_files(id,message,name,mime,content)
             VALUES(?1,?2,'spec.txt','text/plain','hello spec')",
            params![reused_fid, old_mid],
        )?;
        db.execute(
            "UPDATE sessions SET analyzing=1,analysis='active-tok' WHERE id='s-native'",
            [],
        )?;
        Ok(())
    })?;
    let _native_job = st.register_job("s-native", "analysis");
    let native_cancel = _native_job.cancellation();
    let _native_ctrl = st
        .activate_native_analysis("s-native", &native_cancel, "active-tok")
        .context("expected live native handle")?;
    let uploaded = crate::uploads::upload_bytes(
        &st,
        "dev-phone",
        "note.txt",
        "text/plain",
        b"mobile queued text".to_vec(),
    )?;
    let handle = uploaded["handle"].as_str().unwrap().to_owned();

    let enqueued = request_for(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s-native",
            "action": "discuss",
            "text": "mobile queued",
            "mode": "queue",
            "attachments": [format!("repo-file:{reused_fid}"), handle]
        }),
        Some("dev-phone"),
    )?;
    let queued = find_req(&enqueued, "s-native")["queuedMessages"]
        .as_array()
        .expect("queued");
    assert_eq!(queued.len(), 1);
    let qid = queued[0]["id"].as_i64().unwrap();

    let recalled = request_for(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s-native",
            "action": "recall-queued",
            "queueId": qid
        }),
        Some("dev-phone"),
    )?;
    assert_eq!(recalled["recalled"]["id"], json!(qid));
    assert_eq!(recalled["recalled"]["content"], "mobile queued");
    let atts = recalled["recalled"]["attachments"]
        .as_array()
        .expect("recalled attachments");
    assert_eq!(atts.len(), 2);
    assert_eq!(atts[0]["path"], format!("repo-file:{reused_fid}"));
    assert!(
        atts[1]["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("mobile-upload/") && p.ends_with("/note.txt")),
        "expected mobile-upload path, got {:?}",
        atts[1]["path"]
    );
    assert_eq!(find_req(&recalled, "s-native")["queuedMessages"], json!([]));
    Ok(())
}

#[test]
fn native_restart_clears_running_state_prevents_replay_preserves_hot_thread_and_keeps_code_session_queued()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let state_dir = tmp.path().join("state");
    let root = tmp.path().to_string_lossy().into_owned();
    let old_thread = uuid::Uuid::new_v4().to_string();
    let new_thread = uuid::Uuid::new_v4().to_string();

    let (user1_id, legacy_msg_id, code_msg_id) = {
        let st = State::open(&state_dir)?;
        seed_native_repo(&st, &root, "s-native", "codex")?;
        seed_native_repo(&st, &root, "s-native-legacy", "codex")?;
        seed_native_repo(&st, &root, "s-code", "codex")?;

        st.write(&root, |db| {
            db.execute(
                "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                 VALUES('s-native','user','User1','running',100)",
                [],
            )?;
            let user1_id = db.last_insert_rowid();
            db.execute(
                "UPDATE sessions SET analyzing=1,analysis='tok-crash',analysis_started_at=100
                 WHERE id='s-native'",
                [],
            )?;
            storage::commit(
                db,
                "s-native",
                "tok-crash",
                &storage::CoordinatorState {
                    provider: "codex".into(),
                    model: None,
                    thread: old_thread.clone(),
                    protocol_version: session::NATIVE_DIRECT_PROTOCOL_VERSION,
                    last_message_id: user1_id,
                    context_snapshot: json!({}),
                    valid: true,
                },
            )?;

            db.execute(
                "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                 VALUES('s-native-legacy','user','UserLegacy','queued',100)",
                [],
            )?;
            let legacy_msg_id = db.last_insert_rowid();

            db.execute(
                "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                 VALUES('s-code','user','CodeMsg1','running',100)",
                [],
            )?;
            let code_msg_id = db.last_insert_rowid();
            db.execute(
                "UPDATE sessions SET analyzing=1,analysis='tok-code',analysis_started_at=100
                 WHERE id='s-code'",
                [],
            )?;
            Ok((user1_id, legacy_msg_id, code_msg_id))
        })?
    };

    // Reopen database to simulate app crash and startup recovery.
    let mut st = State::open(&state_dir)?;
    let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
    {
        let recorded = Arc::clone(&recorded);
        let new_thread = new_thread.clone();
        Arc::get_mut(&mut st)
            .expect("fresh state")
            .agent
            .mock_native_loop = Some(Box::new(
            move |role, inv, session, _, turn_idx, _, _, emit| {
                let (is_resume, thread) = match session {
                    AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                    _ => (false, None),
                };
                recorded.lock().unwrap().push(RecordedTurn {
                    provider: cli_name(role.cli).to_owned(),
                    turn_idx,
                    is_resume,
                    thread,
                    prompt: inv.prompt.to_owned(),
                });
                emit(json!({"kind": "thread", "thread": new_thread}));
                Ok(NativeTurnOutcome::Completed {
                    reply: format!("回复:{}", inv.prompt),
                    message_id: None,
                })
            },
        ));
    }
    st.repos.lock().expect("repos lock").insert(
        root.clone(),
        json!({"root": root, "branch": "main", "head": "base-sha", "changes": []}),
    );

    st.read(|db| {
        let native_state: Option<String> = db.query_row(
            "SELECT analysis_state FROM messages WHERE id=?1",
            [user1_id],
            |r| r.get(0),
        )?;
        assert_eq!(
            native_state.as_deref(),
            Some("queued"),
            "unified session running message must recover to queued on restart"
        );
        let legacy_state: Option<String> = db.query_row(
            "SELECT analysis_state FROM messages WHERE id=?1",
            [legacy_msg_id],
            |r| r.get(0),
        )?;
        assert_eq!(
            legacy_state.as_deref(),
            Some("queued"),
            "unified session queued message must remain queued on restart"
        );
        let code_state: Option<String> = db.query_row(
            "SELECT analysis_state FROM messages WHERE id=?1",
            [code_msg_id],
            |r| r.get(0),
        )?;
        assert_eq!(
            code_state.as_deref(),
            Some("queued"),
            "unified session running message must recover to queued on restart"
        );
        let saved = storage::load(db, "s-native")?.context("invalidated thread row")?;
        assert!(!saved.valid);
        Ok(())
    })?;

    // Sending idle User2 after restart drains recovered User1 first and then User2 in FIFO order.
    request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s-native",
            "action": "discuss",
            "text": "User2"
        }),
    )?;
    assert!(st.drain_timeout("s-native", WAIT));

    let turns = recorded.lock().unwrap();
    assert_eq!(
        turns.len(),
        2,
        "recovered User1 and follow-up User2 should both complete"
    );
    assert!(turns[0].prompt.contains("User1"));
    assert!(turns[1].prompt.contains("User2"));

    let snap = snapshot(&st, &root)?;
    let msgs = session_messages(&snap, "s-native");
    assert_eq!(msgs.len(), 4, "expected User1, User2, and both replies");
    assert_eq!(msgs[0]["content"], "User1");
    assert_eq!(msgs[1]["content"], "User2");
    assert_eq!(msgs[2]["role"], "lead");
    assert_eq!(msgs[3]["role"], "lead");
    let user2_id = msgs[1]["id"].as_i64().unwrap();

    st.read(|db| {
        let states: Vec<Option<String>> = db
            .prepare(
                "SELECT analysis_state FROM messages WHERE requirement='s-native' ORDER BY id",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(states.iter().all(Option::is_none));
        let saved = storage::load(db, "s-native")?.context("preserved hot thread")?;
        assert!(saved.valid);
        assert_eq!(saved.thread, new_thread);
        assert_eq!(saved.last_message_id, user2_id);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn native_idle_discuss_and_promote_queued_clean_legacy_queued_and_open_only_recovers_code_sessions()
-> Result<()> {
    // Case A: next_pending_analysis and idle discuss drain queued messages uniformly.
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-legacy-discuss";
        let thread_id = uuid::Uuid::new_v4().to_string();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let recorded = Arc::clone(&recorded);
            let thread_id = thread_id.clone();
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, _, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    emit(json!({"kind": "thread", "thread": thread_id}));
                    Ok(NativeTurnOutcome::Completed {
                        reply: "User2 已完成".into(),
                        message_id: None,
                    })
                },
            ));
        }
        seed_native_repo(&st, &root, sid, "antigravity")?;
        let user1_id = st.write(&root, |db| {
            db.execute(
                "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                 VALUES(?1,'user','User1','queued',100)",
                [sid],
            )?;
            Ok(db.last_insert_rowid())
        })?;

        // next_pending_analysis drains queued messages uniformly for unified sessions.
        next_pending_analysis(&st, sid, &root)?;
        assert!(st.drain_timeout(sid, WAIT));
        assert_eq!(recorded.lock().unwrap().len(), 1);

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User2"}),
        )?;
        assert!(st.drain_timeout(sid, WAIT));

        assert_eq!(recorded.lock().unwrap().len(), 2);
        let snap = snapshot(&st, &root)?;
        let msgs = session_messages(&snap, sid);
        assert_eq!(msgs.len(), 4);
        let user2_id = msgs[2]["id"].as_i64().unwrap();
        st.read(|db| {
            let u1_state: Option<String> = db.query_row(
                "SELECT analysis_state FROM messages WHERE id=?1",
                [user1_id],
                |r| r.get(0),
            )?;
            assert_eq!(u1_state, None);
            let saved = storage::load(db, sid)?.context("valid thread")?;
            assert!(saved.valid);
            assert_eq!(saved.thread, thread_id);
            assert_eq!(saved.last_message_id, user2_id);
            Ok(())
        })?;
    }

    // Case B: idle promote-queued runs Q1 first, then drains queued User1.
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-legacy-promote";
        let thread_id = uuid::Uuid::new_v4().to_string();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let recorded = Arc::clone(&recorded);
            let thread_id = thread_id.clone();
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, _, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    emit(json!({"kind": "thread", "thread": thread_id}));
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("{} 已完成", inv.prompt),
                        message_id: None,
                    })
                },
            ));
        }
        seed_native_repo(&st, &root, sid, "codex")?;
        let (user1_id, q1_id) = st.write(&root, |db| {
            db.execute(
                "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                 VALUES(?1,'user','User1','queued',100)",
                [sid],
            )?;
            let user1_id = db.last_insert_rowid();
            let q1 = native_queue::enqueue(
                db,
                &native_queue::EnqueueInput {
                    requirement: sid.into(),
                    content: "Q1".into(),
                    attachments: vec![],
                    author_device: None,
                    author_name: None,
                    target_task_id: None,
                },
            )?;
            Ok((user1_id, q1.id))
        })?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "promote-queued", "queueId": q1_id}),
        )?;
        assert!(st.drain_timeout(sid, WAIT));

        {
            let turns = recorded.lock().unwrap();
            assert_eq!(turns.len(), 2);
            assert!(turns[0].prompt.contains("Q1"));
            assert!(turns[1].prompt.contains("User1"));
        }
        let snap = snapshot(&st, &root)?;
        let msgs = session_messages(&snap, sid);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[1]["content"], "Q1");
        st.read(|db| {
            let states: Vec<Option<String>> = db
                .prepare("SELECT analysis_state FROM messages WHERE requirement=?1 ORDER BY id")?
                .query_map([sid], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert!(states.iter().all(Option::is_none));
            let saved = storage::load(db, sid)?.context("valid thread")?;
            assert!(saved.valid);
            assert_eq!(saved.thread, thread_id);
            assert_eq!(saved.last_message_id, user1_id);
            Ok(())
        })?;
    }

    // Case C: /open recovery drains queued messages across unified sessions and routes each by intent.
    {
        let tmp = tempfile::tempdir()?;
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir)?;
        crate::project::git(&repo_dir, &["init", "-b", "main"])?;
        std::fs::write(repo_dir.join("README.md"), "init\n")?;
        crate::project::git(&repo_dir, &["add", "."])?;
        crate::project::git(
            &repo_dir,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
        )?;

        let native_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let code_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let native_calls = Arc::clone(&native_calls);
            let code_calls = Arc::clone(&code_calls);
            let agent = &mut Arc::get_mut(&mut st).expect("fresh state").agent;
            agent.router_mock = Some(Box::new(|_, inv, _| {
                let payload: Value = serde_json::from_str(inv.prompt)?;
                let route = if payload["currentMessage"]["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("NativeQueued"))
                {
                    "native"
                } else {
                    "orchestrate"
                };
                Ok(json!({ "route": route }).to_string())
            }));
            agent.mock_native_loop = Some(Box::new(move |_, _, _, _, _, _, _, _| {
                native_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(NativeTurnOutcome::Completed {
                    reply: "已恢复原生排队消息".into(),
                    message_id: None,
                })
            }));
            agent.mock_session = Some(Box::new(move |_, _, _, _, _, _, _| {
                code_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(json!({
                    "intent": "reply",
                    "title": "编排恢复",
                    "message": "已恢复编排排队消息",
                    "question": null,
                    "targetTaskId": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "cancelTasks": [],
                    "tasks": [],
                    "fanOut": [],
                    "boardPosts": []
                })
                .to_string())
            }));
        }

        let opened = request(&st, "/open", &json!({"path": repo_dir}))?;
        let root = crate::state::field(&opened["repo"], "root")?.to_owned();
        let base = crate::state::field(&opened["repo"], "head")?.to_owned();
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
                 VALUES('s-open-native',?1,'原生','draft',1,'main',?2),
                       ('s-open-code',?1,'编排','draft',1,'main',?2)",
                params![root, base],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                 VALUES('s-open-native','user','NativeQueued','queued',100),
                       ('s-open-code','user','CodeQueued','queued',100)",
                [],
            )?;
            Ok(())
        })?;

        let _ = request(&st, "/open", &json!({"path": repo_dir}))?;
        assert!(st.drain_timeout("s-open-native", WAIT));
        assert!(st.drain_timeout("s-open-code", WAIT));

        assert_eq!(
            native_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "/open must recover queued native-routed messages on unified sessions"
        );
        assert_eq!(
            code_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "/open must recover queued orchestration-routed messages on unified sessions"
        );
        st.read(|db| {
            for sid in ["s-open-native", "s-open-code"] {
                let state: Option<String> = db.query_row(
                    "SELECT analysis_state FROM messages WHERE requirement=?1 AND role='user'",
                    [sid],
                    |r| r.get(0),
                )?;
                assert_eq!(state, None);
            }
            Ok(())
        })?;
    }
    Ok(())
}
