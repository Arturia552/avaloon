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
            "canvas_upsert"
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
                "canvas_upsert"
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
async fn mcp_board_post_attachments_sandbox_and_workspace_resolution() -> Result<()> {
    let outer = tempfile::tempdir()?;
    let repo_root = outer.path().join("repo");
    let wt_dir = outer.path().join("wt-impl");
    let outside_dir = outer.path().join("outside");
    fs::create_dir_all(repo_root.join("screenshots"))?;
    fs::create_dir_all(repo_root.join(".git"))?;
    fs::create_dir_all(wt_dir.join("artifacts"))?;
    fs::create_dir_all(wt_dir.join(".git"))?;
    fs::create_dir_all(&outside_dir)?;

    let repo_png = repo_root.join("screenshots").join("coord.png");
    let repo_txt = repo_root.join("notes.txt");
    let repo_git = repo_root.join(".git").join("config");
    let wt_png = wt_dir.join("artifacts").join("worker.png");
    let wt_log = wt_dir.join("build.log");
    let wt_git = wt_dir.join(".git").join("HEAD");
    let outside_secret = outside_dir.join("secret.txt");

    fs::write(&repo_png, sample_png_bytes(16, 16, [20, 100, 200]))?;
    fs::write(&repo_txt, "repo line1\r\nrepo line2")?;
    fs::write(&repo_git, "[core]\n\trepositoryformatversion = 0\n")?;
    fs::write(&wt_png, sample_png_bytes(12, 12, [200, 50, 40]))?;
    fs::write(&wt_log, "ok\n")?;
    fs::write(&wt_git, "ref: refs/heads/main\n")?;
    fs::write(&outside_secret, "do not leak")?;

    let repo_str = repo_root.to_string_lossy().into_owned();
    let wt_str = wt_dir.to_string_lossy().into_owned();
    let (_state_dir, st) = setup_board_state_with_root(&repo_str)?;

    // Bind t-wt to isolated worktree dir; leave t-direct with NULL dir (fallback to repo root).
    st.write_silent(|db| {
        db.execute("UPDATE tasks SET dir = ?1 WHERE id = 't-wt'", [&wt_str])?;
        Ok(())
    })?;

    let (coord_ep, _g1) =
        st.register_board_token(BoardTokenSpec::coordinator(&repo_str, "s1"))?;
    let (wt_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        &repo_str,
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (fallback_ep, _g3) = st.register_board_token(BoardTokenSpec::worker(
        &repo_str,
        "s1",
        "t-direct",
        "patch",
        "att-direct",
        TaskWorkspace::Direct,
    ))?;
    let (obs_ep, _g4) =
        st.register_board_token(BoardTokenSpec::observer(&repo_str, "s1", "reviewer"))?;

    // Coordinator attaches relative PNG and absolute text file inside repo_root.
    let (_, coord_post) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "contract",
                    "body": "UI spec attached",
                    "attachments": [
                        "screenshots/coord.png",
                        repo_txt.to_string_lossy()
                    ]
                }
            }
        }),
    )
    .await?;
    assert_eq!(coord_post["result"]["isError"], false, "{coord_post}");
    let coord_atts = coord_post["result"]["structuredContent"]["post"]["attachments"]
        .as_array()
        .unwrap();
    assert_eq!(coord_atts.len(), 2);
    assert!(
        coord_atts[0]["path"]
            .as_str()
            .unwrap()
            .starts_with(board::BOARD_FILE_PREFIX)
    );
    assert_eq!(coord_atts[0]["name"], "coord.png");
    assert_eq!(coord_atts[0]["mime"], "image/png");
    assert_eq!(coord_atts[1]["name"], "notes.txt");
    assert_eq!(coord_atts[1]["mime"], "text/plain");

    // Worktree worker attaches files inside tasks.dir (relative and absolute).
    let (_, wt_post) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "handoff",
                    "body": "worktree screenshot",
                    "attachments": [
                        "artifacts/worker.png",
                        wt_log.to_string_lossy()
                    ]
                }
            }
        }),
    )
    .await?;
    assert_eq!(wt_post["result"]["isError"], false, "{wt_post}");
    let wt_atts = wt_post["result"]["structuredContent"]["post"]["attachments"]
        .as_array()
        .unwrap();
    assert_eq!(wt_atts.len(), 2);
    assert_eq!(wt_atts[0]["name"], "worker.png");
    assert_eq!(wt_atts[1]["name"], "build.log");

    // Worker without tasks.dir falls back to record.root cleanly.
    let (_, fallback_post) = mcp_post(
        &fallback_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "status",
                    "body": "fallback root attachment",
                    "attachments": ["notes.txt"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(fallback_post["result"]["isError"], false, "{fallback_post}");
    assert_eq!(
        fallback_post["result"]["structuredContent"]["post"]["attachments"][0]["name"],
        "notes.txt"
    );

    // Worktree worker cannot reach outside tasks.dir into repo_root, parent dir, .git, dirs, or internal handles.
    let mut blocked_paths = vec![
        repo_txt.to_string_lossy().into_owned(),
        "../outside/secret.txt".into(),
        outside_secret.to_string_lossy().into_owned(),
        ".git/HEAD".into(),
        "artifacts".into(),
        "board-file:injected".into(),
        "repo-file:injected".into(),
    ];

    let link_path = wt_dir.join("escape.txt");
    #[cfg(unix)]
    let link_created = std::os::unix::fs::symlink(&outside_secret, &link_path).is_ok();
    #[cfg(windows)]
    let link_created = std::os::windows::fs::symlink_file(&outside_secret, &link_path).is_ok();
    if link_created {
        blocked_paths.push("escape.txt".into());
    }

    for bad_path in blocked_paths {
        let (_, denied) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {
                        "kind": "status",
                        "body": "sandbox probe",
                        "attachments": [bad_path]
                    }
                }
            }),
        )
        .await?;
        assert_eq!(
            denied["result"]["isError"], true,
            "sandbox must reject path: {bad_path}"
        );
    }

    // Coordinator is also blocked from .git, outside files, and >16 attachments.
    for bad_path in [
        ".git/config".to_owned(),
        outside_secret.to_string_lossy().into_owned(),
        "../outside/secret.txt".to_owned(),
    ] {
        let (_, denied) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {
                        "kind": "notice",
                        "body": "coord sandbox probe",
                        "attachments": [bad_path]
                    }
                }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true, "coord bad={bad_path}");
    }

    let too_many: Vec<&str> = vec!["notes.txt"; board::MAX_BOARD_ATTACHMENTS + 1];
    let (_, denied_many) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "notice",
                    "body": "too many",
                    "attachments": too_many
                }
            }
        }),
    )
    .await?;
    assert_eq!(denied_many["result"]["isError"], true);

    // Observer is denied board_post even with valid attachment paths.
    let (_, obs_denied) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "status",
                    "body": "observer post",
                    "attachments": ["notes.txt"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(obs_denied["result"]["isError"], true);

    // Exactly the 3 valid posts exist in DB.
    let total_posts = st.read_snapshot(|db| Ok(board::list_all_posts(db, "s1")?.len()))?;
    assert_eq!(total_posts, 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_board_read_attachment_metadata_and_bounded_images() -> Result<()> {
    let repo_dir = tempfile::tempdir()?;
    let mut png_paths = Vec::new();
    let mut png_raws = Vec::new();
    for idx in 0..(MAX_READ_IMAGE_BLOCKS + 2) {
        let name = format!("shot-{idx}.png");
        let raw = sample_png_bytes(16, 16, [idx as u8 * 30, 80, 180]);
        fs::write(repo_dir.path().join(&name), &raw)?;
        png_paths.push(name);
        png_raws.push(raw);
    }
    fs::write(repo_dir.path().join("summary.txt"), "plain text attachment")?;

    let repo_str = repo_dir.path().to_string_lossy().into_owned();
    let (_state_dir, st) = setup_board_state_with_root(&repo_str)?;
    let (coord_ep, _g1) =
        st.register_board_token(BoardTokenSpec::coordinator(&repo_str, "s1"))?;
    let (obs_ep, _g2) =
        st.register_board_token(BoardTokenSpec::observer(&repo_str, "s1", "reviewer"))?;

    // Post 1: 3 images + 1 text attachment.
    let (_, p1) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "status",
                    "body": "batch 1",
                    "attachments": [png_paths[0], "summary.txt", png_paths[1], png_paths[2]]
                }
            }
        }),
    )
    .await?;
    assert_eq!(p1["result"]["isError"], false);

    // Post 2: 3 more images (total 6 images across posts > MAX_READ_IMAGE_BLOCKS = 4).
    let (_, p2) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "status",
                    "body": "batch 2",
                    "attachments": [png_paths[3], png_paths[4], png_paths[5]]
                }
            }
        }),
    )
    .await?;
    assert_eq!(p2["result"]["isError"], false);

    // Default board_read returns attachment metadata only (1 text block, 0 image blocks).
    let (_, default_read) = mcp_post(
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
    assert_eq!(default_read["result"]["isError"], false);
    let default_content = default_read["result"]["content"].as_array().unwrap();
    assert_eq!(default_content.len(), 1);
    assert_eq!(default_content[0]["type"], "text");
    assert!(
        default_read["result"]["structuredContent"]
            .get("includedImages")
            .is_none()
    );
    assert_eq!(
        default_read["result"]["structuredContent"]["posts"][0]["attachments"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    // board_read with includeImages=true appends bounded MCP image blocks and omits text files.
    let (_, img_read) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": { "includeImages": true } }
        }),
    )
    .await?;
    assert_eq!(img_read["result"]["isError"], false);
    let content = img_read["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1 + MAX_READ_IMAGE_BLOCKS);
    assert_eq!(content[0]["type"], "text");
    for (idx, block) in content[1..].iter().enumerate() {
        assert_eq!(block["type"], "image");
        assert_eq!(block["mimeType"], "image/png");
        let decoded = STANDARD.decode(block["data"].as_str().unwrap())?;
        assert_eq!(decoded, png_raws[idx]);
    }
    let included = img_read["result"]["structuredContent"]["includedImages"]
        .as_array()
        .unwrap();
    assert_eq!(included.len(), MAX_READ_IMAGE_BLOCKS);
    assert_eq!(included[0]["name"], "shot-0.png");
    assert_eq!(included[1]["name"], "shot-1.png");
    assert_eq!(included[2]["name"], "shot-2.png");
    assert_eq!(included[3]["name"], "shot-3.png");
    assert_eq!(img_read["result"]["structuredContent"]["omittedImages"], 2);

    // Byte budget cap, thumbnail downscaling fallback, and cross-session isolation.
    let big_png = sample_dithered_gradient_png(1280, 320);
    let big_raw_len = big_png.len();
    let big_post_id = st.write_silent(|db| {
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', ?1, 'other session', 'running', 1, 'main', 'base1')",
            [&repo_str],
        )?;
        let big_file = board::attachments::validate_attachment_bytes("big.png", "", big_png)?;
        let post = board::create_post_with_attachments(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "large image".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &[big_file],
            &BoardCircuitLimits::default(),
        )?;
        Ok(post.id)
    })?;

    st.read_snapshot(|db| {
        let posts = board::list_all_posts(db, "s1")?;
        let big_post = posts
            .iter()
            .find(|p| p.id == big_post_id)
            .cloned()
            .context("big post missing")?;

        // When raw image exceeds max_single_bytes, thumbnail downscaling succeeds within budget.
        let downscaled = collect_read_images_with_limits(
            db,
            "s1",
            std::slice::from_ref(&big_post),
            4,
            big_raw_len.saturating_sub(1),
            512 * 1024,
        )?;
        assert_eq!(downscaled.blocks.len(), 1);
        assert_eq!(downscaled.omitted, 0);
        assert_eq!(downscaled.blocks[0]["mimeType"], "image/jpeg");
        assert!(
            downscaled.included[0]["bytes"].as_u64().unwrap() < big_raw_len as u64,
            "expected downscaled thumbnail bytes < raw len"
        );

        // When remaining total byte budget is tiny, even thumbnails are omitted safely.
        let tight = collect_read_images_with_limits(db, "s1", &[big_post.clone()], 4, 16, 16)?;
        assert!(tight.blocks.is_empty());
        assert_eq!(tight.omitted, 1);

        // Cross-session query cannot read s1's board-file:<id> attachment.
        let cross = collect_read_images_with_limits(
            db,
            "s2",
            &[big_post],
            4,
            4 * 1024 * 1024,
            4 * 1024 * 1024,
        )?;
        assert!(cross.blocks.is_empty());
        assert_eq!(cross.omitted, 1);
        Ok(())
    })?;

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_coordinator_readonly_denies_writes_and_advances_coordinator_cursor() -> Result<()> {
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
                body: "Readonly coordinator contract #1".into(),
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
                title: "Readonly coordinator memory".into(),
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

    let (coord_ro_ep, _g_ro) = st.register_board_token(
        BoardTokenSpec::coordinator_readonly("/repo", "s1").with_rev(3),
    )?;
    let (obs_ep, _g_obs) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // initialize advertises read-only coordinator instructions.
    let (status, init_res) = mcp_post(
        &coord_ro_ep,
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
    assert!(
        init_res["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("read-only coordinator")
    );

    // tools/list exposes only read-only tools, while retaining advanceCursor on board_read.
    let (_, ro_tools_res) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await?;
    let ro_tools = ro_tools_res["result"]["tools"].as_array().unwrap();
    let ro_names: Vec<&str> = ro_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        ro_names,
        vec![
            "board_read",
            "memory_read",
            "context_search",
            "context_read",
            "canvas_list",
            "canvas_read"
        ]
    );
    let ro_board_read = &ro_tools[0];
    assert!(
        ro_board_read["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .contains_key("advanceCursor"),
        "coordinator_readonly must retain advanceCursor in board_read schema"
    );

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

    // Direct tools/call to write/sleep tools are rejected and leave DB state untouched.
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
            "memory_propose",
            json!({"kind": "decision", "title": "illegal proposal", "body": "denied"}),
        ),
        (13, "board_sleep", json!({"reason": "illegal sleep"})),
    ] {
        let (_, denied) = mcp_post(
            &coord_ro_ep,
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

    let (post_count, pending_mem_count) = st.read_snapshot(|db| {
        Ok((
            board::list_all_posts(db, "s1")?.len(),
            memory::pending_proposal_count(db, "/repo")?,
        ))
    })?;
    assert_eq!(post_count, 2);
    assert_eq!(pending_mem_count, 0);

    // memory_read, context_search, and context_read all succeed under coordinator_readonly.
    let (_, mem_res) = mcp_post(
        &coord_ro_ep,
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
        &coord_ro_ep,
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
        &coord_ro_ep,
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
        &coord_ro_ep,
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
        &coord_ro_ep,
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
        &coord_ro_ep,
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

#[tokio::test(flavor = "multi_thread")]
async fn mcp_board_read_total_char_budget_paginates_cursor_without_losing_posts() -> Result<()> {
    let (_dir, st) = setup_board_state()?;

    // Seed 5 posts of 10,000 chars each in s1 (total 50,000 chars > 24,000 budget),
    // plus 15 posts of 3,000 chars each in s2 to test default 2,000-char truncation * 12 = 24,000 budget.
    let (s1_ids, s2_ids) = st.write_silent(|db| {
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', '/repo', 'budget default test', 'running', 1, 'main', 'base1')",
            [],
        )?;
        let mut ids1 = Vec::new();
        for idx in 1..=5 {
            let prefix = format!("S1P{idx}_HEAD_");
            let suffix = format!("_TAIL_S1P{idx}");
            let filler_len = 10_000usize - prefix.chars().count() - suffix.chars().count();
            let body = format!("{prefix}{}{suffix}", "甲".repeat(filler_len));
            assert_eq!(body.chars().count(), 10_000);
            let post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s1".into(),
                    rev: Some(3),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body,
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            ids1.push(post.id);
        }

        let mut ids2 = Vec::new();
        for idx in 1..=15 {
            let prefix = format!("S2P{idx:02}_");
            let filler_len = 3_000usize - prefix.chars().count();
            let body = format!("{prefix}{}", "乙".repeat(filler_len));
            assert_eq!(body.chars().count(), 3_000);
            let post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s2".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Status,
                    body,
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            ids2.push(post.id);
        }
        Ok((ids1, ids2))
    })?;

    // 1. CoordinatorReadonly paginates 5 * 10,000-char posts with maxBodyChars=16000:
    //    Page 1 -> [0, 1] (20,000 <= 24,000), Page 2 -> [2, 3] (20,000 <= 24,000), Page 3 -> [4] (10,000).
    let (coord_ro_s1, _g1) =
        st.register_board_token(BoardTokenSpec::coordinator_readonly("/repo", "s1"))?;
    let mut collected_s1 = Vec::new();
    for (page_idx, expected_slice, expected_has_more) in [
        (1, &s1_ids[0..2], true),
        (2, &s1_ids[2..4], true),
        (3, &s1_ids[4..5], false),
    ] {
        let (_, page) = mcp_post(
            &coord_ro_s1,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": page_idx,
                "method": "tools/call",
                "params": {
                    "name": "board_read",
                    "arguments": { "maxBodyChars": MAX_POST_BODY_CHARS }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false, "{page}");
        let sc = &page["result"]["structuredContent"];
        assert_eq!(sc["hasMore"], json!(expected_has_more), "page={page_idx}");
        assert_eq!(sc["latestPostId"], json!(s1_ids[4]));
        let page_posts = sc["posts"].as_array().unwrap();
        let page_ids: Vec<i64> = page_posts
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        assert_eq!(page_ids, expected_slice, "page={page_idx}");
        let total_chars: usize = page_posts
            .iter()
            .map(|p| p["body"].as_str().unwrap().chars().count())
            .sum();
        assert!(total_chars <= MAX_READ_TOTAL_BODY_CHARS);
        let expected_cursor = *expected_slice.last().unwrap();
        assert_eq!(sc["cursorPostId"], json!(expected_cursor));
        let db_cursor =
            st.read_snapshot(|db| board::cursor(db, "s1", COORDINATOR_CURSOR_ID))?;
        assert_eq!(
            db_cursor.as_ref().map(|c| c.last_read_post_id),
            Some(expected_cursor),
            "DB cursor must only advance to last returned post on page {page_idx}"
        );
        collected_s1.extend(page_ids);
    }
    assert_eq!(collected_s1, s1_ids);

    // Next incremental read at watermark returns empty with hasMore=false.
    let (_, empty_after) = mcp_post(
        &coord_ro_s1,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "board_read",
                "arguments": { "maxBodyChars": MAX_POST_BODY_CHARS }
            }
        }),
    )
    .await?;
    assert_eq!(
        empty_after["result"]["structuredContent"]["posts"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        empty_after["result"]["structuredContent"]["hasMore"],
        json!(false)
    );

    // 2. Default maxBodyChars (2,000) across 15 * 3,000-char posts in s2:
    //    Page 1 -> 12 truncated posts (24,000 chars), hasMore=true; Page 2 -> 3 truncated posts (6,000 chars), hasMore=false.
    let (coord_ro_s2, _g2) =
        st.register_board_token(BoardTokenSpec::coordinator_readonly("/repo", "s2"))?;
    let (_, s2_page1) = mcp_post(
        &coord_ro_s2,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    let sc1 = &s2_page1["result"]["structuredContent"];
    let p_arr1 = sc1["posts"].as_array().unwrap();
    assert_eq!(p_arr1.len(), 12);
    assert_eq!(sc1["hasMore"], json!(true));
    assert_eq!(sc1["cursorPostId"], json!(s2_ids[11]));
    for p in p_arr1 {
        assert_eq!(p["truncated"], json!(true));
        assert_eq!(p["fullBodyChars"], json!(3_000));
        assert_eq!(
            p["body"].as_str().unwrap().chars().count(),
            DEFAULT_READ_MAX_BODY_CHARS
        );
    }

    let (_, s2_page2) = mcp_post(
        &coord_ro_s2,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    let sc2 = &s2_page2["result"]["structuredContent"];
    let p_arr2 = sc2["posts"].as_array().unwrap();
    assert_eq!(p_arr2.len(), 3);
    assert_eq!(sc2["hasMore"], json!(false));
    assert_eq!(sc2["cursorPostId"], json!(s2_ids[14]));

    let mut collected_s2: Vec<i64> = p_arr1
        .iter()
        .chain(p_arr2.iter())
        .map(|p| p["id"].as_i64().unwrap())
        .collect();
    assert_eq!(collected_s2.len(), 15);
    assert_eq!(collected_s2, s2_ids);
    collected_s2.dedup();
    assert_eq!(collected_s2.len(), 15);

    // 3. Direct helper verification: at-least-1-post guarantee even when a single post exceeds total_body_budget.
    let two_posts = st.read_snapshot(|db| {
        Ok(board::read_posts(
            db,
            "s1",
            &BoardReadQuery {
                limit: Some(2),
                ..Default::default()
            },
        )?
        .posts)
    })?;
    let (kept, vals, stopped) = budget_read_posts(two_posts, 2_000, 100)?;
    assert_eq!(kept.len(), 1);
    assert_eq!(vals.len(), 1);
    assert!(stopped);
    assert_eq!(kept[0].id, s1_ids[0]);
    Ok(())
}
