use super::*;

#[test]
fn native_fallback_prompt_protects_latest_assistant_reply_in_normal_and_compact_modes() {
    let empty_memory = memory::MemoryContextSlice::default();
    let older = labeled("OLD_HEAD:", 'a', ":OLD_TAIL", 3_000);
    let mid_latest = labeled("MID_HEAD:", 'b', ":MID_REC", 3_200);
    let (prompt_mid, has_history) = build_native_fallback_prompt(
        &empty_memory,
        None,
        vec![
            json!({"id": 1, "role": "assistant", "content": older}),
            json!({"id": 2, "role": "assistant", "content": mid_latest}),
        ],
        &[],
        "按推荐来".into(),
        false,
    );
    assert!(has_history);
    assert!(prompt_mid.contains(&mid_latest));
    assert!(prompt_mid.contains("OLD_HEAD:"));
    assert!(prompt_mid.contains("...[已截断]"));
    assert!(!prompt_mid.contains(":OLD_TAIL"));

    let long_latest = labeled("LONG_HEAD:", 'c', ":FINAL_REC", 5_200);
    let (prompt_long, has_history) = build_native_fallback_prompt(
        &empty_memory,
        None,
        vec![
            json!({"id": 1, "role": "lead", "content": older}),
            json!({"id": 2, "role": "lead", "content": long_latest}),
        ],
        &[],
        "继续".into(),
        false,
    );
    assert!(has_history);
    assert!(prompt_long.contains("LONG_HEAD:"));
    assert!(prompt_long.contains("\n...[已截断]...\n"));
    assert!(prompt_long.contains(":FINAL_REC"));
    assert!(!prompt_long.contains(":OLD_TAIL"));

    let (prompt_compact, has_history) = build_native_fallback_prompt(
        &empty_memory,
        None,
        vec![
            json!({"id": 1, "role": "lead", "content": older}),
            json!({"id": 2, "role": "lead", "content": long_latest}),
        ],
        &[],
        "继续".into(),
        true,
    );
    assert!(has_history);
    assert!(prompt_compact.contains("LONG_HEAD:"));
    assert!(prompt_compact.contains("\n...[已截断]...\n"));
    assert!(prompt_compact.contains(":FINAL_REC"));
    assert!(!prompt_compact.contains(":OLD_TAIL"));
    let history_part = prompt_compact.strip_suffix("\n\n继续").unwrap();
    let body = history_part.strip_prefix("近期对话历史：\n").unwrap();
    assert_eq!(
        body.chars().count(),
        "助手：".chars().count() * 2 + 1 + NATIVE_COMPACT_HISTORY_TOTAL_CHARS
    );
}

#[test]
fn prepare_native_direct_exempts_latest_non_user_from_sql_truncation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    let older = labeled("OLD_NATIVE:", 'a', ":OLD_NATIVE_TAIL", 5_200);
    let latest = labeled("LATEST_NATIVE:", 'b', ":LATEST_NATIVE_REC", 5_200);
    let source = st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,analyzing,analysis)
             VALUES('native','root','','main','base',1,'tok')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native','lead',?)",
            [&older],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native','user','追问')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native','assistant',?)",
            [&latest],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native','user','按推荐来')",
            [],
        )?;
        Ok(db.last_insert_rowid())
    })?;

    let make_analysis = || Analysis {
        st: Arc::clone(&st),
        session: "native".into(),
        root: "root".into(),
        token: "tok".into(),
        source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    };

    let normal = make_analysis().prepare_native_direct(None)?;
    let PreparedMode::NativeDirect {
        prompt: normal_prompt,
        sync_mode: normal_mode,
    } = normal.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(normal_mode, "fallback");
    assert!(normal_prompt.contains("LATEST_NATIVE:"));
    assert!(normal_prompt.contains("\n...[已截断]...\n"));
    assert!(normal_prompt.contains(":LATEST_NATIVE_REC"));
    assert!(normal_prompt.contains("OLD_NATIVE:"));
    assert!(!normal_prompt.contains(":OLD_NATIVE_TAIL"));

    let compact = make_analysis().prepare_native_direct(Some(provider::Recovery::Compact))?;
    let PreparedMode::NativeDirect {
        prompt: compact_prompt,
        sync_mode: compact_mode,
    } = compact.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(compact_mode, "fallback");
    assert!(compact_prompt.contains("LATEST_NATIVE:"));
    assert!(compact_prompt.contains("\n...[已截断]...\n"));
    assert!(compact_prompt.contains(":LATEST_NATIVE_REC"));
    assert!(!compact_prompt.contains(":OLD_NATIVE_TAIL"));
    assert!(compact_prompt.chars().count() < normal_prompt.chars().count());
    Ok(())
}

