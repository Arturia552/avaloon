//! Worker unit tests for pinned memory injection, session purpose mapping, and observation hooks.

use super::*;

mod memory_tests {
    use super::*;

    #[test]
    fn worker_injects_only_pinned_active_repo_memories_and_preserves_guidance_and_tail_lines()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        git(
            &repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
        let mut st = State::open(&tmp.path().join("db"))?;
        let seen = Arc::new(std::sync::Mutex::new(None::<(Option<String>, String)>));
        {
            let seen = Arc::clone(&seen);
            Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
                *seen.lock().unwrap() = Some((
                    invocation.system_prompt.map(str::to_owned),
                    invocation.prompt.to_owned(),
                ));
                Ok("只读排查完成".into())
            }));
        }
        refresh_meta(&st, &root)?;
        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute("INSERT INTO projects VALUES('/other-repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
                 VALUES('s_mem',?,'验证记忆注入','main',?,'running',1,1)",
                params![root, base],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s_mem','user','检查记忆')",
                [],
            )?;
            let src = db.last_insert_rowid();
            let spec = json!({
                "key": "audit",
                "title": "调研",
                "delivery": "只读排查",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES('t_audit','s_mem',?1,'audit',?2,0,'waiting')",
                params![src, spec.to_string()],
            )?;
            memory::create(
                db,
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Architecture,
                    title: "核心置顶记忆".into(),
                    body: "PINNED_CORE_INVARIANT".into(),
                    tags: vec!["core".into()],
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
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Convention,
                    title: "普通生效记忆".into(),
                    body: "UNPINNED_ACTIVE_MUST_NOT_BE_INJECTED".into(),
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
                &root,
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Pitfall,
                    title: "待审提议".into(),
                    body: "PROPOSED_MUST_NOT_BE_INJECTED".into(),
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
                "/other-repo",
                &memory::CreateRepoMemoryInput {
                    kind: memory::RepoMemoryKind::Contract,
                    title: "其他仓库置顶".into(),
                    body: "OTHER_REPO_MUST_NOT_BE_INJECTED".into(),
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
            Ok(())
        })?;

        schedule(&st, &root, "s_mem")?;
        st.drain("s_mem");

        let (system_prompt, prompt) = seen
            .lock()
            .unwrap()
            .clone()
            .context("worker was not invoked")?;
        let full = match system_prompt {
            Some(sys) => format!("{sys}\n{prompt}"),
            None => prompt.clone(),
        };
        assert!(prompt.contains("仓库核心记忆"));
        assert!(prompt.contains("核心置顶记忆"));
        assert!(prompt.contains("PINNED_CORE_INVARIANT"));
        assert!(!full.contains("UNPINNED_ACTIVE_MUST_NOT_BE_INJECTED"));
        assert!(!full.contains("PROPOSED_MUST_NOT_BE_INJECTED"));
        assert!(!full.contains("OTHER_REPO_MUST_NOT_BE_INJECTED"));
        assert!(full.contains("memory_read"));
        assert!(full.contains("memory_propose"));
        assert!(full.contains("attachments"));
        assert!(full.contains("截图"));
        let tail: Value = serde_json::from_str(prompt.lines().last().context("tail spec")?)?;
        assert_eq!(tail["key"], "audit");
        Ok(())
    }
}

mod session_purpose_tests {
    use super::*;

    #[test]
    fn worker_session_purpose_maps_workspace_and_simplify_skill() {
        let simplify = vec!["simplify".to_owned()];
        let other = vec!["review".to_owned()];

        assert_eq!(
            worker_session_purpose(TaskWorkspace::Worktree, &simplify),
            process::SessionPurpose::Simplify
        );
        assert_eq!(
            worker_session_purpose(TaskWorkspace::Direct, &simplify),
            process::SessionPurpose::Simplify
        );
        for workspace in [TaskWorkspace::Worktree, TaskWorkspace::Direct] {
            for skills in [&[][..], &other[..]] {
                assert_eq!(
                    worker_session_purpose(workspace, skills),
                    process::SessionPurpose::Standard(process::CodexPolicy::Worker(
                        process::Subagents::Disabled
                    ))
                );
            }
        }
        for skills in [&[][..], &simplify[..]] {
            assert_eq!(
                worker_session_purpose(TaskWorkspace::Readonly, skills),
                process::SessionPurpose::Standard(process::CodexPolicy::ReadOnly)
            );
        }
    }
}

mod observation_tests {
    use super::*;

