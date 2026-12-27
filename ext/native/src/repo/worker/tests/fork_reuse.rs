//! Worker cross-task hot fork, coordinator anchor fork, resume, and reuse_attempt tests.

use super::*;

#[test]
fn non_worktree_fresh_run_rejects_reuse_paths_and_unresolved_reuse_attempt() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, _, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok("非隔离任务执行完成".into())
        }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
        Ok(())
    })?;

    let seed_task = |sid: &str,
                     tid: &str,
                     handoff_from_pc: Option<&str>,
                     fresh_session: bool,
                     spec: &TaskSpec|
     -> Result<()> {
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,handoff_from_pc,skip_module_verification,skip_full_verification)
                 VALUES(?1,?2,'复用校验','main',?3,'running',?4,1,1)",
                params![sid, root, base, handoff_from_pc],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?,'user','返修')",
                [sid],
            )?;
            let src = db.last_insert_rowid();
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,fresh_session)
                 VALUES(?1,?2,?3,?4,?5,0,'waiting',?6)",
                params![
                    tid,
                    sid,
                    src,
                    spec.key,
                    serde_json::to_string(spec)?,
                    i64::from(fresh_session)
                ],
            )?;
            Ok(())
        })
    };

    let make_spec = |key: &str,
                     workspace: TaskWorkspace,
                     reuse_paths: Vec<&str>,
                     reuse_attempt: Option<&str>| TaskSpec {
        key: key.into(),
        title: format!("任务-{key}"),
        delivery: format!("交付 {key}"),
        depends_on: Vec::new(),
        paths: Vec::new(),
        reuse_paths: reuse_paths.into_iter().map(str::to_owned).collect(),
        reuse_attempt: reuse_attempt.map(str::to_owned),
        fork_from: None,
        skills: Vec::new(),
        workspace,
    };

    // 1. Direct and Readonly tasks with non-empty reuse_paths fail before running agent or taking snapshots.
    for (sid, ws) in [
        ("s_direct_rp", TaskWorkspace::Direct),
        ("s_ro_rp", TaskWorkspace::Readonly),
    ] {
        let tid = format!("t_{sid}");
        seed_task(
            sid,
            &tid,
            None,
            false,
            &make_spec("k1", ws, vec!["a.txt"], Some("prev-att")),
        )?;
        schedule(&st, &root, sid)?;
        st.drain(sid);
        st.read(|db| {
            let t = one(db, "SELECT state,error FROM tasks WHERE id=?", [&tid])?;
            assert_eq!(t["state"], "failed", "{sid}");
            assert!(
                field(&t, "error")?.contains("仅隔离工作区任务支持 reusePaths"),
                "{sid}: {}",
                t["error"]
            );
            let snap_count: i64 = db.query_row(
                "SELECT count(*) FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')='direct_snapshot'",
                [sid],
                |r| r.get(0),
            )?;
            assert_eq!(snap_count, 0, "{sid}");
            Ok(())
        })?;
    }

    // 2. Direct and Readonly tasks with unresolvable reuse_attempt (and no handoff_from_pc) fail without silent fallback.
    for (sid, ws) in [
        ("s_direct_ra", TaskWorkspace::Direct),
        ("s_ro_ra", TaskWorkspace::Readonly),
    ] {
        let tid = format!("t_{sid}");
        seed_task(
            sid,
            &tid,
            None,
            false,
            &make_spec("k2", ws, vec![], Some("missing-attempt")),
        )?;
        schedule(&st, &root, sid)?;
        st.drain(sid);
        st.read(|db| {
            let t = one(db, "SELECT state,error FROM tasks WHERE id=?", [&tid])?;
            assert_eq!(t["state"], "failed", "{sid}");
            assert!(
                field(&t, "error")?.contains("原任务没有可复用的本地会话"),
                "{sid}: {}",
                t["error"]
            );
            let snap_count: i64 = db.query_row(
                "SELECT count(*) FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')='direct_snapshot'",
                [sid],
                |r| r.get(0),
            )?;
            assert_eq!(snap_count, 0, "{sid}");
            Ok(())
        })?;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 3. Handed-off session allows missing local task_runs for reuse_attempt, but still rejects non-empty reuse_paths.
    seed_task(
        "s_handoff_bad_rp",
        "t_handoff_bad_rp",
        Some("pc-origin"),
        false,
        &make_spec("k3", TaskWorkspace::Direct, vec!["a.txt"], Some("remote-att")),
    )?;
    schedule(&st, &root, "s_handoff_bad_rp")?;
    st.drain("s_handoff_bad_rp");
    st.read(|db| {
        let t = one(db, "SELECT state,error FROM tasks WHERE id='t_handoff_bad_rp'", [])?;
        assert_eq!(t["state"], "failed");
        assert!(field(&t, "error")?.contains("仅隔离工作区任务支持 reusePaths"));
        Ok(())
    })?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    seed_task(
        "s_handoff_ok",
        "t_handoff_ok",
        Some("pc-origin"),
        false,
        &make_spec("k4", TaskWorkspace::Direct, vec![], Some("remote-att")),
    )?;
    schedule(&st, &root, "s_handoff_ok")?;
    st.drain("s_handoff_ok");
    st.read(|db| {
        assert_eq!(session(db, "s_handoff_ok")?["state"], "completed");
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='t_handoff_ok'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })?;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 4. Direct task with fresh_session=1 and a valid local task_runs row for reuse_attempt still succeeds.
    seed_task(
        "s_fresh_valid",
        "t_fresh_valid",
        None,
        true,
        &make_spec("k5", TaskWorkspace::Direct, vec![], Some("local-prev")),
    )?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled,current_attempt)
             VALUES('t_old_local','s_fresh_valid','old','{}',0,'superseded',0,'local-prev')",
            [],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('local-prev','t_old_local','th-local','','[]','codex')",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_fresh_valid")?;
    st.drain("s_fresh_valid");
    st.read(|db| {
        assert_eq!(session(db, "s_fresh_valid")?["state"], "completed");
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='t_fresh_valid'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn cross_task_hot_fork_supports_readonly_upstream_and_coordinator_for_codex_and_antigravity()
-> Result<()> {
    use std::sync::Mutex;

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    // Create an extra commit not in base to verify readonly upstream does not leak source_artifact.
    fs::write(repo.join("poison_readonly.txt"), "must-not-inherit\n")?;
    git(&repo, &["add", "poison_readonly.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "poison commit",
        ],
    )?;
    let poison_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["reset", "--hard", &base])?;

    let observed = Arc::new(Mutex::new(Vec::<(String, String, String)>::new()));
    {
        let observed = Arc::clone(&observed);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                let key = field(&spec, "key")?.to_owned();
                let (mode_kind, parent_thread) = match session {
                    process::AgentSession::Fork { thread, .. } => ("fork", thread.to_owned()),
                    process::AgentSession::New => ("new", String::new()),
                    process::AgentSession::Resume { thread, .. } => ("resume", thread.to_owned()),
                    process::AgentSession::Ephemeral => ("ephemeral", String::new()),
                };
                observed
                    .lock()
                    .unwrap()
                    .push((key.clone(), mode_kind.to_owned(), parent_thread.clone()));
                match key.as_str() {
                    "impl_from_ro" => {
                        ensure!(mode_kind == "fork" && parent_thread == "th-ro-audit");
                        ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                        ensure!(inv.prompt.contains("上游任务 audit（只读排查）"));
                        ensure!(!inv.prompt.contains("继续在原工作区完成本轮任务"));
                        ensure!(
                            !inv.dir.join("poison_readonly.txt").exists(),
                            "must not inherit source_artifact from readonly upstream"
                        );
                        emit(json!({"kind": "thread", "thread": "th-impl-from-ro-forked"}));
                        fs::write(inv.dir.join("impl_from_ro.txt"), "ok\n")?;
                        Ok("完成基于只读上游热派生实现\n---COMMIT---\n完成基于只读上游热派生实现".into())
                    }
                    "impl_from_coord" => {
                        ensure!(mode_kind == "fork" && parent_thread == "th-coord-codex");
                        ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                        ensure!(inv.prompt.contains("协调员会话"));
                        emit(json!({"kind": "thread", "thread": "th-impl-from-coord-forked"}));
                        fs::write(inv.dir.join("impl_from_coord.txt"), "ok\n")?;
                        Ok("完成基于协调员热派生实现\n---COMMIT---\n完成基于协调员热派生实现".into())
                    }
                    "agy_child" => {
                        ensure!(mode_kind == "fork" && parent_thread == "th-agy-audit");
                        ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                        ensure!(inv.prompt.contains("上游任务 agy_audit"));
                        emit(json!({"kind": "thread", "thread": "th-agy-child-forked"}));
                        Ok("Antigravity 热派生只读核验完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        // Session 1 (Codex): readonly upstream `audit` -> worktree `impl_from_ro` + `impl_from_coord`.
        seed_workspace_session(db, &root, &base, "s_xfork", &[])?;
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_xfork' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let audit_spec = json!({
            "key": "audit",
            "title": "只读排查",
            "delivery": "只读排查",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        let impl_ro_spec = json!({
            "key": "impl_from_ro",
            "title": "只读上游热派生实现",
            "delivery": "基于调研结果实现",
            "dependsOn": ["audit"],
            "paths": ["impl_from_ro.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "forkFrom": "audit",
            "workspace": "worktree"
        });
        let impl_coord_spec = json!({
            "key": "impl_from_coord",
            "title": "协调员热派生实现",
            "delivery": "基于协调员分析实现",
            "dependsOn": [],
            "paths": ["impl_from_coord.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "forkFrom": "coordinator",
            "workspace": "worktree"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_xfork-audit','s_xfork',?1,'audit',?2,0,'artifact_ready',1,'att-audit',?3)",
            params![src, audit_spec.to_string(), root],
        )?;
        // Intentionally populate expected_head on readonly task_runs to ensure it is NOT inherited.
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,usage,provider)
             VALUES('att-audit','s_xfork-audit','th-ro-audit','','[]',?1,'{\"input\":100,\"cached\":20,\"output\":30}','codex')",
            [&poison_sha],
        )?;
        log(
            db,
            "s_xfork",
            Some("s_xfork-audit"),
            Some("att-audit"),
            &json!({"kind": "turn_status", "thread": "th-ro-audit", "status": "completed", "turnId": "turn-ro-1"}),
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_xfork-impl-ro','s_xfork',?1,'impl_from_ro',?2,1,'waiting',1),
                   ('s_xfork-impl-coord','s_xfork',?1,'impl_from_coord',?3,2,'waiting',1)",
            params![src, impl_ro_spec.to_string(), impl_coord_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_xfork','codex',NULL,'th-coord-codex',7,1,'{}',1)",
            [],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('s_xfork','codex','th-coord-codex','{\"used\":12000,\"size\":100000}')",
            [],
        )?;
        log(
            db,
            "s_xfork",
            None,
            Some("coord-tok"),
            &json!({"kind": "turn_status", "thread": "th-coord-codex", "status": "completed", "turnId": "turn-coord-1"}),
        )?;
        log(
            db,
            "s_xfork",
            None,
            Some("coord-tok"),
            &json!({"kind": "coordinator_call", "provider": "codex", "thread": "th-coord-codex", "turnId": "turn-coord-1", "threadTotal": {"input": 500, "cached": 100, "output": 80}}),
        )?;

        // Session 2 (Antigravity): readonly upstream with messageId -> readonly child fork.
        let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,lead_config,worker_config,skip_module_verification,skip_full_verification)
             VALUES('s_agy_xfork',?,'Agy热派生','main',?,'running',?3,?3,1,1)",
            params![root, base, agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_agy_xfork','user','agy fork')",
            [],
        )?;
        let agy_src = db.last_insert_rowid();
        let agy_audit_spec = json!({
            "key": "agy_audit",
            "title": "Agy调研",
            "delivery": "调研",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        let agy_child_spec = json!({
            "key": "agy_child",
            "title": "Agy核验",
            "delivery": "基于调研核验",
            "dependsOn": ["agy_audit"],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "forkFrom": "agy_audit",
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_agy_xfork-audit','s_agy_xfork',?1,'agy_audit',?2,0,'artifact_ready',1,'att-agy-audit',?3),
                   ('s_agy_xfork-child','s_agy_xfork',?1,'agy_child',?4,1,'waiting',1,NULL,NULL)",
            params![
                agy_src,
                agy_audit_spec.to_string(),
                root,
                agy_child_spec.to_string()
            ],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-agy-audit','s_agy_xfork-audit','th-agy-audit','','[]','antigravity')",
            [],
        )?;
        log(
            db,
            "s_agy_xfork",
            Some("s_agy_xfork-audit"),
            Some("att-agy-audit"),
            &json!({"kind": "turn_status", "thread": "th-agy-audit", "status": "completed", "messageId": "msg-agy-1"}),
        )?;
        Ok(())
    })?;

    for sid in ["s_xfork", "s_agy_xfork"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(observed.lock().unwrap().len(), 3);
    st.read(|db| {
        for (sid, tid, expected_source_kind, expected_from) in [
            ("s_xfork", "s_xfork-impl-ro", "task", "audit"),
            ("s_xfork", "s_xfork-impl-coord", "coordinator", "coordinator"),
            ("s_agy_xfork", "s_agy_xfork-child", "task", "agy_audit"),
        ] {
            let task = one(db, "SELECT state, current_attempt FROM tasks WHERE id=?", [tid])?;
            assert_eq!(task["state"], "artifact_ready", "{tid}: {task}");
            let attempt = field(&task, "current_attempt")?;
            let fork_ev: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement=?1 AND task=?2 AND attempt=?3
                   AND json_extract(event,'$.kind')='cross_task_fork'
                 ORDER BY id DESC LIMIT 1",
                params![sid, tid, attempt],
                |r| r.get(0),
            )?;
            assert_eq!(fork_ev["sourceKind"], expected_source_kind);
            assert_eq!(fork_ev["forkFrom"], expected_from);
        }
        // Coordinator thread remains valid and untouched.
        let coord = coordinator::storage::load(db, "s_xfork")?.context("missing coord thread")?;
        assert!(coord.valid);
        assert_eq!(coord.thread, "th-coord-codex");
        Ok(())
    })
}

#[test]
fn cross_task_hot_fork_degrades_gracefully_to_new_with_timeline_event_without_blocking()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let runtime_fb_calls = Arc::new(AtomicUsize::new(0));
    {
        let runtime_fb_calls = Arc::clone(&runtime_fb_calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                let key = field(&spec, "key")?;
                if key == "rt_fail" {
                    let round = runtime_fb_calls.fetch_add(1, Ordering::SeqCst);
                    if round == 0 {
                        ensure!(matches!(session, process::AgentSession::Fork { .. }));
                        ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                        bail!("Antigravity ACP 不支持 session/fork");
                    }
                    ensure!(matches!(session, process::AgentSession::New));
                    ensure!(
                        !inv.prompt.contains("【跨任务上下文切换】"),
                        "fallback fresh turn must not include cross-task fork header"
                    );
                    emit(json!({"kind": "thread", "thread": "th-rt-fail-recovered"}));
                    return Ok("运行时降级新会话完成".into());
                }
                ensure!(
                    matches!(session, process::AgentSession::New),
                    "key {key} should have degraded to New before invocation"
                );
                ensure!(
                    !inv.prompt.contains("【跨任务上下文切换】"),
                    "degraded key {key} must not include cross-task fork header"
                );
                emit(json!({"kind": "thread", "thread": format!("th-new-{key}")}));
                Ok(format!("降级完成:{key}"))
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    st.write(&root, |db| {
        // 1. Provider mismatch (coordinator is codex, worker is antigravity) + missing messageId on agy upstream.
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,lead_config,worker_config,skip_module_verification,skip_full_verification)
             VALUES('s_fb_agy',?,'降级测试Agy','main',?,'running',?3,?3,1,1)",
            params![root, base, agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_fb_agy','user','fallback')",
            [],
        )?;
        let src_agy = db.last_insert_rowid();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_fb_agy','codex',NULL,'th-codex-coord',7,1,'{}',1)",
            [],
        )?;
        let make_ro = |key: &str, deps: Vec<&str>, fork_from: Option<&str>| {
            json!({
                "key": key,
                "title": key,
                "delivery": key,
                "dependsOn": deps,
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "forkFrom": fork_from,
                "workspace": "readonly"
            })
            .to_string()
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('fb-up-no-msg','s_fb_agy',?1,'up_no_msg',?2,0,'artifact_ready',1,'att-up-no-msg',?3),
                   ('fb-up-ok','s_fb_agy',?1,'up_ok',?4,1,'artifact_ready',1,'att-up-ok',?3),
                   ('fb-mismatch','s_fb_agy',?1,'coord_mismatch',?5,2,'waiting',1,NULL,NULL),
                   ('fb-no-turn','s_fb_agy',?1,'missing_msg_id',?6,3,'waiting',1,NULL,NULL),
                   ('fb-rt','s_fb_agy',?1,'rt_fail',?7,4,'waiting',1,NULL,NULL)",
            params![
                src_agy,
                make_ro("up_no_msg", vec![], None),
                root,
                make_ro("up_ok", vec![], None),
                make_ro("coord_mismatch", vec![], Some("coordinator")),
                make_ro("missing_msg_id", vec!["up_no_msg"], Some("up_no_msg")),
                make_ro("rt_fail", vec!["up_ok"], Some("up_ok")),
            ],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-up-no-msg','fb-up-no-msg','th-agy-no-msg','','[]','antigravity'),
                   ('att-up-ok','fb-up-ok','th-agy-ok','','[]','antigravity')",
            [],
        )?;
        log(
            db,
            "s_fb_agy",
            Some("fb-up-ok"),
            Some("att-up-ok"),
            &json!({"kind": "turn_status", "thread": "th-agy-ok", "status": "completed", "messageId": "msg-ok-1"}),
        )?;

        // 2. Invalid coordinator thread (valid = 0) on Codex session.
        seed_workspace_session(db, &root, &base, "s_fb_codex", &[])?;
        let src_codex: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fb_codex' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_fb_codex','codex',NULL,'th-invalid',7,1,'{}',0)",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('fb-invalid-coord','s_fb_codex',?1,'invalid_coord',?2,0,'waiting',1)",
            params![src_codex, make_ro("invalid_coord", vec![], Some("coordinator"))],
        )?;
        Ok(())
    })?;

    for sid in ["s_fb_agy", "s_fb_codex"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(runtime_fb_calls.load(Ordering::SeqCst), 2);
    st.read(|db| {
        for (sid, tid, expected_reason) in [
            ("s_fb_agy", "fb-mismatch", "provider_mismatch"),
            ("s_fb_agy", "fb-no-turn", "missing_fork_turn"),
            ("s_fb_agy", "fb-rt", "fork_runtime_failed"),
            ("s_fb_codex", "fb-invalid-coord", "coordinator_thread_invalid"),
        ] {
            let task = one(db, "SELECT state, current_attempt FROM tasks WHERE id=?", [tid])?;
            assert_eq!(task["state"], "artifact_ready", "{tid}: {task}");
            let attempt = field(&task, "current_attempt")?;
            let fb: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement=?1 AND task=?2 AND attempt=?3
                   AND json_extract(event,'$.kind')='cross_task_fork_fallback'
                 ORDER BY id DESC LIMIT 1",
                params![sid, tid, attempt],
                |r| r.get(0),
            )?;
            assert_eq!(fb["reason"], expected_reason, "{tid}: {fb}");
        }
        assert_eq!(session(db, "s_fb_agy")?["state"], "completed");
        assert_eq!(session(db, "s_fb_codex")?["state"], "completed");
        Ok(())
    })
}

#[test]
fn worker_resume_skips_redecoding_source_images_uses_slim_anchor_and_delivers_new_input_attachments()
-> Result<()> {
    use image::{ImageFormat, Rgb, RgbImage};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let make_png = |r: u8, g: u8, b: u8| -> Vec<u8> {
        let img = RgbImage::from_pixel(12, 12, Rgb([r, g, b]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).expect("encode png");
        out.into_inner()
    };
    let local_orig_png = tmp.path().join("orig_local.png");
    fs::write(&local_orig_png, make_png(10, 20, 30))?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let src_msg_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let corr_msg_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let new_png_bytes = make_png(200, 100, 50);
    let expected_new_png = new_png_bytes.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let src_msg_slot = Arc::clone(&src_msg_slot);
        let corr_msg_slot = Arc::clone(&corr_msg_slot);
        let local_orig_for_mock = local_orig_png.clone();
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                ensure!(tail["key"] == "slim");

                match round {
                    0 => {
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(
                            inv.images.len() == 2,
                            "round 0 Fresh must deliver both repo-file and local source images, got {:?}",
                            inv.images
                        );
                        ensure!(inv.prompt.contains("派工来源 "));
                        ensure!(inv.prompt.contains("INITIAL_SOURCE_PROMPT_TEXT"));
                        ensure!(inv.prompt.contains("INITIAL_FULL_DELIVERY_SPEC"));

                        // Poison/delete round-0 source image storage after round 0 receives them:
                        // subsequent Resume turns must never re-read or re-decode them.
                        let src_mid = *src_msg_slot.get().expect("src msg id");
                        fs::remove_file(&local_orig_for_mock)?;
                        st_ref.write_silent(|db| {
                            db.execute(
                                "UPDATE message_files SET content='!!!not_valid_base64!!!' WHERE message=?",
                                [src_mid],
                            )?;
                            board::create_post(
                                db,
                                &board::BoardPostInput {
                                    requirement: "s_slim".into(),
                                    rev: Some(0),
                                    author_kind: board::BoardAuthorKind::Coordinator,
                                    author_task_id: None,
                                    author_key: "coordinator".into(),
                                    author_attempt: None,
                                    kind: board::BoardPostKind::Decision,
                                    body: "WAKE_BOARD_DECISION_FOR_ROUND_1".into(),
                                    mentions: vec!["slim".into()],
                                    reply_to: None,
                                    supersedes: None,
                                    pinned: false,
                                },
                                &st_ref.board_limits(),
                            )?;
                            Ok(())
                        })?;

                        emit(json!({"kind": "thread", "thread": "th-slim-warm"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("首轮完成，等待公告板续跑".into())
                    }
                    1 => {
                        ensure!(
                            matches!(session, process::AgentSession::Resume { thread: "th-slim-warm", .. }),
                            "round 1 must resume warm thread"
                        );
                        ensure!(
                            inv.images.is_empty(),
                            "round 1 board-wake Resume must not resend source images: {:?}",
                            inv.images
                        );
                        ensure!(inv.prompt.contains("WAKE_BOARD_DECISION_FOR_ROUND_1"));
                        ensure!(inv.prompt.contains("续跑任务锚点"));
                        ensure!(!inv.prompt.contains("派工来源 "));
                        ensure!(!inv.prompt.contains("本轮新增输入 "));
                        ensure!(!inv.prompt.contains("INITIAL_SOURCE_PROMPT_TEXT"));
                        ensure!(!inv.prompt.contains("INITIAL_FULL_DELIVERY_SPEC"));
                        ensure!(tail.get("delivery").is_none());

                        // Queue a new correction input with both a new repo-file PNG and a new text attachment.
                        let corr_mid = st_ref.write_silent(|db| -> Result<i64> {
                            db.execute(
                                "INSERT INTO messages(requirement,role,content,task_instruction,target_task_id,delivery_status,correction)
                                 VALUES('s_slim','user','补充修正截图与说明','按新附件调整','s_slim-slim','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
                                [],
                            )?;
                            let mid = db.last_insert_rowid();
                            let img_att = save_message_file(
                                db,
                                mid,
                                "delta.png",
                                "image/png",
                                &STANDARD.encode(&expected_new_png),
                                expected_new_png.len() as i64,
                            )?;
                            let txt_att = save_message_file(
                                db,
                                mid,
                                "delta_note.txt",
                                "text/plain",
                                "DELTA_ATTACHMENT_FILE_CONTENT",
                                29,
                            )?;
                            db.execute(
                                "UPDATE messages SET attachments=?1 WHERE id=?2",
                                params![json!([img_att, txt_att]).to_string(), mid],
                            )?;
                            Ok(mid)
                        })?;
                        let _ = corr_msg_slot.set(corr_mid);

                        emit(json!({"kind": "turn_received"}));
                        Ok("次轮完成公告板处理，等待新补充修正".into())
                    }
                    2 => {
                        ensure!(
                            matches!(session, process::AgentSession::Resume { thread: "th-slim-warm", .. }),
                            "round 2 must resume warm thread"
                        );
                        ensure!(
                            inv.images.len() == 1,
                            "round 2 Resume must deliver only the new taskInputs image, got {:?}",
                            inv.images
                        );
                        ensure!(fs::read(&inv.images[0])? == expected_new_png);
                        ensure!(inv.prompt.contains("本轮新增输入 "));
                        ensure!(inv.prompt.contains("补充修正截图与说明"));
                        ensure!(inv.prompt.contains("续跑任务锚点"));
                        ensure!(!inv.prompt.contains("派工来源 "));
                        ensure!(!inv.prompt.contains("INITIAL_SOURCE_PROMPT_TEXT"));
                        ensure!(!inv.prompt.contains("INITIAL_FULL_DELIVERY_SPEC"));

                        let delta_line = inv
                            .prompt
                            .lines()
                            .find_map(|line| line.strip_prefix("本轮新增输入 "))
                            .context("missing 本轮新增输入 line")?;
                        let delta: Value = serde_json::from_str(delta_line)?;
                        let corr_mid = *corr_msg_slot.get().expect("corr mid");
                        ensure!(delta["correctionIds"] == json!([corr_mid]));
                        let att_list = delta["attachments"]
                            .as_array()
                            .context("missing delta attachments")?;
                        ensure!(att_list.len() == 2);
                        ensure!(att_list.iter().all(|a| a["sourceMessageId"] == corr_mid));
                        let txt_path = att_list
                            .iter()
                            .find(|a| a["name"] == "delta_note.txt")
                            .and_then(|a| a["path"].as_str())
                            .context("missing delta_note.txt path")?;
                        ensure!(fs::read_to_string(txt_path)? == "DELTA_ATTACHMENT_FILE_CONTENT");

                        emit(json!({"kind": "turn_received"}));
                        Ok(format!(
                            "增量续跑全部完成\n---CORRECTIONS---\n[{{\"id\":{corr_mid},\"status\":\"applied\",\"summary\":\"已按新增图片和说明处理\"}}]"
                        ))
                    }
                    other => bail!("unexpected round {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    let orig_png_bytes = make_png(1, 2, 3);
    let src_mid = st.write(&root, |db| -> Result<i64> {
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
             VALUES('s_slim',?1,'续跑多模态瘦身','main',?2,'running',1,1)",
            params![root, base],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('s_slim','user','INITIAL_SOURCE_PROMPT_TEXT 初始含图需求')",
            [],
        )?;
        let mid = db.last_insert_rowid();
        let repo_img = save_message_file(
            db,
            mid,
            "orig_repo.png",
            "image/png",
            &STANDARD.encode(&orig_png_bytes),
            orig_png_bytes.len() as i64,
        )?;
        let local_img = json!({
            "path": local_orig_png,
            "name": "orig_local.png"
        });
        db.execute(
            "UPDATE messages SET attachments=?1 WHERE id=?2",
            params![json!([repo_img, local_img]).to_string(), mid],
        )?;
        let spec = TaskSpec {
            key: "slim".into(),
            title: "续跑瘦身核验".into(),
            delivery: "INITIAL_FULL_DELIVERY_SPEC 完整首轮交付说明".into(),
            depends_on: Vec::new(),
            paths: vec!["src/only_in_full_spec.rs".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Readonly,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_slim-slim','s_slim',?1,'slim',?2,0,'waiting')",
            params![mid, serde_json::to_string(&spec)?],
        )?;
        Ok(mid)
    })?;
    let _ = src_msg_slot.set(src_mid);

    schedule(&st, &root, "s_slim")?;
    assert!(st.drain_timeout("s_slim", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    st.read(|db| {
        let task = one(db, "SELECT state, error FROM tasks WHERE id='s_slim-slim'", [])?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        assert_eq!(session(db, "s_slim")?["state"], "completed");
        Ok(())
    })
}

#[test]
fn antigravity_coordinator_structured_turn_anchor_enables_worker_fork_from_coordinator()
-> Result<()> {
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let coord_thread = "283efe9a-38da-4fa6-91df-caf472044b13";
    let schema = r#"{"type":"object","required":["intent","message"],"properties":{"intent":{"type":"string","enum":["execute"]},"message":{"type":"string"}},"additionalProperties":false}"#;

    let observed_fork = Arc::new(std::sync::Mutex::new(None::<String>));
    {
        let observed_fork = Arc::clone(&observed_fork);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let process::AgentSession::Fork { thread, .. } = session else {
                    bail!("expected worker to fork from Antigravity coordinator");
                };
                ensure!(thread == coord_thread, "unexpected fork thread {thread}");
                ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                ensure!(inv.prompt.contains("协调员会话"));
                *observed_fork.lock().unwrap() = Some(thread.to_owned());
                emit(json!({"kind": "thread", "thread": "57aa4bf8-c7c5-453d-8017-8b504ba87113"}));
                Ok("Antigravity 协调员热派生核验完成".into())
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let agy_cfg_struct = crate::AgentConfig {
        provider: "antigravity".into(),
        model: None,
        effort: None,
    };
    let agy_cfg = serde_json::to_string(&agy_cfg_struct)?;
    st.write(&root, |db| {
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,lead_config,worker_config,skip_module_verification,skip_full_verification)
             VALUES('s_agy_coord_fork',?,'Agy协调员热派生','main',?,'running',?3,?3,1,1)",
            params![root, base, agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_agy_coord_fork','user','从协调员热派生')",
            [],
        )?;
        Ok(())
    })?;

    // Run a real Antigravity ACP structured turn (including Schema correction retry) and persist
    // its emitted events through log_agent_event into timeline, mirroring coordinator::Analysis::ask.
    let script = r#"
        const assert = require('node:assert/strict');
        const sid = process.argv[1];
        const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
        let promptCount = 0;
        require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
            const { id, method, params } = JSON.parse(line);
            if (method === 'initialize') {
                return send({
                    id,
                    result: {
                        protocolVersion: 1,
                        agentCapabilities: { sessionCapabilities: { close: {}, resume: {} } },
                    },
                });
            }
            if (method === 'session/new') {
                return send({ id, result: { sessionId: sid } });
            }
            if (method === 'session/prompt') {
                assert.equal(params.sessionId, sid);
                promptCount += 1;
                if (promptCount === 1) {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: sid,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                messageId: 'msg-coord-invalid-1',
                                content: { type: 'text', text: '{"intent":"bad"}' },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                assert.equal(promptCount, 2);
                send({
                    method: 'session/update',
                    params: {
                        sessionId: sid,
                        update: {
                            sessionUpdate: 'agent_message_chunk',
                            messageId: 'msg-coord-fixed-2',
                            content: { type: 'text', text: '{"intent":"execute","message":"已派工"}' },
                        },
                    },
                });
                return send({ id, result: { stopReason: 'end_turn' } });
            }
            if (method === 'session/close') {
                return send({ id, result: {} });
            }
            assert.fail(`unexpected method ${method}`);
        });
    "#;
    let mut cmd = std::process::Command::new("node");
    cmd.args(["-e", script, coord_thread]);
    let server = process::antigravity::Config::from_command(Path::new(&root), cmd);
    let mut emitted_events = Vec::new();
    let (reply, _) = process::runtime()?.block_on(st.acp_servers.execute(
        server,
        process::Invocation {
            dir: Path::new(&root),
            system_prompt: None,
            prompt: "规划并派发任务",
            schema: Some(schema),
            images: &[],
        },
        &process::RoleConfig {
            cli: process::Cli::Antigravity,
            model: None,
            effort: None,
        },
        process::AgentSession::New,
        process::CodexPolicy::Coordinator,
        None,
        None,
        None,
        &Cancellation::default(),
        None,
        None,
        |ev| emitted_events.push(ev),
    ));
    assert_eq!(
        serde_json::from_str::<Value>(&reply?)?,
        json!({"intent": "execute", "message": "已派工"})
    );
    assert!(
        emitted_events.iter().any(|ev| {
            ev["kind"] == "turn_status"
                && ev["thread"] == coord_thread
                && ev["messageId"] == "msg-coord-fixed-2"
                && ev["status"] == "completed"
        }),
        "structured Antigravity coordinator turn must emit turn_status(messageId): {emitted_events:?}"
    );
    for ev in &emitted_events {
        crate::repo::log_agent_event(&st, &root, "s_agy_coord_fork", "coord-tok", ev)?;
    }

    st.write(&root, |db| {
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_agy_coord_fork' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_agy_coord_fork','antigravity',NULL,?1,7,?2,'{}',1)",
            params![coord_thread, src],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('s_agy_coord_fork','antigravity',?1,'{\"used\":8000,\"size\":100000}')",
            [coord_thread],
        )?;

        // Verify fork resolution produces Fork with the final corrected messageId, never missing_fork_turn.
        match resolve_cross_task_fork(
            db,
            "s_agy_coord_fork",
            "coordinator",
            &agy_cfg_struct,
            process::Cli::Antigravity,
        )? {
            CrossTaskForkResolution::Fork { run, origin } => {
                assert_eq!(run["thread"], coord_thread);
                assert_eq!(run["last_turn"], "msg-coord-fixed-2");
                assert_eq!(origin.source_kind, "coordinator");
                assert_eq!(origin.from, "coordinator");
            }
            CrossTaskForkResolution::Fallback(fb) => {
                bail!("unexpected cross_task_fork_fallback: {}", fb.reason);
            }
        }

        let worker_spec = json!({
            "key": "agy_from_coord",
            "title": "Agy协调员热派生任务",
            "delivery": "复用协调员热上下文完成核验",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "forkFrom": "coordinator",
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_agy_coord_fork-worker','s_agy_coord_fork',?1,'agy_from_coord',?2,0,'waiting',1)",
            params![src, worker_spec.to_string()],
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_agy_coord_fork")?;
    assert!(st.drain_timeout("s_agy_coord_fork", std::time::Duration::from_secs(20)));
    assert_eq!(observed_fork.lock().unwrap().as_deref(), Some(coord_thread));

    st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_agy_coord_fork-worker'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let attempt = field(&task, "current_attempt")?;
        let fork_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_agy_coord_fork' AND task='s_agy_coord_fork-worker' AND attempt=?1
               AND json_extract(event,'$.kind')='cross_task_fork'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(fork_ev["sourceKind"], "coordinator");
        assert_eq!(fork_ev["forkFrom"], "coordinator");
        assert_eq!(fork_ev["provider"], "antigravity");
        assert_eq!(fork_ev["parentThread"], coord_thread);
        assert_eq!(fork_ev["messageId"], "msg-coord-fixed-2");

        let fallback_count: i64 = db.query_row(
            "SELECT COUNT(*) FROM timeline
             WHERE requirement='s_agy_coord_fork' AND task='s_agy_coord_fork-worker'
               AND json_extract(event,'$.kind')='cross_task_fork_fallback'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(fallback_count, 0);
        Ok(())
    })
}

#[test]
fn worktree_resume_preserves_prior_files_on_noop_and_cumulative_edits_excluding_upstream_deps()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("tracked.txt"), "base-line\n")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(&repo, &["commit", "-m", "seed tracked"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let work_rounds = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let work_rounds = Arc::clone(&work_rounds);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                match field(&tail, "key")? {
                    "dep" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("dep_only.txt"), "dep\n")?;
                        emit(json!({"kind": "thread", "thread": "th-wt-dep"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-wt-dep",
                            "turnId": "turn-dep",
                            "status": "completed"
                        }));
                        Ok("完成上游依赖\n---COMMIT---\n新增上游依赖文件".into())
                    }
                    "work" => {
                        let round = work_rounds.fetch_add(1, Ordering::SeqCst);
                        ensure!(inv.dir.join("dep_only.txt").is_file());
                        let st_ref = state_slot
                            .get()
                            .and_then(std::sync::Weak::upgrade)
                            .context("missing test state")?;
                        match round {
                            0 => {
                                ensure!(matches!(session, process::AgentSession::New));
                                fs::write(inv.dir.join("first.txt"), "v1\n")?;
                                fs::write(inv.dir.join("tracked.txt"), "base-line\nround0\n")?;
                                emit(json!({"kind": "thread", "thread": "th-wt-work"}));
                                emit(json!({"kind": "turn_received"}));
                                emit(json!({
                                    "kind": "turn_status",
                                    "thread": "th-wt-work",
                                    "turnId": "turn-work-0",
                                    "status": "completed"
                                }));
                                Ok("首轮修改完成\n---COMMIT---\n新增首轮工作区改动".into())
                            }
                            1 => {
                                ensure!(matches!(
                                    session,
                                    process::AgentSession::Resume {
                                        thread: "th-wt-work",
                                        ..
                                    }
                                ));
                                // Startup sync must already expose prior task files (excluding dep_only.txt).
                                st_ref.read(|db| -> Result<()> {
                                    let att: String = db.query_row(
                                        "SELECT current_attempt FROM tasks WHERE id='s_wt_res-work'",
                                        [],
                                        |r| r.get(0),
                                    )?;
                                    let latest: Value = db.query_row(
                                        "SELECT event FROM timeline
                                         WHERE requirement='s_wt_res' AND task='s_wt_res-work' AND attempt=?
                                           AND json_extract(event,'$.kind')='files'
                                         ORDER BY id DESC LIMIT 1",
                                        [att],
                                        |r| r.get(0),
                                    )?;
                                    ensure!(latest["replace"] == true, "missing replace: {latest}");
                                    ensure!(
                                        latest["files"]
                                            == json!([
                                                {"path": "first.txt", "kind": "add"},
                                                {"path": "tracked.txt", "kind": "update"},
                                            ]),
                                        "unexpected startup files: {latest}"
                                    );
                                    Ok(())
                                })?;
                                // No new edits (start_head == sha).
                                emit(json!({"kind": "turn_received"}));
                                emit(json!({
                                    "kind": "turn_status",
                                    "thread": "th-wt-work",
                                    "turnId": "turn-work-1",
                                    "status": "completed"
                                }));
                                Ok("本轮核验确认无需新增改动".into())
                            }
                            2 => {
                                ensure!(matches!(
                                    session,
                                    process::AgentSession::Resume {
                                        thread: "th-wt-work",
                                        ..
                                    }
                                ));
                                fs::write(inv.dir.join("second.txt"), "v2\n")?;
                                emit(json!({"kind": "turn_received"}));
                                emit(json!({
                                    "kind": "turn_status",
                                    "thread": "th-wt-work",
                                    "turnId": "turn-work-2",
                                    "status": "completed"
                                }));
                                Ok("补充次轮文件\n---COMMIT---\n新增次轮工作区文件".into())
                            }
                            other => bail!("unexpected work round {other}"),
                        }
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_wt_res",
            &[
                ("dep", TaskWorkspace::Worktree, &[], &[]),
                ("work", TaskWorkspace::Worktree, &["dep"], &[]),
            ],
        )
    })?;

    // Round 0: initial worktree run.
    schedule(&st, &root, "s_wt_res")?;
    assert!(st.drain_timeout("s_wt_res", std::time::Duration::from_secs(20)));
    let (att0, sha0) = st.read(|db| -> Result<(String, String)> {
        let task = one(
            db,
            "SELECT state, current_attempt, artifact FROM tasks WHERE id='s_wt_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let sha = field(&task, "artifact")?.to_owned();
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_res' AND task='s_wt_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(
            ev["files"],
            json!([
                {"path": "first.txt", "kind": "add"},
                {"path": "tracked.txt", "kind": "update"},
            ])
        );
        Ok((att, sha))
    })?;

    // Round 1: in-place resume with no new edits (start_head == sha).
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_res'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待依赖', error=NULL WHERE id='s_wt_res-work'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_res")?;
    assert!(st.drain_timeout("s_wt_res", std::time::Duration::from_secs(20)));
    let (att1, sha1) = st.read(|db| -> Result<(String, String)> {
        let task = one(
            db,
            "SELECT state, current_attempt, artifact FROM tasks WHERE id='s_wt_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let sha = field(&task, "artifact")?.to_owned();
        assert_ne!(att, att0);
        assert_eq!(sha, sha0, "no-op resume must keep start_head == sha");
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_res' AND task='s_wt_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(
            ev["files"],
            json!([
                {"path": "first.txt", "kind": "add"},
                {"path": "tracked.txt", "kind": "update"},
            ])
        );
        Ok((att, sha))
    })?;

    // Round 2: in-place resume editing additional file cumulatively, still excluding dep_only.txt.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_res'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待依赖', error=NULL WHERE id='s_wt_res-work'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_res")?;
    assert!(st.drain_timeout("s_wt_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt, artifact FROM tasks WHERE id='s_wt_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att2 = field(&task, "current_attempt")?;
        let sha2 = field(&task, "artifact")?;
        assert_ne!(att2, att1);
        assert_ne!(sha2, sha1);
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_res' AND task='s_wt_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att2],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(
            ev["files"],
            json!([
                {"path": "first.txt", "kind": "add"},
                {"path": "second.txt", "kind": "add"},
                {"path": "tracked.txt", "kind": "update"},
            ])
        );
        Ok(())
    })?;
    assert_eq!(work_rounds.load(Ordering::SeqCst), 3);

    // Verify carry_forward_changed_files replays incremental + replace:true + empty reset semantics.
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../schema.sql"))?;
    db.execute_batch(
        "INSERT INTO projects VALUES('root');
         INSERT INTO sessions(id,root,goal,branch,base,state) VALUES('s','root','','main','base','running');
         INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state) VALUES('t','s','work','{}',0,'running');",
    )?;
    log(
        &db,
        "s",
        Some("t"),
        Some("src-1"),
        &json!({"kind": "files", "files": [{"path": "a.txt", "kind": "add"}, {"path": "b.txt", "kind": "update"}]}),
    )?;
    log(
        &db,
        "s",
        Some("t"),
        Some("src-1"),
        &json!({"kind": "files", "files": [{"path": "b.txt", "kind": "delete"}, {"path": "c.txt", "kind": "add"}]}),
    )?;
    carry_forward_changed_files(&db, "s", "t", "src-1", "t", "dst-1")?;
    assert!(has_attempt_files_event(&db, "s", "t", "dst-1")?);
    let carried: Value = db.query_row(
        "SELECT event FROM timeline WHERE requirement='s' AND task='t' AND attempt='dst-1'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(carried["replace"], true);
    assert_eq!(
        carried["files"],
        json!([
            {"path": "a.txt", "kind": "add"},
            {"path": "b.txt", "kind": "delete"},
            {"path": "c.txt", "kind": "add"},
        ])
    );
    log(
        &db,
        "s",
        Some("t"),
        Some("src-1"),
        &json!({"kind": "files", "files": [], "replace": true}),
    )?;
    carry_forward_changed_files(&db, "s", "t", "src-1", "t", "dst-empty")?;
    assert!(!has_attempt_files_event(&db, "s", "t", "dst-empty")?);
    Ok(())
}

#[test]
fn worktree_reuse_attempt_fork_and_partial_reuse_paths_preserve_expected_files() -> Result<()> {
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "dep" => {
                        fs::write(inv.dir.join("dep.txt"), "dep\n")?;
                        emit(json!({"kind": "thread", "thread": "th-reuse-dep"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-reuse-dep",
                            "turnId": "turn-dep",
                            "status": "completed"
                        }));
                        Ok("完成上游\n---COMMIT---\n新增上游依赖".into())
                    }
                    "old" => {
                        ensure!(inv.dir.join("dep.txt").is_file());
                        fs::write(inv.dir.join("old_a.txt"), "a\n")?;
                        fs::write(inv.dir.join("old_b.txt"), "b\n")?;
                        emit(json!({"kind": "thread", "thread": "th-reuse-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-reuse-old",
                            "turnId": "turn-old-1",
                            "status": "completed"
                        }));
                        Ok("原任务完成\n---COMMIT---\n新增原任务文件".into())
                    }
                    "forked" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-reuse-old",
                                ..
                            }
                        ));
                        ensure!(inv.dir.join("dep.txt").is_file());
                        ensure!(inv.dir.join("old_a.txt").is_file());
                        ensure!(inv.dir.join("old_b.txt").is_file());
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_wt_reuse-forked'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-forked' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true, "missing replace: {ev}");
                            ensure!(
                                ev["files"]
                                    == json!([
                                        {"path": "old_a.txt", "kind": "add"},
                                        {"path": "old_b.txt", "kind": "add"},
                                    ]),
                                "unexpected forked startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        // No new edits in forked turn: prior task's files must remain preserved.
                        emit(json!({"kind": "thread", "thread": "th-reuse-forked"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("复用派生确认无新增改动".into())
                    }
                    "partial" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.dir.join("dep.txt").is_file());
                        ensure!(inv.dir.join("old_a.txt").is_file());
                        ensure!(!inv.dir.join("old_b.txt").exists());
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_wt_reuse-partial'",
                                [],
                                |r| r.get(0),
                            )?;
                            let file_events = rows(
                                db,
                                "SELECT event AS 'event:json' FROM timeline
                                 WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-partial' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id ASC",
                                [att],
                            )?;
                            ensure!(
                                file_events.len() == 1,
                                "partial reusePaths must not blindly carry forward old_b.txt: {file_events:?}"
                            );
                            ensure!(file_events[0]["event"]["replace"] == true);
                            ensure!(
                                file_events[0]["event"]["files"]
                                    == json!([{"path": "old_a.txt", "kind": "add"}]),
                                "unexpected partial startup files: {file_events:?}"
                            );
                            Ok(())
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-reuse-partial"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("部分恢复完成\n---COMMIT---\n恢复指定文件".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_wt_reuse",
            &[
                ("dep", TaskWorkspace::Worktree, &[], &[]),
                ("old", TaskWorkspace::Worktree, &["dep"], &[]),
            ],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_wt_reuse-old'",
            [],
            |r| r.get(0),
        )?)
    })?;

    // 1) Run dep and old tasks.
    schedule(&st, &root, "s_wt_reuse")?;
    assert!(st.drain_timeout("s_wt_reuse", std::time::Duration::from_secs(20)));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_wt_reuse-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    // 2) Add forked task with reuseAttempt (empty reusePaths) while old remains enabled to force Fork.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_reuse'",
            [],
        )?;
        let forked_spec = TaskSpec {
            key: "forked".into(),
            title: "任务-forked".into(),
            delivery: "复用并派生".into(),
            depends_on: vec!["dep".into()],
            paths: Vec::new(),
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Worktree,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_wt_reuse-forked','s_wt_reuse',?1,'forked',?2,2,'waiting')",
            params![source, serde_json::to_string(&forked_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_reuse")?;
    assert!(st.drain_timeout("s_wt_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_wt_reuse-forked'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-forked' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(
            ev["files"],
            json!([
                {"path": "old_a.txt", "kind": "add"},
                {"path": "old_b.txt", "kind": "add"},
            ])
        );
        Ok(())
    })?;

    // 3) Partial reusePaths only restores old_a.txt without blindly carrying forward old_b.txt.
    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0 WHERE id IN ('s_wt_reuse-old','s_wt_reuse-forked')",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_reuse'",
            [],
        )?;
        let partial_spec = TaskSpec {
            key: "partial".into(),
            title: "任务-partial".into(),
            delivery: "部分文件恢复".into(),
            depends_on: vec!["dep".into()],
            paths: Vec::new(),
            reuse_paths: vec!["old_a.txt".into()],
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Worktree,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_wt_reuse-partial','s_wt_reuse',?1,'partial',?2,3,'waiting')",
            params![source, serde_json::to_string(&partial_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_reuse")?;
    assert!(st.drain_timeout("s_wt_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_wt_reuse-partial'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-partial' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(ev["files"], json!([{"path": "old_a.txt", "kind": "add"}]));
        Ok(())
    })?;

    // 4) If check_resume_dir fails during in-place resume, carried-forward files remain on the new attempt.
    let old_dir: String = st.read(|db| {
        Ok(db.query_row(
            "SELECT dir FROM tasks WHERE id='s_wt_reuse-partial'",
            [],
            |r| r.get(0),
        )?)
    })?;
    git(Path::new(&old_dir), &["checkout", "-b", "broken-branch"])?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL,
                 worker_config='{\"provider\":\"antigravity\",\"model\":null,\"effort\":null}'
             WHERE id='s_wt_reuse'",
            [],
        )?;
        db.execute(
            "UPDATE task_runs SET provider='antigravity' WHERE task='s_wt_reuse-partial'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待依赖', error=NULL WHERE id='s_wt_reuse-partial'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_reuse")?;
    assert!(st.drain_timeout("s_wt_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_wt_reuse-partial'",
            [],
        )?;
        assert_eq!(task["state"], "resume_failed", "{task}");
        let att = field(&task, "current_attempt")?;
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-partial' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(ev["files"], json!([{"path": "old_a.txt", "kind": "add"}]));
        Ok(())
    })
}

#[test]
fn direct_reuse_attempt_preserves_prior_edits_merges_scope_and_keeps_cross_task_fork_isolated()
-> Result<()> {
    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let initial = project::snapshot_working_tree(&repo)?;
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("own_a.txt"), "a\n")?;
                        fs::write(inv.dir.join("peer.txt"), "peer\n")?;
                        st_ref.write_silent(|db| {
                            log(
                                db,
                                "s_dir_reuse",
                                Some("peer"),
                                Some("peer-run"),
                                &json!({"kind": "direct_snapshot"}),
                            )
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-dir-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-old",
                            "turnId": "turn-dir-old-1",
                            "status": "completed"
                        }));
                        Ok("原直改任务完成".into())
                    }
                    "replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_dir_reuse-replaced'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_dir_reuse' AND task='s_dir_reuse-replaced' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true, "missing replace: {ev}");
                            ensure!(
                                ev["files"] == json!([{"path": "own_a.txt", "kind": "add"}]),
                                "unexpected replaced startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        fs::write(inv.dir.join("own_b.txt"), "b\n")?;
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-old",
                            "turnId": "turn-dir-replaced-1",
                            "status": "completed"
                        }));
                        Ok("替换任务新增 own_b.txt".into())
                    }
                    "child" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-dir-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_dir_reuse-child'",
                                [],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                !has_attempt_files_event(
                                    db,
                                    "s_dir_reuse",
                                    "s_dir_reuse-child",
                                    &att,
                                )?,
                                "cross-task forkFrom must not carry forward upstream files"
                            );
                            Ok(())
                        })?;
                        fs::write(inv.dir.join("child.txt"), "child\n")?;
                        emit(json!({"kind": "thread", "thread": "th-dir-child"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("跨任务热派生直改完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_dir_reuse",
            &[("old", TaskWorkspace::Direct, &[], &["own_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_dir_reuse-old'",
            [],
            |r| r.get(0),
        )?)
    })?;

    // 1) Initial direct task finishes with scoped paths due to concurrent peer snapshot.
    schedule(&st, &root, "s_dir_reuse")?;
    assert!(st.drain_timeout("s_dir_reuse", std::time::Duration::from_secs(20)));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_reuse-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_reuse' AND task='s_dir_reuse-old' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_eq!(snap["paths"], json!(["own_a.txt"]));
        Ok(att)
    })?;

    // 2) Replacement task with reuseAttempt inherits beforeTree and merges scope paths.
    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_dir_reuse-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_dir_reuse'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "替换直改任务".into(),
            delivery: "继承原直改基线并扩展范围".into(),
            depends_on: Vec::new(),
            paths: vec!["own_b.txt".into(), "./own_a.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_dir_reuse-replaced','s_dir_reuse',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_dir_reuse")?;
    assert!(st.drain_timeout("s_dir_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_reuse-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_reuse' AND task='s_dir_reuse-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_eq!(snap["paths"], json!(["own_a.txt", "own_b.txt"]));
        Ok(())
    })?;
    let replaced_diff = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_reuse",
            "action": "diff",
            "task": "s_dir_reuse-replaced",
        }),
    )?;
    let replaced_patch = field(&replaced_diff, "diff")?;
    assert!(
        replaced_patch.contains("own_a.txt") && replaced_patch.contains("own_b.txt"),
        "{replaced_patch}"
    );
    assert!(!replaced_patch.contains("peer.txt"), "{replaced_patch}");
    let snap_after_replace = snapshot(&st, &root)?;
    let replaced_view = snap_after_replace["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_dir_reuse-replaced")
        .context("missing replaced task")?;
    assert_eq!(
        replaced_view["view"]["changedFiles"],
        json!([
            {"path": "own_a.txt", "repoPath": "own_a.txt", "kind": "add"},
            {"path": "own_b.txt", "repoPath": "own_b.txt", "kind": "add"},
        ])
    );
    assert_eq!(
        replaced_view["view"]["directSafety"]["changedCount"],
        json!(2)
    );
    assert_eq!(
        replaced_view["view"]["directSafety"]["canRollback"],
        json!(true)
    );

    // 3) Cross-task forkFrom must NOT inherit upstream direct baseline or files.
    let before_child = project::snapshot_working_tree(&repo)?;
    assert_ne!(before_child, initial);
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_dir_reuse'",
            [],
        )?;
        let child_spec = TaskSpec {
            key: "child".into(),
            title: "下游热派生任务".into(),
            delivery: "不继承上游直改基线".into(),
            depends_on: vec!["replaced".into()],
            paths: vec!["child.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: Some("replaced".into()),
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_dir_reuse-child','s_dir_reuse',?1,'child',?2,2,'waiting')",
            params![source, serde_json::to_string(&child_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_dir_reuse")?;
    assert!(st.drain_timeout("s_dir_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_reuse-child'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_reuse' AND task='s_dir_reuse-child' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], before_child);
        assert_ne!(snap["beforeTree"], initial);
        Ok(())
    })?;
    let child_diff = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_reuse",
            "action": "diff",
            "task": "s_dir_reuse-child",
        }),
    )?;
    let child_patch = field(&child_diff, "diff")?;
    assert!(child_patch.contains("child.txt"), "{child_patch}");
    assert!(
        !child_patch.contains("own_a.txt")
            && !child_patch.contains("own_b.txt")
            && !child_patch.contains("peer.txt"),
        "{child_patch}"
    );
    Ok(())
}

