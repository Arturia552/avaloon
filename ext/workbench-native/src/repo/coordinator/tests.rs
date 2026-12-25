use super::{
    native::{NATIVE_COMPACT_HISTORY_TOTAL_CHARS, build_native_fallback_prompt},
    *,
};
use crate::state::one;

fn labeled(head: &str, fill: char, tail: &str, total_chars: usize) -> String {
    let used = head.chars().count() + tail.chars().count();
    let pad = total_chars.saturating_sub(used);
    let mut out = String::with_capacity(head.len() + tail.len() + pad * fill.len_utf8());
    out.push_str(head);
    for _ in 0..pad {
        out.push(fill);
    }
    out.push_str(tail);
    out
}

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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,analyzing,analysis)
             VALUES('native','root','','main','base',1,1,'tok')",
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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,analyzing,analysis)
             VALUES('native_tasks','root','','main','base',1,1,'tok')",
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
    assert!(ro_pos < direct_pos, "completed summaries should stay chronological");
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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,analyzing,analysis)
             VALUES('native_start','root','','main','base',1,1,'tok1'),
                   ('native_fb','root','','main','base',1,1,'tok2')",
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
    assert!(pinned_pos < active_pos, "pinned memories should appear first");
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
    let mem_pos = fb_prompt.find("仓库长期记忆").context("missing repo memory")?;
    let hist_pos = fb_prompt.find("近期对话历史：").context("missing history")?;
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

struct CaptureBoardHook {
    events: Arc<std::sync::Mutex<Vec<board::BoardEvent>>>,
}

impl board::BoardEventHook for CaptureBoardHook {
    fn on_board_event(&self, _st: &Arc<State>, event: board::BoardEvent) {
        self.events
            .lock()
            .expect("board events lock poisoned")
            .push(event);
    }
}

#[test]
fn enqueue_board_escalation_enforces_cooldown_cap_dedup_queueing_and_ephemeral_thread()
-> Result<()> {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen_ctxs = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let calls = Arc::clone(&calls);
        let seen_ctxs = Arc::clone(&seen_ctxs);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, invocation, _| {
            let ctx: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("context")?)?;
            seen_ctxs.lock().unwrap().push(ctx.clone());
            let idx = calls.fetch_add(1, Ordering::SeqCst) + 1;
            let trigger_post_id = ctx["escalation"]["postId"].as_i64();
            Ok(json!({
                "intent": "reply",
                "title": "升级裁决",
                "message": format!("第 {idx} 次裁决已发布"),
                "question": null,
                "targetTaskId": null,
                "fullTest": false,
                "reviewTests": false,
                "cancelTasks": [],
                "tasks": [],
                "boardPosts": [{
                    "kind": "decision",
                    "body": format!("裁决 #{idx}"),
                    "mentions": ["worker-a"],
                    "replyTo": trigger_post_id,
                    "supersedes": null,
                    "pinned": false
                }]
            })
            .to_string())
        }));
    }

    let captured_events = Arc::new(Mutex::new(Vec::new()));
    st.set_board_event_hook(Arc::new(CaptureBoardHook {
        events: Arc::clone(&captured_events),
    }));

    let (p1_id, p2_id, p3_id, p4_id, p5_id, saved_thread) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('s_esc',?,'测试升级','running',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only)
             VALUES('s_ro',?,'原生','draft',0,'main','',1)",
            [&root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state)
             VALUES('t_a','s_esc','worker-a',?1,0,'running')",
            [json!({
                "key": "worker-a",
                "title": "任务A",
                "delivery": "交付A",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            })
            .to_string()],
        )?;
        let thread = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_esc','codex',NULL,?1,?2,0,'{}',1)",
            params![thread, PROTOCOL_VERSION],
        )?;
        let limits = board::BoardCircuitLimits::default();
        let mut ids = Vec::new();
        for i in 1..=5 {
            let post = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_esc".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Worker,
                    author_task_id: Some("t_a".into()),
                    author_key: "worker-a".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Question,
                    body: format!("需要裁决 #{i}"),
                    mentions: vec!["coordinator".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            ids.push(post.id);
        }
        Ok((ids[0], ids[1], ids[2], ids[3], ids[4], thread))
    })?;

    // Invalid inputs fail with Err; read-only session returns Ok(false).
    assert!(enqueue_board_escalation(&st, &root, "s_esc", "   ", None).is_err());
    assert!(enqueue_board_escalation(&st, &root, "s_esc", "mention", Some(999_999)).is_err());
    assert!(!enqueue_board_escalation(&st, &root, "s_ro", "mention", None)?);

    // 1st escalation starts immediately, emits BoardEvent::PostCreated, and preserves coordinator_threads.
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p1_id),
    )?);
    st.drain("s_esc");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        seen_ctxs.lock().unwrap()[0]["escalation"]["trigger"],
        "mention"
    );
    assert_eq!(seen_ctxs.lock().unwrap()[0]["escalation"]["postId"], p1_id);
    assert_eq!(
        captured_events.lock().unwrap().len(),
        1,
        "expected BoardEvent::PostCreated from coordinator escalation"
    );
    st.read(|db| {
        let preserved = storage::load(db, "s_esc")?.context("coordinator thread lost")?;
        assert_eq!(preserved.thread, saved_thread);
        assert!(preserved.valid);
        Ok(())
    })?;

    // Duplicate post_id in same rev is suppressed; immediate second escalation is suppressed by cooldown.
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p1_id),
    )?);
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p2_id),
    )?);

    // Backdate timeline timestamps to expire cooldown, then run 2nd and 3rd escalations up to cap.
    let expire_cooldown = || -> Result<()> {
        st.write_silent(|db| {
            db.execute(
                "UPDATE timeline SET at = at - ?1
                 WHERE requirement = 's_esc' AND json_extract(event,'$.kind') = 'board_escalation'",
                [BOARD_ESCALATION_COOLDOWN_MS + 1_000],
            )?;
            Ok(())
        })
    };
    expire_cooldown()?;
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "watchdog_l2",
        Some(p2_id),
    )?);
    st.drain("s_esc");
    expire_cooldown()?;
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p3_id),
    )?);
    st.drain("s_esc");
    assert_eq!(calls.load(Ordering::SeqCst), BOARD_ESCALATION_MAX_PER_REV);

    // 4th escalation in same rev hits per-rev cap even after cooldown expires.
    expire_cooldown()?;
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p4_id),
    )?);

    // Bumping rev resets cap & cooldown; busy session queues one escalation and drains via next_pending_analysis.
    st.write_silent(|db| {
        db.execute(
            "UPDATE sessions SET rev=2, analyzing=1, analysis='busy-tok' WHERE id='s_esc'",
            [],
        )?;
        Ok(())
    })?;
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p4_id),
    )?);
    // Second queued escalation in same busy window is deduplicated/suppressed.
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "watchdog_l2",
        Some(p5_id),
    )?);
    assert_eq!(calls.load(Ordering::SeqCst), BOARD_ESCALATION_MAX_PER_REV);

    // Releasing analyzing and invoking next_pending_analysis executes the queued escalation.
    st.write_silent(|db| {
        db.execute(
            "UPDATE sessions SET analyzing=0, analysis=NULL WHERE id='s_esc'",
            [],
        )?;
        Ok(())
    })?;
    next_pending_analysis(&st, "s_esc", &root)?;
    st.drain("s_esc");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        BOARD_ESCALATION_MAX_PER_REV + 1
    );
    Ok(())
}

#[test]
fn board_escalation_supports_intervene_task_change_clarify_and_forbids_merge() -> Result<()> {
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let scripted = Arc::new(Mutex::new(std::collections::VecDeque::<Value>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let scripted = Arc::clone(&scripted);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, invocation, _| {
            if invocation.schema.is_some() {
                let answer = scripted
                    .lock()
                    .unwrap()
                    .pop_front()
                    .context("missing scripted escalation answer")?;
                return Ok(answer.to_string());
            }
            let source_line = invocation
                .prompt
                .lines()
                .rev()
                .nth(1)
                .and_then(|line| line.strip_prefix("派工来源 "));
            if let Some(source_line) = source_line
                && let Ok(source) = serde_json::from_str::<Value>(source_line)
                && let Some(ids) = source["correctionIds"].as_array()
                && !ids.is_empty()
            {
                let reports: Vec<_> = ids
                    .iter()
                    .map(|id| {
                        json!({"id": id, "status": "applied", "summary": "已按升级指令处理"})
                    })
                    .collect();
                return Ok(format!(
                    "worker 已收到升级指令并完成\n---CORRECTIONS---\n{}",
                    Value::Array(reports)
                ));
            }
            Ok("worker 已收到升级指令并完成".into())
        }));
    }

    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES('s_act',?,'升级动作测试','running',1,'main','','cand-sha')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_act','user','初始需求')",
            [],
        )?;
        let src = db.last_insert_rowid();
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('t_sleep','s_act',?1,'sleeper',?2,0,'sleeping')",
            params![
                src,
                json!({
                    "key": "sleeper",
                    "title": "休眠任务",
                    "delivery": "等待裁决",
                    "dependsOn": [],
                    "paths": [],
                    "reusePaths": [],
                    "reuseAttempt": null,
                    "workspace": "readonly"
                })
                .to_string()
            ],
        )?;
        board::record_sleep_intent(
            db,
            &board::BoardSleepInput {
                requirement: "s_act".into(),
                task_id: "t_sleep".into(),
                after_post_id: Some(0),
                reason: "等待协调员决定".into(),
                wait_for: vec!["coordinator".into()],
            },
        )?;
        Ok(())
    })?;

    let expire_cooldown = |st: &Arc<State>| -> Result<()> {
        st.write_silent(|db| {
            db.execute(
                "UPDATE timeline SET at = at - ?1
                 WHERE requirement = 's_act' AND json_extract(event,'$.kind') = 'board_escalation'",
                [BOARD_ESCALATION_COOLDOWN_MS + 1_000],
            )?;
            Ok(())
        })
    };

    // 1. Intervene wakes sleeping task, clears sleep cursor, leaves user message intact, and publishes board decision.
    scripted.lock().unwrap().push_back(json!({
        "intent": "intervene",
        "targetTaskId": "t_sleep",
        "title": "唤醒任务",
        "message": "按新协议继续执行",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "cancelTasks": [],
        "tasks": [],
        "boardPosts": [{
            "kind": "contract",
            "body": "升级后契约",
            "mentions": ["sleeper"],
            "replyTo": null,
            "supersedes": null,
            "pinned": true
        }]
    }));
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_act",
        "watchdog_l2",
        None
    )?);
    st.drain("s_act");
    st.read(|db| {
        let cursor = board::cursor(db, "s_act", "t_sleep")?;
        assert!(cursor.is_none_or(|c| !c.is_sleeping()));
        let user_msg = one(
            db,
            "SELECT target_task_id, delivery_status FROM messages WHERE requirement='s_act' AND role='user' LIMIT 1",
            [],
        )?;
        assert!(user_msg["target_task_id"].is_null());
        assert!(user_msg["delivery_status"].is_null());
        assert_eq!(board::active_contracts(db, "s_act")?.len(), 1);
        let task = one(db, "SELECT state FROM tasks WHERE id='t_sleep'", [])?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(())
    })?;

    // 2. Execute adds a new task and cancels an old one with valid FK source.
    expire_cooldown(&st)?;
    scripted.lock().unwrap().push_back(json!({
        "intent": "execute",
        "targetTaskId": null,
        "title": "增撤任务",
        "message": "替换为新任务",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "cancelTasks": ["t_sleep"],
        "tasks": [{
            "key": "replacement",
            "title": "替代任务",
            "delivery": "完成剩余核查",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        }],
        "boardPosts": []
    }));
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_act",
        "watchdog_l2",
        None
    )?);
    st.drain("s_act");
    st.read(|db| {
        let old = one(db, "SELECT enabled,state FROM tasks WHERE id='t_sleep'", [])?;
        assert_eq!(old["enabled"], 0);
        assert_eq!(old["state"], "superseded");
        let added = one(
            db,
            "SELECT state,source FROM tasks WHERE requirement='s_act' AND plan_key='replacement'",
            [],
        )?;
        assert_eq!(added["state"], "artifact_ready");
        assert!(added["source"].as_i64().is_some_and(|id| id > 0));
        Ok(())
    })?;

    // 3. Clarify escalates to human user and sets session question.
    expire_cooldown(&st)?;
    scripted.lock().unwrap().push_back(json!({
        "intent": "clarify",
        "targetTaskId": null,
        "title": "请用户确认",
        "message": "需要确认兼容策略",
        "question": {
            "mode": "single",
            "prompt": "请选择协议版本",
            "options": ["仅支持 v6", "先暂停"],
            "recommendedIndex": 0,
            "recommendation": "与当前重构一致"
        },
        "fullTest": false,
        "reviewTests": false,
        "cancelTasks": [],
        "tasks": [],
        "boardPosts": [{
            "kind": "notice",
            "body": "已转问用户确认协议版本",
            "mentions": [],
            "replyTo": null,
            "supersedes": null,
            "pinned": false
        }]
    }));
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_act",
        "mention",
        None
    )?);
    st.drain("s_act");
    st.read(|db| {
        let sess = crate::repo::session(db, "s_act")?;
        assert_eq!(sess["question"]["prompt"], "请选择协议版本");
        Ok(())
    })?;

    // 4. Attempting merge in BoardEscalation is strictly rejected.
    expire_cooldown(&st)?;
    st.write_silent(|db| {
        db.execute(
            "UPDATE sessions SET state='artifact_ready', question=NULL WHERE id='s_act'",
            [],
        )?;
        Ok(())
    })?;
    scripted.lock().unwrap().push_back(json!({
        "intent": "merge",
        "targetTaskId": null,
        "title": "禁止自动合并",
        "message": "尝试自动合并",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "cancelTasks": [],
        "tasks": [],
        "boardPosts": []
    }));
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_act",
        "watchdog_l2",
        None
    )?);
    st.drain("s_act");
    st.read(|db| {
        let sess = crate::repo::session(db, "s_act")?;
        assert_eq!(sess["state"], "artifact_ready");
        assert!(
            sess["error"]
                .as_str()
                .is_some_and(|e| e.contains("公告板升级处理失败"))
        );
        Ok(())
    })?;
    Ok(())
}

