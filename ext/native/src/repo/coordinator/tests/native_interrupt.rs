use super::*;
use crate::{
    process::{NativeTurnCommand, NativeTurnOutcome},
    repo::{request, snapshot},
};
use std::{
    sync::{Mutex, mpsc},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
struct RecordedTurn {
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
                move |_, inv, session, _, turn_idx, control, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    recorded.lock().unwrap().push(RecordedTurn {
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
            move |_, inv, session, _, turn_idx, _, _, emit| {
                let (is_resume, thread) = match session {
                    AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                    _ => (false, None),
                };
                recorded.lock().unwrap().push(RecordedTurn {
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