#[test]
fn prepare_native_direct_includes_recent_completed_task_summaries_and_skips_when_resuming()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    let long_direct_summary = labeled("DIRECT_HEAD:", 'd', ":DIRECT_TAIL", 500);
    let source = st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,analyzing,analysis)
             VALUES('native_tasks','root','','main','base',1,'tok')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native_tasks','user','帮我调研并修改')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native_tasks','lead','已派发只读和直改任务')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('native_tasks','user','切回原生对话后总结一下')",
            [],
        )?;
        let source = db.last_insert_rowid();

        let ro_def = json!({"key":"audit","title":"只读调研","delivery":"调研","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null,"workspace":"readonly"});
        let direct_def = json!({"key":"patch","title":"原地修复","delivery":"修改","dependsOn":["audit"],"paths":["a.rs"],"reusePaths":[],"reuseAttempt":null,"workspace":"direct"});
        let old_def = json!({"key":"superseded","title":"旧任务","delivery":"旧","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null,"workspace":"direct"});
        let failed_def = json!({"key":"broken","title":"失败任务","delivery":"失败","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null,"workspace":"direct"});
        let blank_def = json!({"key":"blank","title":"空摘要","delivery":"空","dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null,"workspace":"readonly"});

        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled)
             VALUES('t_ro','native_tasks','audit',?1,0,'artifact_ready',1),
                   ('t_direct','native_tasks','patch',?2,1,'artifact_ready',1),
                   ('t_old','native_tasks','superseded',?3,2,'artifact_ready',0),
                   ('t_failed','native_tasks','broken',?4,3,'failed',1),
                   ('t_blank','native_tasks','blank',?5,4,'artifact_ready',1)",
            params![
                ro_def.to_string(),
                direct_def.to_string(),
                old_def.to_string(),
                failed_def.to_string(),
                blank_def.to_string(),
            ],
        )?;
        db.execute(
            "INSERT INTO timeline(requirement,task,attempt,at,event)
             VALUES('native_tasks','t_ro','a1',1,?1),
                   ('native_tasks','t_ro','a2',2,?2),
                   ('native_tasks','t_direct','a3',3,?3),
                   ('native_tasks','t_old','a4',4,?4),
                   ('native_tasks','t_failed','a5',5,?5),
                   ('native_tasks','t_blank','a6',6,?6)",
            params![
                json!({"kind":"summary","text":"过期的调研结论"}).to_string(),
                json!({"kind":"summary","text":"最新调研结论：发现模式切换限制"}).to_string(),
                json!({"kind":"summary","text":long_direct_summary}).to_string(),
                json!({"kind":"summary","text":"被替换任务摘要"}).to_string(),
                json!({"kind":"summary","text":"失败任务摘要"}).to_string(),
                json!({"kind":"summary","text":" \n\t "}).to_string(),
            ],
        )?;
        Ok(source)
    })?;

    let make_analysis = || Analysis {
        st: Arc::clone(&st),
        session: "native_tasks".into(),
        root: "root".into(),
        token: "tok".into(),
        source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    };

    let normal = make_analysis().prepare_native_direct(None)?;
    let PreparedMode::NativeDirect {
        prompt: normal_prompt,
        sync_mode: normal_mode,
    } = normal.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(normal_mode, "fallback");
    assert!(normal_prompt.contains("近期对话历史：\n"));
    assert!(normal_prompt.contains("近期已完成任务摘要：\n"));
    let ro_pos = normal_prompt
        .find("- [readonly] 只读调研（audit）：最新调研结论：发现模式切换限制")
        .context("missing readonly summary")?;
    let direct_pos = normal_prompt
        .find("- [direct] 原地修复（patch）：DIRECT_HEAD:")
        .context("missing direct summary")?;
    assert!(
        ro_pos < direct_pos,
        "completed summaries should stay chronological"
    );
    assert!(normal_prompt.contains("...[已截断]"));
    assert!(!normal_prompt.contains(":DIRECT_TAIL"));
    assert!(!normal_prompt.contains("过期的调研结论"));
    assert!(!normal_prompt.contains("被替换任务摘要"));
    assert!(!normal_prompt.contains("失败任务摘要"));
    assert!(!normal_prompt.contains("空摘要"));
    assert!(normal_prompt.ends_with("\n\n切回原生对话后总结一下"));

    let compact = make_analysis().prepare_native_direct(Some(provider::Recovery::Compact))?;
    let PreparedMode::NativeDirect {
        prompt: compact_prompt,
        sync_mode: compact_mode,
    } = compact.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(compact_mode, "fallback");
    assert!(compact_prompt.contains("近期已完成任务摘要：\n"));
    assert!(compact_prompt.contains("最新调研结论：发现模式切换限制"));
    assert!(compact_prompt.chars().count() < normal_prompt.chars().count());

    let thread_id = uuid::Uuid::new_v4().to_string();
    st.write_silent(|db| {
        storage::commit(
            db,
            "native_tasks",
            "tok",
            &storage::CoordinatorState {
                provider: "codex".into(),
                model: None,
                thread: thread_id,
                protocol_version: session::NATIVE_DIRECT_PROTOCOL_VERSION,
                last_message_id: source - 1,
                context_snapshot: json!({}),
                valid: true,
            },
        )?;
        Ok(())
    })?;
    let resumed = make_analysis().prepare_native_direct(None)?;
    let PreparedMode::NativeDirect {
        prompt: resumed_prompt,
        sync_mode: resumed_mode,
    } = resumed.mode
    else {
        anyhow::bail!("expected native direct mode");
    };
    assert_eq!(resumed_mode, "resume");
    assert_eq!(resumed_prompt, "切回原生对话后总结一下");
    Ok(())
}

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
            "INSERT INTO messages(requirement,role,content) VALUES('native_fb','user','回退续问')",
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
    let pinned_pos = start_prompt
        .find("STRICT 表规范")
        .context("missing pinned active memory")?;
    let active_pos = start_prompt
        .find("普通生效踩坑")
        .context("missing non-pinned active memory")?;
    assert!(
        pinned_pos < active_pos,
        "pinned memories should appear first"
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
    assert!(fb_prompt.contains("STRICT 表规范"));
    assert!(fb_prompt.contains("普通生效踩坑"));
    assert!(fb_prompt.ends_with("\n\n回退续问"));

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
                    tags: vec![],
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
    let full_large = Analysis {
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
    .prepare_native_direct(None)?;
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

    // 4. Resumed thread skips re-injecting repo memory and history.
    let thread_id = uuid::Uuid::new_v4().to_string();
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
                context_snapshot: json!({}),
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
    assert_eq!(resume_prompt, "回退续问");
    Ok(())
}

#[test]
fn coordinator_prepare_injects_active_repo_memory_and_supports_incremental_diff() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    let (msg1, msg2, pinned_id, active_id) = st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,analyzing,analysis)
             VALUES('coord_mem','root','','main','base',1,'tok')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_mem','user','规划方案')",
            [],
        )?;
        let msg1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('coord_mem','user','补充细节')",
            [],
        )?;
        let msg2 = db.last_insert_rowid();
        let pinned = memory::create(
            db,
            "root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Architecture,
                title: "薄门面拆分".into(),
                body: "保留对外导出零破坏。".into(),
                tags: vec!["rust".into()],
                pinned: true,
                status: Some(memory::RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        let active = memory::create(
            db,
            "root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Convention,
                title: "增量同步字段".into(),
                body: "camelCase 序列化。".into(),
                tags: vec![],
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
                kind: memory::RepoMemoryKind::Pitfall,
                title: "待审提议".into(),
                body: "不应该进入协调员上下文".into(),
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
        Ok((msg1, msg2, pinned.id, active.id))
    })?;

    let prepared1 = Analysis {
        st: Arc::clone(&st),
        session: "coord_mem".into(),
        root: "root".into(),
        token: "tok".into(),
        source: msg1,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord1) = prepared1.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload1: Value =
        serde_json::from_str(coord1.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(payload1["repoMemory"]["totalMatching"], 2);
    let items1 = payload1["repoMemory"]["items"]
        .as_array()
        .context("missing repoMemory items")?;
    assert_eq!(items1.len(), 2);
    assert_eq!(items1[0]["id"], pinned_id);
    assert_eq!(items1[0]["pinned"], true);
    assert_eq!(items1[1]["id"], active_id);

    // Commit turn 1 snapshot, archive active_id, and confirm turn 2 sends only removedIds.
    let thread_id = uuid::Uuid::new_v4().to_string();
    st.write_silent(|db| {
        storage::commit(
            db,
            "coord_mem",
            "tok",
            &storage::CoordinatorState {
                provider: prepared1.lead.provider.clone(),
                model: prepared1.lead.model.clone(),
                thread: thread_id,
                protocol_version: PROTOCOL_VERSION,
                last_message_id: msg1,
                context_snapshot: serde_json::to_value(&coord1.snapshot)?,
                valid: true,
            },
        )?;
        memory::set_status(db, "root", &active_id, memory::RepoMemoryStatus::Archived)?;
        Ok(())
    })?;

    let prepared2 = Analysis {
        st: Arc::clone(&st),
        session: "coord_mem".into(),
        root: "root".into(),
        token: "tok".into(),
        source: msg2,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord2) = prepared2.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    assert_eq!(coord2.sync_mode, "incremental");
    let payload2: Value =
        serde_json::from_str(coord2.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(
        payload2["repoMemory"],
        json!({
            "removedIds": [active_id],
            "totalMatching": 1
        })
    );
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
                // Read-only coordinator token must reject board_post and canvas_upsert.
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
                                "body": "只读协调员禁止通过 MCP 发帖"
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
            "context_search",
            "context_read",
            "canvas_list",
            "canvas_read"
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
            "canvas_upsert"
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
fn build_coordinator_context_and_project_history_project_verification_records_compatibly()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    let (source, new_fail_id, legacy_fail_id, decision_id, pass_id) = st.write("/repo", |db| {
        db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES('s_ver_hist','/repo','验证历史结构化投影','artifact_ready',2,'main','base','cand-2')",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_ver_hist','user','排查最近验证历史')",
            [],
        )?;
        let source = db.last_insert_rowid();

        let full_log = format!(
            "HEAD\n{}\nHIDDEN_MIDDLE_STACK_3311\n{}\nTAIL_ERR: token check failed",
            "a".repeat(25_000),
            "b".repeat(25_000)
        );
        let full_chars = full_log.chars().count();
        let new_fail_id = crate::repo::log_with_output(
            db,
            "s_ver_hist",
            None,
            Some("build:1"),
            &json!({
                "kind": "verification",
                "status": "failed",
                "passed": false,
                "candidate": "cand-1",
                "command": "cargo test --lib",
                "failedCommand": "cargo test --lib auth",
                "exitCode": 101,
                "failedPhase": "模块检查",
                "firstFailedCase": "auth::tests::token_check",
                "failedCases": ["auth::tests::token_check"],
                "lastObservedState": "idle",
                "diagnostics": [{
                    "severity": "error",
                    "file": "src/auth.rs",
                    "line": 42,
                    "code": "E0001",
                    "message": "token mismatch"
                }],
                "keyTail": "TAIL_ERR: token check failed",
                "error": "候选验证失败：cargo test --lib auth: 退出码 101: TAIL_ERR: token check failed",
                "fullLogChars": full_chars,
                "fullOutputChars": full_chars,
                "hasFullLog": true,
                "errorFingerprint": "fp-structured-1"
            }),
            Some(&full_log),
        )?;

        // Legacy raw verification failure row without keyTail / exitCode / hasFullLog.
        let legacy_raw_error = format!(
            "候选验证失败：cargo test legacy: 退出码 2: test legacy::broken ... FAILED\n{}\nLEGACY_TAIL_900",
            "m".repeat(5_500)
        );
        let legacy_fail_id = crate::repo::log_returning_id(
            db,
            "s_ver_hist",
            None,
            Some("build:0"),
            &json!({
                "kind": "verification",
                "status": "failed",
                "passed": false,
                "candidate": "cand-0",
                "command": "cargo test legacy",
                "error": legacy_raw_error
            }),
        )?;

        let decision_id = crate::repo::log_returning_id(
            db,
            "s_ver_hist",
            None,
            Some("build:2"),
            &json!({
                "kind": "verification_decision",
                "candidate": "cand-2",
                "command": "cargo test --lib",
                "reused": false,
                "text": "首次执行此次交付验证"
            }),
        )?;

        let pass_id = crate::repo::log_returning_id(
            db,
            "s_ver_hist",
            None,
            Some("build:2"),
            &json!({
                "kind": "verification",
                "status": "passed",
                "passed": true,
                "candidate": "cand-2",
                "command": "cargo test --lib"
            }),
        )?;

        Ok((source, new_fail_id, legacy_fail_id, decision_id, pass_id))
    })?;

    let mut ctx = st.read_snapshot(|db| {
        let r = crate::repo::session(db, "s_ver_hist")?;
        crate::repo::build_coordinator_context(db, "s_ver_hist", &r, source, &AnalysisKind::Normal)
    })?;

    let ver_items = ctx["verification"]
        .as_array()
        .context("missing verification array")?;
    assert_eq!(ver_items.len(), 4);

    // 1. New structured verification record.
    assert_eq!(ver_items[0]["id"], new_fail_id);
    assert_eq!(ver_items[0]["timelineId"], new_fail_id);
    assert_eq!(ver_items[0]["exitCode"], 101);
    assert_eq!(ver_items[0]["firstFailedCase"], "auth::tests::token_check");
    assert_eq!(ver_items[0]["hasFullLog"], true);
    assert_eq!(ver_items[0]["errorFingerprint"], "fp-structured-1");
    assert!(ver_items[0].get("error").is_none());
    let new_tail = ver_items[0]["keyTail"].as_str().context("new keyTail")?;
    assert!(new_tail.chars().count() <= crate::prompts::COORDINATOR_VERIFICATION_ITEM_MAX_CHARS);
    assert!(
        !ver_items[0]
            .to_string()
            .contains("HIDDEN_MIDDLE_STACK_3311")
    );

    // 2. Legacy raw verification record is compatibly projected.
    assert_eq!(ver_items[1]["id"], legacy_fail_id);
    assert_eq!(ver_items[1]["timelineId"], legacy_fail_id);
    assert_eq!(ver_items[1]["exitCode"], 2);
    assert_eq!(ver_items[1]["firstFailedCase"], "legacy::broken");
    assert_eq!(ver_items[1]["hasFullLog"], false);
    assert!(ver_items[1]["fullLogChars"].as_u64().unwrap_or(0) > 5_000);
    assert!(ver_items[1].get("error").is_none());
    let leg_tail = ver_items[1]["keyTail"].as_str().context("legacy keyTail")?;
    assert!(leg_tail.chars().count() <= crate::prompts::COORDINATOR_VERIFICATION_ITEM_MAX_CHARS);
    assert!(leg_tail.contains("LEGACY_TAIL_900"));

    // 3. verification_decision preserved compatibly.
    assert_eq!(ver_items[2]["id"], decision_id);
    assert_eq!(ver_items[2]["kind"], "verification_decision");
    assert_eq!(ver_items[2]["reused"], false);
    assert_eq!(ver_items[2]["reason"], "首次执行此次交付验证");

    // 4. Passed verification record stays compact.
    assert_eq!(ver_items[3]["id"], pass_id);
    assert_eq!(ver_items[3]["timelineId"], pass_id);
    assert_eq!(ver_items[3]["status"], "passed");
    assert_eq!(ver_items[3]["passed"], true);

    // Full + incremental coordinator_model_context projection preserves ids and elides unchanged entries.
    fn prompt_for(context: &Value) -> crate::prompts::CoordinatorPrompt<'_> {
        crate::prompts::CoordinatorPrompt {
            mode: crate::prompts::CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context,
        }
    }
    let full = crate::prompts::coordinator_model_context(
        &prompt_for(&ctx),
        None,
        crate::prompts::context::ContextWindow {
            size: 64_000,
            used: 0,
        },
    );
    assert_eq!(full.snapshot.max_verification_id(), pass_id);
    let projected = full.payload["verification"]
        .as_array()
        .context("missing projected verification")?;
    assert_eq!(projected.len(), 4);
    assert_eq!(projected[0]["id"], new_fail_id);
    assert_eq!(projected[1]["id"], legacy_fail_id);
    assert!(projected[0].get("error").is_none());
    assert!(projected[1].get("error").is_none());

    ctx["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": source + 1, "role": "user", "content": "继续"}));
    let delta = crate::prompts::coordinator_model_context(
        &prompt_for(&ctx),
        Some(full.snapshot),
        crate::prompts::context::ContextWindow {
            size: 64_000,
            used: 4_000,
        },
    );
    assert!(delta.payload.get("verification").is_none());

    // Capsule watermark trims pre-watermark verification records accurately by id.
    ctx["sessionCapsule"] = json!({
        "version": 1,
        "source": "deterministic",
        "watermarks": {"messageId": 0, "postId": 0, "timelineId": legacy_fail_id},
        "goal": "验证历史结构化投影",
        "decisions": [],
        "constraints": [],
        "progress": [],
        "pitfalls": [],
        "openItems": [],
        "updatedAt": 100
    });
    let wm_full = crate::prompts::coordinator_model_context(
        &prompt_for(&ctx),
        None,
        crate::prompts::context::ContextWindow {
            size: 64_000,
            used: 0,
        },
    );
    let wm_ids: Vec<i64> = wm_full.payload["verification"]
        .as_array()
        .context("missing watermarked verification")?
        .iter()
        .filter_map(|v| v["id"].as_i64())
        .collect();
    assert_eq!(wm_ids, vec![decision_id, pass_id]);
    Ok(())
}

