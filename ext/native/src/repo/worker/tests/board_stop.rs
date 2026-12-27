//! Worker stop receipts, board live appends, corrections, checkpoints, and readonly tests.

use super::*;

#[test]
fn antigravity_resumes_once_for_board_backlog_and_mid_turn_answer() -> Result<()> {
    use board::BoardPostKind::{Answer, Notice, Request, Status};
    use process::AgentSession;

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let state = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let shared = state.clone();
    Arc::get_mut(&mut st).unwrap().agent.mock_session =
        Some(Box::new(move |config, inv, mode, board_mcp, _, _, emit| {
            ensure!(config.cli == process::Cli::Antigravity && board_mcp.is_some());
            let st = shared.get().unwrap().upgrade().unwrap();
            let unread =
                st.read(|db| Ok(board::worker_board_context(db, "s", "s-work")?.unread_mentions))?;
            let post = match mode {
                AgentSession::New => {
                    ensure!(unread.len() == 2);
                    ensure!(inv.prompt.contains("首批要求") && !inv.prompt.contains("积压通知"));
                    emit(json!({"kind":"thread","thread":"agy-thread"}));
                    coordinator_post(Answer, "执行中答复")
                }
                AgentSession::Resume {
                    thread: "agy-thread",
                    ..
                } => {
                    ensure!(unread.len() == 2 && unread[1].body == "执行中答复");
                    ensure!(!inv.prompt.contains("首批要求"));
                    ensure!(inv.prompt.contains("积压通知") && inv.prompt.contains("执行中答复"));
                    coordinator_post(Status, "普通进度")
                }
                _ => bail!("unexpected session"),
            };
            emit(json!({"kind":"turn_received"}));
            st.write_silent(|db| board::create_post(db, &post, &st.board_limits()))?;
            Ok("本轮完成".into())
        }));
    state.set(Arc::downgrade(&st)).unwrap();
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s",
            &[("work", TaskWorkspace::Readonly, &[], &[])],
        )?;
        db.execute(
            "UPDATE sessions SET worker_config=json_set(worker_config,'$.provider','antigravity')",
            [],
        )?;
        for (kind, label) in [(Request, "首批要求"), (Notice, "积压通知")] {
            let post = coordinator_post(kind, &label.repeat(400));
            board::create_post(db, &post, &st.board_limits())?;
        }
        Ok(())
    })?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(20)));
    st.read(|db| {
        let task = one(db, "SELECT state,error FROM tasks WHERE id='s-work'", [])?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        assert_eq!(
            rows(db, "SELECT attempt FROM task_runs WHERE task='s-work'", [])?.len(),
            2
        );
        let ctx = board::worker_board_context(db, "s", "s-work")?;
        assert_eq!(ctx.cursor.unwrap().last_read_post_id, 0);
        assert_eq!(ctx.unread_mentions.len(), 1);
        assert_eq!(ctx.unread_mentions[0].body, "普通进度");
        Ok(())
    })
}

#[test]
fn confirmed_stop_requeues_once_while_unrelated_tasks_can_run() -> Result<()> {
    use TaskWorkspace::Readonly;
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    st.set_max_global_workers(1);
    let (tx, rx) = std::sync::mpsc::channel();
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        let spec: Value = serde_json::from_str(invocation.prompt.lines().last().unwrap())?;
        tx.send(field(&spec, "key")?.to_owned())?;
        Ok("完成".into())
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(db,&root,&base,"s",&[
            ("up",Readonly,&[],&[]),
            ("down",Readonly,&["up"],&[]),
            ("other",Readonly,&[],&[]),
            ("paused",Readonly,&[],&[]),
        ])?;
        db.execute("UPDATE tasks SET state='running',current_attempt='run',stage='等待执行者停止' WHERE id='s-up'", [])?;
        db.execute("UPDATE tasks SET state='resume_failed',stage='提交文本待修正' WHERE id='s-paused'", [])?;
        Ok(())
    })?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(10)));
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["other"]);
    st.write(&root, |db| {
        record_stop_target(
            db,
            "s-up",
            "run",
            "codex",
            &process::StopTarget {
                thread: "thread".into(),
                turn_id: Some("turn".into()),
                instance: None,
            },
            Some(process::TaskControlEvent::StopConfirmed),
        )?;
        finish_task_attempt(db, "s", "s-up", "run", false, Ok(AttemptEnd::RecheckStop))?;
        assert!(!finish_stop_check(db, "s", "s-up", "stale", true)?);
        Ok(())
    })?;
    schedule(&st, &root, "s")?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(15)));
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["up", "down"]);
    st.read(|db| {
        assert!(!finish_stop_check(db, "s", "s-up", "run", true)?);
        assert_eq!(
            one(db, "SELECT stage FROM tasks WHERE id='s-paused'", [])?["stage"],
            "提交文本待修正"
        );
        assert_eq!(session(db, "s")?["state"], "paused");
        Ok(())
    })
}