    fn setup_db() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../../schema.sql"))?;
        db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s1', '/repo', 'Worker 观察钩子测试', 'running', 1, 'main', 'base1')",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, current_attempt)
             VALUES('t-api', 's1', 'api', '{\"title\":\"后端接口\"}', 0, 'running', 'att-1')",
            [],
        )?;
        Ok(db)
    }

    #[test]
    fn worker_summary_and_error_hooks_record_dedup_and_never_block() -> Result<()> {
        let db = setup_db()?;

        // Summary hook records Progress observation and deduplicates on (task, attempt, summary).
        record_worker_summary_observation(&db, "s1", "t-api", "att-1", "   ");
        assert!(capsule::load_active_observations(&db, "s1")?.is_empty());

        record_worker_summary_observation(&db, "s1", "t-api", "att-1", "已完成 REST 接口实现");
        record_worker_summary_observation(&db, "s1", "t-api", "att-1", "已完成 REST 接口实现");
        let obs = capsule::load_active_observations(&db, "s1")?;
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].kind, capsule::ObservationKind::Progress);
        assert_eq!(obs[0].priority, capsule::ObservationPriority::Normal);
        assert_eq!(obs[0].source_type, capsule::ObservationSourceType::Task);
        assert_eq!(
            obs[0].source_ref.as_deref(),
            Some("task:t-api:att-1:summary")
        );
        assert!(obs[0].content.contains("api(后端接口)"));
        assert!(obs[0].content.contains("已完成 REST 接口实现"));

        // Failing attempt records High Pitfall observation without overwriting summary.
        finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-1",
            false,
            Err(anyhow::anyhow!("类型校验失败：缺少导出字段")),
        )?;
        let obs = capsule::load_active_observations(&db, "s1")?;
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[1].kind, capsule::ObservationKind::Pitfall);
        assert_eq!(obs[1].priority, capsule::ObservationPriority::High);
        assert_eq!(obs[1].source_ref.as_deref(), Some("task:t-api:att-1:error"));
        assert!(obs[1].content.contains("类型校验失败：缺少导出字段"));

        // Resume failure via pause_resume also records Pitfall observation.
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='att-2', error=NULL WHERE id='t-api'",
            [],
        )?;
        finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-2",
            true,
            Err(anyhow::anyhow!("原工作区已清理")),
        )?;
        let obs = capsule::load_active_observations(&db, "s1")?;
        assert_eq!(obs.len(), 3);
        assert_eq!(obs[2].kind, capsule::ObservationKind::Pitfall);
        assert_eq!(obs[2].source_ref.as_deref(), Some("task:t-api:att-2:error"));
        assert!(obs[2].content.contains("恢复任务会话失败"));

        // Simulated DB error on session_observations must not block finish_task_attempt_detailed.
        db.execute_batch(
            "CREATE TRIGGER fail_worker_obs BEFORE INSERT ON session_observations
             BEGIN
                 SELECT RAISE(ABORT, 'simulated worker observation failure');
             END;",
        )?;
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='att-3', error=NULL WHERE id='t-api'",
            [],
        )?;
        finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-3",
            false,
            Err(anyhow::anyhow!("网络超时")),
        )?;
        let (state, err): (String, Option<String>) =
            db.query_row("SELECT state, error FROM tasks WHERE id='t-api'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        assert_eq!(state, "failed");
        assert_eq!(err.as_deref(), Some("网络超时"));
        Ok(())
    }

    #[test]
    fn auto_and_manual_handoff_completions_each_record_single_progress_observation() -> Result<()> {
        let db = setup_db()?;

        // 1. Auto-handoff completion: even if a summary timeline event (or stale summary obs) exists,
        // finishing into artifact_ready leaves exactly 1 active Progress observation (the board_post handoff).
        log(
            &db,
            "s1",
            Some("t-api"),
            Some("att-1"),
            &json!({"kind": "summary", "text": "自动交接摘要：已完成 API 实现"}),
        )?;
        record_worker_summary_observation(&db, "s1", "t-api", "att-1", "待去重的旧摘要观察");
        let auto_outcome = finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-1",
            false,
            Ok(AttemptEnd::Completed(Some("abc12345".into()))),
        )?;
        let auto_post = auto_outcome
            .auto_handoff
            .context("expected auto handoff post")?;
        let active = capsule::load_active_observations(&db, "s1")?;
        let progress_obs: Vec<_> = active
            .iter()
            .filter(|o| o.kind == capsule::ObservationKind::Progress)
            .collect();
        assert_eq!(progress_obs.len(), 1);
        assert_eq!(
            progress_obs[0].source_type,
            capsule::ObservationSourceType::BoardPost
        );
        assert_eq!(
            progress_obs[0].source_ref.as_deref(),
            Some(format!("post:{}", auto_post.id).as_str())
        );
        assert!(
            progress_obs[0]
                .content
                .contains("自动交接摘要：已完成 API 实现")
        );
        assert!(
            active
                .iter()
                .all(|o| o.source_ref.as_deref() != Some("task:t-api:att-1:summary"))
        );

        // 2. Manual handoff completion: worker posts handoff manually, then finishes into artifact_ready.
        // Only the manual board_post handoff Progress observation exists (no task summary duplicate).
        db.execute(
            "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, current_attempt)
             VALUES('t-ui', 's1', 'ui', '{\"title\":\"前端组件\"}', 1, 'running', 'att-ui-1')",
            [],
        )?;
        let manual_post = board::create_post(
            &db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t-ui".into()),
                author_key: "ui".into(),
                author_attempt: Some("att-ui-1".into()),
                kind: board::BoardPostKind::Handoff,
                body: "手动交接：前端组件联调完成".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &board::BoardCircuitLimits::default(),
        )?;
        log(
            &db,
            "s1",
            Some("t-ui"),
            Some("att-ui-1"),
            &json!({"kind": "summary", "text": "前端执行摘要"}),
        )?;
        let manual_outcome = finish_task_attempt_detailed(
            &db,
            "s1",
            "t-ui",
            "att-ui-1",
            false,
            Ok(AttemptEnd::Completed(Some("def67890".into()))),
        )?;
        assert!(manual_outcome.auto_handoff.is_none());

        let active = capsule::load_active_observations(&db, "s1")?;
        let ui_progress: Vec<_> = active
            .iter()
            .filter(|o| {
                o.kind == capsule::ObservationKind::Progress
                    && (o.source_ref.as_deref()
                        == Some(format!("post:{}", manual_post.id).as_str())
                        || o.source_ref.as_deref() == Some("task:t-ui:att-ui-1:summary"))
            })
            .collect();
        assert_eq!(ui_progress.len(), 1);
        assert_eq!(
            ui_progress[0].source_type,
            capsule::ObservationSourceType::BoardPost
        );
        assert_eq!(
            ui_progress[0].source_ref.as_deref(),
            Some(format!("post:{}", manual_post.id).as_str())
        );
        Ok(())
    }

    #[test]
    fn pause_and_intermediate_waiting_without_handoff_preserve_task_summary_observation()
    -> Result<()> {
        let db = setup_db()?;

        // 1. commit::Pause without a handoff post preserves task summary Progress + Pitfall error observations.
        let pause_err: anyhow::Error = commit::Pause {
            summary: "已完成核心代码修改但提交说明格式待补齐".into(),
            reason: "缺少提交分隔符".into(),
        }
        .into();
        let outcome =
            finish_task_attempt_detailed(&db, "s1", "t-api", "att-1", false, Err(pause_err))?;
        assert!(outcome.auto_handoff.is_none());
        let active = capsule::load_active_observations(&db, "s1")?;
        assert!(active.iter().any(|o| {
            o.kind == capsule::ObservationKind::Progress
                && o.source_type == capsule::ObservationSourceType::Task
                && o.source_ref.as_deref() == Some("task:t-api:att-1:summary")
                && o.content.contains("已完成核心代码修改但提交说明格式待补齐")
        }));
        assert!(active.iter().any(|o| {
            o.kind == capsule::ObservationKind::Pitfall
                && o.source_ref.as_deref() == Some("task:t-api:att-1:error")
        }));

        // 2. Intermediate Completed -> waiting (queued task message, no handoff post) preserves task summary observation.
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='att-2', error=NULL WHERE id='t-api'",
            [],
        )?;
        db.execute(
            "INSERT INTO messages(requirement, role, content, target_task_id, delivery_status)
             VALUES('s1', 'user', '补充检查边界条件', 't-api', 'queuedForNextRun')",
            [],
        )?;
        log(
            &db,
            "s1",
            Some("t-api"),
            Some("att-2"),
            &json!({"kind": "summary", "text": "初版实现完成，等待补充要求"}),
        )?;
        let waiting_outcome = finish_task_attempt_detailed(
            &db,
            "s1",
            "t-api",
            "att-2",
            false,
            Ok(AttemptEnd::Completed(Some("sha-wait".into()))),
        )?;
        assert!(waiting_outcome.auto_handoff.is_none());
        let state: String =
            db.query_row("SELECT state FROM tasks WHERE id='t-api'", [], |r| r.get(0))?;
        assert_eq!(state, "waiting");
        assert!(
            capsule::load_active_observations(&db, "s1")?
                .iter()
                .any(|o| {
                    o.kind == capsule::ObservationKind::Progress
                        && o.source_type == capsule::ObservationSourceType::Task
                        && o.source_ref.as_deref() == Some("task:t-api:att-2:summary")
                        && o.content.contains("初版实现完成，等待补充要求")
                })
        );

        // 3. commit::Pause AFTER worker already posted a manual handoff post does NOT write a duplicate summary obs.
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='att-3', error=NULL WHERE id='t-api'",
            [],
        )?;
        let manual = board::create_post(
            &db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t-api".into()),
                author_key: "api".into(),
                author_attempt: Some("att-3".into()),
                kind: board::BoardPostKind::Handoff,
                body: "已在暂停前手动交接".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &board::BoardCircuitLimits::default(),
        )?;
        let pause_after_handoff: anyhow::Error = commit::Pause {
            summary: "暂停摘要不应重复写入".into(),
            reason: "提交说明待修正".into(),
        }
        .into();
        finish_task_attempt_detailed(&db, "s1", "t-api", "att-3", false, Err(pause_after_handoff))?;
        let active = capsule::load_active_observations(&db, "s1")?;
        assert!(
            active
                .iter()
                .all(|o| o.source_ref.as_deref() != Some("task:t-api:att-3:summary"))
        );
        assert!(
            active
                .iter()
                .any(|o| o.source_ref.as_deref() == Some(format!("post:{}", manual.id).as_str()))
        );
        Ok(())
    }

    #[test]
    fn scheduled_readonly_worker_completion_writes_single_progress_observation_for_auto_and_manual_handoff()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        git(
            &repo,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
        let mut st = State::open(&tmp.path().join("db"))?;
        let state_slot: Arc<std::sync::OnceLock<std::sync::Weak<State>>> =
            Arc::new(std::sync::OnceLock::new());
        {
            let state_slot = Arc::clone(&state_slot);
            Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
                let tail: Value =
                    serde_json::from_str(invocation.prompt.lines().last().context("tail spec")?)?;
                let key = tail["key"].as_str().context("missing task key")?;
                if key == "manual_ro" {
                    let st_ref = state_slot
                        .get()
                        .and_then(std::sync::Weak::upgrade)
                        .context("missing test state")?;
                    st_ref.write_silent(|db| {
                        board::create_post(
                            db,
                            &board::BoardPostInput {
                                requirement: "s_obs_dedup".into(),
                                rev: Some(1),
                                author_kind: board::BoardAuthorKind::Worker,
                                author_task_id: Some("t_manual".into()),
                                author_key: "manual_ro".into(),
                                author_attempt: None,
                                kind: board::BoardPostKind::Handoff,
                                body: "手动交接：调研结论已整理".into(),
                                mentions: vec![],
                                reply_to: None,
                                supersedes: None,
                                pinned: false,
                            },
                            &board::BoardCircuitLimits::default(),
                        )?;
                        Ok(())
                    })?;
                    return Ok("手动交接任务执行摘要".into());
                }
                Ok("自动交接任务执行摘要".into())
            }));
        }
        let _ = state_slot.set(Arc::downgrade(&st));
        refresh_meta(&st, &root)?;
        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
                 VALUES('s_obs_dedup',?,'验证子任务完成观察去重','main',?,'running',1,1)",
                params![root, base],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s_obs_dedup','user','执行只读任务')",
                [],
            )?;
            let src = db.last_insert_rowid();
            let auto_spec = json!({
                "key": "auto_ro",
                "title": "自动交接调研",
                "delivery": "输出只读摘要",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            let manual_spec = json!({
                "key": "manual_ro",
                "title": "手动交接调研",
                "delivery": "发 handoff 帖并输出摘要",
                "dependsOn": ["auto_ro"],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES('t_auto','s_obs_dedup',?1,'auto_ro',?2,0,'waiting'),
                       ('t_manual','s_obs_dedup',?1,'manual_ro',?3,1,'waiting')",
                params![src, auto_spec.to_string(), manual_spec.to_string()],
            )?;
            Ok(())
        })?;

        schedule(&st, &root, "s_obs_dedup")?;
        st.drain("s_obs_dedup");

        st.read(|db| {
            let active = capsule::load_active_observations(db, "s_obs_dedup")?;
            let progress: Vec<_> = active
                .iter()
                .filter(|o| o.kind == capsule::ObservationKind::Progress)
                .collect();
            // Exactly 2 Progress observations total: 1 auto handoff (t_auto) + 1 manual handoff (t_manual).
            assert_eq!(
                progress.len(),
                2,
                "expected 1 Progress observation per completed task, got {progress:?}"
            );
            assert!(
                progress
                    .iter()
                    .all(|o| o.source_type == capsule::ObservationSourceType::BoardPost),
                "completed tasks with handoff posts must not keep duplicate task summary observations"
            );
            assert!(progress.iter().any(|o| o.content.contains("自动交接任务执行摘要")));
            assert!(progress.iter().any(|o| o.content.contains("手动交接：调研结论已整理")));
            Ok(())
        })
    }
}
