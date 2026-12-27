//! Worker 75% proactive context rollover, runtime compact recovery, and control rebinding tests.

use super::*;

#[tokio::test]
async fn state_rebind_task_control_replaces_channel_for_active_attempt_and_rejects_stale_or_cancelled()
-> Result<()> {
    use process::{TaskControlEvent::*, TaskInstruction};

    let tmp = tempfile::tempdir()?;
    let st = State::open(&tmp.path().join("db"))?;
    let (_job, old_control) = st.register_task("s_rebind", "t1", "att-1");
    drop(old_control);
    assert!(
        st.notify_task(
            "s_rebind",
            "t1",
            "att-1",
            TaskInstruction::AppendBoard {
                prompt: "stale".into()
            }
        )
        .is_none()
    );
    assert!(st.rebind_task_control("s_rebind", "t1", "att-other").is_none());

    let mut rebound = st
        .rebind_task_control("s_rebind", "t1", "att-1")
        .context("expected rebound TaskControl for active attempt")?;
    let mut receipt = st
        .notify_task(
            "s_rebind",
            "t1",
            "att-1",
            TaskInstruction::AppendBoard {
                prompt: "live after compact".into(),
            },
        )
        .context("expected notify_task to route to rebound control")?;
    assert_eq!(
        rebound.recv().await,
        Some(TaskInstruction::AppendBoard {
            prompt: "live after compact".into()
        })
    );
    rebound.report(Appended);
    assert_eq!(receipt.recv().await, Some(Appended));

    st.cancel("s_rebind", Some("att-1"));
    assert!(st.rebind_task_control("s_rebind", "t1", "att-1").is_none());
    Ok(())
}

#[test]
fn proactive_75_percent_resume_runs_hot_extract_reloads_full_inputs_and_replaces_task_runs()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    assert!(coordinator::is_context_overflow_error(&anyhow::anyhow!(
        "context_length_exceeded"
    )));
    assert!(coordinator::is_context_overflow_error(
        &anyhow::anyhow!("模型上下文超限").context(process::TaskRunError::NotStarted)
    ));
    assert!(!coordinator::is_context_overflow_error(&anyhow::anyhow!(
        "network timeout"
    )));

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let prev_attempt = "att-prev-75";
    let wt_dir = worktree_dir(&st, Path::new(&root), "work", "task", prev_attempt);
    fs::create_dir_all(wt_dir.parent().expect("wt parent"))?;
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            wt_dir.to_str().context("wt path")?,
            &base,
        ],
    )?;
    fs::write(wt_dir.join("step1.txt"), "phase-1\n")?;
    git(&wt_dir, &["add", "step1.txt"])?;
    git(
        &wt_dir,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "step1 commit",
        ],
    )?;
    let sha1 = git(&wt_dir, &["rev-parse", "HEAD"])?;

    let call_idx = Arc::new(AtomicUsize::new(0));
    let m2_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    {
        let call_idx = Arc::clone(&call_idx);
        let m2_slot = Arc::clone(&m2_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, board_mcp, control, _, emit| {
                let round = call_idx.fetch_add(1, Ordering::SeqCst);
                if round == 0 {
                    ensure!(
                        matches!(session, process::AgentSession::Resume { thread, .. } if thread == "th-old-75"),
                        "expected hot extraction on resumed thread th-old-75"
                    );
                    ensure!(board_mcp.is_none(), "hot extraction must not attach board MCP");
                    ensure!(control.is_none(), "hot extraction must not take TaskControl");
                    let schema_str = inv
                        .schema
                        .context("hot extraction must pass structured JSON schema")?;
                    let schema_doc: Value = serde_json::from_str(schema_str)?;
                    ensure!(schema_doc["properties"].get("remaining").is_some());
                    ensure!(inv.prompt.contains("不要调用任何工具"));
                    Ok(json!({
                        "summary": "已完成 step1 核心实现",
                        "completed": ["已提交 step1.txt"],
                        "keyFindings": ["保留日志前缀约束"],
                        "pitfalls": ["避免重复修改 step1"],
                        "remaining": ["新增 step2.txt 并回报修正"]
                    })
                    .to_string())
                } else {
                    ensure!(round == 1, "unexpected extra call {round}");
                    ensure!(
                        matches!(session, process::AgentSession::New),
                        "expected fresh AgentSession::New after 75% rollover"
                    );
                    ensure!(board_mcp.is_some(), "fresh worker turn must attach board MCP");
                    ensure!(control.is_some(), "fresh worker turn must keep TaskControl");
                    ensure!(inv.prompt.contains("已完成 step1 核心实现"));
                    ensure!(inv.prompt.contains("step1.txt"));
                    ensure!(inv.prompt.contains("context_search"));
                    ensure!(inv.prompt.contains("context_read"));
                    ensure!(inv.prompt.contains("共享契约：保持错误码兼容"));

                    let source_line = inv
                        .prompt
                        .lines()
                        .rev()
                        .nth(1)
                        .and_then(|line| line.strip_prefix("派工来源 "))
                        .context("missing worker source line")?;
                    let source: Value = serde_json::from_str(source_line)?;
                    let prior = source["priorTaskInputs"]
                        .as_array()
                        .context("expected priorTaskInputs reloaded via received_task_inputs(..., false)")?;
                    ensure!(
                        prior
                            .iter()
                            .any(|item| item["content"] == "前序普通要求：保留日志前缀"),
                        "missing ordinary prior input in {prior:?}"
                    );
                    let m2_id = *m2_slot.get().expect("m2 id seeded");
                    ensure!(source["correctionIds"] == json!([m2_id]));
                    ensure!(source["verificationRepair"]["reason"] == "修复边界校验");

                    emit(json!({"kind": "turn_received"}));
                    emit(json!({"kind": "thread", "thread": "th-new-75"}));
                    emit(json!({"kind": "usage", "input": 3200, "cached": 400, "output": 600}));
                    emit(json!({"kind": "context_usage", "used": 4200, "size": 100000}));
                    fs::write(inv.dir.join("step2.txt"), "phase-2\n")?;
                    Ok(format!(
                        "完成交接续作\n---CORRECTIONS---\n[{{\"id\":{m2_id},\"status\":\"applied\",\"summary\":\"已按要求补充错误处理\"}}]\n---COMMIT---\n补充错误处理并完成交接"
                    ))
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let m2_id = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_hot",
            &[("work", TaskWorkspace::Worktree, &[], &["step1.txt", "step2.txt"])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt=?1, artifact=?2, dir=?3 WHERE id='s_hot-work'",
            params![prev_attempt, sha1, wt_dir.to_str()],
        )?;
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base,task,artifact)
             VALUES(?1,'s_hot',?2,?3,'s_hot-work',?4)",
            params![prev_attempt, wt_dir.to_str(), base, sha1],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,usage,provider)
             VALUES(?1,'s_hot-work','th-old-75','','[]',?2,?3,'codex')",
            params![
                prev_attempt,
                sha1,
                json!({"kind":"usage","input":70000,"cached":10000,"output":5000}).to_string()
            ],
        )?;
        log(
            db,
            "s_hot",
            Some("s_hot-work"),
            Some(prev_attempt),
            &json!({"kind": "context_usage", "used": 78_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_hot",
            Some("s_hot-work"),
            None,
            &json!({"kind": "verification_repair", "rev": 0, "candidate": base, "reason": "修复边界校验"}),
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,delivery_attempt)
             VALUES('s_hot','user','前序普通要求：保留日志前缀','s_hot-work','agentReceived',?1)",
            [prev_attempt],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
             VALUES('s_hot','user','本轮修正：补充错误处理','s_hot-work','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
            [],
        )?;
        let m2_id = db.last_insert_rowid();
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_hot".into(),
                rev: Some(0),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Contract,
                body: "共享契约：保持错误码兼容".into(),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &st.board_limits(),
        )?;
        Ok(m2_id)
    })?;
    let _ = m2_slot.set(m2_id);

    schedule(&st, &root, "s_hot")?;
    assert!(st.drain_timeout("s_hot", std::time::Duration::from_secs(20)));
    assert_eq!(call_idx.load(Ordering::SeqCst), 2);

    st.read(|db| {
        let task = one(db, "SELECT * FROM tasks WHERE id='s_hot-work'", [])?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let new_attempt = field(&task, "current_attempt")?;
        assert_ne!(new_attempt, prev_attempt);
        let final_sha = field(&task, "artifact")?;
        git(&repo, &["cat-file", "-e", &format!("{final_sha}:step1.txt")])?;
        git(&repo, &["cat-file", "-e", &format!("{final_sha}:step2.txt")])?;

        let run = one(
            db,
            "SELECT thread, expected_head FROM task_runs WHERE attempt=?",
            [new_attempt],
        )?;
        assert_eq!(run["thread"], "th-new-75");
        assert_eq!(run["expected_head"], final_sha);

        let rollover: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_hot' AND task='s_hot-work' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [new_attempt],
            |r| r.get(0),
        )?;
        assert_eq!(rollover["trigger"], "proactive");
        assert_eq!(rollover["source"], "hot_extract");
        assert_eq!(rollover["previousThread"], "th-old-75");

        let usage_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_hot' AND task='s_hot-work' AND attempt=?
               AND json_extract(event,'$.kind')='usage'
             ORDER BY id DESC LIMIT 1",
            [new_attempt],
            |r| r.get(0),
        )?;
        assert_eq!(usage_ev["input"], 3200);
        assert_eq!(usage_ev["cached"], 400);
        assert_eq!(usage_ev["output"], 600);

        let next_prev = load_previous_run(db, "s_hot", new_attempt)?
            .context("expected load_previous_run for rolled-over attempt")?;
        assert_eq!(next_prev["thread"], "th-new-75");
        assert_eq!(next_prev["last_context_usage"]["used"], 4200);
        assert_eq!(next_prev["already_resumed"], 0);

        let m2 = one(
            db,
            "SELECT correction AS 'correction:json' FROM messages WHERE id=?",
            [m2_id],
        )?;
        assert_eq!(m2["correction"]["result"]["status"], "applied");
        Ok(())
    })
}

