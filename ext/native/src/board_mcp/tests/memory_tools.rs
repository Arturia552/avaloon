use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn mcp_memory_read_and_propose_permissions_dedup_and_pending_cap() -> Result<()> {
    let (_dir, st) = setup_board_state()?;

    let (active_arch_id, other_repo_mem_id, s1_post_id, s2_post_id) = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', '/repo', 'second session', 'running', 1, 'main', 'base1')",
            [],
        )?;

        let p1 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "schema contract".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        let p2 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s2".into(),
                rev: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "other session post".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;

        let m_active_pin = memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Architecture,
                title: "Thin facade modules".into(),
                body: "Split large modules into thin facades.".into(),
                tags: vec!["rust".into(), "layout".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Pitfall,
                title: "Avoid top-level path arg".into(),
                body: "ACP forbids top-level path/file_path keys.".into(),
                tags: vec!["acp".into()],
                pinned: false,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Convention,
                title: "Archived note".into(),
                body: "Old rule no longer active.".into(),
                tags: vec!["legacy".into()],
                pinned: false,
                status: Some(RepoMemoryStatus::Archived),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        let other_mem = memory::create(
            db,
            "/other-repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Decision,
                title: "Other repo secret".into(),
                body: "Must never leak to /repo.".into(),
                tags: vec!["other".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        Ok((m_active_pin.id, other_mem.id, p1.id, p2.id))
    })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (ro_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-ro",
        "audit",
        "att-ro",
        TaskWorkspace::Readonly,
    ))?;
    let (direct_ep, _g3) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-direct",
        "patch",
        "att-direct",
        TaskWorkspace::Direct,
    ))?;
    let (wt_ep, _g4) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g5) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // All principals can call memory_read; default returns active /repo memories only.
    for ep in [&coord_ep, &ro_ep, &direct_ep, &wt_ep, &obs_ep] {
        let (_, res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "memory_read", "arguments": {} }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false);
        assert_eq!(res["result"]["structuredContent"]["count"], 2);
        assert_eq!(res["result"]["structuredContent"]["pendingProposalCount"], 0);
        let mems = res["result"]["structuredContent"]["memories"]
            .as_array()
            .unwrap();
        assert!(mems.iter().all(|m| m["root"] == "/repo"));
        assert!(mems.iter().all(|m| m["status"] == "active"));
    }

    // Filters on memory_read work and unknown root parameter is rejected.
    let (_, filtered) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "memory_read",
                "arguments": {
                    "kinds": ["pitfall"],
                    "tag": "#ACP",
                    "search": "forbids"
                }
            }
        }),
    )
    .await?;
    assert_eq!(filtered["result"]["isError"], false);
    assert_eq!(filtered["result"]["structuredContent"]["count"], 1);
    assert_eq!(
        filtered["result"]["structuredContent"]["memories"][0]["title"],
        "Avoid top-level path arg"
    );

    let (_, pinned_only) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "memory_read",
                "arguments": { "pinnedOnly": true }
            }
        }),
    )
    .await?;
    assert_eq!(pinned_only["result"]["structuredContent"]["count"], 1);
    assert_eq!(
        pinned_only["result"]["structuredContent"]["memories"][0]["id"],
        active_arch_id
    );

    let (_, bad_root_arg) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "memory_read",
                "arguments": { "root": "/other-repo" }
            }
        }),
    )
    .await?;
    assert_eq!(bad_root_arg["result"]["isError"], true);

    // Observer remains denied memory_propose.
    let (_, denied) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "convention",
                    "title": "Unauthorized proposal",
                    "body": "Observers cannot propose memories."
                }
            }
        }),
    )
    .await?;
    assert_eq!(denied["result"]["isError"], true);
    assert_eq!(
        st.read_snapshot(|db| memory::pending_proposal_count(db, "/repo"))?,
        0
    );

    // Coordinator proposes a memory with sourcePostId & supersedesId; sequence increments.
    let seq_before: i64 =
        st.read_snapshot(|db| Ok(db.query_row("SELECT n FROM sequence", [], |r| r.get(0))?))?;
    let (_, proposed) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "contract",
                    "title": "Board MCP tool names",
                    "body": "Keep BOARD_MCP_TOOL_NAMES synced with ACP whitelist.",
                    "tags": ["#MCP", "acp"],
                    "sourcePostId": s1_post_id,
                    "supersedesId": active_arch_id
                }
            }
        }),
    )
    .await?;
    assert_eq!(proposed["result"]["isError"], false, "{proposed}");
    let prop_mem = &proposed["result"]["structuredContent"]["memory"];
    let prop_id = prop_mem["id"].as_str().unwrap().to_owned();
    assert_eq!(prop_mem["status"], "proposed");
    assert_eq!(prop_mem["pinned"], false);
    assert_eq!(prop_mem["authorKind"], "coordinator");
    assert_eq!(prop_mem["authorKey"], "coordinator");
    assert_eq!(prop_mem["sourceSessionId"], "s1");
    assert_eq!(prop_mem["sourcePostId"], s1_post_id);
    assert_eq!(prop_mem["supersedesId"], active_arch_id);
    assert_eq!(prop_mem["tags"], json!(["mcp", "acp"]));
    assert_eq!(
        proposed["result"]["structuredContent"]["pendingProposalCount"],
        1
    );
    assert_eq!(
        proposed["result"]["structuredContent"]["maxPendingProposals"],
        MAX_PENDING_PROPOSALS_PER_REPO
    );
    let seq_after: i64 =
        st.read_snapshot(|db| Ok(db.query_row("SELECT n FROM sequence", [], |r| r.get(0))?))?;
    assert!(seq_after > seq_before, "memory_propose must notify state");

    // memory_read with includeProposed=true surfaces the proposed entry; default hides it.
    let (_, with_proposed) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": { "name": "memory_read", "arguments": { "includeProposed": true } }
        }),
    )
    .await?;
    assert_eq!(with_proposed["result"]["structuredContent"]["count"], 3);
    assert_eq!(
        with_proposed["result"]["structuredContent"]["pendingProposalCount"],
        1
    );

    // Identical pending proposal (case-insensitive title) deduplicates idempotently.
    let (_, deduped) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "contract",
                    "title": "board mcp tool names",
                    "body": "Keep BOARD_MCP_TOOL_NAMES synced with ACP whitelist."
                }
            }
        }),
    )
    .await?;
    assert_eq!(deduped["result"]["isError"], false);
    assert_eq!(
        deduped["result"]["structuredContent"]["memory"]["id"],
        prop_id
    );
    assert_eq!(
        deduped["result"]["structuredContent"]["pendingProposalCount"],
        1
    );

    // Cross-session sourcePostId, cross-repo supersedesId, and spoofed fields are rejected.
    for bad_args in [
        json!({
            "kind": "contract",
            "title": "cross session post",
            "body": "bad ref",
            "sourcePostId": s2_post_id
        }),
        json!({
            "kind": "contract",
            "title": "cross repo supersedes",
            "body": "bad ref",
            "supersedesId": other_repo_mem_id
        }),
        json!({
            "kind": "contract",
            "title": "spoof status",
            "body": "bad field",
            "status": "active"
        }),
        json!({
            "kind": "contract",
            "title": "spoof pinned",
            "body": "bad field",
            "pinned": true
        }),
    ] {
        let (_, denied) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 23,
                "method": "tools/call",
                "params": { "name": "memory_propose", "arguments": bad_args }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true, "args={bad_args}");
    }

    // Fill up to MAX_PENDING_PROPOSALS_PER_REPO and verify cap enforcement.
    st.write_silent(|db| {
        for idx in 1..MAX_PENDING_PROPOSALS_PER_REPO {
            memory::propose_memory(
                db,
                "/repo",
                &memory::ProposeRepoMemoryInput {
                    kind: RepoMemoryKind::Workflow,
                    title: format!("Pending item {idx}"),
                    body: format!("Proposal body {idx}"),
                    tags: Vec::new(),
                    source_session_id: Some("s1".into()),
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: BoardAuthorKind::Coordinator,
                    author_key: "coordinator".into(),
                },
            )?;
        }
        Ok(())
    })?;

    // Distinct 65th proposal fails against pending cap.
    let (_, capped) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 24,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "workflow",
                    "title": "Overflow proposal",
                    "body": "Must be blocked by pending cap."
                }
            }
        }),
    )
    .await?;
    assert_eq!(capped["result"]["isError"], true);
    assert!(
        capped["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("上限")
    );

    // Re-submitting an identical pending proposal still deduplicates cleanly even at cap.
    let (_, dedup_at_cap) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 25,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "contract",
                    "title": "Board MCP tool names",
                    "body": "Keep BOARD_MCP_TOOL_NAMES synced with ACP whitelist."
                }
            }
        }),
    )
    .await?;
    assert_eq!(dedup_at_cap["result"]["isError"], false);
    assert_eq!(
        dedup_at_cap["result"]["structuredContent"]["memory"]["id"],
        prop_id
    );

    // Accepting one pending proposal frees a slot for a new proposal.
    st.write_silent(|db| {
        memory::set_status(db, "/repo", &prop_id, RepoMemoryStatus::Active)?;
        Ok(())
    })?;
    let (_, after_free) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 26,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "workflow",
                    "title": "Now fits in cap",
                    "body": "Succeeds once one pending proposal is resolved."
                }
            }
        }),
    )
    .await?;
    assert_eq!(after_free["result"]["isError"], false, "{after_free}");
    assert_eq!(
        after_free["result"]["structuredContent"]["pendingProposalCount"],
        MAX_PENDING_PROPOSALS_PER_REPO
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_worker_memory_propose_author_binding_source_post_check_and_limits() -> Result<()> {
    let default_limits = BoardCircuitLimits::default();
    assert_eq!(default_limits.max_memory_proposals_per_attempt, 2);
    assert_eq!(default_limits.max_memory_proposals_per_task, 4);
    let legacy_limits: BoardCircuitLimits = serde_json::from_value(json!({
        "maxPostsPerTask": 10,
        "maxPostsPerSession": 100,
        "maxWakesPerTask": 5,
        "maxReworkWakesPerTask": 2,
        "maxPingPongRounds": 2
    }))?;
    assert_eq!(legacy_limits.max_memory_proposals_per_attempt, 2);
    assert_eq!(legacy_limits.max_memory_proposals_per_task, 4);

    let (_dir, st) = setup_board_state()?;
    let (s1_post_id, s2_post_id, other_repo_mem_id) = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', '/repo', 'other session', 'running', 1, 'main', 'base1')",
            [],
        )?;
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
                body: "s1 contract".into(),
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
                requirement: "s2".into(),
                rev: Some(1),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "s2 contract".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        let other_mem = memory::create(
            db,
            "/other-repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Decision,
                title: "Other repo memory".into(),
                body: "Isolated to /other-repo".into(),
                tags: Vec::new(),
                pinned: false,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        Ok((p1.id, p2.id, other_mem.id))
    })?;

    let (coord_ep, _g_coord) =
        st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (obs_ep, _g_obs) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "candidate-reviewer"))?;
    let (ro_ep, _g_ro) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-ro",
        "audit",
        "att-ro-1",
        TaskWorkspace::Readonly,
    ))?;
    let (direct_ep, _g_direct) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-direct",
        "patch",
        "att-direct-1",
        TaskWorkspace::Direct,
    ))?;
    let (wt_att1_ep, _g_wt1) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt-1",
        TaskWorkspace::Worktree,
    ))?;

    // Observer still cannot see or call memory_propose.
    let (_, obs_list) = mcp_post(
        &obs_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await?;
    assert!(
        !obs_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "memory_propose")
    );
    let (_, obs_call) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "pitfall",
                    "title": "Observer denied",
                    "body": "Must fail"
                }
            }
        }),
    )
    .await?;
    assert_eq!(obs_call["result"]["isError"], true);

    // Worker initialize instructions and tools/list expose memory_propose across all 3 workspaces.
    for (ep, expected_key) in [
        (&ro_ep, "audit"),
        (&direct_ep, "patch"),
        (&wt_att1_ep, "impl"),
    ] {
        let (_, init_resp) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "initialize",
                "params": {"protocolVersion": "2025-06-18"}
            }),
        )
        .await?;
        assert!(
            init_resp["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("memory read/propose")
        );

        let (_, list_resp) = mcp_post(
            ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}),
        )
        .await?;
        let tool = list_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "memory_propose")
            .expect("worker must see memory_propose");
        assert!(tool.get("_meta").is_none());
        let desc = tool["description"].as_str().unwrap();
        assert!(desc.contains("2 per attempt") && desc.contains("4 per task"));

        // Each workspace tier can propose with its bound worker author identity & valid sourcePostId.
        let (_, prop_resp) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "memory_propose",
                    "arguments": {
                        "kind": "pitfall",
                        "title": format!("Finding from {expected_key}"),
                        "body": format!("Detailed pitfall discovered by {expected_key}"),
                        "tags": [expected_key],
                        "sourcePostId": s1_post_id
                    }
                }
            }),
        )
        .await?;
        assert_eq!(prop_resp["result"]["isError"], false, "{prop_resp}");
        let sc = &prop_resp["result"]["structuredContent"];
        assert_eq!(sc["memory"]["status"], "proposed");
        assert_eq!(sc["memory"]["pinned"], false);
        assert_eq!(sc["memory"]["authorKind"], "worker");
        assert_eq!(sc["memory"]["authorKey"], expected_key);
        assert_eq!(sc["memory"]["sourceSessionId"], "s1");
        assert_eq!(sc["memory"]["sourcePostId"], s1_post_id);
        assert_eq!(sc["attemptProposalCount"], 1);
        assert_eq!(sc["maxProposalsPerAttempt"], 2);
        assert_eq!(sc["taskProposalCount"], 1);
        assert_eq!(sc["maxProposalsPerTask"], 4);
    }

    // Invalid refs (cross-session sourcePostId, cross-repo supersedesId) and spoofed fields are rejected
    // without consuming the worker's attempt/task quota (even when title/body matches an existing proposal).
    for bad_args in [
        json!({
            "kind": "pitfall",
            "title": "Finding from impl",
            "body": "Detailed pitfall discovered by impl",
            "sourcePostId": s2_post_id
        }),
        json!({
            "kind": "pitfall",
            "title": "Bad source post",
            "body": "Cross-session post must fail",
            "sourcePostId": s2_post_id
        }),
        json!({
            "kind": "pitfall",
            "title": "Bad supersedes",
            "body": "Cross-repo supersedes must fail",
            "supersedesId": other_repo_mem_id
        }),
        json!({
            "kind": "pitfall",
            "title": "Spoof author",
            "body": "Must reject unknown authorKey field",
            "authorKey": "coordinator"
        }),
    ] {
        let (_, denied) = mcp_post(
            &wt_att1_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {"name": "memory_propose", "arguments": bad_args}
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true, "args={bad_args}");
    }

    // Worker `impl` attempt 1 proposes its 2nd distinct memory -> reaches per-attempt limit (2/2).
    let (_, att1_second) = mcp_post(
        &wt_att1_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "architecture",
                    "title": "Impl attempt 1 item 2",
                    "body": "Second proposal in attempt 1"
                }
            }
        }),
    )
    .await?;
    assert_eq!(att1_second["result"]["isError"], false, "{att1_second}");
    let att1_second_id = att1_second["result"]["structuredContent"]["memory"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        att1_second["result"]["structuredContent"]["attemptProposalCount"],
        2
    );
    assert_eq!(
        att1_second["result"]["structuredContent"]["taskProposalCount"],
        2
    );

    // Re-submitting an identical pending proposal at 2/2 deduplicates cleanly without error.
    let (_, att1_dedup) = mcp_post(
        &wt_att1_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "architecture",
                    "title": "impl attempt 1 item 2",
                    "body": "Second proposal in attempt 1"
                }
            }
        }),
    )
    .await?;
    assert_eq!(att1_dedup["result"]["isError"], false, "{att1_dedup}");
    assert_eq!(
        att1_dedup["result"]["structuredContent"]["memory"]["id"],
        att1_second_id
    );
    assert_eq!(
        att1_dedup["result"]["structuredContent"]["attemptProposalCount"],
        2
    );

    // 3rd distinct proposal in attempt 1 hits the per-attempt guardrail (2/2).
    let (_, att1_overflow) = mcp_post(
        &wt_att1_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "convention",
                    "title": "Impl attempt 1 item 3",
                    "body": "Must be blocked by attempt limit"
                }
            }
        }),
    )
    .await?;
    assert_eq!(att1_overflow["result"]["isError"], true);
    assert!(
        att1_overflow["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("2/2")
    );

    // Attempt 2 of `impl` gets a fresh attempt quota (0/2) and reaches per-task limit (4/4).
    let (wt_att2_ep, _g_wt2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt-2",
        TaskWorkspace::Worktree,
    ))?;
    for (idx, title) in [(3, "Impl attempt 2 item 3"), (4, "Impl attempt 2 item 4")] {
        let (_, ok) = mcp_post(
            &wt_att2_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 20 + idx,
                "method": "tools/call",
                "params": {
                    "name": "memory_propose",
                    "arguments": {
                        "kind": "workflow",
                        "title": title,
                        "body": format!("Body for {title}")
                    }
                }
            }),
        )
        .await?;
        assert_eq!(ok["result"]["isError"], false, "{ok}");
        assert_eq!(ok["result"]["structuredContent"]["taskProposalCount"], idx);
    }

    // Even after one earlier proposal is accepted or rejected, attempt 3 of `impl` is blocked by the
    // per-task session limit (4/4).
    st.write_silent(|db| {
        memory::set_status(db, "/repo", &att1_second_id, RepoMemoryStatus::Rejected)?;
        Ok(())
    })?;
    let (wt_att3_ep, _g_wt3) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt-3",
        TaskWorkspace::Worktree,
    ))?;
    let (_, task_overflow) = mcp_post(
        &wt_att3_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "workflow",
                    "title": "Impl attempt 3 item 5",
                    "body": "Must be blocked by task limit"
                }
            }
        }),
    )
    .await?;
    assert_eq!(task_overflow["result"]["isError"], true);
    assert!(
        task_overflow["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("4/4")
    );

    // Sibling worker `audit` and Coordinator remain unaffected by `impl`'s exhausted quota.
    let (_, audit_second) = mcp_post(
        &ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "convention",
                    "title": "Audit item 2",
                    "body": "Sibling task quota is independent"
                }
            }
        }),
    )
    .await?;
    assert_eq!(audit_second["result"]["isError"], false, "{audit_second}");

    let (_, coord_ok) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 32,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "decision",
                    "title": "Coordinator not bound by worker quota",
                    "body": "Coordinator proposals only obey repository pending cap"
                }
            }
        }),
    )
    .await?;
    assert_eq!(coord_ok["result"]["isError"], false, "{coord_ok}");

    // Custom BoardCircuitLimits overrides apply immediately.
    let (custom_ep, _g_custom) = st.register_board_token(
        BoardTokenSpec::worker(
            "/repo",
            "s1",
            "t-direct",
            "patch",
            "att-direct-custom",
            TaskWorkspace::Direct,
        )
        .with_limits(BoardCircuitLimits {
            max_memory_proposals_per_attempt: 1,
            max_memory_proposals_per_task: 2,
            ..Default::default()
        }),
    )?;
    let (_, custom_first) = mcp_post(
        &custom_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "pitfall",
                    "title": "Custom limit item 1",
                    "body": "Uses 1/1 attempt and 2/2 task"
                }
            }
        }),
    )
    .await?;
    assert_eq!(custom_first["result"]["isError"], false, "{custom_first}");
    let (_, custom_second) = mcp_post(
        &custom_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 41,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "pitfall",
                    "title": "Custom limit item 2",
                    "body": "Blocked by custom 1/1 attempt cap"
                }
            }
        }),
    )
    .await?;
    assert_eq!(custom_second["result"]["isError"], true);
    assert!(
        custom_second["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("1/1")
    );
    Ok(())
}
