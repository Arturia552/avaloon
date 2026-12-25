//! Worker stop receipts, board live appends, corrections, checkpoints, and readonly tests.

use super::*;

#[tokio::test]
async fn stop_receipt_distinguishes_channel_loss_confirmation_and_user_cancel() {
    use process::TaskControlEvent::*;
    for (confirmed, cancelled) in [(false, false), (true, false), (true, true)] {
        let cancel = Cancellation::default();
        let (tx, mut control) = process::TaskControl::channel(&cancel);
        let mut receipt = tx
            .notify(process::TaskInstruction::Interrupt, &cancel)
            .unwrap();
        control.recv().await.unwrap();
        control.report(WaitingForStop);
        assert_eq!(receipt.recv().await, Some(WaitingForStop));
        control.report(StopUnconfirmed);
        if confirmed {
            control.report(StopConfirmed);
        }
        if cancelled {
            cancel.cancel();
        }
        drop(control);
        let result = await_stop_after_interrupt(receipt).await;
        if cancelled {
            assert!(result.is_none());
        } else if confirmed {
            assert!(matches!(result, Some(AttemptEnd::Retry)));
        } else {
            assert!(matches!(result, Some(AttemptEnd::RecheckStop)));
        }
    }
}

#[test]
fn corrections_retry_only_missing_ids_and_block_completion_until_reported() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../schema.sql"))?;
    db.execute_batch(
        "INSERT INTO projects VALUES('root');
         INSERT INTO sessions(id,root,goal,branch,base,state) VALUES('s','root','','main','base','running');
         INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,current_attempt,dir)
            VALUES('t','s','work','{}',0,'running','first','original');
         INSERT INTO messages(id,requirement,role,content,target_task_id,delivery_status,correction)
            VALUES(1,'s','user','列名','t','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[]}'),
                  (2,'s','user','顺序','t','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[]}');",
    )?;
    let start = |attempt: &str| -> Result<_> {
        db.execute(
            "UPDATE tasks SET state='running',current_attempt=?",
            [attempt],
        )?;
        let inputs = claim_task_inputs(&db, "s", "t", attempt)?;
        acknowledge_task_inputs(&db, "s", "t", attempt)?;
        Ok(inputs)
    };
    let finish = |attempt: &str, end| finish_task_attempt(&db, "s", "t", attempt, false, Ok(end));
    let task = || one(&db, "SELECT * FROM tasks WHERE id='t'", []);
    let report = |attempt: &str, id| {
        let mut reply = format!(
            "完成\n---CORRECTIONS---\n[{{\"id\":{id},\"status\":\"applied\",\"summary\":\"已保留\"}}]"
        );
        check_reports(&db, "s", "t", attempt, &mut reply)
    };
    assert_eq!(start("first")?.len(), 2);
    let retry = report("first", 2)?.unwrap();
    assert!(matches!(retry, AttemptEnd::Retry));
    assert!(finish("first", retry)?.is_none());
    assert_eq!(task()?["state"], "waiting");
    let inputs = start("second")?;
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0]["id"], 1);
    assert_eq!(inputs[0]["correction"]["retryCount"], 1);
    let prior = received_task_inputs(&db, "s", "t", true)?;
    assert_eq!(prior[0]["id"], 2);
    assert_eq!(prior[0]["correction"]["result"]["status"], "applied");
    let pause = report("second", 99)?.unwrap();
    assert!(finish("second", pause)?.unwrap().contains("[1]"));
    assert_eq!(task()?["state"], "resume_failed");
    assert_eq!(task()?["dir"], "original");
    assert!(task()?["artifact"].is_null());
    assert_eq!(start("manual")?.len(), 1);
    assert!(report("manual", 1)?.is_none());
    db.execute("INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
        VALUES('s','user','新增','t','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[]}')", [])?;
    assert!(matches!(report("manual", 3)?, Some(AttemptEnd::Retry)));
    finish("manual", AttemptEnd::Completed(Some("checkpoint".into())))?;
    assert_eq!(task()?["state"], "waiting");
    assert_eq!(task()?["artifact"], "checkpoint");
    assert_eq!(start("late")?.len(), 1);
    finish("late", AttemptEnd::Completed(Some("checkpoint".into())))?;
    assert_eq!(task()?["state"], "waiting");
    assert_eq!(start("resume")?[0]["correction"]["retryCount"], 0);
    assert!(report("resume", 3)?.is_none());
    finish("resume", AttemptEnd::Completed(Some("final".into())))?;
    assert_eq!(task()?["state"], "artifact_ready");
    Ok(())
}

