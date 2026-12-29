use super::*;

#[test]
fn prepare_native_direct_injects_active_repo_memory_on_startup_and_fallback_and_skips_on_resume()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    let (startup_source, fallback_source) = st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute("INSERT INTO projects VALUES('other-root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,analyzing,analysis)
             VALUES('native_start','root','','main','base',1,'tok1'),
                   ('native_fb','root','','main','base',1,'tok2')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native_start','user','首次提问')",
            [],
        )?;
        let startup_source = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native_fb','user','之前的问题')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native_fb','assistant','之前的回答')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native_fb','user','回退续问 schema migration')",
            [],
        )?;
        let fallback_source = db.last_insert_rowid();

        memory::create(
            db,
            "root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Architecture,
                title: "STRICT 表规范".into(),
                body: "所有新表必须使用 STRICT 并在迁移中保持幂等。".into(),
                tags: vec!["sqlite".into()],
                pinned: true,
                status: Some(memory::RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Pitfall,
                title: "普通生效踩坑".into(),
                body: "切勿跳过 schema 一致性校验。".into(),
                tags: vec!["migration".into()],
                pinned: false,
                status: Some(memory::RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Convention,
                title: "待审提议不应注入".into(),
                body: "PENDING_SHOULD_NOT_APPEAR".into(),
                tags: vec![],
                pinned: false,
                status: Some(memory::RepoMemoryStatus::Proposed),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Decision,
                title: "归档记忆不应注入".into(),
                body: "ARCHIVED_SHOULD_NOT_APPEAR".into(),
                tags: vec![],
                pinned: false,
                status: Some(memory::RepoMemoryStatus::Archived),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "other-root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Contract,
                title: "跨仓库记忆不应注入".into(),
                body: "OTHER_REPO_SHOULD_NOT_APPEAR".into(),
                tags: vec![],
                pinned: true,
                status: Some(memory::RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        Ok((startup_source, fallback_source))
    })?;

    // 1. Startup turn (no prior history) injects active memories while preserving sync_mode = "direct".
    let startup = Analysis {
        st: Arc::clone(&st),
        session: "native_start".into(),
        root: "root".into(),
        token: "tok1".into(),
        source: startup_source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare_native_direct(None)?;
    let PreparedMode::NativeDirect {
        prompt: start_prompt,
        sync_mode: start_mode,
    } = startup.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(start_mode, "direct");
    assert!(start_prompt.contains("仓库长期记忆"));
    assert!(
        start_prompt.contains("STRICT 表规范"),
        "missing pinned active memory"
    );
    assert!(
        !start_prompt.contains("普通生效踩坑"),
        "unrelated non-pinned active memory should not be injected"
    );
    assert!(!start_prompt.contains("PENDING_SHOULD_NOT_APPEAR"));
    assert!(!start_prompt.contains("ARCHIVED_SHOULD_NOT_APPEAR"));
    assert!(!start_prompt.contains("OTHER_REPO_SHOULD_NOT_APPEAR"));
    assert!(start_prompt.ends_with("\n\n首次提问"));

    // 2. Fallback turn (with prior history) injects active memories ahead of history.
    let fallback = Analysis {
        st: Arc::clone(&st),
        session: "native_fb".into(),
        root: "root".into(),
        token: "tok2".into(),
        source: fallback_source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare_native_direct(None)?;
    let PreparedMode::NativeDirect {
        prompt: fb_prompt,
        sync_mode: fb_mode,
    } = fallback.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(fb_mode, "fallback");
    let mem_pos = fb_prompt
        .find("仓库长期记忆")
        .context("missing repo memory")?;
    let hist_pos = fb_prompt
        .find("近期对话历史：")
        .context("missing history")?;
    assert!(mem_pos < hist_pos);
    let pinned_pos = fb_prompt
        .find("STRICT 表规范")
        .context("missing pinned active memory")?;
    let active_pos = fb_prompt
        .find("普通生效踩坑")
        .context("missing relevant non-pinned active memory")?;
    assert!(
        pinned_pos < active_pos,
        "pinned memories should appear first"
    );
    assert!(fb_prompt.ends_with("\n\n回退续问 schema migration"));

    // 3. Compact recovery keeps active repo memory within the tighter compact budget.
    let compact_source = st.write_silent(|db| {
        for idx in 0..4 {
            memory::create(
                db,
                "root",
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Workflow,
                    title: format!("长流程规范 #{idx}"),
                    body: "流".repeat(900),
                    tags: vec!["migration".into(), "schema".into()],
                    pinned: false,
                    status: Some(memory::RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
        }
        Ok(fallback_source)
    })?;
    let mut full_large_analysis = Analysis {
        st: Arc::clone(&st),
        session: "native_fb".into(),
        root: "root".into(),
        token: "tok2".into(),
        source: compact_source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    };
    let full_large = full_large_analysis.prepare_native_direct(None)?;
    let PreparedMode::NativeDirect {
        prompt: full_large_prompt,
        ..
    } = full_large.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    let compact_fb = Analysis {
        st: Arc::clone(&st),
        session: "native_fb".into(),
        root: "root".into(),
        token: "tok2".into(),
        source: compact_source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare_native_direct(Some(provider::Recovery::Compact))?;
    let PreparedMode::NativeDirect {
        prompt: compact_prompt,
        sync_mode: compact_mode,
    } = compact_fb.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(compact_mode, "fallback");
    assert!(compact_prompt.contains("仓库长期记忆"));
    assert!(compact_prompt.contains("STRICT 表规范"));
    assert!(compact_prompt.contains("因预算省略"));
    assert!(compact_prompt.chars().count() < full_large_prompt.chars().count());

    // 4. Resumed thread skips re-injecting already-injected repo memory and history.
    let thread_id = uuid::Uuid::new_v4().to_string();
    let tracked_snapshot = json!({
        "repoMemory": full_large_analysis.provider_session.native_repo_memories
    });
    st.write_silent(|db| {
        storage::commit(
            db,
            "native_fb",
            "tok2",
            &storage::CoordinatorState {
                provider: fallback.lead.provider.clone(),
                model: None,
                thread: thread_id,
                protocol_version: session::NATIVE_DIRECT_PROTOCOL_VERSION,
                last_message_id: fallback_source - 1,
                context_snapshot: tracked_snapshot,
                valid: true,
            },
        )?;
        Ok(())
    })?;
    let resumed = Analysis {
        st: Arc::clone(&st),
        session: "native_fb".into(),
        root: "root".into(),
        token: "tok2".into(),
        source: fallback_source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare_native_direct(None)?;
    let PreparedMode::NativeDirect {
        prompt: resume_prompt,
        sync_mode: resume_mode,
    } = resumed.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(resume_mode, "resume");
    assert_eq!(resume_prompt, "回退续问 schema migration");
    Ok(())
}

#[test]
fn coordinator_and_native_inject_scoped_board_mcp_tokens_support_recall_and_revoke_on_exit()
-> Result<()> {
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let captured_endpoints = Arc::new(Mutex::new(Vec::<crate::board_mcp::BoardMcpEndpoint>::new()));
    let observed_tools = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let observed_recalls = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let captured_endpoints = Arc::clone(&captured_endpoints);
        let observed_tools = Arc::clone(&observed_tools);
        let observed_recalls = Arc::clone(&observed_recalls);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, inv, _| {
            let payload: Value = serde_json::from_str(inv.prompt)?;
            let route = if payload["currentMessage"]["content"]
                .as_str()
                .is_some_and(|c| c.contains("请核对原生历史原文"))
            {
                "native"
            } else {
                "orchestrate"
            };
            Ok(json!({ "route": route }).to_string())
        }));
        agent.mock_session = Some(Box::new(move |_, invocation, _, board_mcp, _, _, emit| {
            let ep = board_mcp.context("expected BoardMcpEndpoint injected into turn")?;
            captured_endpoints.lock().unwrap().push(ep.clone());

            let (status, list_resp) = mcp_post_sync(
                ep,
                &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
            )?;
            assert_eq!(status, 200);
            let names: Vec<String> = list_resp["result"]["tools"]
                .as_array()
                .context("tools array")?
                .iter()
                .filter_map(|t| t["name"].as_str().map(str::to_owned))
                .collect();
            let is_coord = invocation.schema.is_some();
            observed_tools.lock().unwrap().push(names.clone());

            let (status, search_resp) = mcp_post_sync(
                ep,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "context_search",
                        "arguments": {
                            "query": "ALPHA_NEEDLE_42",
                            "sources": ["messages"]
                        }
                    }
                }),
            )?;
            assert_eq!(status, 200);
            let hit_id = search_resp["result"]["structuredContent"]["hits"][0]["id"]
                .as_str()
                .context("missing recall hit id")?
                .to_owned();
            let (status, read_resp) = mcp_post_sync(
                ep,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "context_read",
                        "arguments": {
                            "source": "message",
                            "id": hit_id,
                            "offsetChars": 0,
                            "maxChars": 4000
                        }
                    }
                }),
            )?;
            assert_eq!(status, 200);
            let content = read_resp["result"]["structuredContent"]["content"]
                .as_str()
                .context("missing context_read content")?
                .to_owned();
            observed_recalls.lock().unwrap().push(content);

            if is_coord {
                let (status, post_resp) = mcp_post_sync(
                    ep,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 4,
                        "method": "tools/call",
                        "params": {
                            "name": "board_post",
                            "arguments": {
                                "kind": "notice",
                                "body": "编排协调员禁止通过 MCP 发帖"
                            }
                        }
                    }),
                )?;
                assert_eq!(status, 200);
                assert_eq!(post_resp["result"]["isError"], true);
                emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                Ok(json!({
                    "intent": "reply",
                    "title": "MCP 接线验证",
                    "message": "已完成无损回查",
                    "question": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "tasks": [],
                    "boardPosts": []
                })
                .to_string())
            } else {
                // NativeChat token keeps board read-only and must reject board_post.
                let (status, post_resp) = mcp_post_sync(
                    ep,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 4,
                        "method": "tools/call",
                        "params": {
                            "name": "board_post",
                            "arguments": {
                                "kind": "notice",
                                "body": "native_chat 禁止发帖"
                            }
                        }
                    }),
                )?;
                assert_eq!(status, 200);
                assert_eq!(post_resp["result"]["isError"], true);
                emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
                Ok("原生对话已完成只读无损回查".into())
            }
        }));
    }

    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('coord_mcp',?,'协调员 MCP 测试','draft',4,'main',''),
                   ('native_mcp',?,'原生 MCP 测试','draft',2,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('coord_mcp','user','历史关键标记 ALPHA_NEEDLE_42 在协调员原文里'),
                   ('native_mcp','user','历史关键标记 ALPHA_NEEDLE_42 在原生对话原文里')",
            [],
        )?;
        Ok(())
    })?;

    run_scripted_turn(&st, &root, "coord_mcp", "tok-c1", "请核对历史原文")?;
    run_scripted_turn(&st, &root, "native_mcp", "tok-n1", "请核对原生历史原文")?;

    let tools = observed_tools.lock().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(
        tools[0],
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

    assert_eq!(
        tools[1],
        vec![
            "board_read",
            "memory_read",
            "context_search",
            "context_read",
            "canvas_list",
            "canvas_read",
            "canvas_upsert",
            "canvas_patch"
        ]
    );

    let recalls = observed_recalls.lock().unwrap();
    assert!(recalls[0].contains("ALPHA_NEEDLE_42 在协调员原文里"));
    assert!(recalls[1].contains("ALPHA_NEEDLE_42 在原生对话原文里"));

    // Both RAII BoardTokenGuards must have revoked their Bearer tokens immediately after invoke.
    let endpoints = captured_endpoints.lock().unwrap();
    assert_eq!(endpoints.len(), 2);
    for ep in endpoints.iter() {
        let (status, _) = mcp_post_sync(
            ep,
            &json!({"jsonrpc": "2.0", "id": 99, "method": "tools/list", "params": {}}),
        )?;
        assert_eq!(status, 401, "revoked token must return HTTP 401");
    }
    Ok(())
}

