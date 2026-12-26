use super::*;

#[test]
fn coordinator_75_percent_rebuild_runs_hot_capsule_extract_and_trims_watermark_tail() -> Result<()>
{
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let hot_thread = uuid::Uuid::new_v4().to_string();
    let new_thread = uuid::Uuid::new_v4().to_string();
    let call_idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rebuilt_payload = Arc::new(Mutex::new(Option::<Value>::None));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let hot_thread = hot_thread.clone();
        let new_thread = new_thread.clone();
        let call_idx = Arc::clone(&call_idx);
        let rebuilt_payload = Arc::clone(&rebuilt_payload);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(
            move |_, invocation, session, board_mcp, _, _, emit| {
                let idx = call_idx.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if idx == 0 {
                    // Call 0: hot-thread prefixed-handoff capsule extraction (no MCP, SessionCapsule schema).
                    assert!(
                        matches!(session, AgentSession::Resume { thread, .. } if thread == hot_thread),
                        "expected hot extraction on existing live thread"
                    );
                    assert!(
                        board_mcp.is_none(),
                        "hot capsule extraction must not inject board MCP"
                    );
                    let schema_str = invocation
                        .schema
                        .context("hot capsule extraction must pass session_capsule_schema")?;
                    let schema_doc: Value = serde_json::from_str(schema_str)?;
                    assert!(schema_doc["properties"].get("watermarks").is_some());
                    emit(json!({"kind": "thread", "thread": hot_thread}));
                    emit(json!({"kind": "usage", "input": 120, "cached": 80, "output": 45}));
                    Ok(json!({
                        "goal": "热线程提炼目标",
                        "decisions": ["决策：保持 v6 协议"],
                        "constraints": ["约束：严格隔离会话"],
                        "progress": ["已完成前半程"],
                        "pitfalls": ["避坑：不要吞掉取消信号"],
                        "openItems": ["继续处理新诉求"],
                        "watermarks": {"messageId": 999999, "postId": 999999, "timelineId": 999999}
                    })
                    .to_string())
                } else {
                    // Call 1: rebuilt fresh thread with coordinator MCP token, sessionCapsule, and watermark-filtered tail.
                    assert!(matches!(session, AgentSession::New));
                    assert!(board_mcp.is_some());
                    let payload: Value = serde_json::from_str(
                        invocation
                            .prompt
                            .lines()
                            .last()
                            .context("missing payload")?,
                    )?;
                    *rebuilt_payload.lock().unwrap() = Some(payload);
                    emit(json!({"kind": "thread", "thread": new_thread}));
                    emit(json!({"kind": "usage", "input": 200, "cached": 0, "output": 60}));
                    Ok(json!({
                        "intent": "reply",
                        "title": "重建后回复",
                        "message": "已基于胶囊接续处理",
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
            },
        ));
    }

    let (msg1_id, msg2_id, post1_id, post2_id, obs1_id, obs2_id) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_75',?,'原始目标','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_75','user','旧消息1')",
            [],
        )?;
        let msg1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_75','lead','旧回复2')",
            [],
        )?;
        let msg2 = db.last_insert_rowid();

        let limits = board::BoardCircuitLimits::default();
        let p1 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "coord_75".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Notice,
                body: "旧公告板帖子".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        let p2 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "coord_75".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Notice,
                body: "热线程未见的新公告板帖子".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        let obs1 = capsule::record_observation(
            db,
            "coord_75",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::Decision,
                priority: capsule::ObservationPriority::High,
                source_type: capsule::ObservationSourceType::Manual,
                source_ref: Some("obs:old".into()),
                content: "热线程已见观察".into(),
            },
        )?;
        let obs2 = capsule::record_observation(
            db,
            "coord_75",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::Fact,
                priority: capsule::ObservationPriority::Normal,
                source_type: capsule::ObservationSourceType::Manual,
                source_ref: Some("obs:new".into()),
                content: "热线程未见的新观察".into(),
            },
        )?;

        // Seed confirmed ContextSnapshot that saw p1 and obs1, at 76% context usage.
        let snapshot_json = json!({
            "session": {},
            "tasks": {},
            "target": null,
            "messages": { msg1.to_string(): 4, msg2.to_string(): 4 },
            "verification": {},
            "board": {"latestPostId": p1.id, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "sessionCapsule": "",
            "observations": { obs1.id.to_string(): "digest-obs1" },
            "discussion": "",
            "handoff": ""
        });
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('coord_75','codex',NULL,?1,?2,?3,?4,1)",
            params![hot_thread, PROTOCOL_VERSION, msg1, snapshot_json.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('coord_75','codex',?1,?2)",
            params![
                hot_thread,
                json!({"used": 76_000, "size": 100_000}).to_string()
            ],
        )?;
        Ok((msg1, msg2, p1.id, p2.id, obs1.id, obs2.id))
    })?;

    run_scripted_turn(
        &st,
        &root,
        "coord_75",
        "tok-75",
        "触发 75% 主动重建的新消息",
    )?;
    assert_eq!(call_idx.load(std::sync::atomic::Ordering::SeqCst), 2);

    let payload = rebuilt_payload
        .lock()
        .unwrap()
        .clone()
        .context("missing rebuilt payload")?;
    assert_eq!(payload["sessionCapsule"]["goal"], "热线程提炼目标");
    assert_eq!(payload["sessionCapsule"]["source"], "prefixed_handoff");
    // Host must clamp watermarks to what the hot thread actually saw (never trusting inflated 999999).
    assert_eq!(
        payload["sessionCapsule"]["watermarks"]["messageId"],
        msg2_id
    );
    assert_eq!(payload["sessionCapsule"]["watermarks"]["postId"], post1_id);
    // Pre-watermark messages (msg1, msg2) and post1 are trimmed; post2 and current message survive.
    let msg_ids: Vec<i64> = payload["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_i64())
        .collect();
    assert_eq!(msg_ids.len(), 1);
    assert!(msg_ids[0] > msg2_id);
    assert!(!msg_ids.contains(&msg1_id));
    let post_ids: Vec<i64> = payload["board"]["posts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_i64())
        .collect();
    assert_eq!(post_ids, vec![post2_id]);
    // obs1 (seen by hot thread) was superseded; obs2 (unseen) remains active in rebuilt payload.
    let obs_ids: Vec<i64> = payload["observations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["id"].as_i64())
        .collect();
    assert_eq!(obs_ids, vec![obs2_id]);

    st.read(|db| {
        let sess = crate::repo::session(db, "coord_75")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        let saved_cap = capsule::load_capsule(db, "coord_75")?.context("missing saved capsule")?;
        assert_eq!(saved_cap.source, capsule::CapsuleSource::PrefixedHandoff);
        assert_eq!(saved_cap.version, 1);
        let active_obs = capsule::load_active_observations(db, "coord_75")?;
        assert_eq!(active_obs.len(), 1);
        assert_eq!(active_obs[0].id, obs2_id);
        assert_ne!(active_obs[0].id, obs1_id);

        let calls = usage::calls(db, "coord_75", "tok-75")?;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["purpose"], "capsule");
        assert_eq!(calls[0]["syncMode"], "capsule");
        assert_eq!(
            calls[0]["protocolVersion"],
            format!("decision-v{PROTOCOL_VERSION}")
        );
        assert_eq!(calls[1]["purpose"], "decision");
        let summary = usage::analysis(db, "coord_75", "tok-75")?.context("missing analysis")?;
        assert_eq!(summary["calls"], 2);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn coordinator_75_percent_rebuild_falls_back_on_over_92_or_error_and_never_swallows_cancel()
-> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    enum MockStep {
        HotFail(String),
        HotCancel,
        MainReply(String),
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let steps = Arc::new(Mutex::new(VecDeque::<MockStep>::new()));
    let observed_modes = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let steps = Arc::clone(&steps);
        let observed_modes = Arc::clone(&observed_modes);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(
            move |_, _, session, board_mcp, _, cancel, emit| {
                let step = steps
                    .lock()
                    .unwrap()
                    .pop_front()
                    .context("unexpected extra mock call")?;
                observed_modes.lock().unwrap().push(match session {
                    AgentSession::New => "new",
                    AgentSession::Resume { .. } => "resume",
                    AgentSession::Fork { .. } => "fork",
                    AgentSession::Ephemeral => "ephemeral",
                });
                match step {
                    MockStep::HotFail(err) => {
                        assert!(board_mcp.is_none());
                        anyhow::bail!("{err}");
                    }
                    MockStep::HotCancel => {
                        assert!(board_mcp.is_none());
                        cancel.cancel();
                        anyhow::bail!("已停止");
                    }
                    MockStep::MainReply(msg) => {
                        assert!(board_mcp.is_some());
                        emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                        Ok(json!({
                            "intent": "reply",
                            "title": "降级完成",
                            "message": msg,
                            "question": null,
                            "fullTest": false,
                            "reviewTests": false,
                            "tasks": [],
                            "boardPosts": []
                        })
                        .to_string())
                    }
                }
            },
        ));
    }

    let seed_session = |st: &Arc<State>, sid: &str, used: u64| -> Result<()> {
        let hot = uuid::Uuid::new_v4().to_string();
        st.write(&root, |db| {
            db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
                 VALUES(?1,?2,'降级与取消测试','draft',1,'main','')",
                params![sid, &root],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','先前消息')",
                [sid],
            )?;
            let prev_msg = db.last_insert_rowid();
            let snap = json!({
                "session": {}, "tasks": {}, "target": null,
                "messages": { prev_msg.to_string(): 4 },
                "verification": {},
                "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
                "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
                "discussion": "", "handoff": ""
            });
            db.execute(
                "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
                 VALUES(?1,'codex',NULL,?2,?3,?4,?5,1)",
                params![sid, hot, PROTOCOL_VERSION, prev_msg, snap.to_string()],
            )?;
            db.execute(
                "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
                 VALUES(?1,'codex',?2,?3)",
                params![sid, hot, json!({"used": used, "size": 100_000}).to_string()],
            )?;
            Ok(())
        })
    };

    // Case A: used >= 92% skips hot extraction and synthesizes deterministic capsule directly.
    seed_session(&st, "coord_over92", 93_000)?;
    steps
        .lock()
        .unwrap()
        .push_back(MockStep::MainReply("92%以上直接降级成功".into()));
    run_scripted_turn(&st, &root, "coord_over92", "tok-92", "超 92% 触发重建")?;
    assert_eq!(*observed_modes.lock().unwrap(), vec!["new"]);
    st.read(|db| {
        let cap =
            capsule::load_capsule(db, "coord_over92")?.context("missing deterministic cap")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        Ok(())
    })?;

    // Case B: used == 80% (< 92%) hot extraction errors -> falls back to deterministic capsule.
    observed_modes.lock().unwrap().clear();
    seed_session(&st, "coord_hot_err", 80_000)?;
    steps
        .lock()
        .unwrap()
        .push_back(MockStep::HotFail("context_window_exceeded".into()));
    steps
        .lock()
        .unwrap()
        .push_back(MockStep::MainReply("热提取失败后降级成功".into()));
    run_scripted_turn(&st, &root, "coord_hot_err", "tok-err", "热提取失败回退")?;
    assert_eq!(*observed_modes.lock().unwrap(), vec!["resume", "new"]);
    st.read(|db| {
        let sess = crate::repo::session(db, "coord_hot_err")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        let cap = capsule::load_capsule(db, "coord_hot_err")?.context("missing fallback cap")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        Ok(())
    })?;

    // Case C: cancellation during hot extraction MUST NOT fall back or run main turn.
    observed_modes.lock().unwrap().clear();
    seed_session(&st, "coord_cancel", 80_000)?;
    steps.lock().unwrap().push_back(MockStep::HotCancel);
    run_scripted_turn(&st, &root, "coord_cancel", "tok-cancel", "中途取消")?;
    assert_eq!(*observed_modes.lock().unwrap(), vec!["resume"]);
    st.read(|db| {
        let sess = crate::repo::session(db, "coord_cancel")?;
        assert_eq!(sess["error"], "已停止");
        assert!(
            capsule::load_capsule(db, "coord_cancel")?.is_none(),
            "cancelled hot extraction must not persist fallback capsule"
        );
        assert!(
            storage::load(db, "coord_cancel")?.is_none(),
            "invalidated hot thread must be discarded after cancel"
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn coordinator_commit_records_deterministic_observations_for_plan_and_confirmed_discussion()
-> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let replies = Arc::new(Mutex::new(VecDeque::<Value>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let replies = Arc::clone(&replies);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, _, _, _, _, _, emit| {
            emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
            Ok(replies
                .lock()
                .unwrap()
                .pop_front()
                .context("missing reply")?
                .to_string())
        }));
    }

    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('obs_plan',?,'观察写入测试','draft',1,'main',''),
                   ('obs_disc',?,'讨论确认测试','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,discussion)
             VALUES('obs_disc','lead','请确认讨论摘要',?1)",
            [json!({
                "status": "awaitingConfirmation",
                "confirmedItems": ["使用 Schema 131", "保持 PROTOCOL_VERSION = 6"],
                "summary": "完整的共识方案摘要"
            })
            .to_string()],
        )?;
        Ok(())
    })?;

    // 1. Coordinator committing Intent::Plan writes deterministic plan observation.
    replies.lock().unwrap().push_back(json!({
        "intent": "plan",
        "title": "无损回查接线计划",
        "message": "已生成待确认计划",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "tasks": [{
            "key": "wire-mcp",
            "title": "接入回环 MCP",
            "delivery": "完成接线",
            "dependsOn": [],
            "paths": ["src/repo/coordinator.rs"],
            "workspace": "worktree"
        }],
        "boardPosts": []
    }));
    run_scripted_turn(&st, &root, "obs_plan", "tok-plan", "给我出一份计划")?;
    st.read(|db| {
        let obs = capsule::load_active_observations(db, "obs_plan")?;
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].kind, capsule::ObservationKind::Decision);
        assert_eq!(obs[0].source_type, capsule::ObservationSourceType::Message);
        assert!(
            obs[0]
                .source_ref
                .as_deref()
                .is_some_and(|r| r.ends_with(":plan"))
        );
        assert!(obs[0].content.contains("无损回查接线计划"));
        assert!(obs[0].content.contains("wire-mcp"));
        Ok(())
    })?;

    // 2. Coordinator committing DiscussionStatus::Confirmed writes deterministic high-priority observation.
    replies.lock().unwrap().push_back(json!({
        "intent": "reply",
        "title": "确认共识",
        "message": "已确认方案共识",
        "question": null,
        "discussion": {
            "status": "confirmed",
            "confirmedItems": ["使用 Schema 131", "保持 PROTOCOL_VERSION = 6"],
            "summary": "完整的共识方案摘要",
            "started": false
        },
        "fullTest": false,
        "reviewTests": false,
        "tasks": [],
        "boardPosts": []
    }));
    run_scripted_turn(&st, &root, "obs_disc", "tok-disc", "我确认上面的方案摘要")?;
    st.read(|db| {
        let obs = capsule::load_active_observations(db, "obs_disc")?;
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].kind, capsule::ObservationKind::Decision);
        assert_eq!(obs[0].priority, capsule::ObservationPriority::High);
        assert!(
            obs[0]
                .source_ref
                .as_deref()
                .is_some_and(|r| r.ends_with(":discussion"))
        );
        assert!(obs[0].content.contains("使用 Schema 131"));
        assert!(obs[0].content.contains("保持 PROTOCOL_VERSION = 6"));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn native_direct_75_percent_rebuild_compact_recovery_and_fallback_capsule_injection() -> Result<()>
{
    use std::collections::VecDeque;
    use std::sync::Mutex;

    // 1. Direct build_native_fallback_prompt verifies structured capsule + post-watermark tail + recall hint.
    let empty_memory = memory::MemoryContextSlice::default();
    let sample_capsule = capsule::SessionCapsuleRecord {
        requirement: "native_cap".into(),
        version: 2,
        watermarks: capsule::CapsuleWatermarks {
            message_id: 2,
            post_id: 1,
            timeline_id: 10,
        },
        source: capsule::CapsuleSource::PrefixedHandoff,
        capsule: capsule::SessionCapsule {
            goal: "原生会话胶囊恢复".into(),
            decisions: vec!["优先注入胶囊".into()],
            constraints: vec!["严禁丢失约束".into()],
            progress: vec!["已完成分析".into()],
            pitfalls: vec![],
            open_items: vec!["继续实现".into()],
            watermarks: capsule::CapsuleWatermarks {
                message_id: 2,
                post_id: 1,
                timeline_id: 10,
            },
        },
        updated_at: 100,
    };
    let (fb_prompt, has_history) = build_native_fallback_prompt(
        &empty_memory,
        Some(&sample_capsule),
        vec![
            json!({"id": 1, "role": "user", "content": "PRE_WATERMARK_MSG_1"}),
            json!({"id": 2, "role": "assistant", "content": "PRE_WATERMARK_MSG_2"}),
            json!({"id": 3, "role": "assistant", "content": "POST_WATERMARK_TAIL_3"}),
        ],
        &[
            json!({"plan_key": "old", "title": "旧任务", "workspace": "readonly", "summary": "OLD_TASK_SUMMARY", "summary_id": 9}),
            json!({"plan_key": "new", "title": "新任务", "workspace": "direct", "summary": "NEW_TASK_SUMMARY", "summary_id": 12}),
        ],
        "当前新提问".into(),
        false,
    );
    assert!(has_history);
    assert!(fb_prompt.contains("会话交接胶囊（水印: msg#2 / post#1 / tl#10）"));
    assert!(fb_prompt.contains("context_search"));
    assert!(fb_prompt.contains("context_read"));
    assert!(!fb_prompt.contains("PRE_WATERMARK_MSG_1"));
    assert!(!fb_prompt.contains("PRE_WATERMARK_MSG_2"));
    assert!(fb_prompt.contains("POST_WATERMARK_TAIL_3"));
    assert!(!fb_prompt.contains("OLD_TASK_SUMMARY"));
    assert!(fb_prompt.contains("NEW_TASK_SUMMARY"));
    assert!(fb_prompt.ends_with("\n\n当前新提问"));

    // 2. End-to-end NativeDirect 75% hot rebuild (< 92%) + >= 92% deterministic fallback + Recovery::Compact.
    enum NativeMockStep {
        HotCapsule {
            expect_thread: String,
            reply: String,
        },
        MainReply {
            expect_new: bool,
            thread: String,
            outcome: std::result::Result<String, String>,
        },
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let scripts = Arc::new(Mutex::new(VecDeque::<NativeMockStep>::new()));
    let captured_prompts = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let scripts = Arc::clone(&scripts);
        let captured_prompts = Arc::clone(&captured_prompts);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, _, _| Ok(r#"{"route":"native"}"#.to_owned())));
        agent.mock_session = Some(Box::new(
            move |_, invocation, session, board_mcp, _, _, emit| {
                let step = scripts
                    .lock()
                    .unwrap()
                    .pop_front()
                    .context("missing native mock step")?;
                match step {
                    NativeMockStep::HotCapsule {
                        expect_thread,
                        reply,
                    } => {
                        assert!(
                            matches!(session, AgentSession::Resume { thread, .. } if thread == expect_thread)
                        );
                        assert!(board_mcp.is_none());
                        assert!(invocation.schema.is_some());
                        emit(json!({"kind": "thread", "thread": expect_thread}));
                        emit(json!({"kind": "usage", "input": 90, "cached": 60, "output": 40}));
                        Ok(reply)
                    }
                    NativeMockStep::MainReply {
                        expect_new,
                        thread,
                        outcome,
                    } => {
                        if expect_new {
                            assert!(matches!(session, AgentSession::New));
                        } else {
                            assert!(matches!(session, AgentSession::Resume { .. }));
                        }
                        assert!(board_mcp.is_some());
                        assert!(invocation.schema.is_none());
                        captured_prompts
                            .lock()
                            .unwrap()
                            .push(invocation.prompt.to_owned());
                        emit(json!({"kind": "thread", "thread": thread}));
                        emit(json!({"kind": "usage", "input": 150, "cached": 0, "output": 50}));
                        outcome.map_err(|e| anyhow::anyhow!(e))
                    }
                }
            },
        ));
    }

    let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    let hot_75 = uuid::Uuid::new_v4().to_string();
    let hot_92 = uuid::Uuid::new_v4().to_string();
    let hot_compact = uuid::Uuid::new_v4().to_string();
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        for (sid, goal, hot, used) in [
            ("nat_75", "自动原生标题", &hot_75, 80_000u64),
            ("nat_92", "超92原生会话", &hot_92, 95_000u64),
            ("nat_compact", "紧凑回退原生会话", &hot_compact, 10_000u64),
        ] {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
                 VALUES(?1,?2,?3,'main','',?4,?4)",
                params![sid, &root, goal, &agy_cfg],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','历史旧问')",
                [sid],
            )?;
            let m1 = db.last_insert_rowid();
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'assistant','历史旧答')",
                [sid],
            )?;
            db.execute(
                "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
                 VALUES(?1,'antigravity',NULL,?2,?3,?4,'{}',1)",
                params![sid, hot, session::NATIVE_DIRECT_PROTOCOL_VERSION, m1],
            )?;
            db.execute(
                "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
                 VALUES(?1,'antigravity',?2,?3)",
                params![
                    sid,
                    hot,
                    json!({"used": used, "size": 100_000, "autoTitle": goal}).to_string()
                ],
            )?;
        }
        Ok(())
    })?;

    // A. NativeDirect 75% (< 92%) hot capsule extract + rebuild + autoTitle preserved + CallMeta::Capsule(native=true).
    let rebuilt_75 = uuid::Uuid::new_v4().to_string();
    scripts
        .lock()
        .unwrap()
        .push_back(NativeMockStep::HotCapsule {
            expect_thread: hot_75,
            reply: json!({
                "goal": "原生热胶囊目标",
                "decisions": ["结论A"],
                "constraints": ["约束B"],
                "progress": ["进展C"],
                "pitfalls": [],
                "openItems": ["继续追问"],
                "watermarks": {"messageId": 0, "postId": 0, "timelineId": 0}
            })
            .to_string(),
        });
    scripts
        .lock()
        .unwrap()
        .push_back(NativeMockStep::MainReply {
            expect_new: true,
            thread: rebuilt_75.clone(),
            outcome: Ok("原生重建后完成答复".into()),
        });
    run_scripted_turn(&st, &root, "nat_75", "tok-n75", "75% 滚动后的新问题")?;
    {
        let prompts = captured_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("原生热胶囊目标"));
        assert!(prompts[0].contains("context_search"));
        assert!(!prompts[0].contains("历史旧问"));
        assert!(prompts[0].ends_with("\n\n75% 滚动后的新问题"));
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "nat_75")?.context("missing nat_75 capsule")?;
        assert_eq!(cap.source, capsule::CapsuleSource::PrefixedHandoff);
        let usage_row = storage::load_usage(db, "nat_75", "antigravity", &rebuilt_75)?
            .context("missing nat_75 usage")?;
        assert_eq!(usage_row["autoTitle"], "自动原生标题");
        let calls = usage::calls(db, "nat_75", "tok-n75")?;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["purpose"], "capsule");
        assert_eq!(
            calls[0]["protocolVersion"],
            usage::NATIVE_DIRECT_USAGE_PROTOCOL
        );
        assert_eq!(calls[1]["purpose"], "native");
        Ok(())
    })?;

    // B. NativeDirect >= 92% skips hot extraction and falls back to deterministic capsule.
    captured_prompts.lock().unwrap().clear();
    let rebuilt_92 = uuid::Uuid::new_v4().to_string();
    scripts
        .lock()
        .unwrap()
        .push_back(NativeMockStep::MainReply {
            expect_new: true,
            thread: rebuilt_92,
            outcome: Ok("超92%降级回复".into()),
        });
    run_scripted_turn(&st, &root, "nat_92", "tok-n92", "92% 以上新问题")?;
    {
        let prompts = captured_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("会话交接胶囊"));
        assert!(prompts[0].contains("context_search"));
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "nat_92")?.context("missing nat_92 capsule")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        Ok(())
    })?;

    // C. NativeDirect runtime Recovery::Compact synthesizes Compact deterministic capsule without hot extraction.
    captured_prompts.lock().unwrap().clear();
    let recovered_compact = uuid::Uuid::new_v4().to_string();
    scripts
        .lock()
        .unwrap()
        .push_back(NativeMockStep::MainReply {
            expect_new: false,
            thread: hot_compact,
            outcome: Err("context_length_exceeded".into()),
        });
    scripts
        .lock()
        .unwrap()
        .push_back(NativeMockStep::MainReply {
            expect_new: true,
            thread: recovered_compact,
            outcome: Ok("Compact 胶囊恢复完成".into()),
        });
    run_scripted_turn(&st, &root, "nat_compact", "tok-nc", "触发超限回退")?;
    {
        let prompts = captured_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[1].contains("会话交接胶囊"));
        assert!(prompts[1].contains("context_search"));
        assert!(prompts[1].ends_with("\n\n触发超限回退"));
    }
    st.read(|db| {
        let sess = crate::repo::session(db, "nat_compact")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        let cap = capsule::load_capsule(db, "nat_compact")?.context("missing compact capsule")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        assert_eq!(cap.watermarks, capsule::CapsuleWatermarks::default());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn deterministic_fallback_preserves_conversation_history_and_watermarks_for_coordinator_and_native()
-> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    enum Step {
        HotFail,
        MainNative(String),
        MainCoord(String),
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let steps = Arc::new(Mutex::new(VecDeque::<Step>::new()));
    let native_prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let coord_payloads = Arc::new(Mutex::new(Vec::<Value>::new()));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let steps = Arc::clone(&steps);
        let native_prompts = Arc::clone(&native_prompts);
        let coord_payloads = Arc::clone(&coord_payloads);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, inv, _| {
            let payload: Value = serde_json::from_str(inv.prompt)?;
            let route = if payload["currentMessage"]["content"]
                .as_str()
                .is_some_and(|c| c.contains("请接着上条助手回复展开"))
            {
                "native"
            } else {
                "orchestrate"
            };
            Ok(json!({ "route": route }).to_string())
        }));
        agent.mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
            let step = steps
                .lock()
                .unwrap()
                .pop_front()
                .context("missing mock step")?;
            match step {
                Step::HotFail => {
                    assert!(matches!(session, AgentSession::Resume { .. }));
                    anyhow::bail!("temporary_extract_error");
                }
                Step::MainNative(reply) => {
                    assert!(matches!(session, AgentSession::New));
                    native_prompts
                        .lock()
                        .unwrap()
                        .push(invocation.prompt.to_owned());
                    emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                    Ok(reply)
                }
                Step::MainCoord(reply) => {
                    assert!(matches!(session, AgentSession::New));
                    let payload: Value = serde_json::from_str(
                        invocation
                            .prompt
                            .lines()
                            .last()
                            .context("missing payload")?,
                    )?;
                    coord_payloads.lock().unwrap().push(payload);
                    emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                    Ok(json!({
                        "intent": "reply",
                        "title": "降级保留上下文",
                        "message": reply,
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
            }
        }));
    }

    let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    let (
        coord92_m1,
        coord92_m2,
        coord92_m3,
        coord92_p1,
        coord92_p2,
        coord_err_m1,
        coord_err_m2,
        coord_err_m3,
    ) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        // 1. NativeDirect >= 92% pure chat without prior capsule.
        let hot_nat = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
             VALUES('nat_det_92',?,'原生纯对话目标','main','',?2,?2)",
            params![&root, &agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_det_92','user','NATIVE_USER_DETAIL_A')",
            [],
        )?;
        let nat_m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_det_92','assistant','NATIVE_LAST_ASSISTANT_REPLY_B')",
            [],
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('nat_det_92','antigravity',NULL,?1,?2,?3,'{}',1)",
            params![hot_nat, session::NATIVE_DIRECT_PROTOCOL_VERSION, nat_m1],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('nat_det_92','antigravity',?1,?2)",
            params![hot_nat, json!({"used": 95_000, "size": 100_000}).to_string()],
        )?;

        // 2. Coordinator >= 92% with existing capsule watermarks + post-watermark lead reply & notice post.
        let hot_c92 = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_det_92',?,'协调员降级保留测试','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_det_92','user','PRE_WM_USER_1')",
            [],
        )?;
        let c92_m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_det_92','user','POST_WM_USER_2')",
            [],
        )?;
        let c92_m2 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_det_92','lead','POST_WM_LEAD_REPLY_3')",
            [],
        )?;
        let c92_m3 = db.last_insert_rowid();

        let limits = board::BoardCircuitLimits::default();
        let p1 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "coord_det_92".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Notice,
                body: "PRE_WM_NOTICE_1".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        let p2 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "coord_det_92".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Notice,
                body: "POST_WM_UNSUMMARIZED_NOTICE_2".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        capsule::save_capsule(
            db,
            "coord_det_92",
            capsule::CapsuleSource::PrefixedHandoff,
            &capsule::SessionCapsule {
                goal: "既有胶囊目标".into(),
                decisions: vec!["既有决策".into()],
                watermarks: capsule::CapsuleWatermarks {
                    message_id: c92_m1,
                    post_id: p1.id,
                    timeline_id: 0,
                },
                ..capsule::SessionCapsule::default()
            },
        )?;
        let snap_c92 = json!({
            "session": {}, "tasks": {}, "target": null,
            "messages": { c92_m2.to_string(): 14, c92_m3.to_string(): 20 },
            "verification": {},
            "board": {"latestPostId": p2.id, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "sessionCapsule": "d1",
            "sessionCapsuleVersion": 1,
            "observations": {},
            "discussion": "",
            "handoff": ""
        });
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('coord_det_92','codex',NULL,?1,?2,?3,?4,1)",
            params![hot_c92, PROTOCOL_VERSION, c92_m2, snap_c92.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('coord_det_92','codex',?1,?2)",
            params![hot_c92, json!({"used": 94_000, "size": 100_000}).to_string()],
        )?;

        // 3. Coordinator < 92% hot extraction failure fallback must also preserve watermarks & history.
        let hot_cerr = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_det_err',?,'热提取失败降级测试','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_det_err','user','ERR_USER_1')",
            [],
        )?;
        let cerr_m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_det_err','lead','ERR_LEAD_REPLY_2')",
            [],
        )?;
        let cerr_m2 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_det_err','user','ERR_USER_3')",
            [],
        )?;
        let cerr_m3 = db.last_insert_rowid();
        let snap_cerr = json!({
            "session": {}, "tasks": {}, "target": null,
            "messages": { cerr_m1.to_string(): 10, cerr_m2.to_string(): 16, cerr_m3.to_string(): 10 },
            "verification": {},
            "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "discussion": "",
            "handoff": ""
        });
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('coord_det_err','codex',NULL,?1,?2,?3,?4,1)",
            params![hot_cerr, PROTOCOL_VERSION, cerr_m3, snap_cerr.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('coord_det_err','codex',?1,?2)",
            params![hot_cerr, json!({"used": 80_000, "size": 100_000}).to_string()],
        )?;

        Ok((c92_m1, c92_m2, c92_m3, p1.id, p2.id, cerr_m1, cerr_m2, cerr_m3))
    })?;

    // Subcase 1: NativeDirect >= 92% retains conversation history and keeps watermarks at 0.
    steps
        .lock()
        .unwrap()
        .push_back(Step::MainNative("已基于完整近期对话继续答复".into()));
    run_scripted_turn(
        &st,
        &root,
        "nat_det_92",
        "tok-nd92",
        "请接着上条助手回复展开",
    )?;
    {
        let prompts = native_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("NATIVE_USER_DETAIL_A"));
        assert!(prompts[0].contains("NATIVE_LAST_ASSISTANT_REPLY_B"));
        assert!(prompts[0].ends_with("\n\n请接着上条助手回复展开"));
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "nat_det_92")?.context("missing nat_det_92 cap")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        assert_eq!(cap.watermarks, capsule::CapsuleWatermarks::default());
        Ok(())
    })?;

    // Subcase 2: Coordinator >= 92% keeps existing watermarks (m1, p1) and preserves m2/m3/p2.
    steps
        .lock()
        .unwrap()
        .push_back(Step::MainCoord("协调员已收到完整尾部对话和通知帖".into()));
    run_scripted_turn(&st, &root, "coord_det_92", "tok-cd92", "按上一条回复推进")?;
    {
        let payloads = coord_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        let p = &payloads[0];
        assert_eq!(p["sessionCapsule"]["watermarks"]["messageId"], coord92_m1);
        assert_eq!(p["sessionCapsule"]["watermarks"]["postId"], coord92_p1);
        let msg_ids: Vec<i64> = p["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_i64())
            .collect();
        assert!(!msg_ids.contains(&coord92_m1));
        assert!(msg_ids.contains(&coord92_m2));
        assert!(msg_ids.contains(&coord92_m3));
        let post_ids: Vec<i64> = p["board"]["posts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|post| post["id"].as_i64())
            .collect();
        assert_eq!(post_ids, vec![coord92_p2]);
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "coord_det_92")?.context("missing coord_det_92 cap")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        assert_eq!(
            cap.watermarks,
            capsule::CapsuleWatermarks {
                message_id: coord92_m1,
                post_id: coord92_p1,
                timeline_id: 0,
            }
        );
        Ok(())
    })?;

    // Subcase 3: Coordinator hot-extract failure falls back without advancing watermarks past 0.
    steps.lock().unwrap().push_back(Step::HotFail);
    steps
        .lock()
        .unwrap()
        .push_back(Step::MainCoord("热提取失败降级后仍保留历史对话".into()));
    run_scripted_turn(&st, &root, "coord_det_err", "tok-cde", "继续处理")?;
    {
        let payloads = coord_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        let p = &payloads[1];
        assert_eq!(p["sessionCapsule"]["watermarks"]["messageId"], 0);
        let msg_ids: Vec<i64> = p["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_i64())
            .collect();
        assert!(msg_ids.contains(&coord_err_m1));
        assert!(msg_ids.contains(&coord_err_m2));
        assert!(msg_ids.contains(&coord_err_m3));
    }
    st.read(|db| {
        let cap =
            capsule::load_capsule(db, "coord_det_err")?.context("missing coord_det_err cap")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        assert_eq!(cap.watermarks, capsule::CapsuleWatermarks::default());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn recovery_compact_preserves_persisted_prefixed_handoff_and_renders_compact_in_memory()
-> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    enum Step {
        FailCompact,
        CoordOk(String),
        NativeOk { thread: String, reply: String },
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let steps = Arc::new(Mutex::new(VecDeque::<Step>::new()));
    let coord_payloads = Arc::new(Mutex::new(Vec::<Value>::new()));
    let native_prompts = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let steps = Arc::clone(&steps);
        let coord_payloads = Arc::clone(&coord_payloads);
        let native_prompts = Arc::clone(&native_prompts);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, inv, _| {
            let payload: Value = serde_json::from_str(inv.prompt)?;
            let current = payload["currentMessage"]["content"].as_str().unwrap_or("");
            let route = if current.contains("原生触发紧凑恢复") || current.contains("首次紧凑恢复")
            {
                "native"
            } else {
                "orchestrate"
            };
            Ok(json!({ "route": route }).to_string())
        }));
        agent.mock_session = Some(Box::new(move |_, invocation, _, _, _, _, emit| {
            let step = steps
                .lock()
                .unwrap()
                .pop_front()
                .context("missing compact recovery step")?;
            match step {
                Step::FailCompact => anyhow::bail!("context_length_exceeded"),
                Step::CoordOk(msg) => {
                    let payload: Value = serde_json::from_str(
                        invocation
                            .prompt
                            .lines()
                            .last()
                            .context("missing payload")?,
                    )?;
                    coord_payloads.lock().unwrap().push(payload);
                    emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                    Ok(json!({
                        "intent": "reply",
                        "title": "紧凑恢复成功",
                        "message": msg,
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
                Step::NativeOk { thread, reply } => {
                    native_prompts
                        .lock()
                        .unwrap()
                        .push(invocation.prompt.to_owned());
                    emit(json!({"kind": "thread", "thread": thread}));
                    Ok(reply)
                }
            }
        }));
    }

    let make_large_capsule = |wm_msg: i64| capsule::SessionCapsule {
        goal: "高质量 5000 字符 PrefixedHandoff 胶囊目标".into(),
        decisions: (0..10)
            .map(|i| format!("核心架构决策 #{i}：{}", "详述方案要点".repeat(25)))
            .collect(),
        constraints: (0..8)
            .map(|i| format!("硬性契约约束 #{i}：{}", "不可违背不变量".repeat(25)))
            .collect(),
        progress: (0..8)
            .map(|i| format!("阶段进展 #{i}：{}", "已交付并验证".repeat(25)))
            .collect(),
        pitfalls: vec!["避坑：禁止覆写持久化高质量胶囊".into()],
        open_items: vec!["待办：完成紧凑恢复".into()],
        watermarks: capsule::CapsuleWatermarks {
            message_id: wm_msg,
            post_id: 0,
            timeline_id: 0,
        },
    };

    let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    let (coord_saved, nat_saved) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_compact_keep',?,'协调员紧凑恢复保护','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_compact_keep','user','水印前历史')",
            [],
        )?;
        let c_m1 = db.last_insert_rowid();
        let coord_saved = capsule::save_capsule(
            db,
            "coord_compact_keep",
            capsule::CapsuleSource::PrefixedHandoff,
            &make_large_capsule(c_m1),
        )?;

        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
             VALUES('nat_compact_keep',?,'原生紧凑恢复保护','main','',?2,?2)",
            params![&root, &agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_compact_keep','user','原生水印前消息')",
            [],
        )?;
        let n_m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_compact_keep','assistant','NATIVE_POST_WM_TAIL')",
            [],
        )?;
        let nat_saved = capsule::save_capsule(
            db,
            "nat_compact_keep",
            capsule::CapsuleSource::PrefixedHandoff,
            &make_large_capsule(n_m1),
        )?;

        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
             VALUES('nat_compact_empty',?,'无胶囊紧凑恢复','main','',?2,?2)",
            params![&root, &agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_compact_empty','user','EMPTY_CAP_OLD_Q')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_compact_empty','assistant','EMPTY_CAP_OLD_A')",
            [],
        )?;
        Ok((coord_saved, nat_saved))
    })?;
    assert!(
        capsule::format_capsule_for_prompt(
            &coord_saved.capsule,
            capsule::CapsuleBudgetMode::Normal
        )
        .chars()
        .count()
            > capsule::COMPACT_CAPSULE_MAX_CHARS
    );

    // 1. Coordinator Recovery::Compact renders existing PrefixedHandoff within Compact budget in memory
    //    without overwriting the persisted capsule row in SQLite.
    steps.lock().unwrap().push_back(Step::FailCompact);
    steps
        .lock()
        .unwrap()
        .push_back(Step::CoordOk("紧凑渲染完成".into()));
    run_scripted_turn(&st, &root, "coord_compact_keep", "tok-cck", "触发紧凑恢复")?;
    {
        let payloads = coord_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        let rendered_chars = payloads[0]["sessionCapsule"].to_string().chars().count();
        assert!(
            rendered_chars <= capsule::COMPACT_CAPSULE_MAX_CHARS,
            "expected compact in-memory capsule <= {}, got {rendered_chars}",
            capsule::COMPACT_CAPSULE_MAX_CHARS
        );
        assert_eq!(payloads[0]["sessionCapsule"]["source"], "prefixed_handoff");
    }
    st.read(|db| {
        let after = capsule::load_capsule(db, "coord_compact_keep")?.context("missing capsule")?;
        assert_eq!(after.version, coord_saved.version);
        assert_eq!(after.source, capsule::CapsuleSource::PrefixedHandoff);
        assert_eq!(after.capsule, coord_saved.capsule);
        assert_eq!(after.watermarks, coord_saved.watermarks);
        Ok(())
    })?;

    // 2. NativeDirect Recovery::Compact preserves persisted PrefixedHandoff and tracks seenCapsuleVersion.
    let nat_recovered_thread = uuid::Uuid::new_v4().to_string();
    steps.lock().unwrap().push_back(Step::FailCompact);
    steps.lock().unwrap().push_back(Step::NativeOk {
        thread: nat_recovered_thread.clone(),
        reply: "原生紧凑恢复完成".into(),
    });
    run_scripted_turn(
        &st,
        &root,
        "nat_compact_keep",
        "tok-nck",
        "原生触发紧凑恢复",
    )?;
    {
        let prompts = native_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("高质量 5000 字符 PrefixedHandoff 胶囊目标"));
        assert!(prompts[0].contains("NATIVE_POST_WM_TAIL"));
        let compact_rendered = capsule::format_capsule_for_prompt(
            &nat_saved.capsule,
            capsule::CapsuleBudgetMode::Compact,
        );
        assert!(prompts[0].contains(&compact_rendered));
    }
    st.read(|db| {
        let after = capsule::load_capsule(db, "nat_compact_keep")?.context("missing capsule")?;
        assert_eq!(after.version, nat_saved.version);
        assert_eq!(after.source, capsule::CapsuleSource::PrefixedHandoff);
        assert_eq!(after.capsule, nat_saved.capsule);
        let usage_row =
            storage::load_usage(db, "nat_compact_keep", "antigravity", &nat_recovered_thread)?
                .context("missing native usage")?;
        assert_eq!(usage_row["seenCapsuleVersion"], nat_saved.version);
        Ok(())
    })?;

    // 3. NativeDirect Recovery::Compact with NO persisted capsule synthesizes deterministic Compact
    //    capsule with all-zero watermarks so conversation history is preserved.
    native_prompts.lock().unwrap().clear();
    steps.lock().unwrap().push_back(Step::FailCompact);
    steps.lock().unwrap().push_back(Step::NativeOk {
        thread: uuid::Uuid::new_v4().to_string(),
        reply: "无胶囊紧凑恢复完成".into(),
    });
    run_scripted_turn(&st, &root, "nat_compact_empty", "tok-nce", "首次紧凑恢复")?;
    {
        let prompts = native_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("EMPTY_CAP_OLD_Q"));
        assert!(prompts[0].contains("EMPTY_CAP_OLD_A"));
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "nat_compact_empty")?.context("missing capsule")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        assert_eq!(cap.watermarks, capsule::CapsuleWatermarks::default());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn prefixed_handoff_merges_post_confirm_and_async_reflector_capsules_without_losing_observations()
-> Result<()> {
    use std::collections::VecDeque;
    use std::sync::{Mutex, Weak};

    enum Step {
        HotCoord {
            concurrent_reflector: Option<(String, String)>,
            extracted_decision: String,
        },
        MainCoord,
        HotNative {
            concurrent_reflector: Option<(String, String)>,
            extracted_decision: String,
        },
        MainNative {
            thread: String,
        },
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let steps = Arc::new(Mutex::new(VecDeque::<Step>::new()));
    let weak_st = Arc::new(Mutex::new(Option::<Weak<State>>::None));
    let coord_payloads = Arc::new(Mutex::new(Vec::<Value>::new()));
    let native_prompts = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let steps = Arc::clone(&steps);
        let weak_st = Arc::clone(&weak_st);
        let coord_payloads = Arc::clone(&coord_payloads);
        let native_prompts = Arc::clone(&native_prompts);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, inv, _| {
            let payload: Value = serde_json::from_str(inv.prompt)?;
            let route = if payload["currentMessage"]["content"]
                .as_str()
                .is_some_and(|c| c.contains("触发原生并发重建"))
            {
                "native"
            } else {
                "orchestrate"
            };
            Ok(json!({ "route": route }).to_string())
        }));
        agent.mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
            let step = steps
                .lock()
                .unwrap()
                .pop_front()
                .context("missing reflector race step")?;
            match step {
                Step::HotCoord {
                    concurrent_reflector,
                    extracted_decision,
                } => {
                    assert!(matches!(session, AgentSession::Resume { .. }));
                    if let Some((sid, obs_text)) = concurrent_reflector {
                        let st = weak_st
                            .lock()
                            .unwrap()
                            .as_ref()
                            .and_then(Weak::upgrade)
                            .context("missing weak state")?;
                        st.write_silent(|db| {
                            capsule::record_observation(
                                db,
                                &sid,
                                &capsule::RecordObservationInput {
                                    kind: capsule::ObservationKind::Pitfall,
                                    priority: capsule::ObservationPriority::High,
                                    source_type: capsule::ObservationSourceType::Verification,
                                    source_ref: Some("verify:async:race".into()),
                                    content: obs_text,
                                },
                            )?;
                            capsule::reflect_observations(db, &sid)?;
                            Ok(())
                        })?;
                    }
                    Ok(json!({
                        "goal": "热线程提取目标",
                        "decisions": [extracted_decision],
                        "constraints": ["热线程原有约束"],
                        "progress": [],
                        "pitfalls": [],
                        "openItems": [],
                        "watermarks": {"messageId": 0, "postId": 0, "timelineId": 0}
                    })
                    .to_string())
                }
                Step::MainCoord => {
                    assert!(matches!(session, AgentSession::New));
                    let payload: Value = serde_json::from_str(
                        invocation
                            .prompt
                            .lines()
                            .last()
                            .context("missing payload")?,
                    )?;
                    coord_payloads.lock().unwrap().push(payload);
                    emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                    Ok(json!({
                        "intent": "reply",
                        "title": "并发合并成功",
                        "message": "已保留全部 Reflector 观察",
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
                Step::HotNative {
                    concurrent_reflector,
                    extracted_decision,
                } => {
                    assert!(matches!(session, AgentSession::Resume { .. }));
                    if let Some((sid, obs_text)) = concurrent_reflector {
                        let st = weak_st
                            .lock()
                            .unwrap()
                            .as_ref()
                            .and_then(Weak::upgrade)
                            .context("missing weak state")?;
                        st.write_silent(|db| {
                            capsule::record_observation(
                                db,
                                &sid,
                                &capsule::RecordObservationInput {
                                    kind: capsule::ObservationKind::Constraint,
                                    priority: capsule::ObservationPriority::High,
                                    source_type: capsule::ObservationSourceType::BoardPost,
                                    source_ref: Some("post:async:race".into()),
                                    content: obs_text,
                                },
                            )?;
                            capsule::reflect_observations(db, &sid)?;
                            Ok(())
                        })?;
                    }
                    Ok(json!({
                        "goal": "原生热提取目标",
                        "decisions": [extracted_decision],
                        "constraints": [],
                        "progress": [],
                        "pitfalls": [],
                        "openItems": [],
                        "watermarks": {"messageId": 0, "postId": 0, "timelineId": 0}
                    })
                    .to_string())
                }
                Step::MainNative { thread } => {
                    assert!(matches!(session, AgentSession::New));
                    native_prompts
                        .lock()
                        .unwrap()
                        .push(invocation.prompt.to_owned());
                    emit(json!({"kind": "thread", "thread": thread}));
                    Ok("原生合并后完成答复".into())
                }
            }
        }));
    }
    *weak_st.lock().unwrap() = Some(Arc::downgrade(&st));

    let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        for sid in ["coord_post_ref", "coord_async_ref"] {
            let hot = uuid::Uuid::new_v4().to_string();
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
                 VALUES(?1,?2,'并发 Reflector 保护','draft',1,'main','')",
                params![sid, &root],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','旧消息')",
                [sid],
            )?;
            let m1 = db.last_insert_rowid();
            let v1 = capsule::save_capsule(
                db,
                sid,
                capsule::CapsuleSource::PrefixedHandoff,
                &capsule::SessionCapsule {
                    goal: "初始胶囊 v1".into(),
                    decisions: vec!["初始决策 v1".into()],
                    watermarks: capsule::CapsuleWatermarks {
                        message_id: m1,
                        post_id: 0,
                        timeline_id: 0,
                    },
                    ..capsule::SessionCapsule::default()
                },
            )?;
            assert_eq!(v1.version, 1);
            let snap = json!({
                "session": {}, "tasks": {}, "target": null,
                "messages": { m1.to_string(): 3 },
                "verification": {},
                "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
                "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
                "sessionCapsule": "digest-v1",
                "sessionCapsuleVersion": 1,
                "observations": {},
                "discussion": "",
                "handoff": ""
            });
            db.execute(
                "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
                 VALUES(?1,'codex',NULL,?2,?3,?4,?5,1)",
                params![sid, hot, PROTOCOL_VERSION, m1, snap.to_string()],
            )?;
            db.execute(
                "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
                 VALUES(?1,'codex',?2,?3)",
                params![sid, hot, json!({"used": 78_000, "size": 100_000}).to_string()],
            )?;
        }

        // Reflector update AFTER confirmed turn (before 75% rebuild) for coord_post_ref -> v2.
        capsule::record_observation(
            db,
            "coord_post_ref",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::Constraint,
                priority: capsule::ObservationPriority::High,
                source_type: capsule::ObservationSourceType::BoardPost,
                source_ref: Some("post:post-confirm".into()),
                content: "POST_CONFIRM_CRITICAL_CONSTRAINT".into(),
            },
        )?;
        let reflected = capsule::reflect_observations(db, "coord_post_ref")?
            .context("expected reflector capsule")?;
        assert_eq!(reflected.version, 2);
        assert!(capsule::load_active_observations(db, "coord_post_ref")?.is_empty());

        // NativeDirect session with seenCapsuleVersion = 1 in usage.
        let hot_nat = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
             VALUES('nat_async_ref',?,'原生并发 Reflector 保护','main','',?2,?2)",
            params![&root, &agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_async_ref','user','旧原生消息')",
            [],
        )?;
        let nm1 = db.last_insert_rowid();
        let nv1 = capsule::save_capsule(
            db,
            "nat_async_ref",
            capsule::CapsuleSource::PrefixedHandoff,
            &capsule::SessionCapsule {
                goal: "原生胶囊 v1".into(),
                watermarks: capsule::CapsuleWatermarks {
                    message_id: nm1,
                    post_id: 0,
                    timeline_id: 0,
                },
                ..capsule::SessionCapsule::default()
            },
        )?;
        assert_eq!(nv1.version, 1);
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('nat_async_ref','antigravity',NULL,?1,?2,?3,'{}',1)",
            params![hot_nat, session::NATIVE_DIRECT_PROTOCOL_VERSION, nm1],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('nat_async_ref','antigravity',?1,?2)",
            params![
                hot_nat,
                json!({"used": 78_000, "size": 100_000, "seenCapsuleVersion": 1}).to_string()
            ],
        )?;
        Ok(())
    })?;

    // 1. Post-confirm Reflector capsule v2 is preserved when PrefixedHandoff saves v3.
    steps.lock().unwrap().push_back(Step::HotCoord {
        concurrent_reflector: None,
        extracted_decision: "HOT_EXTRACTED_DECISION_POST".into(),
    });
    steps.lock().unwrap().push_back(Step::MainCoord);
    run_scripted_turn(&st, &root, "coord_post_ref", "tok-cpr", "触发重建")?;
    st.read(|db| {
        let cap = capsule::load_capsule(db, "coord_post_ref")?.context("missing cap")?;
        assert_eq!(cap.version, 3);
        assert_eq!(cap.source, capsule::CapsuleSource::PrefixedHandoff);
        assert!(
            cap.capsule
                .constraints
                .iter()
                .any(|c| c.contains("POST_CONFIRM_CRITICAL_CONSTRAINT")),
            "post-confirm Reflector constraint lost: {:?}",
            cap.capsule.constraints
        );
        assert!(
            cap.capsule
                .decisions
                .iter()
                .any(|d| d.contains("HOT_EXTRACTED_DECISION_POST"))
        );
        Ok(())
    })?;

    // 2. Concurrent Reflector write DURING async hot extraction is preserved when PrefixedHandoff saves v3.
    steps.lock().unwrap().push_back(Step::HotCoord {
        concurrent_reflector: Some((
            "coord_async_ref".into(),
            "ASYNC_WINDOW_CRITICAL_PITFALL".into(),
        )),
        extracted_decision: "HOT_EXTRACTED_DECISION_ASYNC".into(),
    });
    steps.lock().unwrap().push_back(Step::MainCoord);
    run_scripted_turn(&st, &root, "coord_async_ref", "tok-car", "触发并发重建")?;
    {
        let payloads = coord_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        let async_cap = &payloads[1]["sessionCapsule"];
        assert_eq!(async_cap["version"], 3);
        assert!(
            async_cap["pitfalls"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v
                    .as_str()
                    .is_some_and(|s| s.contains("ASYNC_WINDOW_CRITICAL_PITFALL"))))
        );
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "coord_async_ref")?.context("missing cap")?;
        assert_eq!(cap.version, 3);
        assert_eq!(cap.source, capsule::CapsuleSource::PrefixedHandoff);
        assert!(
            cap.capsule
                .pitfalls
                .iter()
                .any(|p| p.contains("ASYNC_WINDOW_CRITICAL_PITFALL"))
        );
        assert!(
            cap.capsule
                .decisions
                .iter()
                .any(|d| d.contains("HOT_EXTRACTED_DECISION_ASYNC"))
        );
        Ok(())
    })?;

    // 3. NativeDirect async Reflector race preserves reflected constraint and updates seenCapsuleVersion to 3.
    let nat_rebuilt_thread = uuid::Uuid::new_v4().to_string();
    steps.lock().unwrap().push_back(Step::HotNative {
        concurrent_reflector: Some((
            "nat_async_ref".into(),
            "NATIVE_ASYNC_REFLECTOR_CONSTRAINT".into(),
        )),
        extracted_decision: "NATIVE_HOT_DECISION".into(),
    });
    steps.lock().unwrap().push_back(Step::MainNative {
        thread: nat_rebuilt_thread.clone(),
    });
    run_scripted_turn(&st, &root, "nat_async_ref", "tok-nar", "触发原生并发重建")?;
    {
        let prompts = native_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("NATIVE_ASYNC_REFLECTOR_CONSTRAINT"));
        assert!(prompts[0].contains("NATIVE_HOT_DECISION"));
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "nat_async_ref")?.context("missing nat cap")?;
        assert_eq!(cap.version, 3);
        assert_eq!(cap.source, capsule::CapsuleSource::PrefixedHandoff);
        assert!(
            cap.capsule
                .constraints
                .iter()
                .any(|c| c.contains("NATIVE_ASYNC_REFLECTOR_CONSTRAINT"))
        );
        let usage_row =
            storage::load_usage(db, "nat_async_ref", "antigravity", &nat_rebuilt_thread)?
                .context("missing rebuilt native usage")?;
        assert_eq!(usage_row["seenCapsuleVersion"], 3);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn hot_extract_watermark_clamps_to_seen_messages_and_preserves_unseen_escalation_and_repair_notices()
-> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    enum Step {
        HotCapsule,
        MainCoord,
        MainNative,
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let steps = Arc::new(Mutex::new(VecDeque::<Step>::new()));
    let coord_payload = Arc::new(Mutex::new(Option::<Value>::None));
    let native_prompt = Arc::new(Mutex::new(Option::<String>::None));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let steps = Arc::clone(&steps);
        let coord_payload = Arc::clone(&coord_payload);
        let native_prompt = Arc::clone(&native_prompt);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, inv, _| {
            let payload: Value = serde_json::from_str(inv.prompt)?;
            let route = if payload["currentMessage"]["content"]
                .as_str()
                .is_some_and(|c| c.contains("按返修通知处理"))
            {
                "native"
            } else {
                "orchestrate"
            };
            Ok(json!({ "route": route }).to_string())
        }));
        agent.mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
            let step = steps
                .lock()
                .unwrap()
                .pop_front()
                .context("missing watermark step")?;
            match step {
                Step::HotCapsule => {
                    assert!(matches!(session, AgentSession::Resume { .. }));
                    Ok(json!({
                        "goal": "热线程已见范围提炼",
                        "decisions": ["仅总结已见消息"],
                        "constraints": [],
                        "progress": [],
                        "pitfalls": [],
                        "openItems": [],
                        "watermarks": {"messageId": 999999, "postId": 0, "timelineId": 0}
                    })
                    .to_string())
                }
                Step::MainCoord => {
                    assert!(matches!(session, AgentSession::New));
                    let payload: Value = serde_json::from_str(
                        invocation
                            .prompt
                            .lines()
                            .last()
                            .context("missing payload")?,
                    )?;
                    *coord_payload.lock().unwrap() = Some(payload);
                    emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                    Ok(json!({
                        "intent": "reply",
                        "title": "保留未见通知",
                        "message": "已收到升级问题和返修通知",
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
                Step::MainNative => {
                    assert!(matches!(session, AgentSession::New));
                    *native_prompt.lock().unwrap() = Some(invocation.prompt.to_owned());
                    emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                    Ok("原生已收到未见消息".into())
                }
            }
        }));
    }

    let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    let (c_m1, c_m2, c_esc, c_repair, c_disc, n_m1) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        // 1. Coordinator session with unseen BoardEscalation, verification repair, and confirm_discussion messages.
        let hot_c = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_unseen_msgs',?,'水印收敛测试','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_unseen_msgs','user','SEEN_USER_1')",
            [],
        )?;
        let c_m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_unseen_msgs','lead','SEEN_LEAD_2')",
            [],
        )?;
        let c_m2 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_unseen_msgs','lead','UNSEEN_BOARD_ESCALATION_QUESTION')",
            [],
        )?;
        let c_esc = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_unseen_msgs','lead','UNSEEN_VERIFICATION_REPAIR_NOTICE')",
            [],
        )?;
        let c_repair = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_unseen_msgs','user','UNSEEN_CONFIRM_DISCUSSION_MSG')",
            [],
        )?;
        let c_disc = db.last_insert_rowid();

        let snap = json!({
            "session": {}, "tasks": {}, "target": null,
            "messages": { c_m1.to_string(): 11, c_m2.to_string(): 11 },
            "verification": {},
            "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "discussion": "",
            "handoff": ""
        });
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('coord_unseen_msgs','codex',NULL,?1,?2,?3,?4,1)",
            params![hot_c, PROTOCOL_VERSION, c_m1, snap.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('coord_unseen_msgs','codex',?1,?2)",
            params![hot_c, json!({"used": 78_000, "size": 100_000}).to_string()],
        )?;

        // 2. NativeDirect session with unseen out-of-band message inserted after last_message_id.
        let hot_n = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
             VALUES('nat_unseen_msgs',?,'原生水印收敛测试','main','',?2,?2)",
            params![&root, &agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_unseen_msgs','user','NAT_SEEN_USER_1')",
            [],
        )?;
        let n_m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_unseen_msgs','assistant','NAT_PREV_ASSISTANT_2')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('nat_unseen_msgs','lead','NAT_UNSEEN_REPAIR_NOTICE_3')",
            [],
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('nat_unseen_msgs','antigravity',NULL,?1,?2,?3,'{}',1)",
            params![hot_n, session::NATIVE_DIRECT_PROTOCOL_VERSION, n_m1],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('nat_unseen_msgs','antigravity',?1,?2)",
            params![hot_n, json!({"used": 78_000, "size": 100_000}).to_string()],
        )?;
        Ok((c_m1, c_m2, c_esc, c_repair, c_disc, n_m1))
    })?;

    // Coordinator hot extraction clamps message watermark to confirmed.max_message_id() (c_m2).
    steps.lock().unwrap().push_back(Step::HotCapsule);
    steps.lock().unwrap().push_back(Step::MainCoord);
    run_scripted_turn(&st, &root, "coord_unseen_msgs", "tok-cum", "我选方案 A")?;
    let payload = coord_payload
        .lock()
        .unwrap()
        .clone()
        .context("missing rebuilt coord payload")?;
    assert_eq!(payload["sessionCapsule"]["watermarks"]["messageId"], c_m2);
    let msg_ids: Vec<i64> = payload["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_i64())
        .collect();
    assert!(!msg_ids.contains(&c_m1));
    assert!(!msg_ids.contains(&c_m2));
    assert!(msg_ids.contains(&c_esc));
    assert!(msg_ids.contains(&c_repair));
    assert!(msg_ids.contains(&c_disc));

    // NativeDirect hot extraction clamps message watermark to session.last_message_id (n_m1).
    steps.lock().unwrap().push_back(Step::HotCapsule);
    steps.lock().unwrap().push_back(Step::MainNative);
    run_scripted_turn(&st, &root, "nat_unseen_msgs", "tok-num", "按返修通知处理")?;
    let prompt = native_prompt
        .lock()
        .unwrap()
        .clone()
        .context("missing rebuilt native prompt")?;
    assert!(!prompt.contains("NAT_SEEN_USER_1"));
    assert!(prompt.contains("NAT_PREV_ASSISTANT_2"));
    assert!(prompt.contains("NAT_UNSEEN_REPAIR_NOTICE_3"));
    st.read(|db| {
        let cap = capsule::load_capsule(db, "nat_unseen_msgs")?.context("missing nat cap")?;
        assert_eq!(cap.watermarks.message_id, n_m1);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn hot_extract_supersedes_only_seen_observation_ids_preserving_budget_skipped_lower_ids()
-> Result<()> {
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let call_idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rebuilt_payload = Arc::new(Mutex::new(Option::<Value>::None));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let call_idx = Arc::clone(&call_idx);
        let rebuilt_payload = Arc::clone(&rebuilt_payload);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
            let idx = call_idx.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if idx == 0 {
                assert!(matches!(session, AgentSession::Resume { .. }));
                Ok(json!({
                    "goal": "精确失效已见观察",
                    "decisions": ["仅失效高优已发观察"],
                    "constraints": [],
                    "progress": [],
                    "pitfalls": [],
                    "openItems": [],
                    "watermarks": {"messageId": 0, "postId": 0, "timelineId": 0}
                })
                .to_string())
            } else {
                assert!(matches!(session, AgentSession::New));
                let payload: Value = serde_json::from_str(
                    invocation
                        .prompt
                        .lines()
                        .last()
                        .context("missing payload")?,
                )?;
                *rebuilt_payload.lock().unwrap() = Some(payload);
                emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                Ok(json!({
                    "intent": "reply",
                    "title": "精准失效验证",
                    "message": "已保留被预算跳过的低 ID 观察",
                    "question": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "tasks": [],
                    "boardPosts": []
                })
                .to_string())
            }
        }));
    }

    let (obs_low1, obs_low2, obs_high, obs_after) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_obs_exact',?,'精确观察失效测试','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_obs_exact','user','初始需求')",
            [],
        )?;
        let m1 = db.last_insert_rowid();

        let o1 = capsule::record_observation(
            db,
            "coord_obs_exact",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::Progress,
                priority: capsule::ObservationPriority::Low,
                source_type: capsule::ObservationSourceType::Task,
                source_ref: Some("task:t1:a1:summary".into()),
                content: "因预算跳过而未发送的低 ID 观察 1".into(),
            },
        )?;
        let o2 = capsule::record_observation(
            db,
            "coord_obs_exact",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::Fact,
                priority: capsule::ObservationPriority::Normal,
                source_type: capsule::ObservationSourceType::Manual,
                source_ref: Some("manual:low2".into()),
                content: "因预算跳过而未发送的低 ID 观察 2".into(),
            },
        )?;
        let o3 = capsule::record_observation(
            db,
            "coord_obs_exact",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::Constraint,
                priority: capsule::ObservationPriority::High,
                source_type: capsule::ObservationSourceType::BoardPost,
                source_ref: Some("post:high3".into()),
                content: "高优先级已发送观察 3".into(),
            },
        )?;
        let o4 = capsule::record_observation(
            db,
            "coord_obs_exact",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::OpenItem,
                priority: capsule::ObservationPriority::Normal,
                source_type: capsule::ObservationSourceType::Manual,
                source_ref: Some("manual:after4".into()),
                content: "确认后新增的高 ID 观察 4".into(),
            },
        )?;
        assert!(o1.id < o2.id && o2.id < o3.id && o3.id < o4.id);

        // Snapshot records ONLY o3.id as sent to the hot thread (simulating o1/o2 skipped by budget).
        let hot = uuid::Uuid::new_v4().to_string();
        let snap = json!({
            "session": {}, "tasks": {}, "target": null,
            "messages": { m1.to_string(): 4 },
            "verification": {},
            "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "sessionCapsule": "",
            "sessionCapsuleVersion": 0,
            "observations": { o3.id.to_string(): "digest-o3" },
            "discussion": "",
            "handoff": ""
        });
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('coord_obs_exact','codex',NULL,?1,?2,?3,?4,1)",
            params![hot, PROTOCOL_VERSION, m1, snap.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('coord_obs_exact','codex',?1,?2)",
            params![hot, json!({"used": 78_000, "size": 100_000}).to_string()],
        )?;
        Ok((o1.id, o2.id, o3.id, o4.id))
    })?;

    run_scripted_turn(
        &st,
        &root,
        "coord_obs_exact",
        "tok-obs-exact",
        "触发热提取重建",
    )?;
    assert_eq!(call_idx.load(std::sync::atomic::Ordering::SeqCst), 2);

    let payload = rebuilt_payload
        .lock()
        .unwrap()
        .clone()
        .context("missing rebuilt payload")?;
    let payload_obs_ids: Vec<i64> = payload["observations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["id"].as_i64())
        .collect();
    assert_eq!(payload_obs_ids, vec![obs_low1, obs_low2, obs_after]);
    assert!(!payload_obs_ids.contains(&obs_high));

    st.read(|db| {
        let active_ids: Vec<i64> = capsule::load_active_observations(db, "coord_obs_exact")?
            .into_iter()
            .map(|o| o.id)
            .collect();
        assert_eq!(active_ids, vec![obs_low1, obs_low2, obs_after]);
        let all = capsule::load_all_observations(db, "coord_obs_exact")?;
        let high = all
            .iter()
            .find(|o| o.id == obs_high)
            .context("missing o3")?;
        assert_eq!(high.superseded_by_capsule_version, Some(1));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn expired_hot_thread_skips_llm_capsule_extract_and_saves_updated_at_in_usage() -> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    enum Step {
        HotCapsule(String),
        MainCoord { thread: String },
        MainNative { thread: String },
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let steps = Arc::new(Mutex::new(VecDeque::<Step>::new()));
    let coord_payloads = Arc::new(Mutex::new(Vec::<Value>::new()));
    let native_prompts = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let steps = Arc::clone(&steps);
        let coord_payloads = Arc::clone(&coord_payloads);
        let native_prompts = Arc::clone(&native_prompts);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, inv, _| {
            let payload: Value = serde_json::from_str(inv.prompt)?;
            let route = if payload["currentMessage"]["content"]
                .as_str()
                .is_some_and(|c| c.contains("隔了十分钟原生续问"))
            {
                "native"
            } else {
                "orchestrate"
            };
            Ok(json!({ "route": route }).to_string())
        }));
        agent.mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
            let step = steps
                .lock()
                .unwrap()
                .pop_front()
                .context("unexpected extra LLM invocation")?;
            match step {
                Step::HotCapsule(decision) => {
                    assert!(
                        matches!(session, AgentSession::Resume { .. }),
                        "hot capsule extraction must resume warm thread"
                    );
                    Ok(json!({
                        "goal": "温缓存 LLM 提炼胶囊",
                        "decisions": [decision],
                        "constraints": [],
                        "progress": [],
                        "pitfalls": [],
                        "openItems": [],
                        "watermarks": {"messageId": 0, "postId": 0, "timelineId": 0}
                    })
                    .to_string())
                }
                Step::MainCoord { thread } => {
                    assert!(
                        matches!(session, AgentSession::New),
                        "rebuilt/fresh coordinator turn must open a new thread"
                    );
                    let payload: Value = serde_json::from_str(
                        invocation
                            .prompt
                            .lines()
                            .last()
                            .context("missing payload")?,
                    )?;
                    coord_payloads.lock().unwrap().push(payload);
                    emit(json!({"kind": "thread", "thread": thread}));
                    emit(json!({"kind": "usage", "used": 78_000, "size": 100_000}));
                    Ok(json!({
                        "intent": "reply",
                        "title": "重建完成",
                        "message": "已完成本轮协调员回复",
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
                Step::MainNative { thread } => {
                    assert!(
                        matches!(session, AgentSession::New),
                        "rebuilt/fresh native turn must open a new thread"
                    );
                    native_prompts
                        .lock()
                        .unwrap()
                        .push(invocation.prompt.to_owned());
                    emit(json!({"kind": "thread", "thread": thread}));
                    emit(json!({"kind": "usage", "used": 78_000, "size": 100_000}));
                    Ok("已完成本轮原生回复".into())
                }
            }
        }));
    }

    let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    let now_ms = crate::state::now();
    let expired_at = now_ms - session::HOT_CAPSULE_CACHE_TTL_MS - 5_000;
    let warm_at = now_ms - 10_000;

    let (cold_c_m1, cold_c_m2) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;

        // 1. Expired (> 5min) Coordinator thread at 78% (< 92%).
        let t_cold_c = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_cold_ttl',?,'冷缓存协调员重建','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('coord_cold_ttl','user','COLD_COORD_TAIL_MSG_1')",
            [],
        )?;
        let m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('coord_cold_ttl','lead','COLD_COORD_TAIL_REPLY_2')",
            [],
        )?;
        let m2 = db.last_insert_rowid();
        capsule::record_observation(
            db,
            "coord_cold_ttl",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::Decision,
                priority: capsule::ObservationPriority::High,
                source_type: capsule::ObservationSourceType::Message,
                source_ref: Some(format!("msg:{m1}:discussion")),
                content: "COLD_COORD_OBSERVED_CONSENSUS".into(),
            },
        )?;
        let snap_cold = json!({
            "session": {}, "tasks": {}, "target": null,
            "messages": { m1.to_string(): 21, m2.to_string(): 23 },
            "verification": {},
            "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "discussion": "",
            "handoff": ""
        });
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('coord_cold_ttl','codex',NULL,?1,?2,?3,?4,1)",
            params![t_cold_c, PROTOCOL_VERSION, m2, snap_cold.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('coord_cold_ttl','codex',?1,?2)",
            params![
                t_cold_c,
                json!({"used": 78_000, "size": 100_000, "updatedAt": expired_at}).to_string()
            ],
        )?;

        // 2. Expired (> 5min) NativeDirect thread at 78% (< 92%).
        let t_cold_n = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
             VALUES('nat_cold_ttl',?,'冷缓存原生重建','main','',?2,?2)",
            params![&root, &agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('nat_cold_ttl','user','COLD_NATIVE_HISTORY_Q')",
            [],
        )?;
        let nm1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('nat_cold_ttl','assistant','COLD_NATIVE_HISTORY_A')",
            [],
        )?;
        let nm2 = db.last_insert_rowid();
        capsule::record_observation(
            db,
            "nat_cold_ttl",
            &capsule::RecordObservationInput {
                kind: capsule::ObservationKind::Constraint,
                priority: capsule::ObservationPriority::High,
                source_type: capsule::ObservationSourceType::Manual,
                source_ref: Some("manual:nat-cold".into()),
                content: "COLD_NATIVE_CONSTRAINT".into(),
            },
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('nat_cold_ttl','antigravity',NULL,?1,?2,?3,'{}',1)",
            params![t_cold_n, session::NATIVE_DIRECT_PROTOCOL_VERSION, nm2],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('nat_cold_ttl','antigravity',?1,?2)",
            params![
                t_cold_n,
                json!({"used": 78_000, "size": 100_000, "updatedAt": expired_at}).to_string()
            ],
        )?;
        let _ = nm1;

        // 3. Warm (<= 5min) Coordinator thread at 78% still uses LLM PrefixedHandoff extraction.
        let t_warm_c = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_warm_ttl',?,'温缓存协调员重建','draft',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('coord_warm_ttl','user','WARM_COORD_MSG')",
            [],
        )?;
        let wm1 = db.last_insert_rowid();
        let snap_warm = json!({
            "session": {}, "tasks": {}, "target": null,
            "messages": { wm1.to_string(): 14 },
            "verification": {},
            "board": {"latestPostId": 0, "contracts": {}, "blockers": {}, "posts": {}, "sleeping": {}},
            "repoMemory": {"items": {}, "totalMatching": 0, "omittedCount": 0},
            "discussion": "",
            "handoff": ""
        });
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('coord_warm_ttl','codex',NULL,?1,?2,?3,?4,1)",
            params![t_warm_c, PROTOCOL_VERSION, wm1, snap_warm.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('coord_warm_ttl','codex',?1,?2)",
            params![
                t_warm_c,
                json!({"used": 78_000, "size": 100_000, "updatedAt": warm_at}).to_string()
            ],
        )?;

        Ok((m1, m2))
    })?;

    // Case 1: Expired Coordinator thread skips LLM extraction (1 call total), synthesizes Deterministic capsule,
    //         keeps watermarks at 0 so tail messages survive, and writes fresh updatedAt to coordinator_usage.
    let rebuilt_cold_c = uuid::Uuid::new_v4().to_string();
    steps.lock().unwrap().push_back(Step::MainCoord {
        thread: rebuilt_cold_c.clone(),
    });
    let before_commit_ms = crate::state::now();
    run_scripted_turn(
        &st,
        &root,
        "coord_cold_ttl",
        "tok-cct",
        "隔了十分钟继续推进",
    )?;
    assert!(steps.lock().unwrap().is_empty());
    {
        let payloads = coord_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["sessionCapsule"]["source"], "deterministic");
        let msg_ids: Vec<i64> = payloads[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_i64())
            .collect();
        assert!(msg_ids.contains(&cold_c_m1));
        assert!(msg_ids.contains(&cold_c_m2));
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "coord_cold_ttl")?.context("missing cold coord cap")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        assert_eq!(cap.watermarks, capsule::CapsuleWatermarks::default());
        assert!(
            cap.capsule
                .decisions
                .iter()
                .any(|d| d.contains("COLD_COORD_OBSERVED_CONSENSUS"))
        );
        assert!(capsule::load_active_observations(db, "coord_cold_ttl")?.is_empty());
        let saved_usage = storage::load_usage(db, "coord_cold_ttl", "codex", &rebuilt_cold_c)?
            .context("missing saved coord usage")?;
        let updated_at = saved_usage["updatedAt"]
            .as_i64()
            .context("missing updatedAt in coordinator_usage")?;
        assert!(updated_at >= before_commit_ms);
        let lead = crate::SessionRef::Repository("coord_cold_ttl")
            .read_agents(db)?
            .lead;
        let (loaded, _) = Session::load(db, "coord_cold_ttl", i64::MAX, &lead)?;
        assert_eq!(loaded.updated_at, Some(updated_at));
        Ok(())
    })?;

    // Case 2: Expired NativeDirect thread also skips LLM extraction (1 call total), synthesizes Deterministic capsule,
    //         retains history messages, and persists fresh updatedAt.
    let rebuilt_cold_n = uuid::Uuid::new_v4().to_string();
    steps.lock().unwrap().push_back(Step::MainNative {
        thread: rebuilt_cold_n.clone(),
    });
    run_scripted_turn(&st, &root, "nat_cold_ttl", "tok-nct", "隔了十分钟原生续问")?;
    assert!(steps.lock().unwrap().is_empty());
    {
        let prompts = native_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("COLD_NATIVE_CONSTRAINT"));
        assert!(prompts[0].contains("COLD_NATIVE_HISTORY_Q"));
        assert!(prompts[0].contains("COLD_NATIVE_HISTORY_A"));
    }
    st.read(|db| {
        let cap = capsule::load_capsule(db, "nat_cold_ttl")?.context("missing cold nat cap")?;
        assert_eq!(cap.source, capsule::CapsuleSource::Deterministic);
        assert_eq!(cap.watermarks, capsule::CapsuleWatermarks::default());
        let saved_usage = storage::load_usage(db, "nat_cold_ttl", "antigravity", &rebuilt_cold_n)?
            .context("missing saved nat usage")?;
        let updated_at = saved_usage["updatedAt"]
            .as_i64()
            .context("missing updatedAt in native usage")?;
        assert!(updated_at >= before_commit_ms);
        let lead = crate::SessionRef::Repository("nat_cold_ttl")
            .read_agents(db)?
            .lead;
        let loaded = Session::load_native(db, "nat_cold_ttl", i64::MAX, &lead)?;
        assert_eq!(loaded.updated_at, Some(updated_at));
        Ok(())
    })?;

    // Case 3: Warm Coordinator thread (updatedAt within 5min TTL) still executes 2-step PrefixedHandoff extraction.
    let rebuilt_warm_c = uuid::Uuid::new_v4().to_string();
    steps
        .lock()
        .unwrap()
        .push_back(Step::HotCapsule("WARM_HOT_EXTRACTED_DECISION".into()));
    steps.lock().unwrap().push_back(Step::MainCoord {
        thread: rebuilt_warm_c,
    });
    run_scripted_turn(
        &st,
        &root,
        "coord_warm_ttl",
        "tok-cwt",
        "五分钟内热缓存重建",
    )?;
    assert!(steps.lock().unwrap().is_empty());
    st.read(|db| {
        let cap = capsule::load_capsule(db, "coord_warm_ttl")?.context("missing warm coord cap")?;
        assert_eq!(cap.source, capsule::CapsuleSource::PrefixedHandoff);
        assert!(
            cap.capsule
                .decisions
                .iter()
                .any(|d| d.contains("WARM_HOT_EXTRACTED_DECISION"))
        );
        Ok(())
    })
}