fn run_scripted_turn(
    st: &Arc<State>,
    root: &str,
    session_id: &str,
    token: &str,
    user_text: &str,
) -> Result<()> {
    let source = st.write(root, |db| {
        db.execute(
            "INSERT INTO messages(requirement,role,content,analysis_state)
             VALUES(?1,'user',?2,'running')",
            params![session_id, user_text],
        )?;
        let source = db.last_insert_rowid();
        db.execute(
            "UPDATE sessions SET analyzing=1, analysis=?1, error=NULL WHERE id=?2",
            params![token, session_id],
        )?;
        Ok(source)
    })?;
    let runtime = crate::process::runtime()?;
    analyze(
        st,
        &runtime,
        session_id.to_owned(),
        root.to_owned(),
        token.to_owned(),
        source,
        AnalysisKind::Normal,
    );
    st.drain(session_id);
    Ok(())
}

#[test]
fn native_direct_acp_auto_title_applies_upgrades_protects_rename_and_skips_coordinator_mode()
-> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    assert!(crate::repo::skip_agent_event(&json!({
        "kind": "session_title",
        "title": "自动标题"
    })));
    assert!(
        crate::repo::sanitize_agent_event(&json!({
            "kind": "session_title",
            "title": "自动标题"
        }))
        .is_none()
    );

    struct TurnScript {
        thread: String,
        titles: Vec<String>,
        reply: String,
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let scripts = Arc::new(Mutex::new(VecDeque::<TurnScript>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let scripts = Arc::clone(&scripts);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, _, _, _, _, _, emit| {
            let turn = scripts
                .lock()
                .unwrap()
                .pop_front()
                .context("missing scripted turn")?;
            emit(json!({"kind": "thread", "thread": turn.thread}));
            for title in turn.titles {
                emit(json!({"kind": "session_title", "title": title}));
            }
            Ok(turn.reply)
        }));
    }

    let agy_config = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        for (id, goal, read_only) in [
            ("native_direct", "", 1),
            ("native_upgrade", "新仓库会话", 1),
            ("native_rename", "", 1),
            ("native_legacy", "已有历史标题", 1),
            ("coord_mode", "", 0),
        ] {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
                 VALUES(?1,?2,?3,'main','',?4,?5,?5)",
                params![id, &root, goal, read_only, &agy_config],
            )?;
        }
        Ok(())
    })?;

    let read_state = |st: &Arc<State>, sid: &str, thread: &str| -> Result<(String, Option<Value>, i64)> {
        st.read(|db| {
            let sess = crate::repo::session(db, sid)?;
            assert!(
                sess["error"].is_null(),
                "{sid} failed unexpectedly: {}",
                sess["error"]
            );
            let goal = sess["goal"].as_str().unwrap_or("").to_owned();
            let usage = storage::load_usage(db, sid, "antigravity", thread)?;
            let leaked_titles: i64 = db.query_row(
                "SELECT count(*) FROM timeline
                 WHERE requirement=? AND json_extract(event,'$.kind')='session_title'",
                [sid],
                |row| row.get(0),
            )?;
            Ok((goal, usage, leaked_titles))
        })
    };

    // 1. First native direct turn applies ACP title directly (latest non-empty wins) and never logs to timeline.
    let t1 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t1.clone(),
        titles: vec![
            "初版标题".into(),
            "修复登录接口鉴权漏洞".into(),
            "   ".into(),
        ],
        reply: "已分析登录接口问题".into(),
    });
    run_scripted_turn(&st, &root, "native_direct", "tok-direct-1", "帮我看看登录接口")?;
    let (goal, usage, leaked) = read_state(&st, "native_direct", &t1)?;
    assert_eq!(goal, "修复登录接口鉴权漏洞");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("修复登录接口鉴权漏洞")
    );
    assert_eq!(leaked, 0);

    // 2. Greeting fallback on turn 1 -> silent turn 2 keeps autoTitle -> turn 3 upgrades to ACP title -> turn 4 refreshes again.
    let t2 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t2.clone(),
        titles: vec![],
        reply: "你好，有什么可以帮你？".into(),
    });
    run_scripted_turn(&st, &root, "native_upgrade", "tok-up-1", "你好")?;
    let (goal, usage, leaked) = read_state(&st, "native_upgrade", &t2)?;
    assert_eq!(goal, "你好");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("你好")
    );
    assert_eq!(leaked, 0);

    scripts.lock().unwrap().push_back(TurnScript {
        thread: t2.clone(),
        titles: vec![],
        reply: "请发一下报错日志".into(),
    });
    run_scripted_turn(&st, &root, "native_upgrade", "tok-up-2", "帮我查个问题")?;
    let (goal, usage, _) = read_state(&st, "native_upgrade", &t2)?;
    assert_eq!(goal, "你好");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("你好")
    );

    scripts.lock().unwrap().push_back(TurnScript {
        thread: t2.clone(),
        titles: vec!["排查数据库连接池泄漏".into()],
        reply: "定位到未关闭连接".into(),
    });
    run_scripted_turn(
        &st,
        &root,
        "native_upgrade",
        "tok-up-3",
        "连接池一直涨不释放",
    )?;
    let (goal, usage, leaked) = read_state(&st, "native_upgrade", &t2)?;
    assert_eq!(goal, "排查数据库连接池泄漏");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("排查数据库连接池泄漏")
    );
    assert_eq!(leaked, 0);

    scripts.lock().unwrap().push_back(TurnScript {
        thread: t2.clone(),
        titles: vec!["修复连接池连接归还逻辑".into()],
        reply: "给出修复建议".into(),
    });
    run_scripted_turn(&st, &root, "native_upgrade", "tok-up-4", "怎么改最稳妥？")?;
    let (goal, usage, _) = read_state(&st, "native_upgrade", &t2)?;
    assert_eq!(goal, "修复连接池连接归还逻辑");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("修复连接池连接归还逻辑")
    );

    // 3. Manual rename strictly blocks subsequent ACP auto-title overrides (even if renamed back later).
    let t3 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t3.clone(),
        titles: vec![],
        reply: "你好！".into(),
    });
    run_scripted_turn(&st, &root, "native_rename", "tok-ren-1", "你好")?;
    let (goal, _, _) = read_state(&st, "native_rename", &t3)?;
    assert_eq!(goal, "你好");

    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET goal='用户手动重命名标题' WHERE id='native_rename'",
            [],
        )?;
        Ok(())
    })?;
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t3.clone(),
        titles: vec!["ACP 尝试覆盖用户标题".into()],
        reply: "好的，继续".into(),
    });
    run_scripted_turn(&st, &root, "native_rename", "tok-ren-2", "分析一下缓存策略")?;
    let (goal, usage, leaked) = read_state(&st, "native_rename", &t3)?;
    assert_eq!(goal, "用户手动重命名标题");
    assert!(
        usage.as_ref().is_none_or(|u| u["autoTitle"].is_null()),
        "manual rename should clear autoTitle tracking: {usage:?}"
    );
    assert_eq!(leaked, 0);

    // Renaming back to the old fallback text still stays protected.
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET goal='你好' WHERE id='native_rename'", [])?;
        Ok(())
    })?;
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t3.clone(),
        titles: vec!["再次尝试覆盖".into()],
        reply: "明白".into(),
    });
    run_scripted_turn(&st, &root, "native_rename", "tok-ren-3", "继续排查")?;
    let (goal, _, _) = read_state(&st, "native_rename", &t3)?;
    assert_eq!(goal, "你好");

    // 4. Existing non-default goal without autoTitle is never overwritten by ACP title.
    let t4 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t4.clone(),
        titles: vec!["不应覆盖历史标题".into()],
        reply: "已收到".into(),
    });
    run_scripted_turn(&st, &root, "native_legacy", "tok-leg-1", "继续")?;
    let (goal, usage, _) = read_state(&st, "native_legacy", &t4)?;
    assert_eq!(goal, "已有历史标题");
    assert!(usage.as_ref().is_none_or(|u| u["autoTitle"].is_null()));

    // 5. Coordinator orchestration mode completely ignores ACP session_title and only uses Decision.title.
    let t5 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t5.clone(),
        titles: vec!["ACP 自动标题不应影响编排模式".into()],
        reply: json!({
            "intent": "reply",
            "title": "编排决策标题",
            "message": "已了解需求",
            "question": null,
            "targetTaskId": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "tasks": [],
            "boardPosts": []
        })
        .to_string(),
    });
    run_scripted_turn(&st, &root, "coord_mode", "tok-coord-1", "规划这个模块的重构")?;
    let (goal, usage, leaked) = read_state(&st, "coord_mode", &t5)?;
    assert_eq!(goal, "编排决策标题");
    assert!(
        usage.as_ref().is_none_or(|u| u["autoTitle"].is_null()),
        "coordinator mode must not record autoTitle: {usage:?}"
    );
    assert_eq!(leaked, 0);

    scripts.lock().unwrap().push_back(TurnScript {
        thread: t5.clone(),
        titles: vec!["二次 ACP 标题也不应影响编排模式".into()],
        reply: json!({
            "intent": "reply",
            "title": "二次决策标题",
            "message": "收到补充",
            "question": null,
            "targetTaskId": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "tasks": [],
            "boardPosts": []
        })
        .to_string(),
    });
    run_scripted_turn(&st, &root, "coord_mode", "tok-coord-2", "补充一下约束")?;
    let (goal, usage, leaked) = read_state(&st, "coord_mode", &t5)?;
    assert_eq!(goal, "编排决策标题");
    assert!(usage.as_ref().is_none_or(|u| u["autoTitle"].is_null()));
    assert_eq!(leaked, 0);
    Ok(())
}