#[test]
fn proactive_above_92_percent_and_fork_and_hot_extract_failure_use_deterministic_rollover()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;

    // Commit a parent artifact for Fork sub-case.
    fs::write(repo.join("fork_base.txt"), "parent-work\n")?;
    git(&repo, &["add", "fork_base.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "parent fork commit",
        ],
    )?;
    let parent_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["reset", "--hard", &base])?;

    let ro_calls = Arc::new(AtomicUsize::new(0));
    let fork_calls = Arc::new(AtomicUsize::new(0));
    let direct_calls = Arc::new(AtomicUsize::new(0));
    {
        let ro_calls = Arc::clone(&ro_calls);
        let fork_calls = Arc::clone(&fork_calls);
        let direct_calls = Arc::clone(&direct_calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                // Hot extract turns pass a schema and have no task spec line at the bottom.
                if inv.schema.is_some() {
                    direct_calls.fetch_add(1, Ordering::SeqCst);
                    ensure!(
                        matches!(session, process::AgentSession::Resume { thread, .. } if thread == "th-direct-80"),
                        "only direct 80% sub-case should attempt hot extract"
                    );
                    bail!("simulated hot extract timeout");
                }
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                match field(&spec, "key")? {
                    "ro92" => {
                        ro_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.prompt.contains("前序只读结论：瓶颈在索引扫描"));
                        ensure!(inv.prompt.contains("context_search"));
                        ensure!(inv.prompt.contains("context_read"));
                        emit(json!({"kind": "thread", "thread": "th-ro-new"}));
                        Ok("确定性重开只读任务完成".into())
                    }
                    "fork80" => {
                        fork_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.prompt.contains("fork_base.txt"));
                        ensure!(inv.prompt.contains("父任务已完成核心协议"));
                        emit(json!({"kind": "thread", "thread": "th-fork-new"}));
                        fs::write(inv.dir.join("fork_child.txt"), "child-work\n")?;
                        Ok("完成派生续作\n---COMMIT---\n补充派生任务改动".into())
                    }
                    "direct80" => {
                        direct_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.prompt.contains("直改前序摘要"));
                        ensure!(inv.prompt.contains("direct_a.txt"));
                        emit(json!({"kind": "thread", "thread": "th-direct-new"}));
                        fs::write(inv.dir.join("direct_b.txt"), "b\n")?;
                        Ok("直改降级续作完成".into())
                    }
                    other => bail!("unexpected task key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        // Sub-case A: >= 92% on Readonly Resume skips hot extract completely.
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_ro92",
            &[("ro92", TaskWorkspace::Readonly, &[], &[])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt='att-ro92', dir=?1 WHERE id='s_ro92-ro92'",
            [&root],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-ro92','s_ro92-ro92','th-ro-92','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_ro92",
            Some("s_ro92-ro92"),
            Some("att-ro92"),
            &json!({"kind": "context_usage", "used": 93_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_ro92",
            Some("s_ro92-ro92"),
            Some("att-ro92"),
            &json!({"kind": "summary", "text": "前序只读结论：瓶颈在索引扫描"}),
        )?;

        // Sub-case B: Fork at 80% skips hot extract to avoid polluting parent thread.
        seed_workspace_session(db, &root, &base, "s_fork", &[])?;
        let fork_src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fork' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = json!({
            "key": "old_fork",
            "title": "旧任务",
            "delivery": "旧交付",
            "dependsOn": [],
            "paths": ["fork_base.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "worktree"
        });
        let new_spec = json!({
            "key": "fork80",
            "title": "派生返修",
            "delivery": "基于父产物续作",
            "dependsOn": [],
            "paths": ["fork_child.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-fork-src",
            "workspace": "worktree"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,artifact)
             VALUES('s_fork-old','s_fork',?1,'old_fork',?2,0,'superseded',0,'att-fork-src',?3)",
            params![fork_src_msg, old_spec.to_string(), parent_sha],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_fork-fork80','s_fork',?1,'fork80',?2,1,'waiting',1)",
            params![fork_src_msg, new_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider)
             VALUES('att-fork-src','s_fork-old','th-parent-80','','[]',?1,'codex'),
                   ('att-fork-later','s_fork-old','th-parent-80','','[]',?1,'codex')",
            [&parent_sha],
        )?;
        log(
            db,
            "s_fork",
            Some("s_fork-old"),
            Some("att-fork-src"),
            &json!({"kind": "turn_status", "thread": "th-parent-80", "status": "completed", "turnId": "turn-1"}),
        )?;
        log(
            db,
            "s_fork",
            Some("s_fork-old"),
            Some("att-fork-src"),
            &json!({"kind": "context_usage", "used": 80_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_fork",
            Some("s_fork-old"),
            Some("att-fork-src"),
            &json!({"kind": "summary", "text": "父任务已完成核心协议"}),
        )?;

        // Sub-case C: Direct Resume at 80% attempts hot extract, fails, and degrades deterministically.
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_direct80",
            &[("direct80", TaskWorkspace::Direct, &[], &["direct_a.txt", "direct_b.txt"])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt='att-dir80', dir=?1 WHERE id='s_direct80-direct80'",
            [&root],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-dir80','s_direct80-direct80','th-direct-80','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_direct80",
            Some("s_direct80-direct80"),
            Some("att-dir80"),
            &json!({"kind": "context_usage", "used": 80_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_direct80",
            Some("s_direct80-direct80"),
            Some("att-dir80"),
            &json!({"kind": "summary", "text": "直改前序摘要"}),
        )?;
        log(
            db,
            "s_direct80",
            Some("s_direct80-direct80"),
            Some("att-dir80"),
            &json!({"kind": "files", "files": [{"path": "direct_a.txt", "kind": "add"}]}),
        )?;
        Ok(())
    })?;

    for sid in ["s_ro92", "s_fork", "s_direct80"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(ro_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fork_calls.load(Ordering::SeqCst), 1);
    assert_eq!(direct_calls.load(Ordering::SeqCst), 2);

    st.read(|db| {
        for (sid, tid, expected_reason) in [
            ("s_ro92", "s_ro92-ro92", "above_hot_ceiling"),
            ("s_fork", "s_fork-fork80", "fork_threshold"),
            ("s_direct80", "s_direct80-direct80", "proactive_threshold_fallback"),
        ] {
            let task = one(db, "SELECT state, current_attempt FROM tasks WHERE id=?", [tid])?;
            assert_eq!(task["state"], "artifact_ready", "{sid}");
            let att = field(&task, "current_attempt")?;
            let ev: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement=?1 AND task=?2 AND attempt=?3
                   AND json_extract(event,'$.kind')='worker_context_rollover'
                 ORDER BY id DESC LIMIT 1",
                params![sid, tid, att],
                |r| r.get(0),
            )?;
            assert_eq!(ev["trigger"], "proactive", "{sid}");
            assert_eq!(ev["source"], "deterministic", "{sid}");
            assert_eq!(ev["reason"], expected_reason, "{sid}");
        }
        Ok(())
    })
}

#[test]
fn runtime_compact_recovery_preserves_worktree_diff_board_and_live_correction_via_rebound_control()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, _base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("tracked.txt"), "orig\n")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "seed tracked",
        ],
    )?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let m1_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let m2_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let m1_slot = Arc::clone(&m1_slot);
        let m2_slot = Arc::clone(&m2_slot);
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, mut control, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                let rt = tokio::runtime::Handle::current();
                let ctrl = control.as_mut().context("missing TaskControl")?;
                if round == 0 {
                    emit(json!({"kind": "turn_received"}));
                    emit(json!({"kind": "thread", "thread": "th-overflow-0"}));
                    emit(json!({"kind": "usage", "input": 90_000, "cached": 0, "output": 1_000}));
                    emit(json!({"kind": "context_usage", "used": 99_000, "size": 100_000}));
                    emit(json!({"kind": "commentary", "text": "已修改 part1.txt 与 tracked.txt"}));
                    fs::write(inv.dir.join("part1.txt"), "from-round-0\n")?;
                    fs::write(inv.dir.join("tracked.txt"), "edited-in-round-0\n")?;

                    let p2 = st_ref.write_silent(|db| {
                        board::create_post(
                            db,
                            &board::BoardPostInput {
                                requirement: "s_cmp".into(),
                                rev: Some(0),
                                author_kind: board::BoardAuthorKind::Coordinator,
                                author_task_id: None,
                                author_key: "coordinator".into(),
                                author_attempt: None,
                                kind: board::BoardPostKind::Request,
                                body: "首轮实时提及：保留关键注释".into(),
                                mentions: vec!["work".into()],
                                reply_to: None,
                                supersedes: None,
                                pinned: false,
                            },
                            &st_ref.board_limits(),
                        )
                    })?;
                    st_ref.notify(&format!("board_mention:s_cmp-work:{}", p2.id));
                    let instr = rt
                        .block_on(tokio::time::timeout(
                            std::time::Duration::from_secs(10),
                            ctrl.recv(),
                        ))?
                        .context("expected live board mention in round 0")?;
                    match instr {
                        process::TaskInstruction::AppendBoard { prompt } => {
                            ensure!(prompt.contains("首轮实时提及：保留关键注释"));
                            ctrl.report(process::TaskControlEvent::Appended);
                        }
                        other => bail!("unexpected instruction in round 0: {other:?}"),
                    }
                    // Post #3 remains unread when round 0 hits context overflow.
                    st_ref.write_silent(|db| {
                        board::create_post(
                            db,
                            &board::BoardPostInput {
                                requirement: "s_cmp".into(),
                                rev: Some(0),
                                author_kind: board::BoardAuthorKind::Coordinator,
                                author_task_id: None,
                                author_key: "coordinator".into(),
                                author_attempt: None,
                                kind: board::BoardPostKind::Request,
                                body: "超限后新帖：补充收尾文件".into(),
                                mentions: vec!["work".into()],
                                reply_to: None,
                                supersedes: None,
                                pinned: false,
                            },
                            &st_ref.board_limits(),
                        )?;
                        Ok(())
                    })?;
                    bail!("context_length_exceeded: maximum context length reached");
                }

                ensure!(round == 1, "unexpected round {round}");
                ensure!(matches!(session, process::AgentSession::New));
                ensure!(inv.prompt.contains("part1.txt"));
                ensure!(inv.prompt.contains("tracked.txt"));
                ensure!(inv.prompt.contains("已修改 part1.txt 与 tracked.txt"));
                ensure!(inv.prompt.contains("首轮实时提及：保留关键注释"));
                ensure!(inv.prompt.contains("超限后新帖：补充收尾文件"));
                ensure!(inv.prompt.contains("context_search"));
                ensure!(inv.prompt.contains("context_read"));

                let source_line = inv
                    .prompt
                    .lines()
                    .rev()
                    .nth(1)
                    .and_then(|line| line.strip_prefix("派工来源 "))
                    .context("missing source line")?;
                let source: Value = serde_json::from_str(source_line)?;
                let m1_id = *m1_slot.get().expect("m1 id");
                ensure!(source["correctionIds"] == json!([m1_id]));

                // Deliver a live correction after Recovery::Compact via rebound TaskControl.
                let m2_id = st_ref.write_silent(|db| -> Result<i64> {
                    db.execute(
                        "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
                         VALUES('s_cmp','user','恢复后实时修正 M2','s_cmp-work','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
                        [],
                    )?;
                    Ok(db.last_insert_rowid())
                })?;
                let _ = m2_slot.set(m2_id);
                st_ref.notify(&format!("intervention:s_cmp-work:{m2_id}"));
                let live = rt
                    .block_on(tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        ctrl.recv(),
                    ))?
                    .context("expected live correction via rebound TaskControl")?;
                match live {
                    process::TaskInstruction::Append { prompt, .. } => {
                        ensure!(prompt.contains("恢复后实时修正 M2"));
                        ctrl.report(process::TaskControlEvent::Appended);
                    }
                    other => bail!("unexpected instruction in round 1: {other:?}"),
                }

                emit(json!({"kind": "turn_received"}));
                emit(json!({"kind": "thread", "thread": "th-recovered-1"}));
                emit(json!({"kind": "usage", "input": 4_000, "cached": 200, "output": 500}));
                emit(json!({"kind": "context_usage", "used": 4_700, "size": 100_000}));
                fs::write(inv.dir.join("part2.txt"), "from-round-1\n")?;
                Ok(format!(
                    "超限恢复完成\n---CORRECTIONS---\n[{{\"id\":{m1_id},\"status\":\"applied\",\"summary\":\"已落实M1\"}},{{\"id\":{m2_id},\"status\":\"applied\",\"summary\":\"已落实M2\"}}]\n---COMMIT---\n完成上下文超限恢复后的全部改动"
                ))
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    let m1_id = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_cmp",
            &[("work", TaskWorkspace::Worktree, &[], &["tracked.txt", "part1.txt", "part2.txt"])],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
             VALUES('s_cmp','user','初始修正 M1','s_cmp-work','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
            [],
        )?;
        Ok(db.last_insert_rowid())
    })?;
    let _ = m1_slot.set(m1_id);

    schedule(&st, &root, "s_cmp")?;
    assert!(st.drain_timeout("s_cmp", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let m2_id = *m2_slot.get().context("m2 was not created")?;
    st.read(|db| {
        let task = one(db, "SELECT * FROM tasks WHERE id='s_cmp-work'", [])?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let attempt = field(&task, "current_attempt")?;
        let sha = field(&task, "artifact")?;
        assert_eq!(
            git(&repo, &["show", &format!("{sha}:tracked.txt")])?,
            "edited-in-round-0"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{sha}:part1.txt")])?,
            "from-round-0"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{sha}:part2.txt")])?,
            "from-round-1"
        );

        let run = one(
            db,
            "SELECT thread, expected_head FROM task_runs WHERE attempt=?",
            [attempt],
        )?;
        assert_eq!(run["thread"], "th-recovered-1");
        assert_eq!(run["expected_head"], sha);

        let rollover: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_cmp' AND task='s_cmp-work' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(rollover["trigger"], "compact_recovery");
        assert_eq!(rollover["source"], "deterministic");
        assert_eq!(rollover["recoveryCount"], 1);
        assert_eq!(rollover["previousThread"], "th-overflow-0");

        let usages = rows(
            db,
            "SELECT event AS 'event:json' FROM timeline
             WHERE requirement='s_cmp' AND task='s_cmp-work' AND attempt=?
               AND json_extract(event,'$.kind')='usage'
             ORDER BY id ASC",
            [attempt],
        )?;
        assert_eq!(usages.len(), 2);
        assert_eq!(usages[0]["event"]["input"], 90_000);
        assert_eq!(usages[1]["event"]["input"], 4_000);
        assert_eq!(usages[1]["event"]["cached"], 200);
        assert_eq!(usages[1]["event"]["output"], 500);

        let next_prev = load_previous_run(db, "s_cmp", attempt)?.context("previous run")?;
        assert_eq!(next_prev["thread"], "th-recovered-1");
        assert_eq!(next_prev["last_context_usage"]["used"], 4_700);

        for mid in [m1_id, m2_id] {
            let msg = one(
                db,
                "SELECT correction AS 'correction:json' FROM messages WHERE id=?",
                [mid],
            )?;
            assert_eq!(msg["correction"]["result"]["status"], "applied", "msg {mid}");
        }
        Ok(())
    })
}

#[test]
fn runtime_compact_recovery_direct_mode_preserves_direct_baseline_diff() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session =
            Some(Box::new(move |_, inv, session, _, _, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                if round == 0 {
                    emit(json!({"kind": "thread", "thread": "th-dir-0"}));
                    fs::write(inv.dir.join("direct_part1.txt"), "p1\n")?;
                    bail!("ContextWindowExceeded");
                }
                ensure!(round == 1);
                ensure!(matches!(session, process::AgentSession::New));
                ensure!(inv.prompt.contains("direct_part1.txt"));
                emit(json!({"kind": "thread", "thread": "th-dir-1"}));
                fs::write(inv.dir.join("direct_part2.txt"), "p2\n")?;
                Ok("直改超限恢复完成".into())
            }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_dir_cmp",
            &[(
                "dwork",
                TaskWorkspace::Direct,
                &[],
                &["direct_part1.txt", "direct_part2.txt"],
            )],
        )
    })?;

    schedule(&st, &root, "s_dir_cmp")?;
    assert!(st.drain_timeout("s_dir_cmp", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_cmp-dwork'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        let attempt = field(&task, "current_attempt")?;
        let files_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_cmp' AND task='s_dir_cmp-dwork' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(
            files_ev["files"],
            json!([
                {"path": "direct_part1.txt", "kind": "add"},
                {"path": "direct_part2.txt", "kind": "add"},
            ])
        );
        let thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(thread, "th-dir-1");
        Ok(())
    })
}

