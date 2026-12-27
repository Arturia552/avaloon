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