#[test]
fn readonly_reuse_attempt_does_not_carry_forward_files_from_worktree_or_direct() -> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "wt_old" => {
                        fs::write(inv.dir.join("wt_file.txt"), "wt\n")?;
                        emit(json!({"kind": "thread", "thread": "th-ro-wt-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-ro-wt-old",
                            "turnId": "turn-ro-wt-old",
                            "status": "completed"
                        }));
                        Ok("完成工作树任务\n---COMMIT---\n新增工作树文件".into())
                    }
                    "dir_old" => {
                        fs::write(inv.dir.join("dir_file.txt"), "dir\n")?;
                        emit(json!({"kind": "thread", "thread": "th-ro-dir-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-ro-dir-old",
                            "turnId": "turn-ro-dir-old",
                            "status": "completed"
                        }));
                        Ok("完成直改任务".into())
                    }
                    "ro_from_wt" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-ro-wt-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_ro_reuse-ro_from_wt'",
                                [],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                !has_attempt_files_event(
                                    db,
                                    "s_ro_reuse",
                                    "s_ro_reuse-ro_from_wt",
                                    &att,
                                )?,
                                "readonly reuseAttempt from worktree must not carry forward files"
                            );
                            Ok(())
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-ro-from-wt"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("只读核验工作树完成".into())
                    }
                    "ro_from_dir" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-ro-dir-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_ro_reuse-ro_from_dir'",
                                [],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                !has_attempt_files_event(
                                    db,
                                    "s_ro_reuse",
                                    "s_ro_reuse-ro_from_dir",
                                    &att,
                                )?,
                                "readonly reuseAttempt from direct must not carry forward files"
                            );
                            Ok(())
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-ro-from-dir"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("只读核验直改完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    let timeout = std::time::Duration::from_secs(20);
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_ro_reuse",
            &[
                ("wt_old", TaskWorkspace::Worktree, &[], &[]),
                ("dir_old", TaskWorkspace::Direct, &[], &[]),
            ],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_ro_reuse-wt_old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_ro_reuse")?;
    assert!(st.drain_timeout("s_ro_reuse", timeout));

    let (wt_att, dir_att): (String, String) = st.read(|db| {
        let wt = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_ro_reuse-wt_old'",
            [],
        )?;
        let dir = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_ro_reuse-dir_old'",
            [],
        )?;
        assert_eq!(wt["state"], "artifact_ready");
        assert_eq!(dir["state"], "artifact_ready");
        let wt_att = field(&wt, "current_attempt")?.to_owned();
        let dir_att = field(&dir, "current_attempt")?.to_owned();
        assert!(has_attempt_files_event(
            db,
            "s_ro_reuse",
            "s_ro_reuse-wt_old",
            &wt_att,
        )?);
        assert!(has_attempt_files_event(
            db,
            "s_ro_reuse",
            "s_ro_reuse-dir_old",
            &dir_att,
        )?);
        Ok((wt_att, dir_att))
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id IN ('s_ro_reuse-wt_old','s_ro_reuse-dir_old')",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL, error=NULL WHERE id='s_ro_reuse'",
            [],
        )?;
        for (ordinal, (key, prev_att)) in [
            ("ro_from_wt", wt_att),
            ("ro_from_dir", dir_att),
        ]
        .into_iter()
        .enumerate()
        {
            let spec = TaskSpec {
                key: key.into(),
                title: format!("只读替换-{key}"),
                delivery: "只读复核".into(),
                depends_on: Vec::new(),
                paths: Vec::new(),
                reuse_paths: Vec::new(),
                reuse_attempt: Some(prev_att),
                fork_from: None,
                skills: Vec::new(),
                workspace: TaskWorkspace::Readonly,
            };
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES(?1,'s_ro_reuse',?2,?3,?4,?5,'waiting')",
                params![
                    format!("s_ro_reuse-{key}"),
                    source,
                    key,
                    serde_json::to_string(&spec)?,
                    (ordinal + 2) as i64
                ],
            )?;
        }
        Ok(())
    })?;
    schedule(&st, &root, "s_ro_reuse")?;
    assert!(st.drain_timeout("s_ro_reuse", timeout));

    let snap = snapshot(&st, &root)?;
    for tid in ["s_ro_reuse-ro_from_wt", "s_ro_reuse-ro_from_dir"] {
        st.read(|db| -> Result<()> {
            let task = one(
                db,
                "SELECT state, current_attempt FROM tasks WHERE id=?",
                [tid],
            )?;
            assert_eq!(task["state"], "artifact_ready", "{tid}: {task}");
            let att = field(&task, "current_attempt")?;
            assert!(
                !has_attempt_files_event(db, "s_ro_reuse", tid, att)?,
                "{tid} must not have files events"
            );
            Ok(())
        })?;
        let view = snap["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == tid)
            .with_context(|| format!("missing {tid}"))?;
        assert_eq!(view["view"]["changedFiles"], json!([]), "{tid}");
        let diff = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_ro_reuse", "action": "diff", "task": tid}),
        )?;
        assert_eq!(diff["diff"], json!(""), "{tid}");
        assert_eq!(diff["files"], json!([]), "{tid}");
    }
    Ok(())
}