#[tokio::test]
async fn only_codex_appends_board_posts_while_antigravity_accepts_corrections() -> Result<()> {
    use process::{TaskControlEvent, TaskInstruction};

    let tmp = tempfile::tempdir()?;
    let st = State::open(&tmp.path().join("db"))?;
    st.write_silent(|db| {
        seed_running_session(db, "root", "base", "s", &[("work", &[]), ("peer", &[])])?;
        db.execute("UPDATE tasks SET state='running',current_attempt=id", [])?;
        let mut post = coordinator_post(board::BoardPostKind::Answer, "协调员答复");
        post.mentions.push("peer".into());
        board::create_post(db, &post, &st.board_limits())?;
        Ok(())
    })?;
    let (_work, mut agy) = st.register_task("s", "s-work", "s-work");
    let (_peer, mut codex) = st.register_task("s", "s-peer", "s-peer");
    let (finish_agy, agy_done) = tokio::sync::oneshot::channel();
    let (finish_codex, codex_done) = tokio::sync::oneshot::channel();
    let watch = async |provider: &str, task: &str, key: &str, done| {
        let mut slot = ActiveWorkerSlot {
            state: st.clone(),
            slot: None,
        };
        watch_task_signals(
            &st,
            "root",
            "s",
            task,
            key,
            provider,
            task,
            tmp.path(),
            0,
            &mut slot,
            st.events.subscribe(),
            done,
        )
        .await
    };
    let drive = async {
        st.notify("board_mention:s-work:1");
        // Codex's first sweep is a barrier for the earlier Antigravity watcher.
        let Some(TaskInstruction::AppendBoard { prompt }) = codex.recv().await else {
            panic!("expected Codex board delivery");
        };
        assert!(prompt.contains("协调员答复"));
        codex.report(TaskControlEvent::Appended);
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
                 VALUES('s','user','用户修正','s-work','queuedForNextRun','{}')",
                [],
            )?;
            Ok(())
        })?;
        st.notify("intervention:s-work:1");
        let instruction = agy.recv().await;
        assert!(
            matches!(instruction, Some(TaskInstruction::Append { prompt, .. }) if prompt.contains("用户修正"))
        );
        agy.report(TaskControlEvent::Appended);
        drop((finish_agy, finish_codex));
        Ok::<_, anyhow::Error>(())
    };
    let (agy_end, codex_end, driven) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                biased;
                watch("antigravity", "s-work", "work", agy_done),
                watch("codex", "s-peer", "peer", codex_done),
                drive
            )
        })
        .await?;
    driven?;
    assert!(agy_end?.is_none() && codex_end?.is_none());
    st.read(|db| {
        assert!(board::pending_important(db, "s", "s-work")?);
        assert!(!board::pending_important(db, "s", "s-peer")?);
        assert_eq!(
            corrections::for_task(db, "s", "s-work")?[0]["deliveryStatus"],
            "agentReceived"
        );
        Ok(())
    })
}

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
fn important_board_post_during_commit_keeps_checkpoint_until_received() -> Result<()> {
    let (_tmp, _repo, root, base, st) = init_worker_test_repo()?;
    st.write(&root, |db| {
        seed_running_session(db, &root, &base, "s", &[("work", &[])])?;
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='first'",
            [],
        )?;
        let post = board::create_post(
            db,
            &coordinator_post(board::BoardPostKind::Decision, "收尾期间新裁决"),
            &st.board_limits(),
        )?;
        let result = finish_task_attempt_detailed(
            db,
            "s",
            "s-work",
            "first",
            false,
            Ok(AttemptEnd::Completed(Some("checkpoint".into()))),
        )?;
        assert!(result.auto_handoff.is_none());
        let task = one(db, "SELECT state,artifact FROM tasks WHERE id='s-work'", [])?;
        assert_eq!(task["state"], "waiting");
        assert_eq!(task["artifact"], "checkpoint");
        db.execute(
            "UPDATE tasks SET state='running',current_attempt='second'",
            [],
        )?;
        let ctx = board::worker_board_context(db, "s", "s-work")?;
        assert_eq!(ctx.unread_mentions[0].id, post.id);
        board::mark_live_mentions_delivered(db, "s", "s-work", "second", post.id)?;
        finish_task_attempt(
            db,
            "s",
            "s-work",
            "second",
            false,
            Ok(AttemptEnd::Completed(None)),
        )?;
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s-work'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })
}

#[test]
fn startup_evidence_controls_retry_and_unresolved_append_blocks_delivery() -> Result<()> {
    use process::TaskRunError;
    use std::sync::atomic::{AtomicUsize, Ordering};

    for error in [
        Some(TaskRunError::NotStarted),
        None,
        Some(TaskRunError::RecheckStop),
    ] {
        let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
        let state = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
        let shared = state.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, inv, _| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                if error != Some(TaskRunError::RecheckStop) {
                    shared.get().unwrap().upgrade().unwrap().write_silent(|db| {
                        db.execute(
                            "INSERT INTO messages(id,requirement,role,content,target_task_id,delivery_status,correction)
                             VALUES(90,'s','user','新的修正','s-t','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[]}')", [],
                        )?;
                        Ok(())
                    })?;
                }
                let cause = anyhow::anyhow!("任务轮次未启动");
                return Err(match error {
                    Some(kind) => cause.context(kind),
                    None => cause,
                });
            }
            ensure!(inv.prompt.contains("新的修正"));
            Ok("已完成\n---CORRECTIONS---\n[{\"id\":90,\"status\":\"applied\",\"summary\":\"已应用\"}]".into())
        }));
        state.set(Arc::downgrade(&st)).unwrap();
        refresh_meta(&st, &root)?;
        st.write(&root, |db| {
            seed_workspace_session(
                db,
                &root,
                &base,
                "s",
                &[("t", TaskWorkspace::Readonly, &[], &[])],
            )
        })?;
        schedule(&st, &root, "s")?;
        assert!(st.drain_timeout("s", std::time::Duration::from_secs(15)));
        st.read(|db| {
            let task = one(db, "SELECT state,stage,error FROM tasks WHERE id='s-t'", [])?;
            if error == Some(TaskRunError::NotStarted) {
                assert_eq!(calls.load(Ordering::SeqCst), 2);
                assert_eq!(task["state"], "artifact_ready", "{task}");
            } else {
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert_eq!(task["state"], "resume_failed", "{task}");
                assert_eq!(task["stage"], "停止核验暂停");
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn stop_check_separates_bad_targets_from_database_errors() -> Result<()> {
    let (_tmp, _repo, root, base, st) = init_worker_test_repo()?;
    st.write(&root, |db| {
        seed_running_session(db, &root, &base, "s", &[("work", &[])])?;
        db.execute("UPDATE tasks SET state='running',stage='自动核验执行者停止',current_attempt='a'", [])?;
        let check = || stop_check(db, "s", "s-work", "a");
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        db.execute("INSERT INTO task_stop_targets(task,attempt,provider,target) VALUES('s-work','a','codex','{')", [])?;
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        db.execute("UPDATE task_stop_targets SET target=?", [json!({"thread":"t"}).to_string()])?;
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        db.execute("UPDATE task_stop_targets SET confirmed=1", [])?;
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        db.execute("UPDATE task_stop_targets SET confirmed=0,target=?", [json!({"thread":"t","turn_id":"turn"}).to_string()])?;
        assert!(matches!(check()?, Some(StopCheck::Pending(process::Cli::Codex, _))));
        db.execute("UPDATE task_stop_targets SET provider='antigravity',target=?", [json!({"thread":"t","instance":"invalid"}).to_string()])?;
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        let nonce = uuid::Uuid::new_v4();
        let instance = if cfg!(windows) { format!("job:{nonce}") } else { format!("pg:42:{nonce}") };
        db.execute("UPDATE task_stop_targets SET target=?", [json!({"thread":"session","instance":instance}).to_string()])?;
        assert!(matches!(check()?, Some(StopCheck::Pending(process::Cli::Antigravity, _))));
        db.execute("ALTER TABLE task_stop_targets RENAME TO unavailable", [])?;
        assert!(check().is_err());
        Ok(())
    })
}

#[test]
fn restart_preserves_stop_target_and_manual_stop_overrides_recovery() -> Result<()> {
    use TaskWorkspace::Readonly;
    let (tmp, _repo, root, base, st) = init_worker_test_repo()?;
    let target = process::StopTarget {
        thread: "session".into(),
        turn_id: Some("turn".into()),
        instance: None,
    };
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s",
            &[
                ("up", Readonly, &["blocked"], &[]),
                ("blocked", Readonly, &[], &[]),
                ("cancelled", Readonly, &[], &[]),
                ("legacy", Readonly, &[], &[]),
                ("no-attempt", Readonly, &[], &[]),
            ],
        )?;
        db.execute("UPDATE tasks SET state='running',current_attempt=id", [])?;
        db.execute("UPDATE tasks SET stage='等待执行者停止' WHERE id='s-legacy'", [])?;
        db.execute(
            "UPDATE tasks SET stage='等待执行者停止',current_attempt=NULL WHERE id='s-no-attempt'",
            [],
        )?;
        for id in ["s-up", "s-cancelled"] {
            record_stop_target(
                db,
                id,
                id,
                "codex",
                &target,
                Some(process::TaskControlEvent::WaitingForStop),
            )?;
            record_stop_target(
                db,
                id,
                id,
                "codex",
                &target,
                Some(process::TaskControlEvent::StopConfirmed),
            )?;
        }
        db.execute(
            "UPDATE tasks SET state='stopped',stage='已停止' WHERE id='s-cancelled'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='resume_failed',stage='修正待确认' WHERE id='s-blocked'",
            [],
        )?;
        Ok(())
    })?;
    drop(st);
    let st = State::open(&tmp.path().join("db"))?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(10)));
    st.read(|db| {
        let row = one(db,"SELECT t.state,r.provider,r.target FROM tasks t JOIN task_stop_targets r ON r.task=t.id WHERE t.id='s-up'",[])?;
        assert_eq!(row["state"],"waiting");
        assert_eq!(row["provider"],"codex");
        assert_eq!(serde_json::from_str::<process::StopTarget>(field(&row,"target")?)?,target);
        assert_eq!(one(db,"SELECT state FROM tasks WHERE id='s-cancelled'",[])?["state"],"stopped");
        assert!(!finish_stop_check(db,"s","s-cancelled","s-cancelled",true)?);
        for id in ["s-legacy", "s-no-attempt"] {
            assert_eq!(one(db, "SELECT state FROM tasks WHERE id=?", [id])?["state"], "resume_failed");
        }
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
fn pure_readonly_session_runs_in_root_without_worktree_resumes_in_place_and_completes() -> Result<()>
{
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    fs::write(repo.join("notes.txt"), "initial\n")?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let mut st = State::open(&tmp.path().join("db"))?;

    let gate = Arc::new(MockGate::new());
    let active = Arc::new(AtomicUsize::new(0));
    let max_parallel = Arc::new(AtomicUsize::new(0));
    let prompts_seen = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let root_path = PathBuf::from(&root);
        let gate = Arc::clone(&gate);
        let active = Arc::clone(&active);
        let max_parallel = Arc::clone(&max_parallel);
        let prompts_seen = Arc::clone(&prompts_seen);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, cancel| {
            ensure!(
                invocation.dir == root_path.as_path(),
                "readonly task must run in repo root, got {}",
                invocation.dir.display()
            );
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let key = field(&spec, "key")?.to_owned();
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_parallel.fetch_max(current, Ordering::SeqCst);
            let _counter = ActiveCounterGuard(Arc::clone(&active));
            prompts_seen
                .lock()
                .unwrap()
                .insert(key.clone(), invocation.prompt.to_owned());
            started_tx.send(key.clone())?;
            if matches!(key.as_str(), "ro_a" | "ro_b") {
                gate.wait(&key, cancel)?;
            }
            Ok(format!("只读结论:{key}"))
        }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            "",
            "s_ro",
            &[
                ("ro_a", TaskWorkspace::Readonly, &[], &[]),
                ("ro_b", TaskWorkspace::Readonly, &[], &[]),
                ("ro_c", TaskWorkspace::Readonly, &["ro_a"], &[]),
            ],
        )
    })?;

    schedule(&st, &root, "s_ro")?;
    let timeout = std::time::Duration::from_secs(10);
    let mut initial = HashSet::new();
    initial.insert(started_rx.recv_timeout(timeout)?);
    initial.insert(started_rx.recv_timeout(timeout)?);
    assert_eq!(initial, HashSet::from(["ro_a".into(), "ro_b".into()]));
    assert_eq!(max_parallel.load(Ordering::SeqCst), 2);

    gate.release("ro_a");
    gate.release("ro_b");
    assert_eq!(started_rx.recv_timeout(timeout)?, "ro_c");
    st.drain("s_ro");

    let ro_c_prompt = prompts_seen.lock().unwrap().get("ro_c").cloned().unwrap();
    assert!(ro_c_prompt.contains("上游任务摘要"));
    assert!(ro_c_prompt.contains("[ro_a | readonly]"));
    assert!(ro_c_prompt.contains("只读结论:ro_a"));

    let ro_a_attempt = st.read(|db| -> Result<String> {
        let sess = session(db, "s_ro")?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        assert!(sess["candidate"].is_null());
        assert!(sess["error"].is_null());
        assert!(rows(db, "SELECT id FROM worktrees WHERE requirement='s_ro'", [])?.is_empty());
        let tasks = rows(
            db,
            "SELECT id,plan_key,state,artifact,dir,current_attempt FROM tasks WHERE requirement='s_ro' ORDER BY ordinal",
            [],
        )?;
        assert_eq!(tasks.len(), 3);
        for t in &tasks {
            assert_eq!(t["state"], "artifact_ready");
            assert!(t["artifact"].is_null());
            assert_eq!(t["dir"], root);
        }
        let summary: String = db.query_row(
            "SELECT json_extract(event,'$.text') FROM timeline
             WHERE requirement='s_ro' AND task='s_ro-ro_a' AND json_extract(event,'$.kind')='summary'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(summary, "只读结论:ro_a");
        Ok(field(&tasks[0], "current_attempt")?.to_owned())
    })?;
    assert!(git(&repo, &["rev-parse", "--verify", "HEAD"]).is_err());

    // Verify readonly task supports in-place session resume in repo root without worktree.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES(?1,'s_ro-ro_a','th-ro-1','','[]','codex')",
            [&ro_a_attempt],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting',stage='等待依赖' WHERE id='s_ro-ro_a'",
            [],
        )?;
        db.execute("UPDATE sessions SET state='running' WHERE id='s_ro'", [])?;
        Ok(())
    })?;
    gate.release("ro_a");
    schedule(&st, &root, "s_ro")?;
    st.drain("s_ro");

    let resumed_prompt = prompts_seen.lock().unwrap().get("ro_a").cloned().unwrap();
    assert!(resumed_prompt.contains("继续在当前仓库目录以只读方式完成本轮任务"));
    st.read(|db| {
        let sess = session(db, "s_ro")?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        assert!(rows(db, "SELECT id FROM worktrees WHERE requirement='s_ro'", [])?.is_empty());
        let new_attempt: String = db.query_row(
            "SELECT current_attempt FROM tasks WHERE id='s_ro-ro_a'",
            [],
            |r| r.get(0),
        )?;
        assert_ne!(new_attempt, ro_a_attempt);
        let thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [&new_attempt],
            |r| r.get(0),
        )?;
        assert_eq!(thread, "th-ro-1");
        Ok(())
    })?;
    Ok(())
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