#[test]
fn native_window_uses_sample_time_and_rejects_model_changes_and_missing_reports() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    let thread = uuid::Uuid::new_v4().to_string();
    let lead = AgentConfig {
        provider: "antigravity".into(),
        model: Some("m1".into()),
        effort: None,
    };
    let changed = AgentConfig {
        model: Some("m2".into()),
        ..lead.clone()
    };
    st.write_silent(|db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,analyzing,analysis)
                    VALUES('win','root','','main','base',1,'token')",
            [],
        )?;
        let mut session = Session::default();
        session.thread = Some(thread.clone());
        let at = crate::state::now() - 1000;
        session.usage = json!({"provider":"antigravity","model":"m1","thread":thread,
            "sampledAt":at,"used":0,"size":100,"source":"reported","origin":"usage_update"});
        session.commit_native_turn(db, "win", "token", 1, &lead)?;
        let mut loaded = Session::load_native(db, "win", 2, &lead)?;
        assert_eq!(loaded.usage["updatedAt"], at);
        assert!(loaded.window().known());
        assert_eq!(loaded.window().used, 0);
        assert!(loaded.allows_hot_capsule_extract(at + 300_000));
        assert!(!loaded.allows_hot_capsule_extract(at + 300_001));
        assert!(!loaded.window_for(&changed).known());
        let switched = Session::load_native(db, "win", 2, &changed)?;
        assert_eq!(switched.thread.as_deref(), Some(thread.as_str()));
        assert!(!switched.window().known());
        loaded.usage = Value::Null;
        loaded.commit_native_turn(db, "win", "token", 2, &lead)?;
        let missing = Session::load_native(db, "win", 3, &lead)?;
        assert!(missing.usage["updatedAt"].is_null());
        assert!(!missing.window().known());
        Ok(())
    })
}