#[test]
fn runtime_compact_recovery_caps_at_max_retries_and_rejects_codex_thread_reuse() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Part A: Retry cap prevents infinite Recovery::Compact loop.
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session =
            Some(Box::new(move |_, _, _, _, _, _, emit| {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                emit(json!({"kind": "thread", "thread": format!("th-cap-{n}")}));
                bail!("context_length_exceeded attempt {n}");
            }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_cap",
            &[("ro_cap", TaskWorkspace::Readonly, &[], &[])],
        )
    })?;
    schedule(&st, &root, "s_cap")?;
    assert!(st.drain_timeout("s_cap", std::time::Duration::from_secs(20)));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1 + MAX_WORKER_COMPACT_RECOVERIES
    );
    st.read(|db| {
        let task = one(
            db,
            "SELECT state, error, current_attempt FROM tasks WHERE id='s_cap-ro_cap'",
            [],
        )?;
        assert_eq!(task["state"], "failed");
        assert!(field(&task, "error")?.contains("context_length_exceeded"));
        let attempt = field(&task, "current_attempt")?;
        let rollovers = rows(
            db,
            "SELECT event AS 'event:json' FROM timeline
             WHERE requirement='s_cap' AND task='s_cap-ro_cap' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id ASC",
            [attempt],
        )?;
        assert_eq!(rollovers.len(), MAX_WORKER_COMPACT_RECOVERIES);
        assert_eq!(rollovers[0]["event"]["recoveryCount"], 1);
        assert_eq!(rollovers[1]["event"]["recoveryCount"], 2);
        Ok(())
    })?;

    // Part B: Codex thread uniqueness rejects reusing an abandoned thread after compact rollover.
    let (_tmp2, _repo2, root2, base2, mut st2) = init_worker_test_repo()?;
    let dup_calls = Arc::new(AtomicUsize::new(0));
    {
        let dup_calls = Arc::clone(&dup_calls);
        Arc::get_mut(&mut st2).unwrap().agent.mock_session =
            Some(Box::new(move |_, _, _, _, _, _, emit| {
                let n = dup_calls.fetch_add(1, Ordering::SeqCst);
                emit(json!({"kind": "thread", "thread": "th-dup-codex"}));
                if n == 0 {
                    bail!("context_length_exceeded");
                }
                Ok("不应接受重复线程".into())
            }));
    }
    refresh_meta(&st2, &root2)?;
    st2.write(&root2, |db| {
        seed_workspace_session(
            db,
            &root2,
            &base2,
            "s_dup",
            &[("ro_dup", TaskWorkspace::Readonly, &[], &[])],
        )
    })?;
    schedule(&st2, &root2, "s_dup")?;
    assert!(st2.drain_timeout("s_dup", std::time::Duration::from_secs(20)));
    assert_eq!(dup_calls.load(Ordering::SeqCst), 2);
    st2.read(|db| {
        let task = one(
            db,
            "SELECT state, error FROM tasks WHERE id='s_dup-ro_dup'",
            [],
        )?;
        assert_eq!(task["state"], "failed");
        assert!(
            field(&task, "error")?.contains("Codex 返回了已被使用的会话标识"),
            "{}",
            task["error"]
        );
        Ok(())
    })
}