#[test]
fn coordinator_resume_slims_unchanged_rules_and_schema_resends_on_drift_and_meters_prompt_bytes()
-> Result<()> {
    use crate::prompts::{
        CoordinatorMode, CoordinatorPrompt, SkillReference,
        context::{ContextWindow, coordinator_schema_digest},
        coordinator_system_digest, is_coordinator_slim_resume_system_prompt,
    };
    use std::sync::Mutex;

    // 1. Lockstep digest check: coordinator_schema_digest tracks DecisionProtocol::new(input)?.schema
    //    across scene switches, targetTaskId list mutations, history state, and task skills.
    let base_ctx = json!({
        "session": {"id": "s", "rev": 1, "state": "artifact_ready", "candidate": null, "plan": null, "question": null},
        "messages": [{"id": 1, "role": "user", "content": "规划方案"}],
        "tasks": []
    });
    let full_ctx = json!({
        "session": {"id": "s", "rev": 1, "state": "artifact_ready", "candidate": "sha-1", "plan": null, "question": null},
        "messages": [{"id": 1, "role": "user", "content": "规划方案"}],
        "tasks": []
    });
    let tasks_one_ctx = json!({
        "session": {"id": "s", "rev": 1, "state": "running", "candidate": null, "plan": null, "question": null},
        "messages": [{"id": 1, "role": "user", "content": "继续"}],
        "tasks": [{"id": "t1"}]
    });
    let tasks_two_ctx = json!({
        "session": {"id": "s", "rev": 1, "state": "running", "candidate": null, "plan": null, "question": null},
        "messages": [{"id": 1, "role": "user", "content": "继续"}],
        "tasks": [{"id": "t1"}, {"id": "t2"}]
    });
    let target_ctx = json!({
        "session": {"id": "s", "rev": 1, "state": "running", "candidate": null, "plan": null, "question": null},
        "messages": [{"id": 1, "role": "user", "content": "任务追问"}],
        "tasks": [{"id": "t1"}],
        "targetTask": {"id": "t1"}
    });
    let simplify_skills = ["simplify".to_owned()];
    let skill_ref_a = [SkillReference::new("review", "审查规范 A")];
    let skill_ref_b = [SkillReference::new("review", "审查规范 B")];

    let variants = [
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &base_ctx,
        },
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &full_ctx,
        },
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &tasks_one_ctx,
        },
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &tasks_two_ctx,
        },
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &simplify_skills,
            skills: &[],
            handoff_section: "",
            context: &tasks_two_ctx,
        },
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: true,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &base_ctx,
        },
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &target_ctx,
        },
        CoordinatorPrompt {
            mode: CoordinatorMode::BoardEscalation,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &tasks_one_ctx,
        },
    ];
    for (i, a) in variants.iter().enumerate() {
        let schema_a = DecisionProtocol::new(a)?.schema;
        let digest_a = coordinator_schema_digest(a);
        for b in &variants[i + 1..] {
            let schema_b = DecisionProtocol::new(b)?.schema;
            let digest_b = coordinator_schema_digest(b);
            assert_eq!(
                schema_a == schema_b,
                digest_a == digest_b,
                "schema digest equivalence violated"
            );
        }
    }
    let sys_with_a = coordinator_system_digest(&CoordinatorPrompt {
        skills: &skill_ref_a,
        ..variants[0]
    });
    let sys_with_b = coordinator_system_digest(&CoordinatorPrompt {
        skills: &skill_ref_b,
        ..variants[0]
    });
    assert_ne!(sys_with_a, sys_with_b);

    // 2. End-to-end Analysis persistence & promptBytes metering across New -> unchanged Resume ->
    //    targetTaskId list change -> unchanged Resume -> scene switch (Grill).
    #[derive(Debug)]
    struct CapturedCall {
        is_resume: bool,
        system_prompt: Option<String>,
        schema: String,
        slim: bool,
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let captured = Arc::new(Mutex::new(Vec::<CapturedCall>::new()));
    let thread_id = uuid::Uuid::new_v4().to_string();

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let captured = Arc::clone(&captured);
        let thread_id = thread_id.clone();
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
            let is_resume = matches!(session, AgentSession::Resume { .. });
            let slim = is_resume
                && invocation
                    .system_prompt
                    .is_some_and(is_coordinator_slim_resume_system_prompt);
            let schema = invocation.schema.unwrap_or_default().to_owned();
            let schema_bytes = if slim {
                0
            } else {
                crate::prompts::acp_schema_instruction(&schema).len()
            };
            captured.lock().unwrap().push(CapturedCall {
                is_resume,
                system_prompt: invocation.system_prompt.map(str::to_owned),
                schema,
                slim,
            });
            emit(json!({"kind": "thread", "thread": thread_id}));
            emit(json!({
                "kind": "usage_request",
                "model": "gemini-3-pro",
                "schemaBytes": schema_bytes
            }));
            emit(json!({
                "kind": "usage",
                "input": 2_000,
                "cached": 1_500,
                "output": 120,
                "inputIncludesCache": true
            }));
            emit(json!({"kind": "context_usage", "used": 10_000, "size": 200_000}));

            let reply = if invocation.prompt.contains("进入方案拷问") {
                json!({
                    "intent": "clarify",
                    "title": "拷问澄清",
                    "message": "请确认范围",
                    "question": {
                        "mode": "single",
                        "prompt": "确认方案边界？",
                        "options": ["方案 A", "方案 B"],
                        "recommendedIndex": 0,
                        "recommendation": "改动更小"
                    },
                    "discussion": {
                        "status": "awaitingAnswer",
                        "summary": "",
                        "confirmedItems": ["保留向后兼容"]
                    },
                    "fullTest": false,
                    "reviewTests": false,
                    "cancelTasks": [],
                    "tasks": [],
                    "fanOut": [],
                    "boardPosts": []
                })
            } else {
                json!({
                    "intent": "reply",
                    "title": "分析回复",
                    "message": "已完成协调员判断",
                    "question": null,
                    "targetTaskId": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "cancelTasks": [],
                    "tasks": [],
                    "fanOut": [],
                    "boardPosts": []
                })
            };
            Ok(reply.to_string())
        }));
    }

    let agy_cfg =
        json!({"provider": "antigravity", "model": "gemini-3-pro", "effort": null}).to_string();
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,lead_config,worker_config)
             VALUES('coord_slim_e2e',?,'续聊瘦身验收','draft',1,'main','',?2,?2)",
            params![&root, &agy_cfg],
        )?;
        Ok(())
    })?;

    // Turn 1: New thread -> full rules + full schemaBytes, persists systemDigest & schemaDigest.
    run_scripted_turn(&st, &root, "coord_slim_e2e", "tok-s1", "先讨论整体架构")?;
    let (snap1, analysis1) = st.read(|db| {
        let saved = storage::load(db, "coord_slim_e2e")?.context("missing saved turn 1")?;
        let snap: crate::prompts::context::ContextSnapshot =
            serde_json::from_value(saved.context_snapshot)?;
        let analysis = usage::analysis(db, "coord_slim_e2e", "tok-s1")?.context("missing a1")?;
        Ok((snap, analysis))
    })?;
    assert!(!snap1.system_digest.is_empty());
    assert!(!snap1.schema_digest.is_empty());
    assert!(analysis1["promptBytes"]["schema"].as_u64().unwrap() > 1_000);
    let prefix_bytes_1 = analysis1["promptBytes"]["prefixAndSkills"]
        .as_u64()
        .unwrap();
    assert!(prefix_bytes_1 > 4_000);

    // Turn 2: Same scene (Planning) & empty tasks -> slim rules + schemaBytes == 0, preserves digests.
    run_scripted_turn(&st, &root, "coord_slim_e2e", "tok-s2", "补充一个边界问题")?;
    let (snap2, analysis2) = st.read(|db| {
        let saved = storage::load(db, "coord_slim_e2e")?.context("missing saved turn 2")?;
        let snap: crate::prompts::context::ContextSnapshot =
            serde_json::from_value(saved.context_snapshot)?;
        let analysis = usage::analysis(db, "coord_slim_e2e", "tok-s2")?.context("missing a2")?;
        Ok((snap, analysis))
    })?;
    assert_eq!(snap2.system_digest, snap1.system_digest);
    assert_eq!(snap2.schema_digest, snap1.schema_digest);
    assert_eq!(analysis2["promptBytes"]["schema"], json!(0));
    assert_eq!(analysis2["promptBytes"]["hostConstraints"], json!(0));
    let prefix_bytes_2 = analysis2["promptBytes"]["prefixAndSkills"]
        .as_u64()
        .unwrap();
    assert!(
        prefix_bytes_2 * 3 < prefix_bytes_1,
        "expected dramatic prefix reduction: {prefix_bytes_2} vs {prefix_bytes_1}"
    );

    // Seed active task t1 -> Turn 3 sees tasks=["t1"], re-sends full rules + schema and updates digests.
    st.write(&root, |db| {
        let def1 = json!({
            "key": "task-1",
            "title": "子任务1",
            "delivery": "只读调研1",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled)
             VALUES('t_slim_1','coord_slim_e2e','task-1',?1,0,'artifact_ready',1)",
            [def1.to_string()],
        )?;
        Ok(())
    })?;
    run_scripted_turn(&st, &root, "coord_slim_e2e", "tok-s3", "查看 t_slim_1 结论")?;
    let (snap3, analysis3) = st.read(|db| {
        let saved = storage::load(db, "coord_slim_e2e")?.context("missing saved turn 3")?;
        let snap: crate::prompts::context::ContextSnapshot =
            serde_json::from_value(saved.context_snapshot)?;
        let analysis = usage::analysis(db, "coord_slim_e2e", "tok-s3")?.context("missing a3")?;
        Ok((snap, analysis))
    })?;
    assert_ne!(snap3.system_digest, snap2.system_digest);
    assert_ne!(snap3.schema_digest, snap2.schema_digest);
    assert!(analysis3["promptBytes"]["schema"].as_u64().unwrap() > 1_000);

    // Seed second active task t2 -> Turn 4 has IDENTICAL rule prose (route_by_id & has_history already true),
    // ONLY targetTaskId enum in DecisionProtocol.schema changed! Must still resend full rules + schema!
    st.write(&root, |db| {
        let def2 = json!({
            "key": "task-2",
            "title": "子任务2",
            "delivery": "只读调研2",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled)
             VALUES('t_slim_2','coord_slim_e2e','task-2',?1,1,'artifact_ready',1)",
            [def2.to_string()],
        )?;
        Ok(())
    })?;
    run_scripted_turn(&st, &root, "coord_slim_e2e", "tok-s4", "综合两个任务结果")?;
    let (snap4, analysis4) = st.read(|db| {
        let saved = storage::load(db, "coord_slim_e2e")?.context("missing saved turn 4")?;
        let snap: crate::prompts::context::ContextSnapshot =
            serde_json::from_value(saved.context_snapshot)?;
        let analysis = usage::analysis(db, "coord_slim_e2e", "tok-s4")?.context("missing a4")?;
        Ok((snap, analysis))
    })?;
    assert_eq!(snap4.system_digest, snap3.system_digest);
    assert_ne!(snap4.schema_digest, snap3.schema_digest);
    assert!(analysis4["promptBytes"]["schema"].as_u64().unwrap() > 1_000);

    // Turn 5: Unchanged with [t_slim_1, t_slim_2] -> slims again!
    run_scripted_turn(&st, &root, "coord_slim_e2e", "tok-s5", "再确认一个细节")?;
    let analysis5 =
        st.read(|db| usage::analysis(db, "coord_slim_e2e", "tok-s5")?.context("missing a5"))?;
    assert_eq!(analysis5["promptBytes"]["schema"], json!(0));
    assert_eq!(
        analysis5["promptBytes"]["prefixAndSkills"],
        json!(prefix_bytes_2)
    );

    // Turn 6: Scene switch to Grill ($grill-me) -> automatically resends full Grill rules + Discussion schema!
    run_scripted_turn(
        &st,
        &root,
        "coord_slim_e2e",
        "tok-s6",
        "$grill-me 进入方案拷问",
    )?;
    let (snap6, analysis6) = st.read(|db| {
        let saved = storage::load(db, "coord_slim_e2e")?.context("missing saved turn 6")?;
        let snap: crate::prompts::context::ContextSnapshot =
            serde_json::from_value(saved.context_snapshot)?;
        let analysis = usage::analysis(db, "coord_slim_e2e", "tok-s6")?.context("missing a6")?;
        Ok((snap, analysis))
    })?;
    assert_ne!(snap6.system_digest, snap4.system_digest);
    assert_ne!(snap6.schema_digest, snap4.schema_digest);
    assert!(analysis6["promptBytes"]["schema"].as_u64().unwrap() > 1_000);

    let calls = captured.lock().unwrap();
    assert_eq!(calls.len(), 6);
    assert!(!calls[0].is_resume && !calls[0].slim);
    assert!(calls[1].is_resume && calls[1].slim);
    let sys_turn2 = calls[1].system_prompt.as_deref().context("turn 2 sys")?;
    assert!(sys_turn2.contains("本轮为增量上下文"));
    assert!(sys_turn2.contains("严禁修改工作区任何文件"));
    assert!(sys_turn2.contains("Decision JSON Schema"));
    assert!(!sys_turn2.contains("按独立交付单元拆分 tasks"));
    assert!(!sys_turn2.contains("context_search"));
    assert!(calls[2].is_resume && !calls[2].slim);
    assert!(calls[2].schema.contains("t_slim_1"));
    assert!(calls[3].is_resume && !calls[3].slim);
    assert!(calls[3].schema.contains("t_slim_2"));
    assert!(calls[4].is_resume && calls[4].slim);
    assert!(calls[5].is_resume && !calls[5].slim);
    assert!(
        calls[5]
            .system_prompt
            .as_deref()
            .unwrap_or_default()
            .contains("confirmedItems")
    );
    let _ = ContextWindow::default();
    Ok(())
}