#[test]
fn board_upper_contract_and_handoff_pointers_do_not_trigger_spurious_retry_board() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session =
            Some(Box::new(move |_, inv, session, _, _, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                ensure!(
                    round == 0 && matches!(session, process::AgentSession::New),
                    "upper-section folded pointers must fit in round 0 without triggering RetryBoard (round={round})"
                );
                ensure!(inv.prompt.contains("CONTRACT_HEAD_MARKER"));
                ensure!(inv.prompt.contains("HANDOFF_HEAD_MARKER"));
                ensure!(inv.prompt.contains("REAL_MENTION_REQUEST_MARKER"));
                ensure!(inv.prompt.contains("（内容见上方，已 @提及或回复你）"));
                emit(json!({"kind": "thread", "thread": "th-no-spurious-retry"}));
                emit(json!({"kind": "turn_received"}));
                Ok("单轮完成全部公告板提及".into())
            }));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_fold",
            &[
                ("up", TaskWorkspace::Readonly, &[], &[]),
                ("work", TaskWorkspace::Readonly, &["up"], &[]),
            ],
        )?;
        db.execute(
            "UPDATE tasks SET state='artifact_ready', current_attempt='att-up', dir=?1 WHERE id='s_fold-up'",
            [&root],
        )?;
        let limits = st.board_limits();
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_fold".into(),
                rev: Some(0),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Contract,
                body: format!("CONTRACT_HEAD_MARKER {}", "c".repeat(1_850)),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &limits,
        )?;
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_fold".into(),
                rev: Some(0),
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("s_fold-up".into()),
                author_key: "up".into(),
                author_attempt: Some("att-up".into()),
                kind: board::BoardPostKind::Handoff,
                body: format!("HANDOFF_HEAD_MARKER {}", "h".repeat(1_800)),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_fold".into(),
                rev: Some(0),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Request,
                body: format!("REAL_MENTION_REQUEST_MARKER {}", "r".repeat(1_500)),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;

        // Also verify compact mention batching charges pointer costs for displayed upper posts.
        let ctx = board::worker_board_context(db, "s_fold", "s_fold-work")?;
        let compact_upper =
            ctx.displayed_upper_post_ids(crate::prompts::WorkerBudgetMode::Compact);
        assert_eq!(compact_upper.len(), 2);
        let mut compact_posts = ctx.unread_mentions.clone();
        crate::prompts::trim_worker_board_mentions(
            &mut compact_posts,
            crate::prompts::WorkerBudgetMode::Compact,
            &compact_upper,
        );
        assert_eq!(compact_posts.len(), 3);
        Ok(())
    })?;

    schedule(&st, &root, "s_fold")?;
    assert!(st.drain_timeout("s_fold", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    st.read(|db| {
        let task = one(db, "SELECT state FROM tasks WHERE id='s_fold-work'", [])?;
        assert_eq!(task["state"], "artifact_ready");
        assert!(!board::pending_important(db, "s_fold", "s_fold-work")?);
        Ok(())
    })
}
