use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tools_roundtrip_permissions_three_workspaces_and_hooks() -> Result<()> {
    struct CaptureHook(Mutex<Vec<BoardEvent>>);
    impl BoardEventHook for CaptureHook {
        fn on_board_event(&self, _st: &Arc<State>, event: BoardEvent) {
            self.0.lock().expect("hook lock").push(event);
        }
    }

    let (_dir, st) = setup_board_state()?;
    let hook = Arc::new(CaptureHook(Mutex::default()));
    st.set_board_event_hook(hook.clone());

    let (coord_ep, _coord_guard) =
        st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (ro_ep, _ro_guard) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-ro",
        "audit",
        "att-ro",
        TaskWorkspace::Readonly,
    ))?;
    let (direct_ep, _direct_guard) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-direct",
        "patch",
        "att-direct",
        TaskWorkspace::Direct,
    ))?;
    let (wt_ep, _wt_guard) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _obs_guard) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // All tokens share the single loopback server address.
    assert_eq!(coord_ep.url(), ro_ep.url());
    assert_eq!(ro_ep.url(), direct_ep.url());
    assert_eq!(direct_ep.url(), wt_ep.url());

    // tools/list reflects role capabilities.
    let (_, coord_tools) = mcp_post(
        &coord_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await?;
    let coord_names: Vec<&str> = coord_tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        coord_names,
        vec![
            "board_read",
            "board_post",
            "memory_read",
            "memory_propose",
            "context_search",
            "context_read",
            "canvas_list",
            "canvas_read",
            "canvas_upsert",
            "canvas_patch"
        ]
    );

    let (_, obs_tools) = mcp_post(
        &obs_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await?;
    let obs_names: Vec<&str> = obs_tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        obs_names,
        vec![
            "board_read",
            "memory_read",
            "context_search",
            "context_read",
            "canvas_list",
            "canvas_read"
        ]
    );

    for worker_ep in [&ro_ep, &direct_ep, &wt_ep] {
        let (_, worker_tools) = mcp_post(
            worker_ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await?;
        let names: Vec<&str> = worker_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "board_read",
                "board_post",
                "board_sleep",
                "memory_read",
                "memory_propose",
                "context_search",
                "context_read",
                "canvas_list",
                "canvas_read",
                "canvas_upsert",
                "canvas_patch"
            ]
        );
    }

    // Coordinator posts a pinned decision; cannot call board_sleep.
    let (_, post_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "decision",
                    "body": "API v2 frozen",
                    "mentions": ["@audit", "impl"],
                    "pinned": true
                }
            }
        }),
    )
    .await?;
    assert_eq!(post_res["result"]["isError"], false);
    let p1_id = post_res["result"]["structuredContent"]["post"]["id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        post_res["result"]["structuredContent"]["post"]["authorKey"],
        "coordinator"
    );
    assert_eq!(
        post_res["result"]["structuredContent"]["post"]["pinned"],
        true
    );

    let (_, coord_sleep_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "board_sleep",
                "arguments": { "reason": "not allowed" }
            }
        }),
    )
    .await?;
    assert_eq!(coord_sleep_res["result"]["isError"], true);

    // Observer can read (without advancing cursor) but cannot post or sleep.
    let (_, obs_read) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(obs_read["result"]["isError"], false);
    assert_eq!(
        obs_read["result"]["structuredContent"]["posts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (_, obs_advance) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": { "advanceCursor": true } }
        }),
    )
    .await?;
    assert_eq!(obs_advance["result"]["isError"], true);

    let (_, obs_post) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": { "kind": "status", "body": "denied" }
            }
        }),
    )
    .await?;
    assert_eq!(obs_post["result"]["isError"], true);

    // Workers across all three workspace tiers cannot pin, post decision, or spoof identity fields.
    for (ep, expected_key, expected_attempt) in [
        (&ro_ep, "audit", "att-ro"),
        (&direct_ep, "patch", "att-direct"),
        (&wt_ep, "impl", "att-wt"),
    ] {
        let (_, deny_pin) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": { "kind": "status", "body": "try pin", "pinned": true }
                }
            }),
        )
        .await?;
        assert_eq!(deny_pin["result"]["isError"], true);

        let (_, deny_decision) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": { "kind": "decision", "body": "try decision" }
                }
            }),
        )
        .await?;
        assert_eq!(deny_decision["result"]["isError"], true);

        let (_, deny_spoof) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": { "kind": "status", "body": "spoof", "authorKey": "coordinator" }
                }
            }),
        )
        .await?;
        assert_eq!(deny_spoof["result"]["isError"], true);

        // Legitimate worker post binds identity from token.
        let (_, ok_post) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {
                        "kind": "handoff",
                        "body": format!("handoff from {expected_key}"),
                        "replyTo": p1_id
                    }
                }
            }),
        )
        .await?;
        assert_eq!(ok_post["result"]["isError"], false);
        assert_eq!(
            ok_post["result"]["structuredContent"]["post"]["authorKey"],
            expected_key
        );
        assert_eq!(
            ok_post["result"]["structuredContent"]["post"]["authorAttempt"],
            expected_attempt
        );
    }

    // Worktree worker reads incrementally (advances cursor) and calls board_sleep.
    let (_, wt_read) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(wt_read["result"]["isError"], false);
    let latest_id = wt_read["result"]["structuredContent"]["latestPostId"]
        .as_i64()
        .unwrap();
    assert_eq!(
        wt_read["result"]["structuredContent"]["cursorPostId"],
        json!(latest_id)
    );

    // Sleep with stale watermark (0) aborts with missed posts.
    let (_, abort_sleep) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "board_sleep",
                "arguments": {
                    "afterPostId": 0,
                    "reason": "waiting for contract",
                    "waitFor": ["coordinator"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(abort_sleep["result"]["isError"], false);
    assert_eq!(
        abort_sleep["result"]["structuredContent"]["status"],
        "abortedNewPosts"
    );

    // Sleep using current cursor succeeds.
    let (_, ok_sleep) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {
                "name": "board_sleep",
                "arguments": {
                    "reason": "waiting for audit reply",
                    "waitFor": ["audit"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(ok_sleep["result"]["isError"], false);
    assert_eq!(ok_sleep["result"]["structuredContent"]["status"], "sleeping");
    assert_eq!(
        ok_sleep["result"]["structuredContent"]["cursor"]["sleepAfterPostId"],
        json!(latest_id)
    );

    // Verify post & sleep events reached the mounted BoardEventHook.
    let events = hook.0.lock().expect("hook lock").clone();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BoardEvent::PostCreated { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BoardEvent::SleepIntentAborted { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BoardEvent::SleepIntentRecorded { .. }))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_orchestrator_scopes_writes_and_advances_coordinator_cursor() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (p1_id, p2_id, mem_id) = st.write_silent(|db| {
        let p1 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "Coordinator contract #1".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &BoardCircuitLimits::default(),
        )?;
        let p2 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("t-wt".into()),
                author_key: "impl".into(),
                author_attempt: Some("att-wt".into()),
                kind: BoardPostKind::Handoff,
                body: "Worker handoff #2".into(),
                mentions: vec!["coordinator".into()],
                reply_to: Some(p1.id),
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        let mem = memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Architecture,
                title: "Coordinator memory".into(),
                body: "Accessible through memory_read and context_search".into(),
                tags: vec!["coord".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s1".into()),
                source_post_id: Some(p1.id),
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::Coordinator),
                author_key: Some("coordinator".into()),
            },
        )?;
        Ok((p1.id, p2.id, mem.id))
    })?;

    let (coord_ep, _guard) =
        st.register_board_token(BoardTokenSpec::orchestrator("/repo", "s1").with_rev(3))?;
    let (obs_ep, _g_obs) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    let (status, init_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18" }
        }),
    )
    .await?;
    assert_eq!(status, 200);
    let instructions = init_res["result"]["instructions"].as_str().unwrap();
    assert!(instructions.contains("memory_propose"));
    assert!(instructions.contains("canvas_upsert"));
    assert!(instructions.contains("Decision.boardPosts"));

    let (_, tools_res) = mcp_post(
        &coord_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await?;
    let tools = tools_res["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(
        names,
        vec![
            "board_read",
            "memory_read",
            "memory_propose",
            "context_search",
            "context_read",
            "canvas_list",
            "canvas_read",
            "canvas_upsert",
            "canvas_patch"
        ]
    );
    assert!(
        tools[0]["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .contains_key("advanceCursor"),
        "orchestrator must retain advanceCursor in board_read schema"
    );
    let canvas_read_schema = &tools
        .iter()
        .find(|t| t["name"] == "canvas_read")
        .expect("canvas_read tool")["inputSchema"];
    assert_eq!(
        canvas_read_schema["properties"]["actions"]["maxItems"],
        json!(crate::repo::canvas::MAX_RENDER_ACTIONS)
    );
    let canvas_read_validator = jsonschema::validator_for(canvas_read_schema)?;
    assert!(canvas_read_validator.is_valid(&json!({
        "slug": "plan",
        "view": "render",
        "actions": [
            { "type": "click", "ref": "e1" },
            { "type": "fill", "selector": "input", "nth": 0, "value": "hi" },
            { "type": "press", "key": "Enter" },
            { "type": "scroll", "deltaY": 200 },
            { "type": "wait", "ms": 100 }
        ]
    })));
    assert!(!canvas_read_validator.is_valid(&json!({
        "slug": "plan",
        "view": "render",
        "actions": [{ "type": "click", "ref": "e1", "extra": true }]
    })));

    let (_, obs_tools_res) = mcp_post(
        &obs_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
    )
    .await?;
    assert!(
        !obs_tools_res["result"]["tools"][0]["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .contains_key("advanceCursor"),
        "observer must not expose advanceCursor"
    );

    for (id, name, args) in [
        (
            10,
            "board_post",
            json!({"kind": "decision", "body": "illegal write", "pinned": true}),
        ),
        (
            11,
            "board_post",
            json!({"kind": "notice", "body": "illegal notice"}),
        ),
        (
            12,
            "board_sleep",
            json!({"reason": "illegal sleep", "afterPostId": p2_id}),
        ),
    ] {
        let (_, denied) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": args }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true, "tool={name} must fail");
    }

    let (_, proposed) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {"kind": "decision", "title": "Board protocol", "body": "Use Decision.boardPosts."}
            }
        }),
    )
    .await?;
    assert_eq!(proposed["result"]["isError"], false, "{proposed}");
    let proposal = &proposed["result"]["structuredContent"]["memory"];
    assert_eq!(proposal["status"], "proposed");
    assert_eq!(proposal["authorKind"], "coordinator");
    assert_eq!(proposal["sourceSessionId"], "s1");

    let (_, saved) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "canvas_upsert",
                "arguments": {"slug": "plan", "kind": "markdown", "title": "Plan", "content": "# Plan"}
            }
        }),
    )
    .await?;
    assert_eq!(saved["result"]["isError"], false, "{saved}");
    let canvas = &saved["result"]["structuredContent"];
    assert_eq!(canvas["versions"][0]["authorKind"], "coordinator");
    assert_eq!(canvas["versions"][0]["authorKey"], "coordinator");
    assert_eq!(canvas["version"], 1);
    assert_eq!(canvas["writeCount"], 1);
    assert_eq!(canvas["maxWritesPerTurn"], 6);

    let (_, bad_view_actions) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 15,
            "method": "tools/call",
            "params": {
                "name": "canvas_read",
                "arguments": {
                    "slug": "plan",
                    "actions": [{ "type": "click", "ref": "e1" }]
                }
            }
        }),
    )
    .await?;
    assert_eq!(bad_view_actions["result"]["isError"], true);

    let (_, invalid_action_step) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 16,
            "method": "tools/call",
            "params": {
                "name": "canvas_read",
                "arguments": {
                    "slug": "plan",
                    "view": "render",
                    "actions": [{ "type": "click" }]
                }
            }
        }),
    )
    .await?;
    assert_eq!(invalid_action_step["result"]["isError"], true);

    let (_, unsupported_actions_read) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 17,
            "method": "tools/call",
            "params": {
                "name": "canvas_read",
                "arguments": {
                    "slug": "plan",
                    "view": "render",
                    "actions": [{ "type": "click", "ref": "e1" }]
                }
            }
        }),
    )
    .await?;
    assert_eq!(
        unsupported_actions_read["result"]["isError"], false,
        "{unsupported_actions_read}"
    );
    assert_eq!(
        unsupported_actions_read["result"]["structuredContent"]["render"]["status"],
        "unsupported"
    );
    assert_eq!(
        unsupported_actions_read["result"]["structuredContent"]["render"]["imageAttached"],
        false
    );

    let (post_count, pending_mem_count) = st.read_snapshot(|db| {
        Ok((
            board::list_all_posts(db, "s1")?.len(),
            memory::pending_proposal_count(db, "/repo")?,
        ))
    })?;
    assert_eq!(post_count, 2);
    assert_eq!(pending_mem_count, 1);

    let (_, mem_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": { "name": "memory_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(mem_res["result"]["isError"], false);
    assert_eq!(mem_res["result"]["structuredContent"]["count"], 1);

    let (_, search_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": { "query": "Worker handoff #2", "sources": ["board"] }
            }
        }),
    )
    .await?;
    assert_eq!(search_res["result"]["isError"], false);
    assert_eq!(
        search_res["result"]["structuredContent"]["hits"][0]["id"],
        p2_id.to_string()
    );

    let (_, ctx_read_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": { "source": "memory", "id": mem_id }
            }
        }),
    )
    .await?;
    assert_eq!(ctx_read_res["result"]["isError"], false);

    // Incremental board_read advances COORDINATOR_CURSOR_ID monotonically.
    let (_, read1) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(read1["result"]["isError"], false);
    let posts1 = read1["result"]["structuredContent"]["posts"]
        .as_array()
        .unwrap();
    assert_eq!(posts1.len(), 2);
    assert_eq!(posts1[0]["id"], p1_id);
    assert_eq!(posts1[1]["id"], p2_id);
    assert_eq!(
        read1["result"]["structuredContent"]["cursorPostId"],
        json!(p2_id)
    );
    let db_cursor = st.read_snapshot(|db| board::cursor(db, "s1", COORDINATOR_CURSOR_ID))?;
    assert_eq!(
        db_cursor.as_ref().map(|c| c.last_read_post_id),
        Some(p2_id)
    );

    // Publish a 3rd post; filtered or advanceCursor=false reads do not advance COORDINATOR_CURSOR_ID.
    let p3_id = st.write_silent(|db| {
        Ok(board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("t-ro".into()),
                author_key: "audit".into(),
                author_attempt: Some("att-ro".into()),
                kind: BoardPostKind::Status,
                body: "Audit follow-up #3".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?
        .id)
    })?;

    let (_, peek_read) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": { "advanceCursor": false } }
        }),
    )
    .await?;
    assert_eq!(peek_read["result"]["isError"], false);
    assert_eq!(
        peek_read["result"]["structuredContent"]["posts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        peek_read["result"]["structuredContent"]["cursorPostId"],
        json!(p2_id)
    );

    // Subsequent default incremental read returns post #3 and advances COORDINATOR_CURSOR_ID to p3_id.
    let (_, read2) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 32,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(read2["result"]["isError"], false);
    let posts2 = read2["result"]["structuredContent"]["posts"]
        .as_array()
        .unwrap();
    assert_eq!(posts2.len(), 1);
    assert_eq!(posts2[0]["id"], p3_id);
    assert_eq!(
        read2["result"]["structuredContent"]["cursorPostId"],
        json!(p3_id)
    );
    let db_cursor_after =
        st.read_snapshot(|db| board::cursor(db, "s1", COORDINATOR_CURSOR_ID))?;
    assert_eq!(
        db_cursor_after.as_ref().map(|c| c.last_read_post_id),
        Some(p3_id)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_board_read_max_body_chars_head_tail_truncation_and_internal_read_posts_compat()
-> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let short_body = "短帖正文：保持原样不截断";
    let head_marker = "HEAD_头🚀_START_";
    let tail_marker = "_END_尾🎯_TAIL";
    let long_body = format!("{head_marker}{}{tail_marker}", "中".repeat(3_200));
    let long_full_chars = long_body.chars().count();
    assert!(long_full_chars > DEFAULT_READ_MAX_BODY_CHARS);

    let (short_id, long_id) = st.write_silent(|db| {
        let p_short = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: short_body.into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        let p_long = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("t-wt".into()),
                author_key: "impl".into(),
                author_attempt: Some("att-wt".into()),
                kind: BoardPostKind::Handoff,
                body: long_body.clone(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        Ok((p_short.id, p_long.id))
    })?;

    let (obs_ep, _g_obs) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // Validate board_read inputSchema for maxBodyChars (1..=MAX_POST_BODY_CHARS).
    let (_, list_res) = mcp_post(
        &obs_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await?;
    let read_schema = &list_res["result"]["tools"][0]["inputSchema"];
    let validator = jsonschema::validator_for(read_schema)?;
    assert!(validator.is_valid(&json!({ "maxBodyChars": 1 })));
    assert!(validator.is_valid(&json!({ "maxBodyChars": DEFAULT_READ_MAX_BODY_CHARS })));
    assert!(validator.is_valid(&json!({ "maxBodyChars": MAX_POST_BODY_CHARS })));
    assert!(!validator.is_valid(&json!({ "maxBodyChars": 0 })));
    assert!(!validator.is_valid(&json!({ "maxBodyChars": MAX_POST_BODY_CHARS + 1 })));

    for bad_max in [json!(0), json!(-1), json!(MAX_POST_BODY_CHARS + 1)] {
        let (_, bad_res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "board_read",
                    "arguments": { "maxBodyChars": bad_max }
                }
            }),
        )
        .await?;
        assert_eq!(
            bad_res["result"]["isError"], true,
            "maxBodyChars={bad_max} must fail"
        );
    }

    // Default board_read (maxBodyChars = 2000): short post untouched, long post head-tail truncated.
    let (_, default_res) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(default_res["result"]["isError"], false, "{default_res}");
    let posts = default_res["result"]["structuredContent"]["posts"]
        .as_array()
        .unwrap();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0]["id"], short_id);
    assert_eq!(posts[0]["body"], short_body);
    assert!(posts[0].get("truncated").is_none());
    assert!(posts[0].get("fullBodyChars").is_none());

    assert_eq!(posts[1]["id"], long_id);
    assert_eq!(posts[1]["truncated"], json!(true));
    assert_eq!(posts[1]["fullBodyChars"], json!(long_full_chars));
    let truncated_body = posts[1]["body"].as_str().unwrap();
    assert_eq!(truncated_body.chars().count(), DEFAULT_READ_MAX_BODY_CHARS);
    assert!(truncated_body.starts_with(head_marker));
    assert!(truncated_body.ends_with(tail_marker));

    // Text block payload mirrors structuredContent verbatim.
    let text_payload: Value =
        serde_json::from_str(default_res["result"]["content"][0]["text"].as_str().unwrap())?;
    assert_eq!(text_payload["posts"][1]["truncated"], json!(true));
    assert_eq!(
        text_payload["posts"][1]["fullBodyChars"],
        json!(long_full_chars)
    );

    // Small custom maxBodyChars values preserve UTF-8 safety across multi-byte CJK & emoji boundaries.
    for custom_cap in [1usize, 5, 80] {
        let (_, custom_res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10 + custom_cap,
                "method": "tools/call",
                "params": {
                    "name": "board_read",
                    "arguments": { "maxBodyChars": custom_cap }
                }
            }),
        )
        .await?;
        assert_eq!(custom_res["result"]["isError"], false);
        let p_long = &custom_res["result"]["structuredContent"]["posts"][1];
        assert_eq!(p_long["truncated"], json!(true));
        assert_eq!(p_long["fullBodyChars"], json!(long_full_chars));
        let body = p_long["body"].as_str().unwrap();
        assert_eq!(body.chars().count(), custom_cap);
        if custom_cap >= 80 {
            assert!(body.starts_with(head_marker));
            assert!(body.ends_with(tail_marker));
        }
    }

    // Explicit maxBodyChars = MAX_POST_BODY_CHARS returns the full untruncated post via MCP.
    let (_, full_mcp_res) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "board_read",
                "arguments": { "maxBodyChars": MAX_POST_BODY_CHARS }
            }
        }),
    )
    .await?;
    assert_eq!(full_mcp_res["result"]["isError"], false);
    let full_mcp_long = &full_mcp_res["result"]["structuredContent"]["posts"][1];
    assert_eq!(full_mcp_long["body"], long_body);
    assert!(full_mcp_long.get("truncated").is_none());
    assert!(full_mcp_long.get("fullBodyChars").is_none());

    // Internal non-MCP board::read_posts remains completely untruncated by default.
    let internal = st.read_snapshot(|db| board::read_posts(db, "s1", &BoardReadQuery::default()))?;
    assert_eq!(internal.posts.len(), 2);
    assert_eq!(internal.posts[1].body, long_body);
    Ok(())
}