#[test]
fn native_direct_compact_recovery_preserves_auto_title_after_fallback_delete() -> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct RecoveryScript {
        expect_new: bool,
        thread: String,
        titles: Vec<String>,
        outcome: std::result::Result<String, String>,
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let scripts = Arc::new(Mutex::new(VecDeque::<RecoveryScript>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let scripts = Arc::clone(&scripts);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, _, session, _, _, _, emit| {
            let turn = scripts
                .lock()
                .unwrap()
                .pop_front()
                .context("missing scripted recovery turn")?;
            if turn.expect_new {
                assert!(
                    matches!(session, AgentSession::New),
                    "expected fresh provider thread"
                );
            } else {
                assert!(
                    matches!(session, AgentSession::Resume { .. }),
                    "expected resumed provider thread"
                );
            }
            emit(json!({"kind": "thread", "thread": turn.thread}));
            for title in turn.titles {
                emit(json!({"kind": "session_title", "title": title}));
            }
            turn.outcome.map_err(|msg| anyhow::anyhow!(msg))
        }));
    }

    let agy_config = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        for (id, goal) in [
            ("compact_invalid", "新仓库会话"),
            ("compact_switch", "你好"),
            ("compact_renamed", "用户手动标题"),
        ] {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
                 VALUES(?1,?2,?3,'main','',1,?4,?4)",
                params![id, &root, goal, &agy_config],
            )?;
        }
        // Seed provider-switched session: previous turn ran on codex and recorded fallback autoTitle.
        let old_codex_thread = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('compact_switch','user','你好')",
            [],
        )?;
        let switch_prev_msg = db.last_insert_rowid();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('compact_switch','codex',NULL,?1,?2,?3,'{}',1)",
            params![
                old_codex_thread,
                session::NATIVE_DIRECT_PROTOCOL_VERSION,
                switch_prev_msg
            ],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('compact_switch','codex',?1,?2)",
            params![old_codex_thread, json!({"autoTitle": "你好"}).to_string()],
        )?;

        // Seed manually renamed session with invalid previous thread & old autoTitle.
        let old_renamed_thread = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('compact_renamed','user','你好')",
            [],
        )?;
        let renamed_prev_msg = db.last_insert_rowid();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('compact_renamed','antigravity',NULL,?1,?2,?3,'{}',0)",
            params![
                old_renamed_thread,
                session::NATIVE_DIRECT_PROTOCOL_VERSION,
                renamed_prev_msg
            ],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('compact_renamed','antigravity',?1,?2)",
            params![old_renamed_thread, json!({"autoTitle": "你好"}).to_string()],
        )?;
        Ok(())
    })?;

    // 1. saved.valid = false -> prepare_native_direct(None) deletes old thread/usage -> ask writes protocol_version=0
    //    and fails with context_length_exceeded -> Recovery::Compact retry succeeds without ACP title yet preserves autoTitle,
    //    so a subsequent resumed turn with an ACP title upgrades the fallback title.
    let t_invalid_1 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_invalid_1.clone(),
        titles: vec![],
        outcome: Ok("你好，请问有什么需要帮忙？".into()),
    });
    run_scripted_turn(&st, &root, "compact_invalid", "tok-ci-1", "你好")?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE coordinator_threads SET valid=0 WHERE session_id='compact_invalid'",
            [],
        )?;
        Ok(())
    })?;

    let t_invalid_opened = uuid::Uuid::new_v4().to_string();
    let t_invalid_recovered = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_invalid_opened,
        titles: vec![],
        outcome: Err("context_length_exceeded".into()),
    });
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_invalid_recovered.clone(),
        titles: vec![],
        outcome: Ok("压缩后已回复".into()),
    });
    run_scripted_turn(
        &st,
        &root,
        "compact_invalid",
        "tok-ci-2",
        "先帮我看下这段很长的日志",
    )?;
    assert!(
        scripts.lock().unwrap().is_empty(),
        "expected both fallback and compact recovery attempts to run"
    );
    st.read(|db| {
        let sess = crate::repo::session(db, "compact_invalid")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["goal"], "你好");
        let saved = storage::load(db, "compact_invalid")?.context("missing saved state")?;
        assert_eq!(saved.thread, t_invalid_recovered);
        assert_eq!(saved.protocol_version, session::NATIVE_DIRECT_PROTOCOL_VERSION);
        let usage = storage::load_usage(db, "compact_invalid", "antigravity", &t_invalid_recovered)?
            .context("missing recovered usage")?;
        assert_eq!(usage["autoTitle"], "你好");
        Ok(())
    })?;

    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: false,
        thread: t_invalid_recovered.clone(),
        titles: vec!["定位日志异常根因".into()],
        outcome: Ok("已定位异常根因".into()),
    });
    run_scripted_turn(&st, &root, "compact_invalid", "tok-ci-3", "根因找到了吗")?;
    assert!(scripts.lock().unwrap().is_empty());
    st.read(|db| {
        let sess = crate::repo::session(db, "compact_invalid")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["goal"], "定位日志异常根因");
        let usage = storage::load_usage(db, "compact_invalid", "antigravity", &t_invalid_recovered)?
            .context("missing upgraded usage")?;
        assert_eq!(usage["autoTitle"], "定位日志异常根因");
        Ok(())
    })?;

    // 2. Provider switch (codex -> antigravity) -> prepare_native_direct(None) deletes old codex usage ->
    //    ask writes protocol_version=0 and triggers Recovery::Compact -> retry receives ACP title and upgrades fallback goal.
    let t_switch_opened = uuid::Uuid::new_v4().to_string();
    let t_switch_recovered = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_switch_opened,
        titles: vec![],
        outcome: Err("context_window_exceeded".into()),
    });
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_switch_recovered.clone(),
        titles: vec!["排查切换代理后的内存泄漏".into()],
        outcome: Ok("压缩恢复后完成分析".into()),
    });
    run_scripted_turn(
        &st,
        &root,
        "compact_switch",
        "tok-cs-1",
        "切换代理后继续排查内存泄漏",
    )?;
    assert!(
        scripts.lock().unwrap().is_empty(),
        "expected provider-switch fallback and compact recovery attempts to run"
    );
    st.read(|db| {
        let sess = crate::repo::session(db, "compact_switch")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["goal"], "排查切换代理后的内存泄漏");
        let usage = storage::load_usage(db, "compact_switch", "antigravity", &t_switch_recovered)?
            .context("missing switched usage")?;
        assert_eq!(usage["autoTitle"], "排查切换代理后的内存泄漏");
        Ok(())
    })?;

    // 3. Manual rename remains strictly protected even across fallback delete + Recovery::Compact.
    let t_ren_opened = uuid::Uuid::new_v4().to_string();
    let t_ren_recovered = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_ren_opened,
        titles: vec![],
        outcome: Err("context_length_exceeded".into()),
    });
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_ren_recovered.clone(),
        titles: vec!["压缩恢复后不应覆盖用户标题".into()],
        outcome: Ok("已收到".into()),
    });
    run_scripted_turn(&st, &root, "compact_renamed", "tok-cr-1", "继续")?;
    assert!(scripts.lock().unwrap().is_empty());
    st.read(|db| {
        let sess = crate::repo::session(db, "compact_renamed")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["goal"], "用户手动标题");
        let usage = storage::load_usage(db, "compact_renamed", "antigravity", &t_ren_recovered)?
            .context("missing renamed usage")?;
        assert!(usage["autoTitle"].is_null());
        Ok(())
    })?;
    Ok(())
}

