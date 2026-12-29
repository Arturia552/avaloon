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
                json!({"used": 76_000, "size": 100_000, "provider":"codex", "thread":hot_thread,
                    "turnId":"decision", "sampledAt":crate::state::now(),
                    "source":"estimated", "origin":"thread_token_usage"}).to_string()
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