#[test]
fn proactive_cross_task_direct_rollover_and_in_flight_correction_window_deliver_cleanly()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let m_hot_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let xdir_calls = Arc::new(AtomicUsize::new(0));
    let hotcorr_calls = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let m_hot_slot = Arc::clone(&m_hot_slot);
        let xdir_calls = Arc::clone(&xdir_calls);
        let hotcorr_calls = Arc::clone(&hotcorr_calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, mut control, _, emit| {
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                if inv.schema.is_some() {
                    hotcorr_calls.fetch_add(1, Ordering::SeqCst);
                    ensure!(
                        matches!(session, process::AgentSession::Resume { thread, .. } if thread == "th-hotcorr-old"),
                        "expected hot extraction on th-hotcorr-old"
                    );
                    let mid = st_ref.write_silent(|db| -> Result<i64> {
                        db.execute(
                            "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
                             VALUES('s_hotcorr','user','热提取窗口期到达的修正','s_hotcorr-ro','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
                            [],
                        )?;
                        Ok(db.last_insert_rowid())
                    })?;
                    let _ = m_hot_slot.set(mid);
                    st_ref.notify(&format!("intervention:s_hotcorr-ro:{mid}"));
                    return Ok(json!({
                        "summary": "已定位核心模块",
                        "completed": ["排查入口逻辑"],
                        "keyFindings": ["需兼容旧字段"],
                        "pitfalls": [],
                        "remaining": ["完成最终复核"]
                    })
                    .to_string());
                }
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                match field(&spec, "key")? {
                    "xdir_new" => {
                        xdir_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(
                            inv.prompt.contains("旧直改任务前序摘要"),
                            "missing cross-task previous summary in prompt"
                        );
                        ensure!(
                            inv.prompt.contains("legacy_direct.txt"),
                            "missing cross-task previous files fallback in prompt"
                        );
                        emit(json!({"kind": "thread", "thread": "th-xdir-new"}));
                        Ok("跨任务直改续作完成".into())
                    }
                    "ro" => {
                        hotcorr_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.prompt.contains("已定位核心模块"));
                        let rt = tokio::runtime::Handle::current();
                        let ctrl = control.as_mut().context("missing TaskControl")?;
                        let instr = rt
                            .block_on(tokio::time::timeout(
                                std::time::Duration::from_secs(10),
                                ctrl.recv(),
                            ))?
                            .context("expected in-flight correction from hot-extract window")?;
                        match instr {
                            process::TaskInstruction::Append { prompt, .. } => {
                                ensure!(prompt.contains("热提取窗口期到达的修正"));
                                ctrl.report(process::TaskControlEvent::Appended);
                            }
                            other => bail!("unexpected instruction: {other:?}"),
                        }
                        let mid = *m_hot_slot.get().expect("m_hot id seeded");
                        emit(json!({"kind": "thread", "thread": "th-hotcorr-new"}));
                        Ok(format!(
                            "已完成窗口期修正\n---CORRECTIONS---\n[{{\"id\":{mid},\"status\":\"applied\",\"summary\":\"已立即落实窗口期修正\"}}]"
                        ))
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    st.write(&root, |db| {
        // Part A: Cross-task Direct reuse where prev_run["task"] != tid at >= 92%.
        seed_workspace_session(db, &root, &base, "s_xdir", &[])?;
        let xdir_src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_xdir' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_dir_spec = json!({
            "key": "xdir_old",
            "title": "旧直改任务",
            "delivery": "旧直改交付",
            "dependsOn": [],
            "paths": ["legacy_direct.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "direct"
        });
        let new_dir_spec = json!({
            "key": "xdir_new",
            "title": "新直改返修",
            "delivery": "跨任务续作直改",
            "dependsOn": [],
            "paths": ["legacy_direct.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-old-dir",
            "workspace": "direct"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_xdir-old','s_xdir',?1,'xdir_old',?2,0,'superseded',0,'att-old-dir',?3)",
            params![xdir_src_msg, old_dir_spec.to_string(), root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_xdir-new','s_xdir',?1,'xdir_new',?2,1,'waiting',1)",
            params![xdir_src_msg, new_dir_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-old-dir','s_xdir-old','th-old-dir','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_xdir",
            Some("s_xdir-old"),
            Some("att-old-dir"),
            &json!({"kind": "context_usage", "used": 94_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_xdir",
            Some("s_xdir-old"),
            Some("att-old-dir"),
            &json!({"kind": "summary", "text": "旧直改任务前序摘要"}),
        )?;
        log(
            db,
            "s_xdir",
            Some("s_xdir-old"),
            Some("att-old-dir"),
            &json!({"kind": "files", "files": [{"path": "legacy_direct.txt", "kind": "add"}]}),
        )?;

        // Part B: Readonly Resume at 80% receives a correction during hot extraction window.
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_hotcorr",
            &[("ro", TaskWorkspace::Readonly, &[], &[])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt='att-hotcorr-prev', dir=?1 WHERE id='s_hotcorr-ro'",
            [&root],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-hotcorr-prev','s_hotcorr-ro','th-hotcorr-old','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_hotcorr",
            Some("s_hotcorr-ro"),
            Some("att-hotcorr-prev"),
            &json!({"kind": "context_usage", "used": 80_000, "size": 100_000}),
        )?;
        Ok(())
    })?;

    for sid in ["s_xdir", "s_hotcorr"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(xdir_calls.load(Ordering::SeqCst), 1);
    assert_eq!(hotcorr_calls.load(Ordering::SeqCst), 2);
    let m_hot_id = *m_hot_slot.get().context("m_hot was not created")?;

    st.read(|db| {
        let xdir_task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_xdir-new'",
            [],
        )?;
        assert_eq!(xdir_task["state"], "artifact_ready", "{xdir_task}");
        let xdir_att = field(&xdir_task, "current_attempt")?;
        let xdir_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_xdir' AND task='s_xdir-new' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [xdir_att],
            |r| r.get(0),
        )?;
        assert_eq!(xdir_ev["source"], "deterministic");
        assert_eq!(xdir_ev["reason"], "above_hot_ceiling");

        let hot_task = one(db, "SELECT state FROM tasks WHERE id='s_hotcorr-ro'", [])?;
        assert_eq!(hot_task["state"], "artifact_ready", "{hot_task}");
        let m_hot = one(
            db,
            "SELECT correction AS 'correction:json' FROM messages WHERE id=?",
            [m_hot_id],
        )?;
        assert_eq!(m_hot["correction"]["result"]["status"], "applied");
        Ok(())
    })
}

#[test]
fn compact_recovery_inherits_parent_context_and_thread_for_below_threshold_fork_and_cross_task_direct()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("cfork_base.txt"), "fork-parent\n")?;
    git(&repo, &["add", "cfork_base.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "cfork parent commit",
        ],
    )?;
    let parent_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["reset", "--hard", &base])?;

    let cfork_calls = Arc::new(AtomicUsize::new(0));
    let cdir_calls = Arc::new(AtomicUsize::new(0));
    {
        let cfork_calls = Arc::clone(&cfork_calls);
        let cdir_calls = Arc::clone(&cdir_calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                match field(&spec, "key")? {
                    "cfork_new" => {
                        let round = cfork_calls.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(
                                matches!(session, process::AgentSession::Fork { thread, .. } if thread == "th-cfork-parent"),
                                "expected initial Fork session on th-cfork-parent"
                            );
                            // Overflow before writing thread to task_runs or emitting timeline progress.
                            bail!("context_length_exceeded on first fork turn");
                        }
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(
                            inv.prompt.contains("父派生摘要：已完成状态机基础框架"),
                            "round {round} missing parent fork summary"
                        );
                        ensure!(
                            inv.prompt.contains("父派生轨迹：已确认边界不变量"),
                            "round {round} missing parent fork trajectory"
                        );
                        if round == 1 {
                            // Overflow again before opening a thread to confirm 2nd compact recovery
                            // keeps parent fallback summary/trajectory without misattributing previousThread.
                            bail!("context_length_exceeded on second compact turn");
                        }
                        ensure!(round == 2, "unexpected cfork round {round}");
                        emit(json!({"kind": "thread", "thread": "th-cfork-recovered"}));
                        fs::write(inv.dir.join("cfork_done.txt"), "recovered\n")?;
                        Ok("完成派生超限恢复\n---COMMIT---\n补齐派生超限恢复改动".into())
                    }
                    "cdir_new" => {
                        let round = cdir_calls.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(
                                matches!(session, process::AgentSession::Resume { thread, .. } if thread == "th-cdir-parent"),
                                "expected initial Resume session on th-cdir-parent"
                            );
                            bail!("ContextWindowExceeded on direct resume");
                        }
                        ensure!(round == 1, "unexpected cdir round {round}");
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(
                            inv.prompt.contains("direct_parent_file.txt"),
                            "missing cross-task direct parent files fallback"
                        );
                        ensure!(
                            inv.prompt.contains("父直改摘要：已整理配置解析"),
                            "missing cross-task direct parent summary fallback"
                        );
                        ensure!(
                            inv.prompt.contains("cargo check"),
                            "missing cross-task direct parent trajectory fallback"
                        );
                        emit(json!({"kind": "thread", "thread": "th-cdir-recovered"}));
                        fs::write(inv.dir.join("direct_child_file.txt"), "child\n")?;
                        Ok("跨任务直改超限恢复完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        // Sub-case A: Cross-task Fork with missing last_context_usage triggers compact_recovery on round 0.
        seed_workspace_session(db, &root, &base, "s_cfork", &[])?;
        let cfork_src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_cfork' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_fork_spec = json!({
            "key": "cfork_old",
            "title": "旧派生父任务",
            "delivery": "父交付",
            "dependsOn": [],
            "paths": ["cfork_base.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "worktree"
        });
        let new_fork_spec = json!({
            "key": "cfork_new",
            "title": "新派生任务",
            "delivery": "基于父产物续作",
            "dependsOn": [],
            "paths": ["cfork_done.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-cfork-src",
            "workspace": "worktree"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,artifact)
             VALUES('s_cfork-old','s_cfork',?1,'cfork_old',?2,0,'superseded',0,'att-cfork-src',?3)",
            params![cfork_src_msg, old_fork_spec.to_string(), parent_sha],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_cfork-new','s_cfork',?1,'cfork_new',?2,1,'waiting',1)",
            params![cfork_src_msg, new_fork_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider)
             VALUES('att-cfork-src','s_cfork-old','th-cfork-parent','','[]',?1,'codex'),
                   ('att-cfork-later','s_cfork-old','th-cfork-parent','','[]',?1,'codex')",
            [&parent_sha],
        )?;
        log(
            db,
            "s_cfork",
            Some("s_cfork-old"),
            Some("att-cfork-src"),
            &json!({"kind": "turn_status", "thread": "th-cfork-parent", "status": "completed", "turnId": "turn-1"}),
        )?;
        log(
            db,
            "s_cfork",
            Some("s_cfork-old"),
            Some("att-cfork-src"),
            &json!({"kind": "summary", "text": "父派生摘要：已完成状态机基础框架"}),
        )?;
        log(
            db,
            "s_cfork",
            Some("s_cfork-old"),
            Some("att-cfork-src"),
            &json!({"kind": "commentary", "text": "父派生轨迹：已确认边界不变量"}),
        )?;

        // Sub-case B: Cross-task Direct Resume with last_context_usage < 75% triggers compact_recovery on round 0.
        seed_workspace_session(db, &root, &base, "s_cdir", &[])?;
        let cdir_src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_cdir' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_dir_spec = json!({
            "key": "cdir_old",
            "title": "旧直改父任务",
            "delivery": "父直改交付",
            "dependsOn": [],
            "paths": ["direct_parent_file.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "direct"
        });
        let new_dir_spec = json!({
            "key": "cdir_new",
            "title": "新直改子任务",
            "delivery": "跨任务直改续作",
            "dependsOn": [],
            "paths": ["direct_child_file.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-cdir-src",
            "workspace": "direct"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_cdir-old','s_cdir',?1,'cdir_old',?2,0,'superseded',0,'att-cdir-src',?3)",
            params![cdir_src_msg, old_dir_spec.to_string(), root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_cdir-new','s_cdir',?1,'cdir_new',?2,1,'waiting',1)",
            params![cdir_src_msg, new_dir_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-cdir-src','s_cdir-old','th-cdir-parent','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_cdir",
            Some("s_cdir-old"),
            Some("att-cdir-src"),
            &json!({"kind": "context_usage", "used": 40_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_cdir",
            Some("s_cdir-old"),
            Some("att-cdir-src"),
            &json!({"kind": "summary", "text": "父直改摘要：已整理配置解析"}),
        )?;
        log(
            db,
            "s_cdir",
            Some("s_cdir-old"),
            Some("att-cdir-src"),
            &json!({"kind": "command", "command": "cargo check", "exit": 0}),
        )?;
        log(
            db,
            "s_cdir",
            Some("s_cdir-old"),
            Some("att-cdir-src"),
            &json!({"kind": "files", "files": [{"path": "direct_parent_file.txt", "kind": "add"}]}),
        )?;
        Ok(())
    })?;

    for sid in ["s_cfork", "s_cdir"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(cfork_calls.load(Ordering::SeqCst), 3);
    assert_eq!(cdir_calls.load(Ordering::SeqCst), 2);

    st.read(|db| {
        let cfork_task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_cfork-new'",
            [],
        )?;
        assert_eq!(cfork_task["state"], "artifact_ready", "{cfork_task}");
        let cfork_att = field(&cfork_task, "current_attempt")?;
        let cfork_rollovers = rows(
            db,
            "SELECT event AS 'event:json' FROM timeline
             WHERE requirement='s_cfork' AND task='s_cfork-new' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id ASC",
            [cfork_att],
        )?;
        assert_eq!(cfork_rollovers.len(), 2);
        assert_eq!(cfork_rollovers[0]["event"]["recoveryCount"], 1);
        assert_eq!(
            cfork_rollovers[0]["event"]["previousThread"],
            "th-cfork-parent"
        );
        assert_eq!(cfork_rollovers[1]["event"]["recoveryCount"], 2);
        assert!(
            cfork_rollovers[1]["event"].get("previousThread").is_none(),
            "2nd compact recovery must not misattribute previousThread to original parent: {}",
            cfork_rollovers[1]["event"]
        );
        let cfork_thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [cfork_att],
            |r| r.get(0),
        )?;
        assert_eq!(cfork_thread, "th-cfork-recovered");

        let cdir_task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_cdir-new'",
            [],
        )?;
        assert_eq!(cdir_task["state"], "artifact_ready", "{cdir_task}");
        let cdir_att = field(&cdir_task, "current_attempt")?;
        let cdir_rollover: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_cdir' AND task='s_cdir-new' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [cdir_att],
            |r| r.get(0),
        )?;
        assert_eq!(cdir_rollover["trigger"], "compact_recovery");
        assert_eq!(cdir_rollover["previousThread"], "th-cdir-parent");
        let cdir_thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [cdir_att],
            |r| r.get(0),
        )?;
        assert_eq!(cdir_thread, "th-cdir-recovered");
        Ok(())
    })
}

#[test]
fn compact_recovery_prefers_current_attempt_progress_and_opened_thread_over_parent() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("cur_base.txt"), "parent\n")?;
    git(&repo, &["add", "cur_base.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "cur parent commit",
        ],
    )?;
    let parent_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["reset", "--hard", &base])?;

    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                if round == 0 {
                    ensure!(
                        matches!(session, process::AgentSession::Fork { thread, .. } if thread == "th-cur-parent"),
                        "expected initial Fork session on th-cur-parent"
                    );
                    emit(json!({"kind": "thread", "thread": "th-cur-opened-0"}));
                    emit(json!({"kind": "commentary", "text": "本轮新增进展：已重构核心函数"}));
                    bail!("context_length_exceeded after opening forked thread");
                }
                ensure!(round == 1, "unexpected round {round}");
                ensure!(matches!(session, process::AgentSession::New));
                ensure!(
                    inv.prompt.contains("本轮新增进展：已重构核心函数"),
                    "missing current attempt trajectory"
                );
                ensure!(
                    !inv.prompt.contains("父任务旧轨迹不应覆盖本轮进展"),
                    "parent trajectory must not override current attempt progress"
                );
                ensure!(
                    inv.prompt.contains("父任务旧摘要"),
                    "summary should still fall back to parent when current attempt has no summary yet"
                );
                emit(json!({"kind": "thread", "thread": "th-cur-recovered-1"}));
                fs::write(inv.dir.join("cur_done.txt"), "done\n")?;
                Ok("保留本轮进展完成恢复\n---COMMIT---\n保留本轮进展并完成超限恢复".into())
            },
        ));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s_cur", &[])?;
        let src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_cur' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = json!({
            "key": "cur_old",
            "title": "父任务",
            "delivery": "父交付",
            "dependsOn": [],
            "paths": ["cur_base.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "worktree"
        });
        let new_spec = json!({
            "key": "cur_new",
            "title": "子任务",
            "delivery": "子交付",
            "dependsOn": [],
            "paths": ["cur_done.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-cur-src",
            "workspace": "worktree"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,artifact)
             VALUES('s_cur-old','s_cur',?1,'cur_old',?2,0,'superseded',0,'att-cur-src',?3)",
            params![src_msg, old_spec.to_string(), parent_sha],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_cur-new','s_cur',?1,'cur_new',?2,1,'waiting',1)",
            params![src_msg, new_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider)
             VALUES('att-cur-src','s_cur-old','th-cur-parent','','[]',?1,'codex'),
                   ('att-cur-later','s_cur-old','th-cur-parent','','[]',?1,'codex')",
            [&parent_sha],
        )?;
        log(
            db,
            "s_cur",
            Some("s_cur-old"),
            Some("att-cur-src"),
            &json!({"kind": "turn_status", "thread": "th-cur-parent", "status": "completed", "turnId": "turn-1"}),
        )?;
        log(
            db,
            "s_cur",
            Some("s_cur-old"),
            Some("att-cur-src"),
            &json!({"kind": "context_usage", "used": 50_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_cur",
            Some("s_cur-old"),
            Some("att-cur-src"),
            &json!({"kind": "summary", "text": "父任务旧摘要"}),
        )?;
        log(
            db,
            "s_cur",
            Some("s_cur-old"),
            Some("att-cur-src"),
            &json!({"kind": "commentary", "text": "父任务旧轨迹不应覆盖本轮进展"}),
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_cur")?;
    assert!(st.drain_timeout("s_cur", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_cur-new'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let attempt = field(&task, "current_attempt")?;
        let rollover: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_cur' AND task='s_cur-new' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(rollover["trigger"], "compact_recovery");
        assert_eq!(rollover["previousThread"], "th-cur-opened-0");
        let thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(thread, "th-cur-recovered-1");
        Ok(())
    })
}