fn mcp_post_sync(
    endpoint: &crate::board_mcp::BoardMcpEndpoint,
    body: &Value,
) -> Result<(u16, Value)> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    let stripped = endpoint
        .url()
        .strip_prefix("http://")
        .context("expected http loopback URL")?;
    let (addr, path) = stripped
        .split_once('/')
        .map_or((stripped, "/"), |(a, p)| (a, p));
    let req_path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    let payload = serde_json::to_vec(body)?;
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let req = format!(
        "POST {req_path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        endpoint.bearer_header_value(),
        payload.len()
    );
    stream.write_all(req.as_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("malformed HTTP response")?;
    let head = std::str::from_utf8(&raw[..split])?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .context("missing HTTP status")?;
    let resp_body = &raw[split + 4..];
    let parsed = if resp_body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(resp_body)?
    };
    Ok((status, parsed))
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
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, _, board_mcp, _, _, emit| {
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
                // Coordinator token can publish a board post stamped with session rev.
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
                                "body": "协调员通过回环 MCP 发布公告"
                            }
                        }
                    }),
                )?;
                assert_eq!(status, 200);
                assert_eq!(post_resp["result"]["isError"], false);
                assert_eq!(post_resp["result"]["structuredContent"]["post"]["rev"], 4);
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
                // Native observer token is strictly read-only and must reject board_post.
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
                                "body": "observer 禁止发帖"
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
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only)
             VALUES('coord_mcp',?,'协调员 MCP 测试','draft',4,'main','',0),
                   ('native_mcp',?,'原生 MCP 测试','draft',2,'main','',1)",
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
    assert!(tools[0].contains(&"board_post".to_owned()));
    assert!(tools[0].contains(&"memory_propose".to_owned()));
    assert!(tools[0].contains(&"context_search".to_owned()));
    assert!(tools[0].contains(&"context_read".to_owned()));
    assert!(!tools[0].contains(&"board_sleep".to_owned()));

    assert_eq!(
        tools[1],
        vec!["board_read", "memory_read", "context_search", "context_read"]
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
                        invocation.prompt.lines().last().context("missing payload")?,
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

    run_scripted_turn(&st, &root, "coord_75", "tok-75", "触发 75% 主动重建的新消息")?;
    assert_eq!(call_idx.load(std::sync::atomic::Ordering::SeqCst), 2);

    let payload = rebuilt_payload
        .lock()
        .unwrap()
        .clone()
        .context("missing rebuilt payload")?;
    assert_eq!(payload["sessionCapsule"]["goal"], "热线程提炼目标");
    assert_eq!(payload["sessionCapsule"]["source"], "prefixed_handoff");
    // Host must clamp watermarks to what the hot thread actually saw (never trusting inflated 999999).
    assert_eq!(payload["sessionCapsule"]["watermarks"]["messageId"], msg2_id);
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
        let cap = capsule::load_capsule(db, "coord_over92")?.context("missing deterministic cap")?;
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
        assert!(obs[0].source_ref.as_deref().is_some_and(|r| r.ends_with(":plan")));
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
fn native_direct_75_percent_rebuild_compact_recovery_and_fallback_capsule_injection() -> Result<()> {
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
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(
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
                "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
                 VALUES(?1,?2,?3,'main','',1,?4,?4)",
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
        assert_eq!(calls[0]["protocolVersion"], usage::NATIVE_DIRECT_USAGE_PROTOCOL);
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
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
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
                        invocation.prompt.lines().last().context("missing payload")?,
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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
             VALUES('nat_det_92',?,'原生纯对话目标','main','',1,?2,?2)",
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
    run_scripted_turn(&st, &root, "nat_det_92", "tok-nd92", "请接着上条助手回复展开")?;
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
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, _, _, _, _, emit| {
            let step = steps
                .lock()
                .unwrap()
                .pop_front()
                .context("missing compact recovery step")?;
            match step {
                Step::FailCompact => anyhow::bail!("context_length_exceeded"),
                Step::CoordOk(msg) => {
                    let payload: Value = serde_json::from_str(
                        invocation.prompt.lines().last().context("missing payload")?,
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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
             VALUES('nat_compact_keep',?,'原生紧凑恢复保护','main','',1,?2,?2)",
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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
             VALUES('nat_compact_empty',?,'无胶囊紧凑恢复','main','',1,?2,?2)",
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
    run_scripted_turn(&st, &root, "nat_compact_keep", "tok-nck", "原生触发紧凑恢复")?;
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
        let usage_row = storage::load_usage(db, "nat_compact_keep", "antigravity", &nat_recovered_thread)?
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
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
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
                        invocation.prompt.lines().last().context("missing payload")?,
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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
             VALUES('nat_async_ref',?,'原生并发 Reflector 保护','main','',1,?2,?2)",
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
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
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
                        invocation.prompt.lines().last().context("missing payload")?,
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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
             VALUES('nat_unseen_msgs',?,'原生水印收敛测试','main','',1,?2,?2)",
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
                    invocation.prompt.lines().last().context("missing payload")?,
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

    run_scripted_turn(&st, &root, "coord_obs_exact", "tok-obs-exact", "触发热提取重建")?;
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
    assert!(!ver_items[0].to_string().contains("HIDDEN_MIDDLE_STACK_3311"));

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
fn coordinator_decision_materializes_fan_out_for_plan_and_execute_and_filters_skills() -> Result<()>
{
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
            .mock_session = Some(Box::new(move |_, invocation, _, _, _, _, emit| {
            emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
            if invocation.schema.is_some() {
                Ok(replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .context("missing coordinator reply")?
                    .to_string())
            } else {
                Ok("只读分片调研完成".into())
            }
        }));
    }

    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('fan_plan',?,'扇出计划测试','draft',1,'main',''),
                   ('fan_exec',?,'扇出执行测试','draft',1,'main','')",
            [&root],
        )?;
        Ok(())
    })?;

    // 1. Intent::Plan materializes fanOut into sessions.plan.tasks, filters skills, and records observation.
    replies.lock().unwrap().push_back(json!({
        "intent": "plan",
        "title": "只读分片计划",
        "message": "已生成只读分片计划待确认",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "tasks": [],
        "fanOut": [{
            "keyPrefix": "audit",
            "titlePrefix": "只读排查",
            "deliveryTemplate": "排查 {target}（{paths}）",
            "items": [
                {"key": "api", "target": "接口层", "paths": ["src/api.rs"], "note": null},
                {"key": "store", "target": "存储层", "paths": ["src/store.rs"], "note": "检查索引"}
            ],
            "workspace": "readonly",
            "dependsOn": [],
            "forkFrom": "coordinator",
            "sharedPaths": ["src/common.rs"],
            "skills": ["simplify", "disallowed-skill"]
        }],
        "boardPosts": []
    }));
    run_scripted_turn(
        &st,
        &root,
        "fan_plan",
        "tok-fan-plan",
        "使用 $simplify 先出一份分片排查计划",
    )?;
    st.read(|db| {
        let sess = crate::repo::session(db, "fan_plan")?;
        let plan_raw = crate::state::field(&sess, "plan")?;
        let plan_json: Value = serde_json::from_str(plan_raw)?;
        assert!(plan_json.get("fanOut").is_none());
        let tasks = plan_json["tasks"].as_array().context("plan tasks")?;
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0]["key"], "audit-api");
        assert_eq!(tasks[0]["forkFrom"], "coordinator");
        assert_eq!(tasks[0]["skills"], json!(["simplify"]));
        assert_eq!(tasks[0]["paths"], json!(["src/api.rs", "src/common.rs"]));
        assert_eq!(tasks[1]["key"], "audit-store");
        assert!(
            tasks[1]["delivery"]
                .as_str()
                .unwrap_or("")
                .contains("补充说明：检查索引")
        );
        let obs = capsule::load_active_observations(db, "fan_plan")?;
        assert_eq!(obs.len(), 1);
        assert!(obs[0].content.contains("audit-api"));
        assert!(obs[0].content.contains("audit-store"));
        Ok(())
    })?;

    // 2. Intent::Execute materializes fanOut into standard tasks rows and schedules them to completion.
    replies.lock().unwrap().push_back(json!({
        "intent": "execute",
        "title": "并行只读分片",
        "message": "已展开并启动只读分片",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "tasks": [],
        "fanOut": [{
            "keyPrefix": "scan",
            "titlePrefix": "扫描",
            "deliveryTemplate": "只读扫描 {target}",
            "items": [
                {"key": null, "target": "前端目录", "paths": ["desktop"], "note": null},
                {"key": null, "target": "后端目录", "paths": ["ext"], "note": null}
            ],
            "workspace": "readonly",
            "dependsOn": [],
            "forkFrom": "coordinator",
            "sharedPaths": []
        }],
        "boardPosts": []
    }));
    run_scripted_turn(
        &st,
        &root,
        "fan_exec",
        "tok-fan-exec",
        "直接并行扫描前后端目录",
    )?;
    assert!(st.drain_timeout("fan_exec", std::time::Duration::from_secs(20)));
    st.read(|db| {
        let sess = crate::repo::session(db, "fan_exec")?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        let keys: Vec<String> = crate::state::rows(
            db,
            "SELECT plan_key FROM tasks WHERE requirement='fan_exec' AND enabled=1 ORDER BY ordinal",
            [],
        )?
        .into_iter()
        .map(|row| crate::state::field(&row, "plan_key").map(str::to_owned))
        .collect::<Result<_>>()?;
        assert_eq!(keys, vec!["scan-1", "scan-2"]);
        Ok(())
    })
}

#[test]
fn board_escalation_isolates_history_skips_old_images_and_trims_tail_by_watermark_and_budget()
-> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};

    // 1x1 transparent PNG in base64.
    const PNG_1X1_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let st = State::open(&tmp.path().join("state"))?;
    let long_tail_user = labeled("ESC_TAIL_USER_HEAD:", 'u', ":ESC_TAIL_USER_END", 4_500);
    let missing_disk_img = tmp
        .path()
        .join("deleted_historical_image.png")
        .to_string_lossy()
        .into_owned();

    let (m1, m2, p_trig) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,analyzing,analysis)
             VALUES('s_esc_iso',?,'升级历史隔离测试','running',1,'main','',1,'tok-esc')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('s_esc_iso','user','早期会话级需求')",
            [],
        )?;
        let m1 = db.last_insert_rowid();

        let attachments = json!([
            {"path": "repo-file:oldimg1", "name": "old.png", "mime": "image/png", "bytes": 68},
            {"path": missing_disk_img, "name": "gone.png", "mime": "image/png", "bytes": 120}
        ]);
        db.execute(
            "INSERT INTO messages(requirement,role,content,attachments)
             VALUES('s_esc_iso','user',?1,?2)",
            params![&long_tail_user, attachments.to_string()],
        )?;
        let m2 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO message_files(id,message,name,mime,content)
             VALUES('oldimg1',?1,'old.png','image/png',?2)",
            params![m2, PNG_1X1_B64],
        )?;

        let active_def = json!({
            "key": "worker-live",
            "title": "活跃任务",
            "delivery": "执行中",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        let replaced_def = json!({
            "key": "worker-old",
            "title": "已替换旧任务",
            "delivery": "已废弃",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('t_live','s_esc_iso',?1,'worker-live',?2,0,'running',1),
                   ('t_old','s_esc_iso',?1,'worker-old',?3,1,'superseded',0)",
            params![m1, active_def.to_string(), replaced_def.to_string()],
        )?;

        let post = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_esc_iso".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t_live".into()),
                author_key: "worker-live".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Question,
                body: "请协调员确认边界".into(),
                mentions: vec!["coordinator".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &board::BoardCircuitLimits::default(),
        )?;
        let _ = STANDARD.decode(PNG_1X1_B64)?;
        Ok((m1, m2, post.id))
    })?;

    let esc_kind = Arc::new(AnalysisKind::BoardEscalation {
        trigger: "mention".into(),
        post_id: Some(p_trig),
        event_id: 1,
    });

    // 1. When max(messages.id) == m2 has historical images and >4000 chars:
    //    - images list is empty (neither repo-file image nor deleted disk image is resent/copied);
    //    - id == source (m2) is NOT exempted from SQL/history truncation.
    let prepared_m2 = Analysis {
        st: Arc::clone(&st),
        session: "s_esc_iso".into(),
        root: root.clone(),
        token: "tok-esc".into(),
        source: m2,
        kind: Arc::clone(&esc_kind),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    assert!(
        prepared_m2.images.is_empty(),
        "escalation must never resend historical message images: {:?}",
        prepared_m2.images
    );
    let PreparedMode::Coordinator(coord_m2) = prepared_m2.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let raw_m2 = coord_m2.context["messages"]
        .as_array()
        .context("raw messages")?
        .iter()
        .find(|m| m["id"].as_i64() == Some(m2))
        .context("missing m2 in raw context")?;
    let raw_m2_text = raw_m2["content"].as_str().unwrap_or("");
    assert!(
        raw_m2_text.chars().count() <= crate::prompts::HISTORY_MESSAGE_MAX_CHARS,
        "id == source in BoardEscalation must not bypass history truncation"
    );
    assert!(!raw_m2_text.contains(":ESC_TAIL_USER_END"));

    let payload_m2: Value =
        serde_json::from_str(coord_m2.prompt.lines().last().context("missing payload")?)?;
    let projected_m2 = payload_m2["messages"]
        .as_array()
        .context("projected messages")?
        .iter()
        .find(|m| m["id"].as_i64() == Some(m2))
        .context("missing m2 in projected payload")?;
    assert!(!projected_m2["content"]
        .as_str()
        .unwrap_or("")
        .contains(":ESC_TAIL_USER_END"));

    // 2. When the latest message (m3 == source) targets a subtask (even a replaced/disabled task t_old):
    //    - subtask messages (target_task_id IS NOT NULL) are excluded from escalation history;
    //    - replaced task t_old (enabled = 0) is excluded from tasks.
    let m3 = st.write_silent(|db| {
        db.execute(
            "INSERT INTO messages(requirement,role,content,target_task_id)
             VALUES('s_esc_iso','user','SUBTASK_TARGETED_POLLUTION','t_old')",
            [],
        )?;
        Ok(db.last_insert_rowid())
    })?;
    let prepared_m3 = Analysis {
        st: Arc::clone(&st),
        session: "s_esc_iso".into(),
        root: root.clone(),
        token: "tok-esc".into(),
        source: m3,
        kind: Arc::clone(&esc_kind),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_m3) = prepared_m3.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_m3: Value =
        serde_json::from_str(coord_m3.prompt.lines().last().context("missing payload")?)?;
    assert!(payload_m3["targetTask"].is_null());
    let msg_ids: Vec<i64> = payload_m3["messages"]
        .as_array()
        .context("messages")?
        .iter()
        .filter_map(|m| m["id"].as_i64())
        .collect();
    assert_eq!(msg_ids, vec![m1, m2]);
    assert!(!coord_m3.prompt.contains("SUBTASK_TARGETED_POLLUTION"));
    let task_ids: Vec<&str> = payload_m3["tasks"]
        .as_array()
        .context("tasks")?
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert_eq!(task_ids, vec!["t_live"]);

    // 3. Tight history budget in BoardEscalation also trims/drops the final historical message,
    //    and capsule watermarks.message_id >= m2 trims ALL historical messages including m2.
    let tight_model = crate::prompts::coordinator_model_context(
        &crate::prompts::CoordinatorPrompt {
            mode: crate::prompts::CoordinatorMode::BoardEscalation,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &coord_m3.context,
        },
        None,
        crate::prompts::context::ContextWindow {
            size: 1_200,
            used: 0,
        },
    );
    let tight_msgs = tight_model.payload["messages"]
        .as_array()
        .context("tight messages")?;
    let tight_chars: usize = tight_msgs.iter().map(|m| m.to_string().chars().count()).sum();
    assert!(
        tight_chars <= 100,
        "escalation tail history must obey budget.history (got {tight_chars} chars: {tight_msgs:?})"
    );

    st.write_silent(|db| {
        capsule::save_capsule(
            db,
            "s_esc_iso",
            capsule::CapsuleSource::PrefixedHandoff,
            &capsule::SessionCapsule {
                goal: "已吸收全部历史消息".into(),
                decisions: vec!["沿用既有边界".into()],
                watermarks: capsule::CapsuleWatermarks {
                    message_id: m3,
                    post_id: 0,
                    timeline_id: 0,
                },
                ..capsule::SessionCapsule::default()
            },
        )?;
        Ok(())
    })?;
    let prepared_wm = Analysis {
        st: Arc::clone(&st),
        session: "s_esc_iso".into(),
        root,
        token: "tok-esc".into(),
        source: m3,
        kind: esc_kind,
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_wm) = prepared_wm.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_wm: Value =
        serde_json::from_str(coord_wm.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(payload_wm["messages"], json!([]));
    Ok(())
}

#[test]
fn board_context_deduplicates_inlined_board_observations_and_escalation_trigger_post() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let st = State::open(&tmp.path().join("state"))?;

    let (source, p_contract, p_slid_handoff, p_blocker, p_recent_handoff, task_obs_id) =
        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,analyzing,analysis)
                 VALUES('s_bdedup',?,'公告板去重测试','running',1,'main','',1,'tok-bd')",
                [&root],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content)
                 VALUES('s_bdedup','user','检查板面与观察去重')",
                [],
            )?;
            let source = db.last_insert_rowid();
            let worker_def = json!({
                "key": "worker-a",
                "title": "子任务A",
                "delivery": "实现模块A",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
                 VALUES('t_a','s_bdedup',?1,'worker-a',?2,0,'running',1)",
                params![source, worker_def.to_string()],
            )?;

            let limits = board::BoardCircuitLimits {
                max_posts_per_task: 128,
                max_posts_per_session: 256,
                ..board::BoardCircuitLimits::default()
            };
            let contract = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_bdedup".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Contract,
                    body: "ACTIVE_CONTRACT_BODY_ONCE".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &limits,
            )?;
            let slid_handoff = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_bdedup".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Worker,
                    author_task_id: Some("t_a".into()),
                    author_key: "worker-a".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Handoff,
                    body: "SLID_OUT_HANDOFF_KEEP_IN_OBS".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            let blocker = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_bdedup".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Worker,
                    author_task_id: Some("t_a".into()),
                    author_key: "worker-a".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Blocker,
                    body: "ACTIVE_BLOCKER_TRIGGER_BODY".into(),
                    mentions: vec!["coordinator".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            // Push 40 status posts so `slid_handoff` slides out of the 40-post `board.posts` window.
            for idx in 0..40 {
                board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s_bdedup".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Worker,
                        author_task_id: Some("t_a".into()),
                        author_key: "worker-a".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Status,
                        body: format!("状态进展 #{idx}"),
                        mentions: vec![],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &limits,
                )?;
            }
            let recent_handoff = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_bdedup".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Worker,
                    author_task_id: Some("t_a".into()),
                    author_key: "worker-a".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Handoff,
                    body: "RECENT_WINDOW_HANDOFF_BODY".into(),
                    mentions: vec!["coordinator".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            let task_obs = capsule::record_observation(
                db,
                "s_bdedup",
                &capsule::RecordObservationInput {
                    kind: capsule::ObservationKind::Progress,
                    priority: capsule::ObservationPriority::Normal,
                    source_type: capsule::ObservationSourceType::Task,
                    source_ref: Some("task:t_a:att1:summary".into()),
                    content: "NON_BOARD_TASK_OBS_KEEP".into(),
                },
            )?;
            Ok((
                source,
                contract.id,
                slid_handoff.id,
                blocker.id,
                recent_handoff.id,
                task_obs.id,
            ))
        })?;

    // 1. Normal turn: observations drop activeContracts, blockers, and recent-40 board.posts entries,
    //    keeping ONLY the board_post observation that slid out of the 40-post window + non-board observations.
    let normal = Analysis {
        st: Arc::clone(&st),
        session: "s_bdedup".into(),
        root: root.clone(),
        token: "tok-bd".into(),
        source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_norm) = normal.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_norm: Value =
        serde_json::from_str(coord_norm.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(payload_norm["board"]["activeContracts"][0]["id"], p_contract);
    assert_eq!(payload_norm["board"]["blockers"][0]["id"], p_blocker);
    let recent_post_ids: Vec<i64> = payload_norm["board"]["posts"]
        .as_array()
        .context("board.posts")?
        .iter()
        .filter_map(|p| p["id"].as_i64())
        .collect();
    assert!(recent_post_ids.contains(&p_recent_handoff));
    assert!(!recent_post_ids.contains(&p_slid_handoff));

    let norm_obs = payload_norm["observations"]
        .as_array()
        .context("observations")?;
    let norm_refs: Vec<&str> = norm_obs
        .iter()
        .filter_map(|o| o["sourceRef"].as_str())
        .collect();
    let slid_ref = format!("post:{p_slid_handoff}");
    assert_eq!(
        norm_refs,
        vec![slid_ref.as_str(), "task:t_a:att1:summary"],
        "only slid-out board observation and non-board observation should remain: {norm_obs:?}"
    );
    assert!(norm_obs.iter().any(|o| o["id"].as_i64() == Some(task_obs_id)));

    // Incremental follow-up turn with unchanged board must NOT re-inject inlined board observations.
    let mut next_ctx = coord_norm.context.clone();
    next_ctx["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": source + 1, "role": "user", "content": "继续"}));
    let delta = crate::prompts::coordinator_model_context(
        &crate::prompts::CoordinatorPrompt {
            mode: crate::prompts::CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &next_ctx,
        },
        Some(coord_norm.snapshot),
        crate::prompts::context::ContextWindow {
            size: 64_000,
            used: 4_000,
        },
    );
    assert!(delta.payload.get("board").is_none());
    assert!(delta.payload.get("observations").is_none());

    // 2. BoardEscalation triggered by Blocker post: `escalation.post` carries full body once;
    //    `board.blockers` and `observations` both omit `p_blocker` (no double/triple injection).
    let esc_blocker = Analysis {
        st: Arc::clone(&st),
        session: "s_bdedup".into(),
        root: root.clone(),
        token: "tok-bd".into(),
        source,
        kind: Arc::new(AnalysisKind::BoardEscalation {
            trigger: "mention".into(),
            post_id: Some(p_blocker),
            event_id: 10,
        }),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_eb) = esc_blocker.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_eb: Value =
        serde_json::from_str(coord_eb.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(payload_eb["escalation"]["post"]["id"], p_blocker);
    assert_eq!(
        payload_eb["escalation"]["post"]["body"],
        "ACTIVE_BLOCKER_TRIGGER_BODY"
    );
    assert!(
        payload_eb["board"].get("blockers").is_none(),
        "trigger blocker post must be removed from board.blockers when escalation.post carries it"
    );
    assert_eq!(
        coord_eb.prompt.matches("ACTIVE_BLOCKER_TRIGGER_BODY").count(),
        1,
        "trigger blocker body must appear exactly once across the entire prompt"
    );

    // 3. BoardEscalation triggered by Handoff post in `posts`: removed from `board.posts` & `observations`.
    let esc_handoff = Analysis {
        st: Arc::clone(&st),
        session: "s_bdedup".into(),
        root,
        token: "tok-bd".into(),
        source,
        kind: Arc::new(AnalysisKind::BoardEscalation {
            trigger: "mention".into(),
            post_id: Some(p_recent_handoff),
            event_id: 11,
        }),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_eh) = esc_handoff.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_eh: Value =
        serde_json::from_str(coord_eh.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(payload_eh["escalation"]["post"]["id"], p_recent_handoff);
    assert!(
        !payload_eh["board"]["posts"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["id"].as_i64() == Some(p_recent_handoff))
    );
    assert_eq!(
        coord_eh.prompt.matches("RECENT_WINDOW_HANDOFF_BODY").count(),
        1,
        "trigger handoff body must appear exactly once across the entire prompt"
    );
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
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, session, _, _, _, emit| {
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
                        invocation.prompt.lines().last().context("missing payload")?,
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
            "INSERT INTO sessions(id,root,goal,branch,base,read_only,lead_config,worker_config)
             VALUES('nat_cold_ttl',?,'冷缓存原生重建','main','',1,?2,?2)",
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
    run_scripted_turn(&st, &root, "coord_cold_ttl", "tok-cct", "隔了十分钟继续推进")?;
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
        let lead = crate::SessionRef::Repository("coord_cold_ttl").read_agents(db)?.lead;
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
        let saved_usage =
            storage::load_usage(db, "nat_cold_ttl", "antigravity", &rebuilt_cold_n)?
                .context("missing saved nat usage")?;
        let updated_at = saved_usage["updatedAt"]
            .as_i64()
            .context("missing updatedAt in native usage")?;
        assert!(updated_at >= before_commit_ms);
        let lead = crate::SessionRef::Repository("nat_cold_ttl").read_agents(db)?.lead;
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
    run_scripted_turn(&st, &root, "coord_warm_ttl", "tok-cwt", "五分钟内热缓存重建")?;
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

#[test]
fn coordinator_resume_slims_unchanged_rules_and_schema_resends_on_drift_and_meters_prompt_bytes()
-> Result<()> {
    use crate::prompts::{
        CoordinatorMode, CoordinatorPrompt, SkillReference,
        context::{coordinator_schema_digest, ContextWindow},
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
    let prefix_bytes_1 = analysis1["promptBytes"]["prefixAndSkills"].as_u64().unwrap();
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
    let prefix_bytes_2 = analysis2["promptBytes"]["prefixAndSkills"].as_u64().unwrap();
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
    let analysis5 = st.read(|db| {
        usage::analysis(db, "coord_slim_e2e", "tok-s5")?.context("missing a5")
    })?;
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

mod native_hot_orchestration_tests {
    use super::*;
    use crate::{
        process::{NativeTurnCommand, NativeTurnOutcome},
        repo::{request, request_for, snapshot},
    };
    use std::{
        sync::{Mutex, mpsc},
        time::Duration,
    };

    const WAIT: Duration = Duration::from_secs(10);

    fn cli_name(cli: crate::process::Cli) -> &'static str {
        match cli {
            crate::process::Cli::Codex => "codex",
            crate::process::Cli::Antigravity => "antigravity",
        }
    }

    #[derive(Debug, Clone)]
    struct RecordedTurn {
        provider: String,
        turn_idx: usize,
        is_resume: bool,
        thread: Option<String>,
        prompt: String,
    }

    fn seed_native_repo(
        st: &Arc<State>,
        root: &str,
        sid: &str,
        provider: &str,
        read_only: bool,
    ) -> Result<()> {
        st.repos.lock().expect("repos lock").insert(
            root.to_owned(),
            json!({"root": root, "branch": "main", "head": "base-sha", "changes": []}),
        );
        let lead_cfg = json!({"provider": provider, "model": null, "effort": null}).to_string();
        st.write(root, |db| {
            db.execute("INSERT OR IGNORE INTO projects(root) VALUES(?)", [root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only,lead_config,worker_config)
                 VALUES(?1,?2,'新仓库会话','draft',1,'main','base-sha',?3,?4,?4)",
                params![sid, root, i64::from(read_only), lead_cfg],
            )?;
            Ok(())
        })
    }

    fn find_req<'a>(snap: &'a Value, sid: &str) -> &'a Value {
        snap["requirements"]
            .as_array()
            .expect("requirements array")
            .iter()
            .find(|r| r["id"] == sid)
            .expect("session exists in snapshot")
    }

    fn session_messages(snap: &Value, sid: &str) -> Vec<Value> {
        snap["messages"]
            .as_array()
            .expect("messages array")
            .iter()
            .filter(|m| m["requirement"] == sid)
            .cloned()
            .collect()
    }

    #[test]
    fn native_hot_interrupt_both_engines_preserves_order_and_in_place_thread() -> Result<()> {
        for provider in ["codex", "antigravity"] {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().to_string_lossy().into_owned();
            let sid = format!("s-hot-{provider}");
            let thread_id = uuid::Uuid::new_v4().to_string();
            let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
            let (ready_tx, ready_rx) = mpsc::channel::<()>();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let release_rx = Arc::new(Mutex::new(release_rx));

            let mut st = State::open(&tmp.path().join("state"))?;
            {
                let recorded = Arc::clone(&recorded);
                let thread_id = thread_id.clone();
                let release_rx = Arc::clone(&release_rx);
                Arc::get_mut(&mut st)
                    .expect("fresh state is unique")
                    .agent
                    .mock_native_loop = Some(Box::new(
                    move |role, inv, session, _, turn_idx, control, _, emit| {
                        let (is_resume, thread) = match session {
                            AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                            _ => (false, None),
                        };
                        recorded.lock().unwrap().push(RecordedTurn {
                            provider: cli_name(role.cli).to_owned(),
                            turn_idx,
                            is_resume,
                            thread,
                            prompt: inv.prompt.to_owned(),
                        });
                        if turn_idx == 0 {
                            emit(json!({"kind": "thread", "thread": thread_id}));
                            emit(json!({"kind": "reasoning", "text": "先分析用户问题"}));
                            emit(json!({
                                "kind": "tool",
                                "op": "call-1",
                                "text": "读取配置"
                            }));
                            let _ = ready_tx.send(());
                            let cmd = tokio::runtime::Handle::current().block_on(
                                tokio::time::timeout(WAIT, control.recv()),
                            )?;
                            assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                            release_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(WAIT)
                                .expect("release turn 0");
                            emit(json!({
                                "kind": "tool",
                                "op": "call-1",
                                "text": "读取配置",
                                "outcome": "cancelled"
                            }));
                            return Ok(NativeTurnOutcome::Interrupted {
                                partial_reply: "Lead1 半截正文".into(),
                                confirmed: true,
                            });
                        }
                        Ok(NativeTurnOutcome::Completed {
                            reply: format!("Lead2 回复：{}", inv.prompt),
                            message_id: Some("msg-2".into()),
                        })
                    },
                ));
            }
            seed_native_repo(&st, &root, &sid, provider, true)?;

            let _ = request(
                &st,
                "/coordinator",
                &json!({
                    "root": root,
                    "requirement": sid,
                    "action": "discuss",
                    "text": "User1"
                }),
            )?;
            ready_rx.recv_timeout(WAIT).expect("turn 0 started");

            let mid = request(
                &st,
                "/coordinator",
                &json!({
                    "root": root,
                    "requirement": sid,
                    "action": "discuss",
                    "text": "User2",
                    "mode": "interrupt"
                }),
            )?;
            assert_eq!(
                find_req(&mid, &sid)["interrupting"],
                json!(true),
                "{provider}: interrupting flag must be true while awaiting stop confirm"
            );
            let mid_msgs = session_messages(&mid, &sid);
            assert_eq!(
                mid_msgs.len(),
                1,
                "{provider}: User2 must not enter messages before Lead1[interrupted]"
            );
            assert_eq!(mid_msgs[0]["content"], "User1");

            release_tx.send(()).expect("release turn 0");
            assert!(
                st.drain_timeout(&sid, WAIT),
                "{provider}: analysis job should drain cleanly"
            );

            let after = snapshot(&st, &root)?;
            let req = find_req(&after, &sid);
            assert_eq!(req["interrupting"], json!(false));
            assert_eq!(req["queuedMessages"], json!([]));
            assert_ne!(req["state"], "planning");

            let msgs = session_messages(&after, &sid);
            assert_eq!(msgs.len(), 4, "{provider}: expected User1 -> Lead1 -> User2 -> Lead2");
            let ids: Vec<i64> = msgs.iter().map(|m| m["id"].as_i64().unwrap()).collect();
            assert!(
                ids.windows(2).all(|w| w[0] < w[1]),
                "{provider}: message ids must strictly increase: {ids:?}"
            );
            assert_eq!(msgs[0]["role"], "user");
            assert_eq!(msgs[0]["content"], "User1");
            assert!(msgs[0].get("interrupted").is_none());

            assert_eq!(msgs[1]["role"], "lead");
            assert_eq!(msgs[1]["content"], "Lead1 半截正文");
            assert_eq!(msgs[1]["interrupted"], json!(true));
            let steps = msgs[1]["analysisSteps"]
                .as_array()
                .expect("interrupted message should retain steps");
            assert!(!steps.is_empty());
            assert!(steps.iter().all(|s| s["running"] == json!(false)));

            assert_eq!(msgs[2]["role"], "user");
            assert_eq!(msgs[2]["content"], "User2");
            assert!(msgs[2].get("interrupted").is_none());

            assert_eq!(msgs[3]["role"], "lead");
            assert_eq!(msgs[3]["content"], "Lead2 回复：User2");
            assert!(msgs[3].get("interrupted").is_none());

            st.read(|db| {
                let analysis_states: Vec<Option<String>> = db
                    .prepare("SELECT analysis_state FROM messages WHERE requirement=? ORDER BY id")?
                    .query_map([&sid], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                assert!(
                    analysis_states.iter().all(Option::is_none),
                    "{provider}: analysis_state must never contain 'interrupted' or remain stuck: {analysis_states:?}"
                );
                let saved = storage::load(db, &sid)?.context("saved coordinator thread")?;
                assert!(saved.valid, "{provider}: hot thread must remain valid=1");
                assert_eq!(saved.provider, provider);
                assert_eq!(saved.thread, thread_id);
                assert_eq!(saved.protocol_version, session::NATIVE_DIRECT_PROTOCOL_VERSION);
                assert_eq!(saved.last_message_id, ids[2]);
                Ok(())
            })?;

            let turns = recorded.lock().unwrap();
            assert_eq!(turns.len(), 2, "{provider}: expected 2 turns in one hot loop");
            assert_eq!(turns[0].turn_idx, 0);
            assert!(!turns[0].is_resume);
            assert_eq!(turns[0].prompt, "User1");
            assert_eq!(turns[1].turn_idx, 1);
            assert!(turns[1].is_resume);
            assert_eq!(turns[1].thread.as_deref(), Some(thread_id.as_str()));
            assert_eq!(turns[1].prompt, "User2");
        }
        Ok(())
    }

    #[test]
    fn native_empty_interrupt_skips_bubble_and_steps_only_interrupt_persists_collapsed()
    -> Result<()> {
        // Case A: empty interrupt (no partial_reply, no steps) -> no Lead1 bubble.
        {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().to_string_lossy().into_owned();
            let sid = "s-empty-interrupt";
            let thread_id = uuid::Uuid::new_v4().to_string();
            let (ready_tx, ready_rx) = mpsc::channel::<()>();

            let mut st = State::open(&tmp.path().join("state"))?;
            {
                let thread_id = thread_id.clone();
                Arc::get_mut(&mut st)
                    .expect("fresh state")
                    .agent
                    .mock_native_loop = Some(Box::new(
                    move |_, inv, _, _, turn_idx, control, _, emit| {
                        if turn_idx == 0 {
                            emit(json!({"kind": "thread", "thread": thread_id}));
                            let _ = ready_tx.send(());
                            let cmd = tokio::runtime::Handle::current().block_on(
                                tokio::time::timeout(WAIT, control.recv()),
                            )?;
                            assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                            return Ok(NativeTurnOutcome::Interrupted {
                                partial_reply: "   \n ".into(),
                                confirmed: true,
                            });
                        }
                        Ok(NativeTurnOutcome::Completed {
                            reply: format!("答复 {}", inv.prompt),
                            message_id: None,
                        })
                    },
                ));
            }
            seed_native_repo(&st, &root, sid, "antigravity", true)?;

            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
            )?;
            ready_rx.recv_timeout(WAIT).expect("turn 0 ready");
            request(
                &st,
                "/coordinator",
                &json!({
                    "root": root,
                    "requirement": sid,
                    "action": "discuss",
                    "text": "User2",
                    "mode": "interrupt"
                }),
            )?;
            assert!(st.drain_timeout(sid, WAIT));

            let snap = snapshot(&st, &root)?;
            let msgs = session_messages(&snap, sid);
            assert_eq!(msgs.len(), 3, "empty interrupt must not insert empty lead bubble");
            assert_eq!(msgs[0]["role"], "user");
            assert_eq!(msgs[0]["content"], "User1");
            assert_eq!(msgs[1]["role"], "user");
            assert_eq!(msgs[1]["content"], "User2");
            assert_eq!(msgs[2]["role"], "lead");
            assert_eq!(msgs[2]["content"], "答复 User2");
        }

        // Case B: steps-only interrupt (empty partial_reply, non-empty reasoning/tool step) -> persists interrupted=true with empty content and steps.
        {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().to_string_lossy().into_owned();
            let sid = "s-steps-only-interrupt";
            let thread_id = uuid::Uuid::new_v4().to_string();
            let (ready_tx, ready_rx) = mpsc::channel::<()>();

            let mut st = State::open(&tmp.path().join("state"))?;
            {
                let thread_id = thread_id.clone();
                Arc::get_mut(&mut st)
                    .expect("fresh state")
                    .agent
                    .mock_native_loop = Some(Box::new(
                    move |_, _, _, _, turn_idx, control, _, emit| {
                        assert_eq!(turn_idx, 0);
                        emit(json!({"kind": "thread", "thread": thread_id}));
                        emit(json!({"kind": "reasoning", "text": "正在排查依赖"}));
                        let _ = ready_tx.send(());
                        let cmd = tokio::runtime::Handle::current().block_on(
                            tokio::time::timeout(WAIT, control.recv()),
                        )?;
                        assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                        Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: String::new(),
                            confirmed: true,
                        })
                    },
                ));
            }
            seed_native_repo(&st, &root, sid, "codex", true)?;

            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
            )?;
            ready_rx.recv_timeout(WAIT).expect("turn 0 ready");
            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "stop-analysis"}),
            )?;
            assert!(st.drain_timeout(sid, WAIT));

            let snap = snapshot(&st, &root)?;
            let msgs = session_messages(&snap, sid);
            assert_eq!(msgs.len(), 2);
            assert_eq!(msgs[1]["role"], "lead");
            assert_eq!(msgs[1]["content"], "");
            assert_eq!(msgs[1]["interrupted"], json!(true));
            assert!(
                msgs[1]["analysisSteps"]
                    .as_array()
                    .is_some_and(|steps| !steps.is_empty() && steps.iter().all(|s| s["running"] == json!(false)))
            );
        }
        Ok(())
    }

    #[test]
    fn native_pure_stop_preserves_hot_thread_does_not_drain_queue_and_allows_idle_promote()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-pure-stop";
        let thread_id = uuid::Uuid::new_v4().to_string();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let run_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let recorded = Arc::clone(&recorded);
            let thread_id = thread_id.clone();
            let release_rx = Arc::clone(&release_rx);
            let run_count = Arc::clone(&run_count);
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, control, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    let idx = run_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    if idx == 0 {
                        emit(json!({"kind": "thread", "thread": thread_id}));
                        let _ = ready_tx.send(());
                        let cmd = tokio::runtime::Handle::current().block_on(
                            tokio::time::timeout(WAIT, control.recv()),
                        )?;
                        assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                        release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(WAIT)
                            .expect("release pure stop");
                        return Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: "纯停止前输出".into(),
                            confirmed: true,
                        });
                    }
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("完成:{}", inv.prompt),
                        message_id: None,
                    })
                },
            ));
        }
        seed_native_repo(&st, &root, sid, "codex", true)?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
        )?;
        ready_rx.recv_timeout(WAIT).expect("turn 0 ready");

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q1"}),
        )?;
        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q2", "mode": "queue"}),
        )?;

        let stopping = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "stop-analysis"}),
        )?;
        assert_eq!(find_req(&stopping, sid)["interrupting"], json!(true));
        release_tx.send(()).expect("release pure stop");
        assert!(st.drain_timeout(sid, WAIT));

        let stopped = snapshot(&st, &root)?;
        let req = find_req(&stopped, sid);
        assert_eq!(req["interrupting"], json!(false));
        assert_ne!(req["state"], "planning");
        let queued = req["queuedMessages"].as_array().expect("queuedMessages");
        assert_eq!(queued.len(), 2, "pure stop must NOT consume queued messages");
        assert_eq!(queued[0]["content"], "Q1");
        assert_eq!(queued[1]["content"], "Q2");
        let q2_id = queued[1]["id"].as_i64().unwrap();

        // Preserved hot thread valid=1 and set-read-only blocked while queue non-empty.
        st.read(|db| {
            let saved = storage::load(db, sid)?.context("preserved thread")?;
            assert!(saved.valid);
            assert_eq!(saved.thread, thread_id);
            Ok(())
        })?;
        assert!(
            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "set-read-only", "readOnly": false})
            )
            .is_err(),
            "set-read-only must reject switching when native_queued_messages is non-empty"
        );

        // Idle promote-queued on Q2 resumes the preserved hot thread and then FIFO-drains Q1 in-place.
        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "promote-queued", "queueId": q2_id}),
        )?;
        assert!(st.drain_timeout(sid, WAIT));

        let done = snapshot(&st, &root)?;
        assert_eq!(find_req(&done, sid)["queuedMessages"], json!([]));
        let turns = recorded.lock().unwrap();
        assert_eq!(turns.len(), 3);
        assert!(!turns[0].is_resume && turns[0].prompt == "User1");
        assert!(turns[1].is_resume);
        assert_eq!(turns[1].thread.as_deref(), Some(thread_id.as_str()));
        assert_eq!(turns[1].prompt, "Q2");
        assert_eq!(turns[2].turn_idx, 1);
        assert!(turns[2].is_resume);
        assert_eq!(turns[2].thread.as_deref(), Some(thread_id.as_str()));
        assert_eq!(turns[2].prompt, "Q1");

        // Now queue is empty -> set-read-only to orchestration mode succeeds.
        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "set-read-only", "readOnly": false}),
        )?;
        Ok(())
    }

    #[test]
    fn native_normal_completion_auto_consumes_queue_fifo_with_delete_and_recall() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-fifo";
        let thread_id = uuid::Uuid::new_v4().to_string();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let recorded = Arc::clone(&recorded);
            let thread_id = thread_id.clone();
            let release_rx = Arc::clone(&release_rx);
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, _, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    if turn_idx == 0 {
                        emit(json!({"kind": "thread", "thread": thread_id}));
                        let _ = ready_tx.send(());
                        release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(WAIT)
                            .expect("release turn 0");
                    }
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("回复:{}", inv.prompt),
                        message_id: None,
                    })
                },
            ));
        }
        seed_native_repo(&st, &root, sid, "antigravity", true)?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
        )?;
        ready_rx.recv_timeout(WAIT).expect("turn 0 ready");

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q1"}),
        )?;
        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q2"}),
        )?;
        let queued_snap = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q3"}),
        )?;
        let queued = find_req(&queued_snap, sid)["queuedMessages"]
            .as_array()
            .expect("queued");
        assert_eq!(queued.len(), 3);
        let q2_id = queued[1]["id"].as_i64().unwrap();
        let q3_id = queued[2]["id"].as_i64().unwrap();

        // Delete Q2 and recall Q3 (verifying top-level recalled payload), then re-enqueue Q3-edited.
        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "delete-queued", "queueId": q2_id}),
        )?;
        let recalled_resp = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "recall-queued", "queueId": q3_id}),
        )?;
        assert_eq!(recalled_resp["recalled"]["id"], json!(q3_id));
        assert_eq!(recalled_resp["recalled"]["content"], "Q3");
        assert_eq!(recalled_resp["recalled"]["attachments"], json!([]));

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q3-edited"}),
        )?;

        release_tx.send(()).expect("release turn 0");
        assert!(st.drain_timeout(sid, WAIT));

        let turns = recorded.lock().unwrap();
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[0].turn_idx, 0);
        assert_eq!(turns[0].prompt, "User1");
        assert_eq!(turns[1].turn_idx, 1);
        assert_eq!(turns[1].thread.as_deref(), Some(thread_id.as_str()));
        assert_eq!(turns[1].prompt, "Q1");
        assert_eq!(turns[2].turn_idx, 2);
        assert_eq!(turns[2].thread.as_deref(), Some(thread_id.as_str()));
        assert_eq!(turns[2].prompt, "Q3-edited");

        let done = snapshot(&st, &root)?;
        let msgs = session_messages(&done, sid);
        let pairs: Vec<(&str, &str)> = msgs
            .iter()
            .map(|m| (m["role"].as_str().unwrap(), m["content"].as_str().unwrap()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("user", "User1"),
                ("lead", "回复:User1"),
                ("user", "Q1"),
                ("lead", "回复:Q1"),
                ("user", "Q3-edited"),
                ("lead", "回复:Q3-edited"),
            ]
        );
        Ok(())
    }

    #[test]
    fn native_rapid_fire_interrupt_overwrites_safely_pushing_displaced_direct_to_queue_head()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let sid = "s-rapid-fire";
        let thread_id = uuid::Uuid::new_v4().to_string();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));

        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let recorded = Arc::clone(&recorded);
            let thread_id = thread_id.clone();
            let release_rx = Arc::clone(&release_rx);
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, control, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    if turn_idx == 0 {
                        emit(json!({"kind": "thread", "thread": thread_id}));
                        let _ = ready_tx.send(());
                        let cmd = tokio::runtime::Handle::current().block_on(
                            tokio::time::timeout(WAIT, control.recv()),
                        )?;
                        assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                        release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(WAIT)
                            .expect("release turn 0");
                        return Ok(NativeTurnOutcome::Interrupted {
                            partial_reply: "Lead1 中断".into(),
                            confirmed: true,
                        });
                    }
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("完成:{}", inv.prompt),
                        message_id: None,
                    })
                },
            ));
        }
        seed_native_repo(&st, &root, sid, "codex", true)?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
        )?;
        ready_rx.recv_timeout(WAIT).expect("turn 0 ready");

        // Enqueue Q1 first.
        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q1"}),
        )?;
        // Rapid interrupt 1: User2.
        request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": sid,
                "action": "discuss",
                "text": "User2",
                "mode": "interrupt"
            }),
        )?;
        // Rapid interrupt 2 before turn 0 confirms stop: User3 overwrites User2 -> User2 pushed to head before Q1!
        let snap_after_2 = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": sid,
                "action": "discuss",
                "text": "User3",
                "mode": "interrupt"
            }),
        )?;
        let q_after_2: Vec<(i64, String)> = find_req(&snap_after_2, sid)["queuedMessages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| (q["id"].as_i64().unwrap(), q["content"].as_str().unwrap().to_owned()))
            .collect();
        assert_eq!(
            q_after_2.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>(),
            vec!["User2", "Q1"],
            "displaced User2 must be pushed to head ahead of Q1"
        );
        let q1_id = q_after_2[1].0;

        // Rapid interrupt 3: promote-queued Q1 overwrites User3 -> User3 pushed to head ahead of User2, Q1 remapped and runs first!
        let snap_after_3 = request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": sid,
                "action": "promote-queued",
                "queueId": q1_id
            }),
        )?;
        let q_after_3: Vec<&str> = find_req(&snap_after_3, sid)["queuedMessages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| q["content"].as_str().unwrap())
            .collect();
        assert_eq!(q_after_3, vec!["User3", "User2", "Q1"]);

        release_tx.send(()).expect("release turn 0");
        assert!(st.drain_timeout(sid, WAIT));

        let turns = recorded.lock().unwrap();
        let prompts: Vec<&str> = turns.iter().map(|t| t.prompt.as_str()).collect();
        assert_eq!(prompts, vec!["User1", "Q1", "User3", "User2"]);
        assert_eq!(
            turns.iter().map(|t| t.turn_idx).collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
            "all 4 turns should stay in a single hot native loop"
        );
        assert!(
            turns[1..]
                .iter()
                .all(|t| t.is_resume && t.thread.as_deref() == Some(thread_id.as_str()))
        );
        Ok(())
    }

    #[test]
    fn native_unconfirmed_timeout_and_engine_switch_degrade_and_continue_next_input() -> Result<()>
    {
        // Case A: 5s timeout (confirmed = false) deletes old thread and degrades to fresh loop with fallback history.
        {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().to_string_lossy().into_owned();
            let sid = "s-timeout-degrade";
            let thread_1 = uuid::Uuid::new_v4().to_string();
            let thread_2 = uuid::Uuid::new_v4().to_string();
            let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
            let (ready_tx, ready_rx) = mpsc::channel::<()>();
            let call_num = Arc::new(std::sync::atomic::AtomicUsize::new(0));

            let mut st = State::open(&tmp.path().join("state"))?;
            {
                let recorded = Arc::clone(&recorded);
                let thread_1 = thread_1.clone();
                let thread_2 = thread_2.clone();
                let call_num = Arc::clone(&call_num);
                Arc::get_mut(&mut st)
                    .expect("fresh state")
                    .agent
                    .mock_native_loop = Some(Box::new(
                    move |role, inv, session, _, turn_idx, control, _, emit| {
                        let (is_resume, thread) = match session {
                            AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                            _ => (false, None),
                        };
                        let n = call_num.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        recorded.lock().unwrap().push(RecordedTurn {
                            provider: cli_name(role.cli).to_owned(),
                            turn_idx,
                            is_resume,
                            thread,
                            prompt: inv.prompt.to_owned(),
                        });
                        if n == 0 {
                            emit(json!({"kind": "thread", "thread": thread_1}));
                            let _ = ready_tx.send(());
                            let cmd = tokio::runtime::Handle::current().block_on(
                                tokio::time::timeout(WAIT, control.recv()),
                            )?;
                            assert_eq!(cmd, Some(NativeTurnCommand::Interrupt));
                            return Ok(NativeTurnOutcome::Interrupted {
                                partial_reply: "超时前半截".into(),
                                confirmed: false,
                            });
                        }
                        emit(json!({"kind": "thread", "thread": thread_2}));
                        Ok(NativeTurnOutcome::Completed {
                            reply: "降级续跑成功".into(),
                            message_id: None,
                        })
                    },
                ));
            }
            seed_native_repo(&st, &root, sid, "antigravity", true)?;

            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
            )?;
            ready_rx.recv_timeout(WAIT).expect("turn 0 ready");
            request(
                &st,
                "/coordinator",
                &json!({
                    "root": root,
                    "requirement": sid,
                    "action": "discuss",
                    "text": "User2",
                    "mode": "interrupt"
                }),
            )?;
            assert!(st.drain_timeout(sid, WAIT));

            let turns = recorded.lock().unwrap();
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[0].turn_idx, 0);
            assert!(!turns[0].is_resume);
            assert_eq!(turns[1].turn_idx, 0, "confirmed=false must start a fresh degraded loop");
            assert!(!turns[1].is_resume);
            assert!(turns[1].prompt.contains("User1"));
            assert!(turns[1].prompt.contains("超时前半截"));
            assert!(turns[1].prompt.contains("User2"));

            let snap = snapshot(&st, &root)?;
            let msgs = session_messages(&snap, sid);
            assert_eq!(msgs.len(), 4);
            assert_eq!(msgs[1]["content"], "超时前半截");
            assert_eq!(msgs[1]["interrupted"], json!(true));
            assert_eq!(msgs[2]["content"], "User2");
            assert_eq!(msgs[3]["content"], "降级续跑成功");

            st.read(|db| {
                let saved = storage::load(db, sid)?.context("new thread committed")?;
                assert!(saved.valid);
                assert_eq!(saved.thread, thread_2);
                Ok(())
            })?;
        }

        // Case B: Engine switch (codex -> antigravity) between turns closes old loop and rebuilds on new engine.
        {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().to_string_lossy().into_owned();
            let sid = "s-engine-switch";
            let codex_thread = uuid::Uuid::new_v4().to_string();
            let agy_thread = uuid::Uuid::new_v4().to_string();
            let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
            let (ready_tx, ready_rx) = mpsc::channel::<()>();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let release_rx = Arc::new(Mutex::new(release_rx));
            let call_num = Arc::new(std::sync::atomic::AtomicUsize::new(0));

            let mut st = State::open(&tmp.path().join("state"))?;
            {
                let recorded = Arc::clone(&recorded);
                let codex_thread = codex_thread.clone();
                let agy_thread = agy_thread.clone();
                let release_rx = Arc::clone(&release_rx);
                let call_num = Arc::clone(&call_num);
                Arc::get_mut(&mut st)
                    .expect("fresh state")
                    .agent
                    .mock_native_loop = Some(Box::new(
                    move |role, inv, session, _, turn_idx, _, _, emit| {
                        let (is_resume, thread) = match session {
                            AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                            _ => (false, None),
                        };
                        let n = call_num.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        recorded.lock().unwrap().push(RecordedTurn {
                            provider: cli_name(role.cli).to_owned(),
                            turn_idx,
                            is_resume,
                            thread,
                            prompt: inv.prompt.to_owned(),
                        });
                        if n == 0 {
                            emit(json!({"kind": "thread", "thread": codex_thread}));
                            let _ = ready_tx.send(());
                            release_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(WAIT)
                                .expect("release codex turn");
                            return Ok(NativeTurnOutcome::Completed {
                                reply: "Codex 首轮回复".into(),
                                message_id: None,
                            });
                        }
                        emit(json!({"kind": "thread", "thread": agy_thread}));
                        Ok(NativeTurnOutcome::Completed {
                            reply: "Antigravity 切换续跑回复".into(),
                            message_id: None,
                        })
                    },
                ));
            }
            seed_native_repo(&st, &root, sid, "codex", true)?;

            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User1"}),
            )?;
            ready_rx.recv_timeout(WAIT).expect("codex turn ready");
            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "discuss", "text": "Q1"}),
            )?;
            // Switch lead_config to antigravity while turn 0 is running.
            st.write(&root, |db| {
                let agy = crate::AgentConfig {
                    provider: "antigravity".into(),
                    model: None,
                    effort: None,
                };
                crate::SessionRef::Repository(sid).write_agents(db, &agy, None)
            })?;
            release_tx.send(()).expect("release codex turn");
            assert!(st.drain_timeout(sid, WAIT));

            let turns = recorded.lock().unwrap();
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[0].provider, "codex");
            assert_eq!(turns[0].turn_idx, 0);
            assert_eq!(turns[1].provider, "antigravity");
            assert_eq!(turns[1].turn_idx, 0, "engine switch must close old loop and open new engine");
            assert!(!turns[1].is_resume);
            assert!(turns[1].prompt.contains("Codex 首轮回复"));
            assert!(turns[1].prompt.contains("Q1"));

            st.read(|db| {
                let saved = storage::load(db, sid)?.context("antigravity thread")?;
                assert!(saved.valid);
                assert_eq!(saved.provider, "antigravity");
                assert_eq!(saved.thread, agy_thread);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn native_queue_routes_reject_non_native_and_mobile_recall_preserves_attachments() -> Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_string_lossy().into_owned();
        let st = State::open(&tmp.path().join("state"))?;
        seed_native_repo(&st, &root, "s-code", "codex", false)?;
        seed_native_repo(&st, &root, "s-native", "codex", true)?;

        // Orchestration mode rejects native queue actions and discuss mode.
        assert!(
            request(
                &st,
                "/coordinator",
                &json!({
                    "root": root,
                    "requirement": "s-code",
                    "action": "discuss",
                    "text": "hello",
                    "mode": "interrupt"
                })
            )
            .is_err()
        );
        for action in ["promote-queued", "recall-queued", "delete-queued"] {
            assert!(
                request(
                    &st,
                    "/coordinator",
                    &json!({
                        "root": root,
                        "requirement": "s-code",
                        "action": action,
                        "queueId": 1
                    })
                )
                .is_err(),
                "{action} must reject non-native session"
            );
        }

        // Seed a mobile device, an existing message_files entry, and analyzing=1 on s-native.
        let reused_fid = crate::state::id();
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO remote_devices(id,name,public_key,created_at,last_seen_at,kind)
                 VALUES('dev-phone','Phone','pk-phone',1,1,'mobile')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s-native','user','old')",
                [],
            )?;
            let old_mid = db.last_insert_rowid();
            db.execute(
                "INSERT INTO message_files(id,message,name,mime,content)
                 VALUES(?1,?2,'spec.txt','text/plain','hello spec')",
                params![reused_fid, old_mid],
            )?;
            db.execute(
                "UPDATE sessions SET analyzing=1,analysis='active-tok' WHERE id='s-native'",
                [],
            )?;
            Ok(())
        })?;
        let uploaded = crate::uploads::upload_bytes(
            &st,
            "dev-phone",
            "note.txt",
            "text/plain",
            b"mobile queued text".to_vec(),
        )?;
        let handle = uploaded["handle"].as_str().unwrap().to_owned();

        let enqueued = request_for(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s-native",
                "action": "discuss",
                "text": "mobile queued",
                "mode": "queue",
                "attachments": [format!("repo-file:{reused_fid}"), handle]
            }),
            Some("dev-phone"),
        )?;
        let queued = find_req(&enqueued, "s-native")["queuedMessages"]
            .as_array()
            .expect("queued");
        assert_eq!(queued.len(), 1);
        let qid = queued[0]["id"].as_i64().unwrap();

        let recalled = request_for(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s-native",
                "action": "recall-queued",
                "queueId": qid
            }),
            Some("dev-phone"),
        )?;
        assert_eq!(recalled["recalled"]["id"], json!(qid));
        assert_eq!(recalled["recalled"]["content"], "mobile queued");
        let atts = recalled["recalled"]["attachments"]
            .as_array()
            .expect("recalled attachments");
        assert_eq!(atts.len(), 2);
        assert_eq!(atts[0]["path"], format!("repo-file:{reused_fid}"));
        assert!(
            atts[1]["path"]
                .as_str()
                .is_some_and(|p| p.starts_with("mobile-upload/") && p.ends_with("/note.txt")),
            "expected mobile-upload path, got {:?}",
            atts[1]["path"]
        );
        assert_eq!(find_req(&recalled, "s-native")["queuedMessages"], json!([]));
        Ok(())
    }

    #[test]
    fn native_restart_clears_running_state_prevents_replay_preserves_hot_thread_and_keeps_code_session_queued()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let state_dir = tmp.path().join("state");
        let root = tmp.path().to_string_lossy().into_owned();
        let old_thread = uuid::Uuid::new_v4().to_string();
        let new_thread = uuid::Uuid::new_v4().to_string();

        let (user1_id, legacy_msg_id, code_msg_id) = {
            let st = State::open(&state_dir)?;
            seed_native_repo(&st, &root, "s-native", "codex", true)?;
            seed_native_repo(&st, &root, "s-native-legacy", "codex", true)?;
            seed_native_repo(&st, &root, "s-code", "codex", false)?;

            st.write(&root, |db| {
                db.execute(
                    "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                     VALUES('s-native','user','User1','running',100)",
                    [],
                )?;
                let user1_id = db.last_insert_rowid();
                db.execute(
                    "UPDATE sessions SET analyzing=1,analysis='tok-crash',analysis_started_at=100
                     WHERE id='s-native'",
                    [],
                )?;
                storage::commit(
                    db,
                    "s-native",
                    "tok-crash",
                    &storage::CoordinatorState {
                        provider: "codex".into(),
                        model: None,
                        thread: old_thread.clone(),
                        protocol_version: session::NATIVE_DIRECT_PROTOCOL_VERSION,
                        last_message_id: user1_id,
                        context_snapshot: json!({}),
                        valid: true,
                    },
                )?;

                db.execute(
                    "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                     VALUES('s-native-legacy','user','UserLegacy','queued',100)",
                    [],
                )?;
                let legacy_msg_id = db.last_insert_rowid();

                db.execute(
                    "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                     VALUES('s-code','user','CodeMsg1','running',100)",
                    [],
                )?;
                let code_msg_id = db.last_insert_rowid();
                db.execute(
                    "UPDATE sessions SET analyzing=1,analysis='tok-code',analysis_started_at=100
                     WHERE id='s-code'",
                    [],
                )?;
                Ok((user1_id, legacy_msg_id, code_msg_id))
            })?
        };

        // Reopen database to simulate app crash and startup recovery.
        let mut st = State::open(&state_dir)?;
        let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));
        {
            let recorded = Arc::clone(&recorded);
            let new_thread = new_thread.clone();
            Arc::get_mut(&mut st)
                .expect("fresh state")
                .agent
                .mock_native_loop = Some(Box::new(
                move |role, inv, session, _, turn_idx, _, _, emit| {
                    let (is_resume, thread) = match session {
                        AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                        _ => (false, None),
                    };
                    recorded.lock().unwrap().push(RecordedTurn {
                        provider: cli_name(role.cli).to_owned(),
                        turn_idx,
                        is_resume,
                        thread,
                        prompt: inv.prompt.to_owned(),
                    });
                    emit(json!({"kind": "thread", "thread": new_thread}));
                    Ok(NativeTurnOutcome::Completed {
                        reply: format!("回复:{}", inv.prompt),
                        message_id: None,
                    })
                },
            ));
        }
        st.repos.lock().expect("repos lock").insert(
            root.clone(),
            json!({"root": root, "branch": "main", "head": "base-sha", "changes": []}),
        );

        st.read(|db| {
            let native_state: Option<String> = db.query_row(
                "SELECT analysis_state FROM messages WHERE id=?1",
                [user1_id],
                |r| r.get(0),
            )?;
            assert_eq!(
                native_state, None,
                "native session running message must be cleared to NULL on restart"
            );
            let legacy_state: Option<String> = db.query_row(
                "SELECT analysis_state FROM messages WHERE id=?1",
                [legacy_msg_id],
                |r| r.get(0),
            )?;
            assert_eq!(
                legacy_state, None,
                "native session legacy queued message must be cleared to NULL on restart"
            );
            let code_state: Option<String> = db.query_row(
                "SELECT analysis_state FROM messages WHERE id=?1",
                [code_msg_id],
                |r| r.get(0),
            )?;
            assert_eq!(
                code_state.as_deref(),
                Some("queued"),
                "orchestration session running message must still recover to queued"
            );
            let saved = storage::load(db, "s-native")?.context("invalidated thread row")?;
            assert!(!saved.valid);
            Ok(())
        })?;

        // Sending idle User2 after restart must run only User2 without replaying User1.
        request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s-native",
                "action": "discuss",
                "text": "User2"
            }),
        )?;
        assert!(st.drain_timeout("s-native", WAIT));

        let turns = recorded.lock().unwrap();
        assert_eq!(turns.len(), 1, "User1 must not be replayed after User2 completes");
        assert!(turns[0].prompt.contains("User2"));

        let snap = snapshot(&st, &root)?;
        let msgs = session_messages(&snap, "s-native");
        assert_eq!(msgs.len(), 3, "expected User1 -> User2 -> Lead2");
        assert_eq!(msgs[0]["content"], "User1");
        assert_eq!(msgs[1]["content"], "User2");
        assert_eq!(msgs[2]["role"], "lead");
        let user2_id = msgs[1]["id"].as_i64().unwrap();

        st.read(|db| {
            let states: Vec<Option<String>> = db
                .prepare("SELECT analysis_state FROM messages WHERE requirement='s-native' ORDER BY id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert!(states.iter().all(Option::is_none));
            let saved = storage::load(db, "s-native")?.context("preserved hot thread")?;
            assert!(saved.valid);
            assert_eq!(saved.thread, new_thread);
            assert_eq!(saved.last_message_id, user2_id);
            Ok(())
        })?;

        request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s-native",
                "action": "set-read-only",
                "readOnly": false
            }),
        )?;
        Ok(())
    }

    #[test]
    fn native_idle_discuss_and_promote_queued_clean_legacy_queued_and_open_only_recovers_code_sessions()
    -> Result<()> {
        // Case A: idle discuss with legacy messages.analysis_state='queued' on read_only=1.
        {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().to_string_lossy().into_owned();
            let sid = "s-legacy-discuss";
            let thread_id = uuid::Uuid::new_v4().to_string();
            let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));

            let mut st = State::open(&tmp.path().join("state"))?;
            {
                let recorded = Arc::clone(&recorded);
                let thread_id = thread_id.clone();
                Arc::get_mut(&mut st)
                    .expect("fresh state")
                    .agent
                    .mock_native_loop = Some(Box::new(
                    move |role, inv, session, _, turn_idx, _, _, emit| {
                        let (is_resume, thread) = match session {
                            AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                            _ => (false, None),
                        };
                        recorded.lock().unwrap().push(RecordedTurn {
                            provider: cli_name(role.cli).to_owned(),
                            turn_idx,
                            is_resume,
                            thread,
                            prompt: inv.prompt.to_owned(),
                        });
                        emit(json!({"kind": "thread", "thread": thread_id}));
                        Ok(NativeTurnOutcome::Completed {
                            reply: "User2 已完成".into(),
                            message_id: None,
                        })
                    },
                ));
            }
            seed_native_repo(&st, &root, sid, "antigravity", true)?;
            let user1_id = st.write(&root, |db| {
                db.execute(
                    "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                     VALUES(?1,'user','User1','queued',100)",
                    [sid],
                )?;
                Ok(db.last_insert_rowid())
            })?;

            // next_pending_analysis must skip read_only=1 even if legacy queued row exists.
            next_pending_analysis(&st, sid, &root)?;
            assert!(st.drain_timeout(sid, WAIT));
            assert!(recorded.lock().unwrap().is_empty());

            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "discuss", "text": "User2"}),
            )?;
            assert!(st.drain_timeout(sid, WAIT));

            assert_eq!(recorded.lock().unwrap().len(), 1);
            let snap = snapshot(&st, &root)?;
            let msgs = session_messages(&snap, sid);
            assert_eq!(msgs.len(), 3);
            let user2_id = msgs[1]["id"].as_i64().unwrap();
            st.read(|db| {
                let u1_state: Option<String> = db.query_row(
                    "SELECT analysis_state FROM messages WHERE id=?1",
                    [user1_id],
                    |r| r.get(0),
                )?;
                assert_eq!(u1_state, None);
                let saved = storage::load(db, sid)?.context("valid thread")?;
                assert!(saved.valid);
                assert_eq!(saved.thread, thread_id);
                assert_eq!(saved.last_message_id, user2_id);
                Ok(())
            })?;
            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "set-read-only", "readOnly": false}),
            )?;
        }

        // Case B: idle promote-queued with legacy messages.analysis_state='queued' on read_only=1.
        {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().to_string_lossy().into_owned();
            let sid = "s-legacy-promote";
            let thread_id = uuid::Uuid::new_v4().to_string();
            let recorded = Arc::new(Mutex::new(Vec::<RecordedTurn>::new()));

            let mut st = State::open(&tmp.path().join("state"))?;
            {
                let recorded = Arc::clone(&recorded);
                let thread_id = thread_id.clone();
                Arc::get_mut(&mut st)
                    .expect("fresh state")
                    .agent
                    .mock_native_loop = Some(Box::new(
                    move |role, inv, session, _, turn_idx, _, _, emit| {
                        let (is_resume, thread) = match session {
                            AgentSession::Resume { thread, .. } => (true, Some(thread.to_owned())),
                            _ => (false, None),
                        };
                        recorded.lock().unwrap().push(RecordedTurn {
                            provider: cli_name(role.cli).to_owned(),
                            turn_idx,
                            is_resume,
                            thread,
                            prompt: inv.prompt.to_owned(),
                        });
                        emit(json!({"kind": "thread", "thread": thread_id}));
                        Ok(NativeTurnOutcome::Completed {
                            reply: "Q1 已完成".into(),
                            message_id: None,
                        })
                    },
                ));
            }
            seed_native_repo(&st, &root, sid, "codex", true)?;
            let (user1_id, q1_id) = st.write(&root, |db| {
                db.execute(
                    "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                     VALUES(?1,'user','User1','queued',100)",
                    [sid],
                )?;
                let user1_id = db.last_insert_rowid();
                let q1 = native_queue::enqueue(
                    db,
                    &native_queue::EnqueueInput {
                        requirement: sid.into(),
                        content: "Q1".into(),
                        attachments: vec![],
                        author_device: None,
                        author_name: None,
                    },
                )?;
                Ok((user1_id, q1.id))
            })?;

            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "promote-queued", "queueId": q1_id}),
            )?;
            assert!(st.drain_timeout(sid, WAIT));

            assert_eq!(recorded.lock().unwrap().len(), 1);
            let snap = snapshot(&st, &root)?;
            let msgs = session_messages(&snap, sid);
            assert_eq!(msgs.len(), 3);
            assert_eq!(msgs[1]["content"], "Q1");
            let q1_msg_id = msgs[1]["id"].as_i64().unwrap();
            st.read(|db| {
                let u1_state: Option<String> = db.query_row(
                    "SELECT analysis_state FROM messages WHERE id=?1",
                    [user1_id],
                    |r| r.get(0),
                )?;
                assert_eq!(u1_state, None);
                let saved = storage::load(db, sid)?.context("valid thread")?;
                assert!(saved.valid);
                assert_eq!(saved.thread, thread_id);
                assert_eq!(saved.last_message_id, q1_msg_id);
                Ok(())
            })?;
            request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "set-read-only", "readOnly": false}),
            )?;
        }

        // Case C: /open recovery picks up queued messages for read_only=0 only, skipping read_only=1.
        {
            let tmp = tempfile::tempdir()?;
            let repo_dir = tmp.path().join("repo");
            std::fs::create_dir_all(&repo_dir)?;
            crate::project::git(&repo_dir, &["init", "-b", "main"])?;
            std::fs::write(repo_dir.join("README.md"), "init\n")?;
            crate::project::git(&repo_dir, &["add", "."])?;
            crate::project::git(
                &repo_dir,
                &[
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "-m",
                    "init",
                ],
            )?;

            let native_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let code_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut st = State::open(&tmp.path().join("state"))?;
            {
                let native_calls = Arc::clone(&native_calls);
                let code_calls = Arc::clone(&code_calls);
                let agent = &mut Arc::get_mut(&mut st).expect("fresh state").agent;
                agent.mock_native_loop = Some(Box::new(move |_, _, _, _, _, _, _, _| {
                    native_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(NativeTurnOutcome::Completed {
                        reply: "should not run".into(),
                        message_id: None,
                    })
                }));
                agent.mock_session = Some(Box::new(move |_, _, _, _, _, _, _| {
                    code_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(json!({
                        "intent": "reply",
                        "title": "编排恢复",
                        "message": "已恢复编排排队消息",
                        "question": null,
                        "targetTaskId": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "cancelTasks": [],
                        "tasks": [],
                        "fanOut": [],
                        "boardPosts": []
                    })
                    .to_string())
                }));
            }

            let opened = request(&st, "/open", &json!({"path": repo_dir}))?;
            let root = crate::state::field(&opened["repo"], "root")?.to_owned();
            let base = crate::state::field(&opened["repo"], "head")?.to_owned();
            st.write(&root, |db| {
                db.execute(
                    "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only)
                     VALUES('s-open-native',?1,'原生','draft',1,'main',?2,1),
                           ('s-open-code',?1,'编排','draft',1,'main',?2,0)",
                    params![root, base],
                )?;
                db.execute(
                    "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
                     VALUES('s-open-native','user','NativeQueued','queued',100),
                           ('s-open-code','user','CodeQueued','queued',100)",
                    [],
                )?;
                Ok(())
            })?;

            let _ = request(&st, "/open", &json!({"path": repo_dir}))?;
            assert!(st.drain_timeout("s-open-native", WAIT));
            assert!(st.drain_timeout("s-open-code", WAIT));

            assert_eq!(
                native_calls.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "/open must not trigger queued messages on read_only=1 sessions"
            );
            assert_eq!(
                code_calls.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "/open must still recover queued messages on read_only=0 sessions"
            );
            st.read(|db| {
                let code_state: Option<String> = db.query_row(
                    "SELECT analysis_state FROM messages WHERE requirement='s-open-code' AND role='user'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(code_state, None);
                Ok(())
            })?;
        }
        Ok(())
    }
}