#[test]
fn native_rebuild_fits_history_around_current_message_and_text_attachment() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    let current = "完整输入".repeat(3_800);
    let source = st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,analyzing,analysis)
             VALUES('budget','root','','main','base',1,'token')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('budget','lead',?)",
            ["旧回复".repeat(1_000)],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,attachments)
             VALUES('budget','user',?,?)",
            params![
                current,
                json!([{"path":"work/notes.txt","name":"notes.txt"}]).to_string()
            ],
        )?;
        Ok(db.last_insert_rowid())
    })?;
    let mut analysis = Analysis {
        st,
        session: "budget".into(),
        root: "root".into(),
        token: "token".into(),
        source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    };
    let budget = RequestBudget::rebuilt(ContextWindow::default());
    let PrepareStep::Ready(prepared) = analysis.prepare_native_direct_step(None, Some(budget))?
    else {
        anyhow::bail!("expected a fresh request");
    };
    let PreparedMode::NativeDirect { prompt, .. } = prepared.mode else {
        anyhow::bail!("expected native prompt");
    };
    assert_eq!(prompt, format!("{current}\n\n附件：\n- work/notes.txt"));
    assert!(prepared.images.is_empty());
    let err = analysis.prepare_native_direct_step(Some(provider::Recovery::Compact), None);
    assert!(err.is_err_and(|e| e.to_string().contains("请求预算不足")));
    Ok(())
}
