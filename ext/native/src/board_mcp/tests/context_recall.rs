use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_recall_cross_session_repository_scope_and_session_id_read() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (s2_msg_id, s2_post_id, s2_tl_id, other_msg_id, other_post_id, other_tl_id) =
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
                   ('s2', '/repo', '历史重构会话', 'merged', 2, 'feat/v2', 'base1'),
                   ('s-other', '/other-repo', '跨仓库会话', 'running', 1, 'main', 'base1')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES
                   ('s1', 'user', 'cross_repo_marker_99 current s1 msg', 100),
                   ('s2', 'assistant', 'cross_repo_marker_99 historical s2 full msg 🚀', 200),
                   ('s-other', 'user', 'cross_repo_marker_99 other repo secret', 300)",
                [],
            )?;
            let s2_msg_id: i64 = db.query_row(
                "SELECT id FROM messages WHERE requirement = 's2'",
                [],
                |r| r.get(0),
            )?;
            let other_msg_id: i64 = db.query_row(
                "SELECT id FROM messages WHERE requirement = 's-other'",
                [],
                |r| r.get(0),
            )?;

            let s2_post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s2".into(),
                    rev: Some(2),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body: "cross_repo_marker_99 historical s2 board contract".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &BoardCircuitLimits::default(),
            )?;
            let other_post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-other".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body: "cross_repo_marker_99 other repo board".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;

            let s2_tl_id = crate::repo::log_with_output(
                db,
                "s2",
                None,
                Some("verify-s2"),
                &json!({"kind": "verification", "status": "failed", "command": "cargo test"}),
                Some("cross_repo_marker_99 historical s2 verification stacktrace"),
            )?;
            let other_tl_id = crate::repo::log_with_output(
                db,
                "s-other",
                None,
                Some("verify-other"),
                &json!({"kind": "verification", "status": "failed"}),
                Some("cross_repo_marker_99 other repo verification"),
            )?;

            capsule::save_capsule(
                db,
                "s2",
                CapsuleSource::Deterministic,
                &SessionCapsule {
                    goal: "s2 historical capsule".into(),
                    ..SessionCapsule::default()
                },
            )?;
            capsule::save_capsule(
                db,
                "s-other",
                CapsuleSource::Deterministic,
                &SessionCapsule {
                    goal: "other repo secret capsule".into(),
                    ..SessionCapsule::default()
                },
            )?;

            Ok((
                s2_msg_id,
                s2_post.id,
                s2_tl_id,
                other_msg_id,
                other_post.id,
                other_tl_id,
            ))
        })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (obs_ep, _g2) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // 1. scope="repository" recalls s1 + s2 records with sessionId & session meta, excluding /other-repo.
    for ep in [&coord_ep, &obs_ep] {
        let (_, res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": {
                        "query": "cross_repo_marker_99",
                        "scope": "repository",
                        "limit": 20
                    }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "{res}");
        let sc = &res["result"]["structuredContent"];
        assert_eq!(sc["scope"], json!("repository"));
        let hits = sc["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 4, "{hits:?}");
        for hit in hits {
            assert_ne!(hit["sessionId"], json!("s-other"));
            assert!(!hit["snippet"].as_str().unwrap().contains("other repo"));
        }
        let s2_hit = hits
            .iter()
            .find(|h| h["source"] == "board_post" && h["id"] == s2_post_id.to_string())
            .expect("s2 board hit");
        assert_eq!(s2_hit["sessionId"], json!("s2"));
        assert_eq!(s2_hit["session"]["goal"], json!("历史重构会话"));
        assert_eq!(s2_hit["session"]["state"], json!("merged"));
        assert_eq!(s2_hit["session"]["branch"], json!("feat/v2"));
        assert_eq!(s2_hit["session"]["current"], json!(false));
    }

    // 2. context_read with sessionId="s2" succeeds losslessly for same-repo historical records.
    for (req, expected_substr) in [
        (
            json!({ "source": "message", "id": s2_msg_id.to_string(), "sessionId": "s2", "maxChars": 200 }),
            "historical s2 full msg 🚀",
        ),
        (
            json!({ "source": "board_post", "id": s2_post_id.to_string(), "sessionId": "s2" }),
            "historical s2 board contract",
        ),
        (
            json!({ "source": "timeline", "id": s2_tl_id.to_string(), "sessionId": "s2" }),
            "historical s2 verification stacktrace",
        ),
        (
            json!({ "source": "capsule", "sessionId": "s2" }),
            "s2 historical capsule",
        ),
    ] {
        let (_, res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "context_read", "arguments": req }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "req={req}, res={res}");
        let sc = &res["result"]["structuredContent"];
        assert_eq!(sc["sessionId"], json!("s2"));
        assert_eq!(sc["session"]["goal"], json!("历史重构会话"));
        assert!(sc["content"].as_str().unwrap().contains(expected_substr));
    }

    // 3. context_read with cross-repo sessionId="s-other" is strictly rejected.
    for forbidden in [
        json!({ "source": "message", "id": other_msg_id.to_string(), "sessionId": "s-other" }),
        json!({ "source": "board_post", "id": other_post_id.to_string(), "sessionId": "s-other" }),
        json!({ "source": "timeline", "id": other_tl_id.to_string(), "sessionId": "s-other" }),
        json!({ "source": "capsule", "sessionId": "s-other" }),
    ] {
        let (_, res) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "context_read", "arguments": forbidden }
            }),
        )
        .await?;
        assert_eq!(
            res["result"]["isError"], true,
            "cross-repo context_read must be rejected: {forbidden}"
        );
    }
    Ok(())
}
