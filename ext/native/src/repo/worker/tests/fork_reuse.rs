//! Worker cross-task hot fork, coordinator anchor fork, resume, and reuse_attempt tests.

use super::*;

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
            canvas_slug: None,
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
            canvas_slug: None,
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
