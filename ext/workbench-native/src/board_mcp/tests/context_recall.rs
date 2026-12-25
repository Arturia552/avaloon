use super::*;
use crate::repo::context_recall;

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_recall_tools_schema_and_argument_validation() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (worker_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g3) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "native"))?;

    // Verify JSON Schemas and read-only annotations across Coordinator, Worker, and Observer.
    for ep in [&coord_ep, &worker_ep, &obs_ep] {
        let (status, list_res) = mcp_post(
            ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await?;
        assert_eq!(status, 200);
        let tools = list_res["result"]["tools"].as_array().unwrap();

        let search_tool = tools
            .iter()
            .find(|t| t["name"] == "context_search")
            .expect("context_search tool exposed");
        let read_tool = tools
            .iter()
            .find(|t| t["name"] == "context_read")
            .expect("context_read tool exposed");

        for tool in [search_tool, read_tool] {
            assert_eq!(tool["annotations"]["readOnlyHint"], json!(true));
            assert_eq!(tool["annotations"]["destructiveHint"], json!(false));
            assert_eq!(tool["annotations"]["idempotentHint"], json!(true));
            assert_eq!(tool["annotations"]["openWorldHint"], json!(false));
            assert!(tool.get("_meta").is_none());
            assert_eq!(tool["inputSchema"]["additionalProperties"], json!(false));
        }

        let search_validator = jsonschema::validator_for(&search_tool["inputSchema"])?;
        assert!(search_validator.is_valid(&json!({ "query": "fts5" })));
        assert!(search_validator.is_valid(&json!({
            "query": "DatabaseError",
            "scope": "repository",
            "sources": ["messages", "board", "verification", "timeline", "memories"],
            "limit": context_recall::MAX_SEARCH_LIMIT,
            "beforeId": 100,
            "afterId": 0
        })));
        assert!(search_validator.is_valid(&json!({ "query": "fts5", "scope": "session" })));
        for invalid in [
            json!({}),
            json!({ "query": "" }),
            json!({ "query": "a".repeat(context_recall::MAX_QUERY_CHARS + 1) }),
            json!({ "query": "ok", "scope": "global" }),
            json!({ "query": "ok", "limit": 0 }),
            json!({ "query": "ok", "limit": context_recall::MAX_SEARCH_LIMIT + 1 }),
            json!({ "query": "ok", "beforeId": 0 }),
            json!({ "query": "ok", "afterId": -1 }),
            json!({ "query": "ok", "sources": ["unknown_bucket"] }),
            json!({ "query": "ok", "root": "/other-repo" }),
            json!({ "query": "ok", "requirement": "s2" }),
        ] {
            assert!(
                !search_validator.is_valid(&invalid),
                "context_search schema must reject {invalid}"
            );
        }

        let read_validator = jsonschema::validator_for(&read_tool["inputSchema"])?;
        assert!(read_validator.is_valid(&json!({ "source": "capsule" })));
        assert!(read_validator.is_valid(&json!({
            "source": "message",
            "id": "42",
            "sessionId": "s2",
            "offsetChars": 0,
            "maxChars": context_recall::MAX_READ_MAX_CHARS
        })));
        for invalid in [
            json!({}),
            json!({ "source": "unknown" }),
            json!({ "source": "capsule", "id": "" }),
            json!({ "source": "capsule", "sessionId": "" }),
            json!({ "source": "message", "id": "1", "offsetChars": -1 }),
            json!({ "source": "message", "id": "1", "maxChars": 0 }),
            json!({ "source": "message", "id": "1", "maxChars": context_recall::MAX_READ_MAX_CHARS + 1 }),
            json!({ "source": "message", "id": "1", "root": "/other-repo" }),
            json!({ "source": "message", "id": "1", "path": "/etc/passwd" }),
        ] {
            assert!(
                !read_validator.is_valid(&invalid),
                "context_read schema must reject {invalid}"
            );
        }
    }

    // Verify runtime parameter validation rejects out-of-bounds and unknown arguments.
    let padded_oversized_query = format!("{}abc", " ".repeat(context_recall::MAX_QUERY_CHARS));
    for bad_search in [
        json!({}),
        json!({ "query": "" }),
        json!({ "query": "   \t\n" }),
        json!({ "query": "abc\0def" }),
        json!({ "query": "x".repeat(context_recall::MAX_QUERY_CHARS + 1) }),
        json!({ "query": padded_oversized_query }),
        json!({ "query": "ok", "limit": 0 }),
        json!({ "query": "ok", "limit": context_recall::MAX_SEARCH_LIMIT + 1 }),
        json!({ "query": "ok", "limit": -1 }),
        json!({ "query": "ok", "beforeId": 0 }),
        json!({ "query": "ok", "beforeId": -3 }),
        json!({ "query": "ok", "afterId": -1 }),
        json!({ "query": "ok", "afterId": 10, "beforeId": 10 }),
        json!({ "query": "ok", "afterId": 10, "beforeId": 5 }),
        json!({ "query": "ok", "scope": "global" }),
        json!({ "query": "ok", "sources": ["invalid"] }),
        json!({ "query": "ok", "root": "/other-repo" }),
        json!({ "query": "ok", "requirement": "s2" }),
        json!({ "query": "ok", "path": "README.md" }),
    ] {
        let (status, res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": "context_search", "arguments": bad_search }
            }),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(
            res["result"]["isError"], true,
            "context_search must reject {bad_search}"
        );
    }

    for bad_read in [
        json!({}),
        json!({ "source": "invalid" }),
        json!({ "source": "message" }),
        json!({ "source": "board_post" }),
        json!({ "source": "timeline" }),
        json!({ "source": "memory" }),
        json!({ "source": "capsule", "id": "" }),
        json!({ "source": "capsule", "id": "   " }),
        json!({ "source": "capsule", "sessionId": "" }),
        json!({ "source": "capsule", "sessionId": "   " }),
        json!({ "source": "message", "id": "0" }),
        json!({ "source": "message", "id": "-1" }),
        json!({ "source": "message", "id": "not-a-number" }),
        json!({ "source": "message", "id": "1", "offsetChars": -1 }),
        json!({ "source": "message", "id": "1", "maxChars": 0 }),
        json!({ "source": "message", "id": "1", "maxChars": context_recall::MAX_READ_MAX_CHARS + 1 }),
        json!({ "source": "message", "id": "1", "maxChars": -5 }),
        json!({ "source": "capsule", "root": "/other-repo" }),
        json!({ "source": "capsule", "requirement": "s2" }),
        json!({ "source": "capsule", "file_path": "/etc/passwd" }),
        // Capsule does not exist yet in this fresh session.
        json!({ "source": "capsule" }),
    ] {
        let (status, res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": { "name": "context_read", "arguments": bad_read }
            }),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(
            res["result"]["isError"], true,
            "context_read must reject {bad_read}"
        );
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_search_multilingual_symbols_short_fallback_and_filters() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (msg1_id, msg2_id) = st.write_silent(|db| {
        let long_prefix = "前置上下文说明。".repeat(45);
        let long_suffix = "后续补充说明。".repeat(45);
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at) VALUES(?1, 'user', ?2, 100)",
            params![
                "s1",
                format!("{long_prefix}核心错误 DatabaseError::Timeout 发生于第 42 行{long_suffix}")
            ],
        )?;
        let m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at)
             VALUES('s1', 'assistant', '排查 C++ std::sync::Arc<State> 与 \"quoted-token\" AND NOT 语法，缓存命中率 98%。', 101)",
            [],
        )?;
        let m2 = db.last_insert_rowid();

        let _post = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "公告板契约：支持无损回查、DatabaseError 定位与短词缓存回退".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &BoardCircuitLimits::default(),
        )?;

        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
               ('s1', NULL, NULL, 200, '{\"kind\":\"verification\",\"status\":\"failed\",\"command\":\"cargo test\",\"error\":\"DatabaseError::Timeout in verify_suite\"}'),
               ('s1', 't-wt', 'att-wt', 201, '{\"kind\":\"summary\",\"text\":\"子任务摘要：修复 DatabaseError 重试逻辑\"}'),
               ('s1', NULL, NULL, 202, '{\"kind\":\"usage\",\"text\":\"DatabaseError ignored usage event\"}')",
            [],
        )?;

        memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Pitfall,
                title: "DatabaseError 踩坑记录".into(),
                body: "发生 timeout 时应保留 WAL 日志并核查缓存状态。".into(),
                tags: vec!["sqlite".into(), "timeout".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s1".into()),
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::Coordinator),
                author_key: Some("coordinator".into()),
            },
        )?;
        Ok((m1, m2))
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
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "native"))?;

    // All principals (Coordinator, 3 Worker workspace tiers, Observer) can invoke context_search.
    for ep in [&coord_ep, &ro_ep, &direct_ep, &wt_ep, &obs_ep] {
        let (status, res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": { "query": "DatabaseError" }
                }
            }),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(res["result"]["isError"], false, "{res}");
        let sc = &res["result"]["structuredContent"];
        assert_eq!(sc["usedFts"], json!(true));
        let hits = sc["hits"].as_array().unwrap();
        // message + board_post + verification + timeline summary + repo_memory (usage excluded).
        assert_eq!(hits.len(), 5, "{sc}");
        for hit in hits {
            let snippet = hit["snippet"].as_str().unwrap();
            assert!(
                snippet.chars().count() <= context_recall::MAX_SNIPPET_CHARS,
                "snippet exceeded cap: {}",
                snippet.chars().count()
            );
        }
    }

    // Code symbols, quotes, FTS5 operator keywords, and Chinese phrases run through FTS5 safely.
    for tricky in [
        "std::sync::Arc<State>",
        "\"quoted-token\"",
        "C++",
        "AND NOT",
        "无损回查",
    ] {
        let (_, res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": { "query": tricky }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "query={tricky}");
        assert_eq!(
            res["result"]["structuredContent"]["usedFts"],
            json!(true),
            "query={tricky}"
        );
        assert!(
            !res["result"]["structuredContent"]["hits"]
                .as_array()
                .unwrap()
                .is_empty(),
            "expected hits for query={tricky}"
        );
    }

    // 1-2 character CJK and ASCII queries fall back cleanly (usedFts = false).
    for (short_query, expected_hits) in [("缓", 3usize), ("缓存", 3), ("98", 1), ("42", 1)] {
        let (_, res) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": { "query": short_query }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "short={short_query}");
        assert_eq!(
            res["result"]["structuredContent"]["usedFts"],
            json!(false),
            "short={short_query}"
        );
        assert_eq!(
            res["result"]["structuredContent"]["hits"]
                .as_array()
                .unwrap()
                .len(),
            expected_hits,
            "short={short_query}"
        );
    }

    // Mixed >=3 char + <3 char terms combine FTS5 with exact short-term filtering.
    let (_, mixed) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": { "query": "DatabaseError 42" }
            }
        }),
    )
    .await?;
    assert_eq!(mixed["result"]["isError"], false);
    assert_eq!(mixed["result"]["structuredContent"]["usedFts"], json!(true));
    let mixed_hits = mixed["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(mixed_hits.len(), 1);
    assert_eq!(mixed_hits[0]["source"], "message");
    assert_eq!(mixed_hits[0]["id"], msg1_id.to_string());

    // Disjoint verification vs timeline source filters and ID range bounds (with snake_case aliases).
    let (_, only_verify) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "DatabaseError",
                    "sources": ["verification"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(only_verify["result"]["isError"], false);
    let verify_hits = only_verify["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(verify_hits.len(), 1);
    assert_eq!(verify_hits[0]["source"], "timeline");
    assert_eq!(verify_hits[0]["kind"], "verification");

    let (_, only_timeline) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "DatabaseError",
                    "sources": ["timeline"]
                }
            }
        }),
    )
    .await?;
    let tl_hits = only_timeline["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(tl_hits.len(), 1);
    assert_eq!(tl_hits[0]["kind"], "summary");

    let (_, bounded) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "缓存",
                    "sources": ["messages"],
                    "after_id": msg1_id,
                    "before_id": msg2_id
                }
            }
        }),
    )
    .await?;
    assert_eq!(bounded["result"]["isError"], false);
    let bounded_hits = bounded["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(bounded_hits.len(), 1);
    assert_eq!(bounded_hits[0]["id"], msg2_id.to_string());

    // Default limit (10) and maximum limit (30) set truncated accurately.
    st.write_silent(|db| {
        for i in 0..35 {
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES('s1', 'user', ?1, ?2)",
                params![format!("bulk_recall_marker entry #{i}"), 1000 + i],
            )?;
        }
        Ok(())
    })?;

    let (_, default_page) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "bulk_recall_marker",
                    "sources": ["messages"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(
        default_page["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .len(),
        context_recall::DEFAULT_SEARCH_LIMIT
    );
    assert_eq!(
        default_page["result"]["structuredContent"]["truncated"],
        json!(true)
    );

    let (_, max_page) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "bulk_recall_marker",
                    "sources": ["messages"],
                    "limit": context_recall::MAX_SEARCH_LIMIT
                }
            }
        }),
    )
    .await?;
    assert_eq!(
        max_page["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .len(),
        context_recall::MAX_SEARCH_LIMIT
    );
    assert_eq!(
        max_page["result"]["structuredContent"]["truncated"],
        json!(true)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_read_utf8_pagination_default_budget_and_capsule() -> Result<()> {
    let (_dir, st) = setup_board_state()?;

    let long_msg = "中文长消息片段🚀ASCII<>&\"'\n第二行含表情🎉与符号std::sync::Arc".repeat(110);
    let long_msg_chars = long_msg.chars().count();
    assert!(
        long_msg_chars > context_recall::DEFAULT_READ_MAX_CHARS,
        "test message must exceed default 4000-char page size"
    );

    let long_log_body = "FAILED test_case_🔥 详细日志输出行: 错误码 E0597\n".repeat(120);
    let (msg_id, post_id, tl_id, mem_id) = st.write_silent(|db| {
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at) VALUES('s1', 'assistant', ?1, 100)",
            [&long_msg],
        )?;
        let msg_id = db.last_insert_rowid();

        let post = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Decision,
                body: "最终裁决正文：完整 UTF-8 字符保留✅".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &BoardCircuitLimits::default(),
        )?;

        let tl_event = json!({
            "kind": "verification",
            "status": "failed",
            "command": "cargo test --workspace",
            "error": long_log_body,
        })
        .to_string();
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES('s1', 't-wt', 'att-wt', 300, ?1)",
            [&tl_event],
        )?;
        let tl_id = db.last_insert_rowid();

        let mem = memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Architecture,
                title: "FTS5 无损回查架构".into(),
                body: "使用 trigram FTS5 与 UTF-8 字符分页实现无损回查📘".into(),
                tags: vec!["fts5".into()],
                pinned: false,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s1".into()),
                source_post_id: Some(post.id),
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::Coordinator),
                author_key: Some("coordinator".into()),
            },
        )?;

        let _saved = capsule::save_capsule(
            db,
            "s1",
            CapsuleSource::PrefixedHandoff,
            &SessionCapsule {
                goal: "完成回环 MCP 无损回查工具🚀".into(),
                decisions: vec!["对 Coordinator/Worker/Observer 全部开放只读回查".into()],
                constraints: vec!["严格校验 root 与 requirement 归属".into()],
                progress: vec!["已完成 context_search 与 context_read".into()],
                pitfalls: vec!["短词必须回退到 instr(lower(...))".into()],
                open_items: vec!["候选阶段执行全量单测".into()],
                watermarks: CapsuleWatermarks {
                    message_id: msg_id,
                    post_id: post.id,
                    timeline_id: tl_id,
                },
            },
        )?;

        Ok((msg_id, post.id, tl_id, mem.id))
    })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (wt_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g3) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "native"))?;

    // 1. Default maxChars (4000) pagination on an oversized UTF-8 message reassembles byte-for-byte.
    let (_, page1) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": {
                    "source": "message",
                    "id": msg_id.to_string()
                }
            }
        }),
    )
    .await?;
    assert_eq!(page1["result"]["isError"], false, "{page1}");
    let sc1 = &page1["result"]["structuredContent"];
    assert_eq!(sc1["offsetChars"], json!(0));
    assert_eq!(
        sc1["returnedChars"],
        json!(context_recall::DEFAULT_READ_MAX_CHARS)
    );
    assert_eq!(sc1["totalChars"], json!(long_msg_chars));
    assert_eq!(
        sc1["nextOffset"],
        json!(context_recall::DEFAULT_READ_MAX_CHARS)
    );
    assert_eq!(sc1["hasMore"], json!(true));

    let mut reassembled = sc1["content"].as_str().unwrap().to_owned();
    let mut next_offset = sc1["nextOffset"].as_u64().map(|v| v as usize);
    while let Some(offset) = next_offset {
        let (_, page) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "message",
                        "id": msg_id.to_string(),
                        "offsetChars": offset
                    }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false);
        let sc = &page["result"]["structuredContent"];
        assert_eq!(sc["offsetChars"], json!(offset));
        assert_eq!(sc["totalChars"], json!(long_msg_chars));
        reassembled.push_str(sc["content"].as_str().unwrap());
        next_offset = sc["nextOffset"].as_u64().map(|v| v as usize);
        if next_offset.is_none() {
            assert_eq!(sc["hasMore"], json!(false));
            assert!(sc["nextOffset"].is_null());
        }
    }
    assert_eq!(reassembled, long_msg);

    // 2. Paginate long UTF-8 verification timeline log in small chunks using snake_case aliases.
    let mut tl_reassembled = String::new();
    let mut tl_offset = 0usize;
    let mut tl_total = None;
    loop {
        let (_, page) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "timeline",
                        "id": tl_id.to_string(),
                        "offset_chars": tl_offset,
                        "max_chars": 513
                    }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false, "{page}");
        let sc = &page["result"]["structuredContent"];
        let total = sc["totalChars"].as_u64().unwrap() as usize;
        if let Some(prev) = tl_total {
            assert_eq!(total, prev);
        } else {
            tl_total = Some(total);
        }
        let chunk = sc["content"].as_str().unwrap();
        assert_eq!(sc["returnedChars"], json!(chunk.chars().count()));
        tl_reassembled.push_str(chunk);
        match sc["nextOffset"].as_u64() {
            Some(next) => {
                assert_eq!(sc["hasMore"], json!(true));
                tl_offset = next as usize;
            }
            None => {
                assert_eq!(sc["hasMore"], json!(false));
                break;
            }
        }
    }
    assert_eq!(tl_reassembled.chars().count(), tl_total.unwrap());
    assert!(tl_reassembled.contains("cargo test --workspace"));
    assert!(tl_reassembled.contains("FAILED test_case_🔥"));

    // 3. Past-end offsetChars returns empty content with nextOffset = null and hasMore = false.
    let (_, past_end) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": {
                    "source": "message",
                    "id": msg_id.to_string(),
                    "offsetChars": long_msg_chars + 100
                }
            }
        }),
    )
    .await?;
    assert_eq!(past_end["result"]["isError"], false);
    assert_eq!(past_end["result"]["structuredContent"]["content"], "");
    assert_eq!(
        past_end["result"]["structuredContent"]["returnedChars"],
        json!(0)
    );
    assert_eq!(
        past_end["result"]["structuredContent"]["totalChars"],
        json!(long_msg_chars)
    );
    assert!(past_end["result"]["structuredContent"]["nextOffset"].is_null());
    assert_eq!(
        past_end["result"]["structuredContent"]["hasMore"],
        json!(false)
    );

    // 4. Read board_post and memory losslessly.
    let (_, bp_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": { "source": "board_post", "id": post_id.to_string() }
            }
        }),
    )
    .await?;
    assert_eq!(bp_res["result"]["isError"], false);
    assert_eq!(
        bp_res["result"]["structuredContent"]["content"],
        "最终裁决正文：完整 UTF-8 字符保留✅"
    );

    let (_, mem_res) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": { "source": "memory", "id": mem_id }
            }
        }),
    )
    .await?;
    assert_eq!(mem_res["result"]["isError"], false);
    assert_eq!(
        mem_res["result"]["structuredContent"]["content"],
        "使用 trigram FTS5 与 UTF-8 字符分页实现无损回查📘"
    );

    // 5. Capsule reads (omitted id, id="current", id="s1", and paginated UTF-8 read) across all principals.
    for (ep, cap_args) in [
        (&coord_ep, json!({ "source": "capsule" })),
        (&wt_ep, json!({ "source": "capsule", "id": "current" })),
        (&obs_ep, json!({ "source": "capsule", "id": "s1" })),
    ] {
        let (_, cap_res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": { "name": "context_read", "arguments": cap_args }
            }),
        )
        .await?;
        assert_eq!(cap_res["result"]["isError"], false, "{cap_res}");
        let sc = &cap_res["result"]["structuredContent"];
        assert_eq!(sc["source"], "capsule");
        assert_eq!(sc["id"], "s1");
        assert_eq!(sc["kind"], "prefixed_handoff");
        assert_eq!(sc["metadata"]["version"], json!(1));
        assert_eq!(sc["metadata"]["watermarks"]["messageId"], json!(msg_id));
        assert_eq!(sc["metadata"]["watermarks"]["postId"], json!(post_id));
        assert_eq!(sc["metadata"]["watermarks"]["timelineId"], json!(tl_id));
        assert_eq!(sc["hasMore"], json!(false));
        assert!(sc["nextOffset"].is_null());
        let parsed_cap: SessionCapsule = serde_json::from_str(sc["content"].as_str().unwrap())?;
        assert_eq!(parsed_cap.goal, "完成回环 MCP 无损回查工具🚀");
    }

    // Small-chunk pagination over capsule JSON reassembles valid identical JSON.
    let mut cap_joined = String::new();
    let mut cap_offset = 0usize;
    loop {
        let (_, page) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "capsule",
                        "offsetChars": cap_offset,
                        "maxChars": 45
                    }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false);
        let sc = &page["result"]["structuredContent"];
        cap_joined.push_str(sc["content"].as_str().unwrap());
        match sc["nextOffset"].as_u64() {
            Some(next) => cap_offset = next as usize,
            None => break,
        }
    }
    let reparsed_cap: SessionCapsule = serde_json::from_str(&cap_joined)?;
    assert_eq!(reparsed_cap.goal, "完成回环 MCP 无损回查工具🚀");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_recall_strict_cross_session_and_cross_repo_isolation() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (
        s2_msg_id,
        s2_post_id,
        s2_tl_id,
        other_msg_id,
        other_post_id,
        other_tl_id,
        other_mem_id,
    ) = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
               ('s2', '/repo', '同仓库另一会话', 'running', 1, 'main', 'base1'),
               ('s-other', '/other-repo', '跨仓库会话', 'running', 1, 'main', 'base1')",
            [],
        )?;

        // Seed s1 (/repo)
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at)
             VALUES('s1', 'user', 'isolation_canary_xyz in s1', 100)",
            [],
        )?;
        let _p1 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "isolation_canary_xyz board s1".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event)
             VALUES('s1', NULL, NULL, 101, '{\"kind\":\"summary\",\"text\":\"isolation_canary_xyz tl s1\"}')",
            [],
        )?;
        memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Convention,
                title: "isolation_canary_xyz repo mem".into(),
                body: "allowed for /repo".into(),
                tags: vec!["iso".into()],
                pinned: false,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s1".into()),
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        capsule::save_capsule(
            db,
            "s1",
            CapsuleSource::Deterministic,
            &SessionCapsule {
                goal: "s1 capsule".into(),
                ..SessionCapsule::default()
            },
        )?;

        // Seed s2 (/repo - same repo, different session)
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at)
             VALUES('s2', 'user', 'isolation_canary_xyz secret in s2', 200)",
            [],
        )?;
        let s2_msg_id = db.last_insert_rowid();
        let p2 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s2".into(),
                rev: Some(1),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "isolation_canary_xyz board s2".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event)
             VALUES('s2', NULL, NULL, 201, '{\"kind\":\"summary\",\"text\":\"isolation_canary_xyz tl s2\"}')",
            [],
        )?;
        let s2_tl_id = db.last_insert_rowid();
        capsule::save_capsule(
            db,
            "s2",
            CapsuleSource::Deterministic,
            &SessionCapsule {
                goal: "s2 private capsule".into(),
                ..SessionCapsule::default()
            },
        )?;

        // Seed s-other (/other-repo - different repo)
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at)
             VALUES('s-other', 'user', 'isolation_canary_xyz secret in other repo', 300)",
            [],
        )?;
        let other_msg_id = db.last_insert_rowid();
        let p_other = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s-other".into(),
                rev: Some(1),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "isolation_canary_xyz board other".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event)
             VALUES('s-other', NULL, NULL, 301, '{\"kind\":\"summary\",\"text\":\"isolation_canary_xyz tl other\"}')",
            [],
        )?;
        let other_tl_id = db.last_insert_rowid();
        let other_mem = memory::create(
            db,
            "/other-repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Decision,
                title: "isolation_canary_xyz other repo mem".into(),
                body: "must never leak across repos".into(),
                tags: vec!["secret".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s-other".into()),
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        capsule::save_capsule(
            db,
            "s-other",
            CapsuleSource::Deterministic,
            &SessionCapsule {
                goal: "other repo capsule".into(),
                ..SessionCapsule::default()
            },
        )?;

        Ok((
            s2_msg_id,
            p2.id,
            s2_tl_id,
            other_msg_id,
            p_other.id,
            other_tl_id,
            other_mem.id,
        ))
    })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (wt_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g3) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "native"))?;

    // 1. context_search under s1 (/repo) sees only s1's records + /repo's active memory.
    for ep in [&coord_ep, &wt_ep, &obs_ep] {
        let (_, search_res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": { "query": "isolation_canary_xyz", "limit": 30 }
                }
            }),
        )
        .await?;
        assert_eq!(search_res["result"]["isError"], false);
        let hits = search_res["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap();
        assert_eq!(hits.len(), 4, "{hits:?}");
        for hit in hits {
            let text = hit.to_string();
            assert!(!text.contains("s2"), "must not leak s2: {text}");
            assert!(!text.contains("other"), "must not leak other repo: {text}");
        }
    }

    // 2. context_read from s1 rejects every cross-session and cross-repo record ID.
    let forbidden_reads = [
        json!({ "source": "message", "id": s2_msg_id.to_string() }),
        json!({ "source": "board_post", "id": s2_post_id.to_string() }),
        json!({ "source": "timeline", "id": s2_tl_id.to_string() }),
        json!({ "source": "capsule", "id": "s2" }),
        json!({ "source": "message", "id": other_msg_id.to_string() }),
        json!({ "source": "board_post", "id": other_post_id.to_string() }),
        json!({ "source": "timeline", "id": other_tl_id.to_string() }),
        json!({ "source": "capsule", "id": "s-other" }),
        json!({ "source": "memory", "id": other_mem_id }),
    ];
    for ep in [&coord_ep, &wt_ep, &obs_ep] {
        for req in &forbidden_reads {
            let (_, res) = mcp_post(
                ep,
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": "context_read", "arguments": req }
                }),
            )
            .await?;
            assert_eq!(
                res["result"]["isError"], true,
                "cross-tenant read must be rejected: {req}"
            );
        }
    }

    // 3. Mismatched (root, requirement) token cannot search or read even if both exist separately.
    let (mismatch_ep, _g4) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s-other", "mismatch"))?;
    let (_, bad_search) = mcp_post(
        &mismatch_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": { "query": "isolation_canary_xyz" }
            }
        }),
    )
    .await?;
    assert_eq!(bad_search["result"]["isError"], true);

    let (_, bad_read) = mcp_post(
        &mismatch_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": { "source": "capsule" }
            }
        }),
    )
    .await?;
    assert_eq!(bad_read["result"]["isError"], true);
    Ok(())
}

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

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_recall_timeline_outputs_search_dedup_and_paginated_read() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let full_verify_log = format!(
        "{}SharedVerifyToken 中间关键堆栈 DeepVerifyStack::Panic77 死锁🔥\n{}",
        "编译步骤输出行中文测试🚀\n".repeat(180),
        "测试尾部输出行 emoji 🎉\n".repeat(180),
    );
    assert!(
        full_verify_log.chars().count() > context_recall::DEFAULT_READ_MAX_CHARS,
        "test verification output must span multiple read pages"
    );
    let full_cmd_output = format!(
        "{}DeepCmdStdout::Marker88 命令完整输出行\n{}",
        "stdout line prefix\n".repeat(50),
        "stdout line suffix\n".repeat(50),
    );

    let (verify_id, cmd_id, s2_verify_id, other_verify_id) = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
               ('s2', '/repo', '同仓库另一会话', 'running', 1, 'main', 'base1'),
               ('s-other', '/other-repo', '跨仓库会话', 'running', 1, 'main', 'base1')",
            [],
        )?;

        let verify_id = crate::repo::log_with_output(
            db,
            "s1",
            None,
            Some("verify-run"),
            &json!({
                "kind": "verification",
                "status": "failed",
                "command": "cargo test --workspace",
                "exitCode": 101,
                "firstFailedCase": "suite::SharedVerifyToken",
                "keyTail": "compact tail without deep stack"
            }),
            Some(&full_verify_log),
        )?;

        let cmd_id = crate::repo::log_returning_id(
            db,
            "s1",
            Some("t-wt"),
            Some("att-wt"),
            &json!({
                "kind": "command",
                "command": "cargo check --tests",
                "output": "short 600-char inline tail",
                "_fullOutput": full_cmd_output
            }),
        )?;
        let stored_cmd_raw: String = db.query_row(
            "SELECT event FROM timeline WHERE id = ?1",
            [cmd_id],
            |r| r.get(0),
        )?;
        let stored_cmd: Value = serde_json::from_str(&stored_cmd_raw)?;
        assert!(stored_cmd.get("_fullOutput").is_none());
        assert_eq!(stored_cmd["hasFullOutput"], json!(true));

        let s2_verify_id = crate::repo::log_with_output(
            db,
            "s2",
            None,
            Some("verify-s2"),
            &json!({"kind": "verification", "status": "failed"}),
            Some("s2 leak guard DeepVerifyStack::Panic77 DeepCmdStdout::Marker88 死锁"),
        )?;
        let other_verify_id = crate::repo::log_with_output(
            db,
            "s-other",
            None,
            Some("verify-other"),
            &json!({"kind": "verification", "status": "failed"}),
            Some("other repo leak guard DeepVerifyStack::Panic77 DeepCmdStdout::Marker88 死锁"),
        )?;
        Ok((verify_id, cmd_id, s2_verify_id, other_verify_id))
    })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (wt_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g3) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "verifier"))?;

    // 1. Search verification output via FTS5 across coordinator, worker, and observer tokens.
    let mut expected_total_chars = None;
    for ep in [&coord_ep, &wt_ep, &obs_ep] {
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
                        "query": "DeepVerifyStack::Panic77",
                        "sources": ["verification"]
                    }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "{res}");
        let sc = &res["result"]["structuredContent"];
        assert_eq!(sc["usedFts"], json!(true));
        let hits = sc["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0]["source"], "timeline");
        assert_eq!(hits[0]["id"], verify_id.to_string());
        assert_eq!(hits[0]["kind"], "verification");
        let snippet = hits[0]["snippet"].as_str().unwrap();
        assert!(snippet.contains("DeepVerifyStack::Panic77"));
        assert!(snippet.chars().count() <= context_recall::MAX_SNIPPET_CHARS);
        expected_total_chars = Some(hits[0]["totalChars"].as_u64().unwrap() as usize);
    }

    // 2. Bucket separation & command output recall.
    let (_, ver_in_tl) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "DeepVerifyStack::Panic77",
                    "sources": ["timeline"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(ver_in_tl["result"]["isError"], false);
    assert!(
        ver_in_tl["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let (_, cmd_search) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "DeepCmdStdout::Marker88",
                    "sources": ["timeline"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(cmd_search["result"]["isError"], false);
    let cmd_hits = cmd_search["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(cmd_hits.len(), 1);
    assert_eq!(cmd_hits[0]["id"], cmd_id.to_string());
    assert_eq!(cmd_hits[0]["kind"], "command");

    // 3. Deduplication across timeline_fts + timeline_outputs_fts and short-term fallback.
    let (_, dedup_res) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "SharedVerifyToken",
                    "sources": ["verification"],
                    "limit": 1
                }
            }
        }),
    )
    .await?;
    assert_eq!(dedup_res["result"]["isError"], false);
    assert_eq!(
        dedup_res["result"]["structuredContent"]["truncated"],
        json!(false)
    );
    assert_eq!(
        dedup_res["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (_, short_res) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "死锁",
                    "sources": ["verification"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(short_res["result"]["isError"], false);
    assert_eq!(
        short_res["result"]["structuredContent"]["usedFts"],
        json!(false)
    );
    assert_eq!(
        short_res["result"]["structuredContent"]["hits"][0]["id"],
        verify_id.to_string()
    );

    // 4. Lossless UTF-8 paginated context_read returns full verification output and metadata.
    let mut joined = String::new();
    let mut offset = 0usize;
    loop {
        let (_, page) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "timeline",
                        "id": verify_id.to_string(),
                        "offsetChars": offset,
                        "maxChars": 617
                    }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false, "{page}");
        let sc = &page["result"]["structuredContent"];
        assert_eq!(sc["totalChars"], json!(expected_total_chars.unwrap()));
        assert_eq!(sc["metadata"]["hasFullOutput"], json!(true));
        assert_eq!(
            sc["metadata"]["fullOutputChars"],
            json!(full_verify_log.chars().count())
        );
        joined.push_str(sc["content"].as_str().unwrap());
        match sc["nextOffset"].as_u64() {
            Some(next) => {
                assert_eq!(sc["hasMore"], json!(true));
                offset = next as usize;
            }
            None => {
                assert_eq!(sc["hasMore"], json!(false));
                break;
            }
        }
    }
    assert_eq!(joined.chars().count(), expected_total_chars.unwrap());
    assert!(joined.ends_with(&full_verify_log));

    // 5. Cross-session & cross-repo timeline output reads remain strictly rejected.
    for forbidden in [s2_verify_id, other_verify_id] {
        let (_, denied) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "timeline",
                        "id": forbidden.to_string()
                    }
                }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true);
    }
    Ok(())
}