#[test]
fn mixed_three_mode_session_injects_board_context_and_synthesizes_only_worktree_commits()
-> Result<()> {
    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let root_path = PathBuf::from(&root);
    let prompts_seen = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let root_path = root_path.clone();
        let prompts_seen = Arc::clone(&prompts_seen);
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let key = field(&spec, "key")?.to_owned();
            prompts_seen
                .lock()
                .unwrap()
                .insert(key.clone(), invocation.prompt.to_owned());
            let post_handoff = |task_key: &str, body: &str, mentions: Vec<String>| -> Result<()> {
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                st_ref.write_silent(|db| {
                    board::create_post(
                        db,
                        &board::BoardPostInput {
                            requirement: "s_mix".into(),
                            rev: None,
                            author_kind: board::BoardAuthorKind::Worker,
                            author_task_id: Some(format!("s_mix-{task_key}")),
                            author_key: task_key.to_owned(),
                            author_attempt: None,
                            kind: board::BoardPostKind::Handoff,
                            body: body.to_owned(),
                            mentions,
                            reply_to: None,
                            supersedes: None,
                            pinned: false,
                        },
                        &board::BoardCircuitLimits::default(),
                    )?;
                    Ok(())
                })
            };
            match key.as_str() {
                "audit" => {
                    ensure!(invocation.dir == root_path.as_path());
                    post_handoff(
                        "audit",
                        "调研结论：需要在 feature.txt 中增加校验",
                        vec!["work".into()],
                    )?;
                    Ok("调研结论：需要在 feature.txt 中增加校验".into())
                }
                "work" => {
                    ensure!(invocation.dir != root_path.as_path());
                    fs::write(invocation.dir.join("feature.txt"), "validated\n")?;
                    post_handoff("work", "已实现 feature.txt", vec!["patch".into()])?;
                    Ok("已实现 feature.txt\n---COMMIT---\n新增特性校验文件".into())
                }
                "patch" => {
                    ensure!(invocation.dir == root_path.as_path());
                    fs::write(invocation.dir.join("local_note.txt"), "direct-only\n")?;
                    post_handoff(
                        "patch",
                        "已在主工作区补充 local_note.txt",
                        vec!["verify_ro".into()],
                    )?;
                    Ok("已在主工作区补充 local_note.txt".into())
                }
                "verify_ro" => {
                    ensure!(invocation.dir == root_path.as_path());
                    Ok("最终复核通过".into())
                }
                other => bail!("unexpected key {other}"),
            }
        }));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_mix",
            &[
                ("audit", TaskWorkspace::Readonly, &[], &[]),
                ("work", TaskWorkspace::Worktree, &["audit"], &["feature.txt"]),
                ("patch", TaskWorkspace::Direct, &["work"], &["local_note.txt"]),
                (
                    "verify_ro",
                    TaskWorkspace::Readonly,
                    &["work", "patch"],
                    &[],
                ),
            ],
        )?;
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_mix".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: board::BoardPostKind::Contract,
                body: "全局契约：feature.txt 写入 validated".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &board::BoardCircuitLimits::default(),
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_mix")?;
    st.drain("s_mix");

    let prompts = prompts_seen.lock().unwrap();
    for key in ["audit", "work", "patch", "verify_ro"] {
        assert!(prompts[key].contains("全局契约：feature.txt 写入 validated"), "{key}");
        assert!(prompts[key].contains("board_read"), "{key}");
        assert!(prompts[key].contains("board_post"), "{key}");
        assert!(prompts[key].contains("board_sleep"), "{key}");
        assert!(!prompts[key].contains("上游任务摘要"), "{key}");
        assert!(!prompts[key].contains("upstreamSummaries"), "{key}");
    }
    assert!(prompts["work"].contains("handoff | by audit"));
    assert!(prompts["work"].contains("调研结论：需要在 feature.txt 中增加校验"));
    assert!(prompts["patch"].contains("handoff | by work"));
    assert!(prompts["patch"].contains("已实现 feature.txt"));
    assert!(prompts["verify_ro"].contains("handoff | by work"));
    assert!(prompts["verify_ro"].contains("handoff | by patch"));
    assert!(prompts["verify_ro"].contains("已在主工作区补充 local_note.txt"));

    st.read(|db| {
        let sess = session(db, "s_mix")?;
        assert_eq!(sess["state"], "artifact_ready", "{}", sess["error"]);
        let cand = field(&sess, "candidate")?;
        assert!(!cand.is_empty());
        assert_eq!(
            git(&repo, &["show", &format!("{cand}:feature.txt")])?,
            "validated"
        );
        assert!(git(&repo, &["cat-file", "-e", &format!("{cand}:local_note.txt")]).is_err());

        for (key, expect_artifact) in [
            ("audit", false),
            ("work", true),
            ("patch", false),
            ("verify_ro", false),
        ] {
            let t = one(
                db,
                "SELECT state,artifact FROM tasks WHERE id=?",
                [format!("s_mix-{key}")],
            )?;
            assert_eq!(t["state"], "artifact_ready", "{key}");
            assert_eq!(t["artifact"].is_string(), expect_artifact, "{key}");
        }
        Ok(())
    })?;
    assert_eq!(
        fs::read_to_string(repo.join("local_note.txt"))?,
        "direct-only\n"
    );
    Ok(())
}
