//! Worker 75% proactive context rollover, runtime compact recovery, and control rebinding tests.

use super::*;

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
                    ensure!(schema_doc["properties"].get("verifiedFacts").is_some());
                    ensure!(schema_doc["properties"].get("acceptanceStatus").is_some());
                    ensure!(inv.prompt.contains("不要调用任何工具"));
                    Ok(json!({
                        "summary": "已完成 step1 核心实现",
                        "completed": ["已提交 step1.txt"],
                        "verifiedFacts": ["step1.txt 已提交到 worktree HEAD"],
                        "acceptanceStatus": ["[未验证] step2.txt 尚未实现"],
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
                    ensure!(inv.prompt.contains("真实环境与约束"));
                    ensure!(inv.prompt.contains("当前生效验收条件与验证状态"));
                    ensure!(inv.prompt.contains("已完成 step1 核心实现"));
                    ensure!(inv.prompt.contains("step1.txt 已提交到 worktree HEAD"));
                    ensure!(inv.prompt.contains("[未验证] step2.txt 尚未实现"));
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
            &json!({"kind": "context_usage", "used": 78_000, "size": 100_000,
                "provider":"codex", "thread":"th-old-75", "turnId":"prior",
                "sampledAt":crate::state::now(),"source":"estimated","origin":"thread_token_usage"}),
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
                ensure!(inv.prompt.contains("真实环境与约束"));
                ensure!(inv.prompt.contains("当前生效验收条件与验证状态"));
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
fn proactive_worker_estimate_includes_split_rules_and_image_at_fork_threshold() {
    let mut state = rollover::ActivePromptState {
        rebuilt_budget: crate::prompts::RequestBudget::COMPACT,
        images: vec!["a.png".into()],
        system_prompt: Some("规则".repeat(500)),
        prompt: "任务".repeat(500),
        initial_board_post_id: 0,
        effective_skills: vec![],
        has_inputs: false,
    };
    let run = json!({
        "provider":"antigravity","thread":"parent","session_model":"m",
        "last_context_usage":{
            "provider":"antigravity","model":"m","thread":"parent",
            "sampledAt":crate::state::now(),"source":"reported","origin":"usage_update",
            "used":4476,"size":10000
        }
    });
    let window = rollover::run_context_window_for(&run, Some("m"));
    assert!(!window.exceeds_cross_task_fork_limit());
    assert!(!window.should_rebuild(3023));
    assert!(window.should_rebuild(state.tokens("antigravity")));
    assert!(!rollover::run_context_window_for(&run, Some("other")).known());
    state.images.clear();
    assert!(!window.should_rebuild(state.tokens("antigravity")));
    state
        .prompt
        .insert_str(0, &state.system_prompt.take().unwrap());
    assert_eq!(state.tokens("codex"), 2000);
}
