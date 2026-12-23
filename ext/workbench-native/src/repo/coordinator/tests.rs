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
