//! Worker direct-workspace concurrent path isolation, snapshot baselines, and scope clipping tests.

use super::*;

#[test]
fn direct_paths_conflict_normalizes_prefixes_and_empty_scopes() {
    let paths = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert!(direct_paths_conflict(&paths(&[]), &paths(&["src/a.rs"])));
    assert!(direct_paths_conflict(&paths(&["src/a.rs"]), &paths(&[])));
    assert!(direct_paths_conflict(&paths(&[]), &paths(&[])));
    assert!(direct_paths_conflict(&paths(&["."]), &paths(&["src/a.rs"])));
    assert!(direct_paths_conflict(&paths(&["./"]), &paths(&["src/a.rs"])));
    assert!(direct_paths_conflict(
        &paths(&["./src\\a.rs"]),
        &paths(&["src/a.rs"])
    ));
    assert!(direct_paths_conflict(
        &paths(&["src/sub/"]),
        &paths(&["src/sub/file.rs"])
    ));
    assert!(direct_paths_conflict(
        &paths(&["src/sub/file.rs"]),
        &paths(&["./src\\sub"])
    ));
    assert!(!direct_paths_conflict(
        &paths(&["src/foo"]),
        &paths(&["src/foobar"])
    ));
    assert!(!direct_paths_conflict(
        &paths(&["dir_a/a.rs"]),
        &paths(&["dir_b/b.rs"])
    ));
}

#[test]
fn direct_retry_reserves_paths_until_the_original_writer_is_safe() -> Result<()> {
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(|_, _, _| Ok("完成".into())));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s", &[
            ("owner", TaskWorkspace::Direct, &[], &["shared"]),
        ])?;
        seed_workspace_session(db, &root, &base, "peer", &[
            ("conflict", TaskWorkspace::Direct, &[], &["shared/a"]),
            ("other", TaskWorkspace::Direct, &[], &["other"]),
        ])?;
        db.execute("UPDATE tasks SET stage='等待公告板新帖续跑',current_attempt='first' WHERE id='s-owner'", [])?;
        db.execute("UPDATE tasks SET enabled=0 WHERE id='peer-other'", [])?;
        Ok(())
    })?;
    schedule(&st, &root, "peer")?;
    st.write(&root, |db| {
        db.execute("UPDATE tasks SET enabled=1 WHERE id='peer-other'", [])?;
        assert_eq!(
            one(db, "SELECT stage FROM tasks WHERE id='peer-conflict'", [])?["stage"],
            "等待主工作区释放"
        );
        db.execute(
            "UPDATE tasks SET state='resume_failed',stage='停止核验暂停' WHERE id='s-owner'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "peer")?;
    assert!(st.drain_timeout("peer", std::time::Duration::from_secs(15)));
    st.read(|db| {
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='peer-other'", [])?["state"],
            "artifact_ready"
        );
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='peer-conflict'", [])?["state"],
            "waiting"
        );
        Ok(())
    })
}

#[test]
fn direct_board_retries_keep_scoped_diff_when_last_attempt_edits_nothing() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let initial = project::snapshot_working_tree(&repo)?;
    let state = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let shared = state.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    Arc::get_mut(&mut st).unwrap().agent.mock_session =
        Some(Box::new(move |_, inv, _, _, _, _, emit| {
            let round = counter.fetch_add(1, Ordering::SeqCst);
            emit(json!({"kind":"turn_received"}));
            if round > 0 {
                ensure!(inv.prompt.contains(&format!("更新要求 {round}")));
            }
            if round == 2 {
                return Ok("收尾无新增修改".into());
            }
            ensure!(round < 2);
            fs::write(inv.dir.join(format!("own{round}.txt")), "ours\n")?;
            let st = shared.get().unwrap().upgrade().unwrap();
            st.write_silent(|db| {
                if round == 0 {
                    fs::write(inv.dir.join("peer.txt"), "theirs\n")?;
                    log(
                        db,
                        "s",
                        Some("peer"),
                        Some("peer-run"),
                        &json!({"kind":"direct_snapshot"}),
                    )?;
                }
                board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Coordinator,
                        author_task_id: None,
                        author_key: "coordinator".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Request,
                        body: format!("更新要求 {}", round + 1),
                        mentions: vec!["work".into()],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &st.board_limits(),
                )?;
                Ok(())
            })?;
            Ok("准备完成".into())
        }));
    state.set(Arc::downgrade(&st)).unwrap();
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s",
            &[(
                "work",
                TaskWorkspace::Direct,
                &[],
                &["own0.txt", "own1.txt"],
            )],
        )
    })?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    st.read(|db| {
        let task = one(db, "SELECT state,current_attempt FROM tasks WHERE id='s-work'", [])?;
        assert_eq!(task["state"], "artifact_ready");
        let attempt = field(&task, "current_attempt")?;
        let event = |kind: &str| -> Result<Value> {
            Ok(db.query_row(
                "SELECT event FROM timeline WHERE task='s-work' AND attempt=? AND event->>'$.kind'=? ORDER BY id DESC LIMIT 1",
                params![attempt, kind],
                |r| r.get(0),
            )?)
        };
        let snapshot = event("direct_snapshot")?;
        assert_eq!(snapshot["beforeTree"], initial);
        assert_eq!(snapshot["paths"], json!(["own0.txt","own1.txt"]));
        assert_eq!(git(&repo, &["rev-parse", &direct_snapshot_ref(attempt,"before")])?, initial);
        assert_eq!(event("files")?["files"], json!([
            {"path":"own0.txt","kind":"add"}, {"path":"own1.txt","kind":"add"}
        ]));
        assert_eq!(board::cursor(db, "s", "s-work")?.unwrap().last_read_post_id, 0);
        assert!(!board::pending_important(db, "s", "s-work")?);
        Ok(())
    })?;
    let diff = request(
        &st,
        "/coordinator",
        &json!({
            "root":root, "requirement":"s", "action":"diff", "task":"s-work"
        }),
    )?;
    let patch = field(&diff, "diff")?;
    assert!(patch.contains("own0.txt") && patch.contains("own1.txt"));
    assert!(!patch.contains("peer.txt"));
    Ok(())
}

#[test]
fn dirty_workspace_direct_task_snapshots_without_committing_and_preserves_index() -> Result<()> {
    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("staged.txt"), "base-staged\n")?;
    fs::write(repo.join("dirty.txt"), "base-dirty\n")?;
    fs::write(repo.join("target.txt"), "base-target\n")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-m", "seed files"])?;
    let head_before = git(&repo, &["rev-parse", "HEAD"])?;
    assert_ne!(head_before, base);

    // Pre-existing dirty state in main working tree and real index.
    fs::write(repo.join("staged.txt"), "staged-v1\n")?;
    git(&repo, &["add", "staged.txt"])?;
    fs::write(repo.join("staged.txt"), "worktree-v2\n")?;
    fs::write(repo.join("dirty.txt"), "local-dirty\n")?;
    fs::write(repo.join("pre_untracked.txt"), "keep-untracked\n")?;
    let real_index_before = git(&repo, &["write-tree"])?;

    let root_path = PathBuf::from(&root);
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        ensure!(
            invocation.dir == root_path.as_path(),
            "direct task must run in repo root"
        );
        fs::write(invocation.dir.join("target.txt"), "edited-by-direct\n")?;
        fs::write(invocation.dir.join("added.txt"), "created-by-direct\n")?;
        Ok("已在主工作区原地更新 target.txt 并新增 added.txt".into())
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &head_before,
            "s_direct",
            &[("d1", TaskWorkspace::Direct, &[], &["target.txt"])],
        )
    })?;

    schedule(&st, &root, "s_direct")?;
    st.drain("s_direct");

    assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, head_before);
    assert_eq!(git(&repo, &["write-tree"])?, real_index_before);
    assert_eq!(git(&repo, &["show", ":staged.txt"])?, "staged-v1");
    assert_eq!(fs::read_to_string(repo.join("staged.txt"))?, "worktree-v2\n");
    assert_eq!(fs::read_to_string(repo.join("dirty.txt"))?, "local-dirty\n");
    assert_eq!(
        fs::read_to_string(repo.join("pre_untracked.txt"))?,
        "keep-untracked\n"
    );

    st.read(|db| {
        let sess = session(db, "s_direct")?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        assert!(sess["candidate"].is_null());
        assert!(sess["error"].is_null());
        assert!(rows(db, "SELECT id FROM worktrees WHERE requirement='s_direct'", [])?.is_empty());

        let task = one(db, "SELECT * FROM tasks WHERE id='s_direct-d1'", [])?;
        assert_eq!(task["state"], "artifact_ready");
        assert!(task["artifact"].is_null());
        assert_eq!(task["dir"], root);
        let attempt = field(&task, "current_attempt")?;

        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_direct' AND task='s_direct-d1' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        let before_tree = field(&snap, "beforeTree")?;
        let after_tree = field(&snap, "afterTree")?;
        assert!(snap.get("paths").is_none());
        assert_ne!(before_tree, after_tree);
        assert_eq!(
            git(&repo, &["rev-parse", &direct_snapshot_ref(attempt, "before")])?,
            before_tree
        );
        assert_eq!(
            git(&repo, &["rev-parse", &direct_snapshot_ref(attempt, "after")])?,
            after_tree
        );

        let files_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_direct' AND task='s_direct-d1' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(
            files_ev["files"],
            json!([
                {"path": "added.txt", "kind": "add"},
                {"path": "target.txt", "kind": "update"},
            ])
        );
        let summary: String = db.query_row(
            "SELECT json_extract(event,'$.text') FROM timeline
             WHERE requirement='s_direct' AND task='s_direct-d1' AND attempt=?
               AND json_extract(event,'$.kind')='summary'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert!(summary.contains("原地更新 target.txt"));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn direct_concurrency_runs_disjoint_paths_in_parallel_and_serializes_overlapping_across_sessions()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let gate = Arc::new(MockGate::new());
    let active = Arc::new(AtomicUsize::new(0));
    let max_observed = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        let active = Arc::clone(&active);
        let max_observed = Arc::clone(&max_observed);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, cancel| {
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let key = field(&spec, "key")?.to_owned();
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_observed.fetch_max(current, Ordering::SeqCst);
            let _counter = ActiveCounterGuard(Arc::clone(&active));
            started_tx.send(key.clone())?;
            gate.wait(&key, cancel)?;
            match key.as_str() {
                "da" => {
                    fs::create_dir_all(invocation.dir.join("dir_a"))?;
                    fs::write(invocation.dir.join("dir_a/a.txt"), "from-da\n")?;
                }
                "db" => {
                    fs::create_dir_all(invocation.dir.join("dir_b"))?;
                    fs::write(invocation.dir.join("dir_b/b.txt"), "from-db\n")?;
                }
                "dh" => {
                    fs::create_dir_all(invocation.dir.join("shared"))?;
                    fs::write(invocation.dir.join("shared/root.txt"), "from-dh\n")?;
                }
                "dw_child" => {
                    fs::create_dir_all(invocation.dir.join("shared/sub"))?;
                    fs::write(invocation.dir.join("shared/sub/file.txt"), "from-child\n")?;
                }
                "dw_empty" => {
                    fs::write(invocation.dir.join("whole.txt"), "from-empty\n")?;
                }
                other => bail!("unexpected key {other}"),
            }
            Ok(format!("完成 {key}"))
        }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_par",
            &[
                ("da", TaskWorkspace::Direct, &[], &["dir_a/"]),
                ("db", TaskWorkspace::Direct, &[], &["dir_b/"]),
            ],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_hold",
            &[("dh", TaskWorkspace::Direct, &[], &["shared/"])],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_wait",
            &[
                (
                    "dw_child",
                    TaskWorkspace::Direct,
                    &[],
                    &["shared/sub/file.txt"],
                ),
                ("dw_empty", TaskWorkspace::Direct, &[], &[]),
            ],
        )?;
        Ok(())
    })?;

    let timeout = std::time::Duration::from_secs(10);

    // Part A: disjoint direct paths run in parallel and filter files attribution by spec.paths.
    schedule(&st, &root, "s_par")?;
    let mut par_started = HashSet::new();
    par_started.insert(started_rx.recv_timeout(timeout)?);
    par_started.insert(started_rx.recv_timeout(timeout)?);
    assert_eq!(par_started, HashSet::from(["da".into(), "db".into()]));
    assert_eq!(max_observed.load(Ordering::SeqCst), 2);
    gate.release("da");
    gate.release("db");
    st.drain("s_par");

    st.read(|db| {
        assert_eq!(session(db, "s_par")?["state"], "completed");
        let da_files: Value = db.query_row(
            "SELECT event->'$.files' FROM timeline
             WHERE requirement='s_par' AND task='s_par-da' AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let db_files: Value = db.query_row(
            "SELECT event->'$.files' FROM timeline
             WHERE requirement='s_par' AND task='s_par-db' AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(da_files, json!([{"path": "dir_a/a.txt", "kind": "add"}]));
        assert_eq!(db_files, json!([{"path": "dir_b/b.txt", "kind": "add"}]));
        let da_snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_par' AND task='s_par-da' AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let db_snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_par' AND task='s_par-db' AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(da_snap["paths"], json!(["dir_a"]));
        assert_eq!(db_snap["paths"], json!(["dir_b"]));
        Ok(())
    })?;

    // Part B: overlapping / empty paths across two sessions serialize with stage '等待主工作区释放'.
    max_observed.store(0, Ordering::SeqCst);
    schedule(&st, &root, "s_hold")?;
    assert_eq!(started_rx.recv_timeout(timeout)?, "dh");

    schedule(&st, &root, "s_wait")?;
    assert!(started_rx.try_recv().is_err());
    st.read(|db| {
        assert_eq!(session(db, "s_wait")?["state"], "running");
        for tid in ["s_wait-dw_child", "s_wait-dw_empty"] {
            let t = one(db, "SELECT state,stage FROM tasks WHERE id=?", [tid])?;
            assert_eq!(t["state"], "waiting", "{tid}");
            assert_eq!(t["stage"], "等待主工作区释放", "{tid}");
        }
        Ok(())
    })?;

    gate.release("dh");
    st.drain("s_hold");

    let first_waiter = started_rx.recv_timeout(timeout)?;
    assert_eq!(first_waiter, "dw_child");
    assert!(started_rx.try_recv().is_err());
    st.read(|db| {
        let second = one(
            db,
            "SELECT state,stage FROM tasks WHERE id='s_wait-dw_empty'",
            [],
        )?;
        assert_eq!(second["state"], "waiting");
        assert_eq!(second["stage"], "等待主工作区释放");
        Ok(())
    })?;

    gate.release("dw_child");
    assert_eq!(started_rx.recv_timeout(timeout)?, "dw_empty");
    gate.release("dw_empty");
    st.drain("s_wait");

    assert_eq!(max_observed.load(Ordering::SeqCst), 1);
    st.read(|db| {
        assert_eq!(session(db, "s_hold")?["state"], "completed");
        assert_eq!(session(db, "s_wait")?["state"], "completed");
        Ok(())
    })?;
    assert!(repo.join("shared/root.txt").is_file());
    assert!(repo.join("shared/sub/file.txt").is_file());
    assert!(repo.join("whole.txt").is_file());
    Ok(())
}

#[test]
fn direct_resume_via_retry_resume_and_wake_task_preserves_baseline_diff_files_and_safety()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("tracked.txt"), "base-line\n")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(&repo, &["commit", "-m", "seed tracked"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let rounds = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let rounds = Arc::clone(&rounds);
        let root_for_mock = root.clone();
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let round = rounds.fetch_add(1, Ordering::SeqCst);
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match round {
                    0 => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("first.txt"), "v1\n")?;
                        fs::write(inv.dir.join("tracked.txt"), "base-line\nround0\n")?;
                        emit(json!({"kind": "thread", "thread": "th-dir-res"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-0",
                            "status": "completed"
                        }));
                        bail!("transient direct failure after edits");
                    }
                    1 => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-res",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_dir_res-work'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true, "missing replace: {ev}");
                            ensure!(
                                ev["files"]
                                    == json!([
                                        {"path": "first.txt", "kind": "add"},
                                        {"path": "tracked.txt", "kind": "update"},
                                    ]),
                                "unexpected retry startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        let live_diff = request(
                            &st_ref,
                            "/coordinator",
                            &json!({
                                "root": root_for_mock,
                                "requirement": "s_dir_res",
                                "action": "diff",
                                "task": "s_dir_res-work",
                            }),
                        )?;
                        let patch = field(&live_diff, "diff")?;
                        ensure!(
                            patch.contains("first.txt") && patch.contains("tracked.txt"),
                            "live diff missing prior edits: {patch}"
                        );
                        fs::write(inv.dir.join("second.txt"), "v2\n")?;
                        st_ref.write_silent(|db| {
                            let _ = board::record_sleep_intent(
                                db,
                                &board::BoardSleepInput {
                                    requirement: "s_dir_res".into(),
                                    task_id: "s_dir_res-work".into(),
                                    after_post_id: Some(0),
                                    reason: "等待人工唤醒验证".into(),
                                    wait_for: vec![board::USER_KEY.to_owned()],
                                },
                            )?;
                            Ok(())
                        })?;
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-1",
                            "status": "completed"
                        }));
                        Ok("进入休眠等待唤醒".into())
                    }
                    2 => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-res",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_dir_res-work'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true, "missing replace: {ev}");
                            ensure!(
                                ev["files"]
                                    == json!([
                                        {"path": "first.txt", "kind": "add"},
                                        {"path": "second.txt", "kind": "add"},
                                        {"path": "tracked.txt", "kind": "update"},
                                    ]),
                                "unexpected wake startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        // No new edits in this resumed turn.
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-2",
                            "status": "completed"
                        }));
                        Ok("唤醒后确认无新增改动".into())
                    }
                    3 => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-res",
                                ..
                            }
                        ));
                        fs::write(inv.dir.join("third.txt"), "v3\n")?;
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-3",
                            "status": "completed"
                        }));
                        Ok("返工追加 third.txt".into())
                    }
                    4 => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-res",
                                ..
                            }
                        ));
                        // Revert all previous edits back to initial working tree state.
                        fs::remove_file(inv.dir.join("first.txt"))?;
                        fs::remove_file(inv.dir.join("second.txt"))?;
                        fs::remove_file(inv.dir.join("third.txt"))?;
                        fs::write(inv.dir.join("tracked.txt"), "base-line\n")?;
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-4",
                            "status": "completed"
                        }));
                        Ok("已将全部前序改动恢复原状".into())
                    }
                    other => bail!("unexpected direct resume round {other}"),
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
            "s_dir_res",
            &[("work", TaskWorkspace::Direct, &[], &[])],
        )
    })?;

    let find_task = |st: &Arc<State>| -> Result<Value> {
        let snap = snapshot(st, &root)?;
        snap["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == "s_dir_res-work")
            .cloned()
            .context("missing s_dir_res-work in snapshot")
    };

    // Round 0: initial run fails after modifying files.
    schedule(&st, &root, "s_dir_res")?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    st.read(|db| {
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_dir_res-work'", [])?["state"],
            "failed"
        );
        Ok(())
    })?;

    // Round 1: retry -> inherits beforeTree, edits second.txt, enters sleeping.
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "retry",
            "task": "s_dir_res-work",
        }),
    )?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "sleeping", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(snap["afterTree"].is_null());
        Ok(())
    })?;

    // Round 2: wake-task on sleeping -> no new edits, completes artifact_ready keeping prior diff/files/safety.
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "wake-task",
            "task": "s_dir_res-work",
        }),
    )?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_ne!(snap["afterTree"], initial);
        assert_eq!(
            git(&repo, &["rev-parse", &direct_snapshot_ref(att, "before")])?,
            initial
        );
        Ok(())
    })?;
    let diff2 = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "diff",
            "task": "s_dir_res-work",
        }),
    )?;
    let patch2 = field(&diff2, "diff")?;
    assert!(
        patch2.contains("first.txt")
            && patch2.contains("second.txt")
            && patch2.contains("tracked.txt"),
        "{patch2}"
    );
    let view2 = find_task(&st)?;
    assert_eq!(
        view2["view"]["changedFiles"],
        json!([
            {"path": "first.txt", "repoPath": "first.txt", "kind": "add"},
            {"path": "second.txt", "repoPath": "second.txt", "kind": "add"},
            {"path": "tracked.txt", "repoPath": "tracked.txt", "kind": "update"},
        ])
    );
    assert_eq!(
        view2["view"]["directSafety"],
        json!({
            "canRollback": true,
            "canPromote": true,
            "rolledBack": false,
            "promoted": false,
            "changedCount": 3,
            "paths": ["first.txt", "second.txt", "tracked.txt"],
        })
    );

    // Round 3: wake-task on artifact_ready rework -> adds third.txt cumulatively on original beforeTree.
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "wake-task",
            "task": "s_dir_res-work",
        }),
    )?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    let diff3 = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "diff",
            "task": "s_dir_res-work",
        }),
    )?;
    let patch3 = field(&diff3, "diff")?;
    assert!(
        patch3.contains("first.txt")
            && patch3.contains("second.txt")
            && patch3.contains("third.txt")
            && patch3.contains("tracked.txt"),
        "{patch3}"
    );
    let view3 = find_task(&st)?;
    assert_eq!(
        view3["view"]["changedFiles"],
        json!([
            {"path": "first.txt", "repoPath": "first.txt", "kind": "add"},
            {"path": "second.txt", "repoPath": "second.txt", "kind": "add"},
            {"path": "third.txt", "repoPath": "third.txt", "kind": "add"},
            {"path": "tracked.txt", "repoPath": "tracked.txt", "kind": "update"},
        ])
    );
    assert_eq!(view3["view"]["directSafety"]["changedCount"], json!(4));
    assert_eq!(view3["view"]["directSafety"]["canRollback"], json!(true));

    // Round 4: resume from stopped -> reverts all edits back to initial state, clearing changedFiles & directSafety.
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET state='stopped' WHERE id='s_dir_res'", [])?;
        db.execute(
            "UPDATE tasks SET state='stopped', stage='已停止' WHERE id='s_dir_res-work'",
            [],
        )?;
        Ok(())
    })?;
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "resume",
        }),
    )?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_eq!(snap["afterTree"], initial);
        let files_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(files_ev["replace"], true);
        assert_eq!(files_ev["files"], json!([]));
        Ok(())
    })?;
    let view4 = find_task(&st)?;
    assert_eq!(view4["view"]["changedFiles"], json!([]));
    assert_eq!(view4["view"]["directSafety"]["changedCount"], json!(0));
    assert_eq!(view4["view"]["directSafety"]["canRollback"], json!(false));
    assert_eq!(view4["view"]["directSafety"]["canPromote"], json!(false));
    let diff4 = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "diff",
            "task": "s_dir_res-work",
        }),
    )?;
    assert_eq!(diff4["diff"], json!(""));
    assert_eq!(diff4["files"], json!([]));
    assert_eq!(rounds.load(Ordering::SeqCst), 5);
    Ok(())
}

#[test]
fn direct_new_task_session_rollback_and_missing_tree_capture_fresh_baseline() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let initial = project::snapshot_working_tree(&repo)?;
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let fresh_rounds = Arc::new(AtomicUsize::new(0));
    let rb_rounds = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let fresh_rounds = Arc::clone(&fresh_rounds);
        let rb_rounds = Arc::clone(&rb_rounds);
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
                    "fresh_k" => {
                        let round = fresh_rounds.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(matches!(session, process::AgentSession::New));
                            fs::write(inv.dir.join("prior_fresh.txt"), "prior\n")?;
                            emit(json!({"kind": "thread", "thread": "th-dir-fresh-0"}));
                            emit(json!({"kind": "turn_received"}));
                            Ok("首轮完成".into())
                        } else {
                            ensure!(round == 1);
                            ensure!(matches!(session, process::AgentSession::New));
                            st_ref.read(|db| -> Result<()> {
                                let att: String = db.query_row(
                                    "SELECT current_attempt FROM tasks WHERE id='s_fresh-fresh_k'",
                                    [],
                                    |r| r.get(0),
                                )?;
                                ensure!(
                                    !has_attempt_files_event(
                                        db,
                                        "s_fresh",
                                        "s_fresh-fresh_k",
                                        &att,
                                    )?,
                                    "new-task-session must not carry forward old files"
                                );
                                Ok(())
                            })?;
                            fs::write(inv.dir.join("after_fresh.txt"), "after\n")?;
                            emit(json!({"kind": "thread", "thread": "th-dir-fresh-1"}));
                            emit(json!({"kind": "turn_received"}));
                            Ok("新会话完成".into())
                        }
                    }
                    "rb_k" => {
                        let round = rb_rounds.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(matches!(session, process::AgentSession::New));
                            fs::write(inv.dir.join("rb_file.txt"), "rollback-me\n")?;
                            emit(json!({"kind": "thread", "thread": "th-dir-rb"}));
                            emit(json!({"kind": "turn_received"}));
                            Ok("写入待回滚文件".into())
                        } else {
                            ensure!(round == 1);
                            ensure!(matches!(
                                session,
                                process::AgentSession::Resume {
                                    thread: "th-dir-rb",
                                    ..
                                }
                            ));
                            st_ref.read(|db| -> Result<()> {
                                let att: String = db.query_row(
                                    "SELECT current_attempt FROM tasks WHERE id='s_rb_res-rb_k'",
                                    [],
                                    |r| r.get(0),
                                )?;
                                ensure!(
                                    !has_attempt_files_event(
                                        db,
                                        "s_rb_res",
                                        "s_rb_res-rb_k",
                                        &att,
                                    )?,
                                    "rolled-back direct task must not carry forward old files"
                                );
                                Ok(())
                            })?;
                            emit(json!({"kind": "turn_received"}));
                            Ok("回滚后唤醒确认无新增改动".into())
                        }
                    }
                    "missing_k" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-missing",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_missing-missing_k'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_missing' AND task='s_missing-missing_k' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true && ev["files"] == json!([]), "{ev}");
                            Ok(())
                        })?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("树对象缺失降级完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;

    // A) new-task-session (fresh_session=1) captures a new beforeTree and does not carry forward old files.
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_fresh",
            &[("fresh_k", TaskWorkspace::Direct, &[], &[])],
        )
    })?;
    schedule(&st, &root, "s_fresh")?;
    assert!(st.drain_timeout("s_fresh", std::time::Duration::from_secs(20)));
    let tree_after_prior_fresh = project::snapshot_working_tree(&repo)?;
    assert_ne!(tree_after_prior_fresh, initial);
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET state='paused' WHERE id='s_fresh'", [])?;
        db.execute(
            "UPDATE tasks SET state='resume_failed', stage='会话恢复暂停' WHERE id='s_fresh-fresh_k'",
            [],
        )?;
        Ok(())
    })?;
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_fresh",
            "action": "new-task-session",
            "task": "s_fresh-fresh_k",
        }),
    )?;
    assert!(st.drain_timeout("s_fresh", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fresh-fresh_k'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_fresh' AND task='s_fresh-fresh_k' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], tree_after_prior_fresh);
        assert_ne!(snap["beforeTree"], initial);
        Ok(())
    })?;
    let fresh_diff = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_fresh",
            "action": "diff",
            "task": "s_fresh-fresh_k",
        }),
    )?;
    let fresh_patch = field(&fresh_diff, "diff")?;
    assert!(fresh_patch.contains("after_fresh.txt"), "{fresh_patch}");
    assert!(!fresh_patch.contains("prior_fresh.txt"), "{fresh_patch}");

    // B) Rolled-back direct task (direct_rollback) recaptures baseline on wake-task and skips carry-forward.
    let pre_rb_tree = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_rb_res",
            &[("rb_k", TaskWorkspace::Direct, &[], &[])],
        )
    })?;
    schedule(&st, &root, "s_rb_res")?;
    assert!(st.drain_timeout("s_rb_res", std::time::Duration::from_secs(20)));
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_rb_res",
            "action": "rollback-direct-task",
            "task": "s_rb_res-rb_k",
        }),
    )?;
    assert!(!repo.join("rb_file.txt").exists());
    // External edit after rollback must become part of the new baseline, not attributed to rb_k.
    fs::write(repo.join("external_after_rb.txt"), "user-edit\n")?;
    let post_rb_tree = project::snapshot_working_tree(&repo)?;
    assert_ne!(post_rb_tree, pre_rb_tree);
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_rb_res",
            "action": "wake-task",
            "task": "s_rb_res-rb_k",
        }),
    )?;
    assert!(st.drain_timeout("s_rb_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_rb_res-rb_k'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_rb_res' AND task='s_rb_res-rb_k' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], post_rb_tree);
        assert_eq!(snap["afterTree"], post_rb_tree);
        assert_ne!(snap["beforeTree"], pre_rb_tree);
        Ok(())
    })?;
    let rb_diff = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_rb_res",
            "action": "diff",
            "task": "s_rb_res-rb_k",
        }),
    )?;
    assert_eq!(rb_diff["diff"], json!(""));
    let snap_rb = snapshot(&st, &root)?;
    let rb_view = snap_rb["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_rb_res-rb_k")
        .context("missing s_rb_res-rb_k")?;
    assert_eq!(rb_view["view"]["changedFiles"], json!([]));
    assert_eq!(rb_view["view"]["directSafety"]["changedCount"], json!(0));

    // C) Missing inherited beforeTree git object safely degrades to fresh snapshot_working_tree.
    let expected_fallback_tree = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_missing",
            &[("missing_k", TaskWorkspace::Direct, &[], &[])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt='att-missing', dir=?1 WHERE id='s_missing-missing_k'",
            [&root],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-missing','s_missing-missing_k','th-dir-missing','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_missing",
            Some("s_missing-missing_k"),
            Some("att-missing"),
            &json!({
                "kind": "direct_snapshot",
                "beforeTree": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
                "afterTree": Value::Null,
            }),
        )?;
        log(
            db,
            "s_missing",
            Some("s_missing-missing_k"),
            Some("att-missing"),
            &json!({
                "kind": "files",
                "files": [{"path": "stale.txt", "kind": "add"}],
                "replace": true,
            }),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_missing")?;
    assert!(st.drain_timeout("s_missing", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_missing-missing_k'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_missing' AND task='s_missing-missing_k' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], expected_fallback_tree);
        assert_eq!(snap["afterTree"], expected_fallback_tree);
        Ok(())
    })?;
    let snap_missing = snapshot(&st, &root)?;
    let missing_view = snap_missing["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_missing-missing_k")
        .context("missing s_missing-missing_k")?;
    assert_eq!(missing_view["view"]["changedFiles"], json!([]));
    Ok(())
}

#[test]
fn direct_resume_preserves_concurrent_path_isolation() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let initial = project::snapshot_working_tree(&repo)?;
    let gate = Arc::new(MockGate::new());
    let a_rounds = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        let a_rounds = Arc::clone(&a_rounds);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, cancel, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let key = field(&tail, "key")?.to_owned();
                match key.as_str() {
                    "a" => {
                        let round = a_rounds.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(matches!(session, process::AgentSession::New));
                            fs::create_dir_all(inv.dir.join("dir_a"))?;
                            fs::write(inv.dir.join("dir_a/one.txt"), "a1\n")?;
                            emit(json!({"kind": "thread", "thread": "th-iso-a"}));
                            emit(json!({"kind": "turn_received"}));
                            Ok("a 首轮完成".into())
                        } else {
                            ensure!(round == 1);
                            ensure!(matches!(
                                session,
                                process::AgentSession::Resume {
                                    thread: "th-iso-a",
                                    ..
                                }
                            ));
                            started_tx.send("a".to_owned())?;
                            gate.wait("a", cancel)?;
                            fs::write(inv.dir.join("dir_a/two.txt"), "a2\n")?;
                            emit(json!({"kind": "turn_received"}));
                            Ok("a 恢复追加完成".into())
                        }
                    }
                    "b" => {
                        fs::create_dir_all(inv.dir.join("dir_b"))?;
                        fs::write(inv.dir.join("dir_b/peer.txt"), "b1\n")?;
                        emit(json!({"kind": "thread", "thread": "th-iso-b"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("b 完成".into())
                    }
                    "c" => {
                        started_tx.send("c".to_owned())?;
                        gate.wait("c", cancel)?;
                        fs::create_dir_all(inv.dir.join("dir_c"))?;
                        fs::write(inv.dir.join("dir_c/c.txt"), "c1\n")?;
                        emit(json!({"kind": "thread", "thread": "th-iso-c"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("c 完成".into())
                    }
                    "overlap" => {
                        fs::create_dir_all(inv.dir.join("dir_a"))?;
                        fs::write(inv.dir.join("dir_a/sub.txt"), "sub\n")?;
                        emit(json!({"kind": "thread", "thread": "th-iso-overlap"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("overlap 完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(15);

    // 1) Run task a solo first (records beforeTree=initial, paths=None).
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_iso_a",
            &[("a", TaskWorkspace::Direct, &[], &["dir_a/"])],
        )
    })?;
    schedule(&st, &root, "s_iso_a")?;
    assert!(st.drain_timeout("s_iso_a", timeout));

    // 2) Run disjoint task b after a completes (adds a direct_snapshot after a's snapshot).
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_iso_b",
            &[("b", TaskWorkspace::Direct, &[], &["dir_b/"])],
        )
    })?;
    schedule(&st, &root, "s_iso_b")?;
    assert!(st.drain_timeout("s_iso_b", timeout));

    // 3) Wake task a to resume, then concurrently schedule disjoint c and overlapping overlap.
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_iso_a",
            "action": "wake-task",
            "task": "s_iso_a-a",
        }),
    )?;
    assert_eq!(started_rx.recv_timeout(timeout)?, "a");

    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_iso_c",
            &[
                ("c", TaskWorkspace::Direct, &[], &["dir_c/"]),
                ("overlap", TaskWorkspace::Direct, &[], &["dir_a/sub.txt"]),
            ],
        )
    })?;
    schedule(&st, &root, "s_iso_c")?;
    assert_eq!(started_rx.recv_timeout(timeout)?, "c");

    // Overlapping direct task must remain serialized behind resuming task a.
    st.read(|db| {
        let ov = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_iso_c-overlap'",
            [],
        )?;
        assert_eq!(ov["state"], "waiting", "{ov}");
        assert_eq!(ov["stage"], "等待主工作区释放", "{ov}");
        Ok(())
    })?;

    gate.release("a");
    gate.release("c");
    assert!(st.drain_timeout("s_iso_a", timeout));
    assert!(st.drain_timeout("s_iso_c", timeout));

    st.read(|db| -> Result<()> {
        let a = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_iso_a-a'",
            [],
        )?;
        assert_eq!(a["state"], "artifact_ready", "{a}");
        let a_att = field(&a, "current_attempt")?;
        let a_snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_iso_a' AND task='s_iso_a-a' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [a_att],
            |r| r.get(0),
        )?;
        assert_eq!(a_snap["beforeTree"], initial);
        assert_eq!(a_snap["paths"], json!(["dir_a"]));
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_iso_c-c'", [])?["state"],
            "artifact_ready"
        );
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_iso_c-overlap'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })?;

    let diff_a = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_iso_a",
            "action": "diff",
            "task": "s_iso_a-a",
        }),
    )?;
    let patch_a = field(&diff_a, "diff")?;
    assert!(
        patch_a.contains("dir_a/one.txt") && patch_a.contains("dir_a/two.txt"),
        "{patch_a}"
    );
    assert!(
        !patch_a.contains("dir_b/peer.txt")
            && !patch_a.contains("dir_c/c.txt")
            && !patch_a.contains("dir_a/sub.txt"),
        "{patch_a}"
    );

    let diff_c = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_iso_c",
            "action": "diff",
            "task": "s_iso_c-c",
        }),
    )?;
    let patch_c = field(&diff_c, "diff")?;
    assert!(patch_c.contains("dir_c/c.txt"), "{patch_c}");
    assert!(
        !patch_c.contains("dir_a/") && !patch_c.contains("dir_b/"),
        "{patch_c}"
    );

    let snap = snapshot(&st, &root)?;
    let find_task = |tid: &str| -> Result<Value> {
        snap["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == tid)
            .cloned()
            .with_context(|| format!("missing {tid}"))
    };
    let a_view = find_task("s_iso_a-a")?;
    assert_eq!(
        a_view["view"]["changedFiles"],
        json!([
            {"path": "dir_a/one.txt", "repoPath": "dir_a/one.txt", "kind": "add"},
            {"path": "dir_a/two.txt", "repoPath": "dir_a/two.txt", "kind": "add"},
        ])
    );
    assert_eq!(
        a_view["view"]["directSafety"]["paths"],
        json!(["dir_a/one.txt", "dir_a/two.txt"])
    );
    let c_view = find_task("s_iso_c-c")?;
    assert_eq!(
        c_view["view"]["changedFiles"],
        json!([{"path": "dir_c/c.txt", "repoPath": "dir_c/c.txt", "kind": "add"}])
    );
    let ov_view = find_task("s_iso_c-overlap")?;
    assert_eq!(
        ov_view["view"]["changedFiles"],
        json!([{"path": "dir_a/sub.txt", "repoPath": "dir_a/sub.txt", "kind": "add"}])
    );
    Ok(())
}

#[test]
fn direct_fork_retry_prefers_current_attempt_snapshot_over_parent_fork_fallback() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let fk1_rounds = Arc::new(AtomicUsize::new(0));
    let fk2_rounds = Arc::new(AtomicUsize::new(0));
    let fk3_rounds = Arc::new(AtomicUsize::new(0));
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let fk1_rounds = Arc::clone(&fk1_rounds);
        let fk2_rounds = Arc::clone(&fk2_rounds);
        let fk3_rounds = Arc::clone(&fk3_rounds);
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
                    "forked1" => {
                        let round = fk1_rounds.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-parent-1",
                                ..
                            }
                        ));
                        if round == 0 {
                            // Fail before writing thread/task_runs while keeping an unlisted edit.
                            fs::write(inv.dir.join("unlisted_extra.txt"), "extra\n")?;
                            bail!("failed before writing thread");
                        }
                        ensure!(round == 1);
                        fs::write(inv.dir.join("declared.txt"), "decl\n")?;
                        emit(json!({"kind": "thread", "thread": "th-forked-1"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("fork1 重试完成".into())
                    }
                    "forked2" => {
                        let round = fk2_rounds.fetch_add(1, Ordering::SeqCst);
                        match round {
                            0 => {
                                ensure!(matches!(
                                    session,
                                    process::AgentSession::Fork {
                                        thread: "th-parent-2",
                                        ..
                                    }
                                ));
                                emit(json!({"kind": "thread", "thread": "th-fk2-overflow"}));
                                fs::write(inv.dir.join("extra_rollover.txt"), "roll\n")?;
                                bail!("ContextWindowExceeded");
                            }
                            1 => {
                                // Compact rollover cleared task_runs; fail before opening a new thread.
                                ensure!(matches!(session, process::AgentSession::New));
                                bail!("compact turn failed before new thread");
                            }
                            2 => {
                                ensure!(matches!(
                                    session,
                                    process::AgentSession::Fork {
                                        thread: "th-parent-2",
                                        ..
                                    }
                                ));
                                emit(json!({"kind": "thread", "thread": "th-fk2-retry"}));
                                emit(json!({"kind": "turn_received"}));
                                Ok("fork2 滚动失败后重试完成".into())
                            }
                            other => bail!("unexpected forked2 round {other}"),
                        }
                    }
                    "forked3" => {
                        let round = fk3_rounds.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-parent-3",
                                ..
                            }
                        ));
                        if round == 0 {
                            fs::write(inv.dir.join("after_rb_fork.txt"), "fresh-edit\n")?;
                            bail!("failed before thread after fresh baseline");
                        }
                        ensure!(round == 1);
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_fk3-forked3'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_fk3' AND task='s_fk3-forked3' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                ev["files"]
                                    == json!([{"path": "after_rb_fork.txt", "kind": "add"}]),
                                "unexpected forked3 startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-fk3-retry"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("fork3 重试完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    let timeout = std::time::Duration::from_secs(20);

    // Subcase 1: Fork attempt wrote direct_snapshot and failed before task_runs -> retry prefers current_attempt.
    fs::write(repo.join("parent_out.txt"), "from-parent\n")?;
    let parent1_after = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s_fk1", &[])?;
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fk1' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = TaskSpec {
            key: "old1".into(),
            title: "父直改1".into(),
            delivery: "父直改1".into(),
            depends_on: Vec::new(),
            paths: vec!["old_only.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        let fork_spec = TaskSpec {
            key: "forked1".into(),
            title: "派生直改1".into(),
            delivery: "派生直改1".into(),
            depends_on: Vec::new(),
            paths: vec!["declared.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some("att-parent-1".into()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_fk1-old1','s_fk1',?1,'old1',?2,0,'artifact_ready',1,'att-parent-1',?3)",
            params![src, serde_json::to_string(&old_spec)?, root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_fk1-forked1','s_fk1',?1,'forked1',?2,1,'waiting',1)",
            params![src, serde_json::to_string(&fork_spec)?],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-parent-1','s_fk1-old1','th-parent-1','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_fk1",
            Some("s_fk1-old1"),
            Some("att-parent-1"),
            &json!({"kind": "turn_status", "thread": "th-parent-1", "turnId": "turn-parent-1", "status": "completed"}),
        )?;
        log(
            db,
            "s_fk1",
            Some("s_fk1-old1"),
            Some("att-parent-1"),
            &json!({"kind": "direct_snapshot", "beforeTree": initial, "afterTree": parent1_after}),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_fk1")?;
    assert!(st.drain_timeout("s_fk1", timeout));
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk1-forked1'",
            [],
        )?;
        assert_eq!(row["state"], "resume_failed", "{row}");
        let att = field(&row, "current_attempt")?;
        let runs: i64 = db.query_row(
            "SELECT count(*) FROM task_runs WHERE attempt=?",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(runs, 0, "round 0 must have no task_runs row");
        Ok(())
    })?;
    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk1", "action": "retry", "task": "s_fk1-forked1"}),
    )?;
    assert!(st.drain_timeout("s_fk1", timeout));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk1-forked1'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_fk1' AND task='s_fk1-forked1' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(
            snap.get("paths").is_none(),
            "current_attempt snapshot must not self-trigger concurrent clipping: {snap}"
        );
        Ok(())
    })?;
    let diff1 = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk1", "action": "diff", "task": "s_fk1-forked1"}),
    )?;
    let patch1 = field(&diff1, "diff")?;
    assert!(
        patch1.contains("parent_out.txt")
            && patch1.contains("unlisted_extra.txt")
            && patch1.contains("declared.txt"),
        "{patch1}"
    );
    let snap1 = snapshot(&st, &root)?;
    let fk1_view = snap1["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_fk1-forked1")
        .context("missing s_fk1-forked1")?;
    assert_eq!(
        fk1_view["view"]["changedFiles"],
        json!([
            {"path": "declared.txt", "repoPath": "declared.txt", "kind": "add"},
            {"path": "parent_out.txt", "repoPath": "parent_out.txt", "kind": "add"},
            {"path": "unlisted_extra.txt", "repoPath": "unlisted_extra.txt", "kind": "add"},
        ])
    );

    // Subcase 2: Fork attempt triggers compact rollover (clear_attempt_task_run) then fails -> retry uses current_attempt.
    let base2_tree = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s_fk2", &[])?;
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fk2' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = TaskSpec {
            key: "old2".into(),
            title: "父直改2".into(),
            delivery: "父直改2".into(),
            depends_on: Vec::new(),
            paths: vec!["declared2.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        let fork_spec = TaskSpec {
            key: "forked2".into(),
            title: "派生直改2".into(),
            delivery: "派生直改2".into(),
            depends_on: Vec::new(),
            paths: vec!["declared2.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some("att-parent-2".into()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_fk2-old2','s_fk2',?1,'old2',?2,0,'artifact_ready',1,'att-parent-2',?3)",
            params![src, serde_json::to_string(&old_spec)?, root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_fk2-forked2','s_fk2',?1,'forked2',?2,1,'waiting',1)",
            params![src, serde_json::to_string(&fork_spec)?],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-parent-2','s_fk2-old2','th-parent-2','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_fk2",
            Some("s_fk2-old2"),
            Some("att-parent-2"),
            &json!({"kind": "turn_status", "thread": "th-parent-2", "turnId": "turn-parent-2", "status": "completed"}),
        )?;
        log(
            db,
            "s_fk2",
            Some("s_fk2-old2"),
            Some("att-parent-2"),
            &json!({"kind": "direct_snapshot", "beforeTree": base2_tree, "afterTree": base2_tree}),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_fk2")?;
    assert!(st.drain_timeout("s_fk2", timeout));
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk2-forked2'",
            [],
        )?;
        assert_eq!(row["state"], "failed", "{row}");
        let att = field(&row, "current_attempt")?;
        let runs: i64 = db.query_row(
            "SELECT count(*) FROM task_runs WHERE attempt=?",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(runs, 0, "rollover must have cleared task_runs");
        Ok(())
    })?;
    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk2", "action": "retry", "task": "s_fk2-forked2"}),
    )?;
    assert!(st.drain_timeout("s_fk2", timeout));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk2-forked2'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_fk2' AND task='s_fk2-forked2' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], base2_tree);
        assert!(
            snap.get("paths").is_none(),
            "rollover retry must not self-trigger concurrent clipping: {snap}"
        );
        Ok(())
    })?;
    let diff2 = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk2", "action": "diff", "task": "s_fk2-forked2"}),
    )?;
    assert!(field(&diff2, "diff")?.contains("extra_rollover.txt"));

    // Subcase 3: Parent attempt had direct_rollback; Fork current_attempt captured fresh baseline,
    // edited after_rb_fork.txt, and failed before task_runs -> retry keeps current_attempt baseline.
    let fresh3_tree = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s_fk3", &[])?;
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fk3' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = TaskSpec {
            key: "old3".into(),
            title: "父直改3".into(),
            delivery: "父直改3".into(),
            depends_on: Vec::new(),
            paths: vec!["after_rb_fork.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        let fork_spec = TaskSpec {
            key: "forked3".into(),
            title: "派生直改3".into(),
            delivery: "派生直改3".into(),
            depends_on: Vec::new(),
            paths: vec!["after_rb_fork.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some("att-parent-3".into()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_fk3-old3','s_fk3',?1,'old3',?2,0,'artifact_ready',1,'att-parent-3',?3)",
            params![src, serde_json::to_string(&old_spec)?, root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_fk3-forked3','s_fk3',?1,'forked3',?2,1,'waiting',1)",
            params![src, serde_json::to_string(&fork_spec)?],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-parent-3','s_fk3-old3','th-parent-3','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_fk3",
            Some("s_fk3-old3"),
            Some("att-parent-3"),
            &json!({"kind": "turn_status", "thread": "th-parent-3", "turnId": "turn-parent-3", "status": "completed"}),
        )?;
        log(
            db,
            "s_fk3",
            Some("s_fk3-old3"),
            Some("att-parent-3"),
            &json!({"kind": "direct_snapshot", "beforeTree": initial, "afterTree": fresh3_tree}),
        )?;
        log(
            db,
            "s_fk3",
            Some("s_fk3-old3"),
            Some("att-parent-3"),
            &json!({"kind": "direct_rollback", "beforeTree": initial, "afterTree": fresh3_tree, "force": false, "paths": []}),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_fk3")?;
    assert!(st.drain_timeout("s_fk3", timeout));
    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk3", "action": "retry", "task": "s_fk3-forked3"}),
    )?;
    assert!(st.drain_timeout("s_fk3", timeout));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk3-forked3'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_fk3' AND task='s_fk3-forked3' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], fresh3_tree);
        assert_ne!(snap["afterTree"], fresh3_tree);
        Ok(())
    })?;
    let diff3 = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk3", "action": "diff", "task": "s_fk3-forked3"}),
    )?;
    assert!(field(&diff3, "diff")?.contains("after_rb_fork.txt"));
    let snap3 = snapshot(&st, &root)?;
    let fk3_view = snap3["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_fk3-forked3")
        .context("missing s_fk3-forked3")?;
    assert_eq!(
        fk3_view["view"]["changedFiles"],
        json!([{"path": "after_rb_fork.txt", "repoPath": "after_rb_fork.txt", "kind": "add"}])
    );
    assert_eq!(fk3_view["view"]["directSafety"]["canRollback"], json!(true));
    assert_eq!(fk1_rounds.load(Ordering::SeqCst), 2);
    assert_eq!(fk2_rounds.load(Ordering::SeqCst), 3);
    assert_eq!(fk3_rounds.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn direct_reuse_attempt_from_solo_task_preserves_both_scopes_under_concurrent_clipping_and_ops()
-> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let gate = Arc::new(MockGate::new());
    let (signal_tx, signal_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, cancel, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                match field(&tail, "key")? {
                    "old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                        fs::write(inv.dir.join("old_unlisted.txt"), "old-unlisted\n")?;
                        emit(json!({"kind": "thread", "thread": "th-clip-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-clip-old",
                            "turnId": "turn-clip-old",
                            "status": "completed"
                        }));
                        Ok("单跑原任务完成".into())
                    }
                    "replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-clip-old",
                                ..
                            }
                        ));
                        signal_tx.send("replaced_started".to_owned())?;
                        gate.wait("replaced_write", cancel)?;
                        fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                        signal_tx.send("replaced_written".to_owned())?;
                        gate.wait("replaced_finish", cancel)?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("替换任务新增 new_b.txt".into())
                    }
                    "peer" => {
                        fs::write(inv.dir.join("peer.txt"), "peer-only\n")?;
                        signal_tx.send("peer_written".to_owned())?;
                        gate.wait("peer_finish", cancel)?;
                        emit(json!({"kind": "thread", "thread": "th-clip-peer"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("并发任务完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(20);

    // 1) Solo direct task completes without narrowed paths.
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_clip",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_clip-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_clip")?;
    assert!(st.drain_timeout("s_clip", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_clip-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_clip' AND task='s_clip-old' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(snap.get("paths").is_none());
        Ok(att)
    })?;

    // 2) Replace with bounded narrow paths (only new_b.txt) and start alone so opening snapshot records clipPaths.
    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_clip-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_clip'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "替换直改任务".into(),
            delivery: "继承原单跑基线并新增文件".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_clip-replaced','s_clip',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_clip")?;
    assert_eq!(signal_rx.recv_timeout(timeout)?, "replaced_started");

    st.read(|db| -> Result<()> {
        let att: String = db.query_row(
            "SELECT current_attempt FROM tasks WHERE id='s_clip-replaced'",
            [],
            |r| r.get(0),
        )?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_clip' AND task='s_clip-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(snap.get("paths").is_none(), "{snap}");
        let clip_paths: Vec<&str> = snap["clipPaths"]
            .as_array()
            .context("missing clipPaths")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(clip_paths.contains(&"old_a.txt"), "{clip_paths:?}");
        assert!(clip_paths.contains(&"old_unlisted.txt"), "{clip_paths:?}");
        assert!(clip_paths.contains(&"new_b.txt"), "{clip_paths:?}");
        Ok(())
    })?;

    // Rival targeting source task's path must be serialized by running clipPaths scope.
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_rival",
            &[("rival", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )
    })?;
    schedule(&st, &root, "s_rival")?;
    st.read(|db| {
        let rival = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_rival-rival'",
            [],
        )?;
        assert_eq!(rival["state"], "waiting", "{rival}");
        assert_eq!(rival["stage"], "等待主工作区释放", "{rival}");
        Ok(())
    })?;
    st.write(&root, |db| {
        db.execute("UPDATE tasks SET enabled=0 WHERE id='s_rival-rival'", [])?;
        db.execute("UPDATE sessions SET state='stopped' WHERE id='s_rival'", [])?;
        Ok(())
    })?;

    // Disjoint peer starts concurrently while replaced is running.
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_peer",
            &[("peer", TaskWorkspace::Direct, &[], &["peer.txt"])],
        )
    })?;
    schedule(&st, &root, "s_peer")?;
    assert_eq!(signal_rx.recv_timeout(timeout)?, "peer_written");

    gate.release("replaced_write");
    assert_eq!(signal_rx.recv_timeout(timeout)?, "replaced_written");

    // Live /diff must use clipPaths: includes source edits + new edit, excludes peer.txt.
    let live_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "diff", "task": "s_clip-replaced"}),
    )?;
    let live_patch = field(&live_diff, "diff")?;
    assert!(
        live_patch.contains("old_a.txt")
            && live_patch.contains("old_unlisted.txt")
            && live_patch.contains("new_b.txt"),
        "{live_patch}"
    );
    assert!(!live_patch.contains("peer.txt"), "{live_patch}");
    let live_index = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "diff", "task": "s_clip-replaced", "indexOnly": true}),
    )?;
    let mut live_paths: Vec<&str> = live_index["files"]
        .as_array()
        .context("files array")?
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    live_paths.sort();
    assert_eq!(live_paths, vec!["new_b.txt", "old_a.txt", "old_unlisted.txt"]);

    gate.release("replaced_finish");
    gate.release("peer_finish");
    assert!(st.drain_timeout("s_clip", timeout));
    assert!(st.drain_timeout("s_peer", timeout));

    // Completed snapshot, /diff, changedFiles, promote-direct, and rollback-direct-task all preserve both scopes.
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_clip-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_clip' AND task='s_clip-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(snap.get("clipPaths").is_none(), "{snap}");
        assert!(snap.get("turnBeforeTree").is_none(), "{snap}");
        let mut paths: Vec<&str> = snap["paths"]
            .as_array()
            .context("final paths")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["new_b.txt", "old_a.txt", "old_unlisted.txt"]);
        Ok(())
    })?;

    let done_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "diff", "task": "s_clip-replaced"}),
    )?;
    let done_patch = field(&done_diff, "diff")?;
    assert!(
        done_patch.contains("old_a.txt")
            && done_patch.contains("old_unlisted.txt")
            && done_patch.contains("new_b.txt"),
        "{done_patch}"
    );
    assert!(!done_patch.contains("peer.txt"), "{done_patch}");

    let snap_done = snapshot(&st, &root)?;
    let replaced_view = snap_done["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_clip-replaced")
        .context("missing s_clip-replaced")?;
    assert_eq!(
        replaced_view["view"]["changedFiles"],
        json!([
            {"path": "new_b.txt", "repoPath": "new_b.txt", "kind": "add"},
            {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
            {"path": "old_unlisted.txt", "repoPath": "old_unlisted.txt", "kind": "add"},
        ])
    );

    let promoted = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "promote-direct", "task": "s_clip-replaced"}),
    )?;
    let cand_sha = field(&promoted, "candidate")?.to_owned();
    assert!(st.drain_timeout("s_clip", timeout));
    let mut cand_files: Vec<String> = git(&repo, &["diff", "--name-only", &base, &cand_sha])?
        .lines()
        .map(str::to_owned)
        .collect();
    cand_files.sort();
    assert_eq!(cand_files, vec!["new_b.txt", "old_a.txt", "old_unlisted.txt"]);

    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "rollback-direct-task", "task": "s_clip-replaced"}),
    )?;
    assert!(!repo.join("old_a.txt").exists());
    assert!(!repo.join("old_unlisted.txt").exists());
    assert!(!repo.join("new_b.txt").exists());
    assert!(repo.join("peer.txt").is_file());
    Ok(())
}

#[test]
fn direct_reuse_attempt_whole_repo_replacement_over_narrow_baseline_keeps_new_and_old_changes()
-> Result<()> {
    let cases: [(&str, Vec<String>); 2] = [
        ("empty", Vec::new()),
        ("dot", vec![".".to_owned()]),
    ];

    for (label, whole_paths) in cases {
        let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
        fs::write(repo.join("base.txt"), "base\n")?;
        git(&repo, &["add", "base.txt"])?;
        git(&repo, &["commit", "-m", "seed base"])?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let initial = project::snapshot_working_tree(&repo)?;

        let gate = Arc::new(MockGate::new());
        let (written_tx, written_rx) = std::sync::mpsc::channel();
        let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
        {
            let gate = Arc::clone(&gate);
            let state_slot = Arc::clone(&state_slot);
            Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
                move |_, inv, session, _, _, cancel, emit| {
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
                            fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                            fs::write(inv.dir.join("peer.txt"), "historical-peer\n")?;
                            st_ref.write_silent(|db| {
                                log(
                                    db,
                                    "s_whole",
                                    Some("peer"),
                                    Some("peer-run"),
                                    &json!({"kind": "direct_snapshot"}),
                                )
                            })?;
                            emit(json!({"kind": "thread", "thread": "th-whole-old"}));
                            emit(json!({"kind": "turn_received"}));
                            emit(json!({
                                "kind": "turn_status",
                                "thread": "th-whole-old",
                                "turnId": "turn-whole-old",
                                "status": "completed"
                            }));
                            Ok("窄范围原任务完成".into())
                        }
                        "replaced" => {
                            ensure!(matches!(
                                session,
                                process::AgentSession::Resume {
                                    thread: "th-whole-old",
                                    ..
                                }
                            ));
                            fs::write(inv.dir.join("outside_new.txt"), "outside-edit\n")?;
                            written_tx.send(())?;
                            gate.wait("finish", cancel)?;
                            emit(json!({"kind": "turn_received"}));
                            Ok("整仓替换任务完成".into())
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
                "s_whole",
                &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
            )?;
            Ok(db.query_row(
                "SELECT source FROM tasks WHERE id='s_whole-old'",
                [],
                |r| r.get(0),
            )?)
        })?;
        schedule(&st, &root, "s_whole")?;
        assert!(st.drain_timeout("s_whole", timeout), "{label}");
        let old_att: String = st.read(|db| {
            let task = one(
                db,
                "SELECT state, current_attempt FROM tasks WHERE id='s_whole-old'",
                [],
            )?;
            assert_eq!(task["state"], "artifact_ready", "{label}: {task}");
            let att = field(&task, "current_attempt")?.to_owned();
            let snap: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement='s_whole' AND task='s_whole-old' AND attempt=?
                   AND json_extract(event,'$.kind')='direct_snapshot'
                 ORDER BY id DESC LIMIT 1",
                [&att],
                |r| r.get(0),
            )?;
            assert_eq!(snap["paths"], json!(["old_a.txt"]), "{label}");
            Ok(att)
        })?;

        st.write(&root, |db| {
            db.execute(
                "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_whole-old'",
                [],
            )?;
            db.execute(
                "UPDATE sessions SET state='running', error=NULL WHERE id='s_whole'",
                [],
            )?;
            let replaced_spec = TaskSpec {
                key: "replaced".into(),
                title: "整仓替换直改".into(),
                delivery: "整仓范围替换窄基线".into(),
                depends_on: Vec::new(),
                paths: whole_paths,
                reuse_paths: Vec::new(),
                reuse_attempt: Some(old_att.clone()),
                fork_from: None,
                skills: Vec::new(),
                workspace: TaskWorkspace::Direct,
            };
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES('s_whole-replaced','s_whole',?1,'replaced',?2,1,'waiting')",
                params![source, serde_json::to_string(&replaced_spec)?],
            )?;
            Ok(())
        })?;

        schedule(&st, &root, "s_whole")?;
        written_rx.recv_timeout(timeout)?;

        // Opening snapshot records both inherited narrow paths and turnBeforeTree.
        st.read(|db| -> Result<()> {
            let att: String = db.query_row(
                "SELECT current_attempt FROM tasks WHERE id='s_whole-replaced'",
                [],
                |r| r.get(0),
            )?;
            let snap: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement='s_whole' AND task='s_whole-replaced' AND attempt=?
                   AND json_extract(event,'$.kind')='direct_snapshot'
                 ORDER BY id DESC LIMIT 1",
                [att],
                |r| r.get(0),
            )?;
            assert_eq!(snap["beforeTree"], initial, "{label}");
            assert_eq!(snap["paths"], json!(["old_a.txt"]), "{label}");
            assert!(
                snap["turnBeforeTree"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty()),
                "{label}: {snap}"
            );
            Ok(())
        })?;

        // Live /diff (full, indexOnly, single-file) includes old_a.txt and outside_new.txt, excludes peer.txt.
        let live_diff = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "diff", "task": "s_whole-replaced"}),
        )?;
        let live_patch = field(&live_diff, "diff")?;
        assert!(
            live_patch.contains("old_a.txt") && live_patch.contains("outside_new.txt"),
            "{label}: {live_patch}"
        );
        assert!(!live_patch.contains("peer.txt"), "{label}: {live_patch}");
        let live_index = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "diff", "task": "s_whole-replaced", "indexOnly": true}),
        )?;
        let mut live_paths: Vec<&str> = live_index["files"]
            .as_array()
            .context("files array")?
            .iter()
            .filter_map(|f| f["path"].as_str())
            .collect();
        live_paths.sort();
        assert_eq!(live_paths, vec!["old_a.txt", "outside_new.txt"], "{label}");
        let live_peer = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "diff", "task": "s_whole-replaced", "file": "peer.txt"}),
        )?;
        assert_eq!(live_peer["diff"], json!(""), "{label}");

        gate.release("finish");
        assert!(st.drain_timeout("s_whole", timeout), "{label}");

        // Final direct_snapshot persists unioned paths and omits turnBeforeTree.
        st.read(|db| -> Result<()> {
            let task = one(
                db,
                "SELECT state, current_attempt FROM tasks WHERE id='s_whole-replaced'",
                [],
            )?;
            assert_eq!(task["state"], "artifact_ready", "{label}: {task}");
            let att = field(&task, "current_attempt")?;
            let snap: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement='s_whole' AND task='s_whole-replaced' AND attempt=?
                   AND json_extract(event,'$.kind')='direct_snapshot'
                 ORDER BY id DESC LIMIT 1",
                [att],
                |r| r.get(0),
            )?;
            assert_eq!(snap["beforeTree"], initial, "{label}");
            assert!(snap.get("turnBeforeTree").is_none(), "{label}: {snap}");
            assert_eq!(
                snap["paths"],
                json!(["old_a.txt", "outside_new.txt"]),
                "{label}"
            );
            Ok(())
        })?;

        let done_diff = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "diff", "task": "s_whole-replaced"}),
        )?;
        let done_patch = field(&done_diff, "diff")?;
        assert!(
            done_patch.contains("old_a.txt") && done_patch.contains("outside_new.txt"),
            "{label}: {done_patch}"
        );
        assert!(!done_patch.contains("peer.txt"), "{label}: {done_patch}");

        let snap_done = snapshot(&st, &root)?;
        let view = snap_done["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == "s_whole-replaced")
            .context("missing s_whole-replaced")?;
        assert_eq!(
            view["view"]["changedFiles"],
            json!([
                {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
                {"path": "outside_new.txt", "repoPath": "outside_new.txt", "kind": "add"},
            ]),
            "{label}"
        );
        assert_eq!(view["view"]["directSafety"]["changedCount"], json!(2), "{label}");

        let _ = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "rollback-direct-task", "task": "s_whole-replaced"}),
        )?;
        assert!(!repo.join("old_a.txt").exists(), "{label}");
        assert!(!repo.join("outside_new.txt").exists(), "{label}");
        assert!(repo.join("peer.txt").is_file(), "{label}");
    }
    Ok(())
}

#[test]
fn direct_reuse_attempt_is_blocked_when_competing_task_already_holds_source_path() -> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let gate = Arc::new(MockGate::new());
    let (signal_tx, signal_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, cancel, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                match field(&tail, "key")? {
                    "old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                        emit(json!({"kind": "thread", "thread": "th-rev-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-rev-old",
                            "turnId": "turn-rev-old",
                            "status": "completed"
                        }));
                        Ok("原直改完成".into())
                    }
                    "rival" => {
                        fs::write(inv.dir.join("rival_side.txt"), "rival\n")?;
                        signal_tx.send("rival_started".to_owned())?;
                        gate.wait("rival_finish", cancel)?;
                        emit(json!({"kind": "thread", "thread": "th-rev-rival"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("竞争直改完成".into())
                    }
                    "replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-rev-old",
                                ..
                            }
                        ));
                        signal_tx.send("replaced_started".to_owned())?;
                        fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("替换直改完成".into())
                    }
                    "same_old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("same_old.txt"), "same-old\n")?;
                        emit(json!({"kind": "thread", "thread": "th-same-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-same-old",
                            "turnId": "turn-same-old",
                            "status": "completed"
                        }));
                        Ok("同会话原直改完成".into())
                    }
                    "same_rival" => {
                        fs::write(inv.dir.join("same_rival.txt"), "same-rival\n")?;
                        signal_tx.send("same_rival_started".to_owned())?;
                        gate.wait("same_rival_finish", cancel)?;
                        emit(json!({"kind": "thread", "thread": "th-same-rival"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("同会话竞争直改完成".into())
                    }
                    "same_replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-same-old",
                                ..
                            }
                        ));
                        signal_tx.send("same_replaced_started".to_owned())?;
                        fs::write(inv.dir.join("same_new.txt"), "same-new\n")?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("同会话替换直改完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(20);

    // Part A: Cross-session reverse order - competing direct task holds old_a.txt before reuseAttempt schedules.
    let source_a = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_rev",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_rev-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_rev")?;
    assert!(st.drain_timeout("s_rev", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_rev-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_rev-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_rev'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "反向替换直改".into(),
            delivery: "继承原直改基线并新增 new_b.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_rev-replaced','s_rev',?1,'replaced',?2,1,'waiting')",
            params![source_a, serde_json::to_string(&replaced_spec)?],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_rev_rival",
            &[(
                "rival",
                TaskWorkspace::Direct,
                &[],
                &["old_a.txt", "rival_side.txt"],
            )],
        )?;
        Ok(())
    })?;

    // Start competing direct task holding old_a.txt FIRST.
    schedule(&st, &root, "s_rev_rival")?;
    assert_eq!(signal_rx.recv_timeout(timeout)?, "rival_started");

    // Scheduling reuseAttempt task (narrow def.paths=["new_b.txt"], inherited old_a.txt) must block.
    schedule(&st, &root, "s_rev")?;
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_rev-replaced'",
            [],
        )?;
        assert_eq!(row["state"], "waiting", "{row}");
        assert_eq!(row["stage"], "等待主工作区释放", "{row}");
        Ok(())
    })?;
    assert!(
        signal_rx.try_recv().is_err(),
        "replaced must not start while competing task holds old_a.txt"
    );

    // Release rival -> completes -> automatically wakes s_rev -> replaced runs cleanly with isolation.
    gate.release("rival_finish");
    assert_eq!(signal_rx.recv_timeout(timeout)?, "replaced_started");
    assert!(st.drain_timeout("s_rev_rival", timeout));
    assert!(st.drain_timeout("s_rev", timeout));

    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_rev-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_rev' AND task='s_rev-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        let mut paths: Vec<&str> = snap["paths"]
            .as_array()
            .context("final paths")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["new_b.txt", "old_a.txt"]);
        Ok(())
    })?;
    let diff_rev = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_rev", "action": "diff", "task": "s_rev-replaced"}),
    )?;
    let patch_rev = field(&diff_rev, "diff")?;
    assert!(
        patch_rev.contains("old_a.txt") && patch_rev.contains("new_b.txt"),
        "{patch_rev}"
    );
    assert!(!patch_rev.contains("rival_side.txt"), "{patch_rev}");
    let snap_rev = snapshot(&st, &root)?;
    let rev_view = snap_rev["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_rev-replaced")
        .context("missing s_rev-replaced")?;
    assert_eq!(
        rev_view["view"]["changedFiles"],
        json!([
            {"path": "new_b.txt", "repoPath": "new_b.txt", "kind": "add"},
            {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
        ])
    );

    // Part B: Same-session batch reverse order - competing task ordered ahead of reuseAttempt in one schedule().
    let before_same = project::snapshot_working_tree(&repo)?;
    let source_b = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_same",
            &[("same_old", TaskWorkspace::Direct, &[], &["same_old.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_same-same_old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_same")?;
    assert!(st.drain_timeout("s_same", timeout));
    let same_old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_same-same_old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_same-same_old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_same'",
            [],
        )?;
        let rival_spec = TaskSpec {
            key: "same_rival".into(),
            title: "同批竞争直改".into(),
            delivery: "先占用 same_old.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["same_old.txt".into(), "same_rival.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        let replaced_spec = TaskSpec {
            key: "same_replaced".into(),
            title: "同批替换直改".into(),
            delivery: "继承 same_old.txt 并新增 same_new.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["same_new.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(same_old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_same-same_rival','s_same',?1,'same_rival',?2,1,'waiting')",
            params![source_b, serde_json::to_string(&rival_spec)?],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_same-same_replaced','s_same',?1,'same_replaced',?2,2,'waiting')",
            params![source_b, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_same")?;
    assert_eq!(signal_rx.recv_timeout(timeout)?, "same_rival_started");
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_same-same_replaced'",
            [],
        )?;
        assert_eq!(row["state"], "waiting", "{row}");
        assert_eq!(row["stage"], "等待主工作区释放", "{row}");
        Ok(())
    })?;
    assert!(
        signal_rx.try_recv().is_err(),
        "same_replaced must stay blocked in the same schedule batch"
    );

    gate.release("same_rival_finish");
    assert_eq!(signal_rx.recv_timeout(timeout)?, "same_replaced_started");
    assert!(st.drain_timeout("s_same", timeout));

    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_same-same_replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_same' AND task='s_same-same_replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], before_same);
        let mut paths: Vec<&str> = snap["paths"]
            .as_array()
            .context("final paths")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["same_new.txt", "same_old.txt"]);
        Ok(())
    })?;
    let diff_same = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_same", "action": "diff", "task": "s_same-same_replaced"}),
    )?;
    let patch_same = field(&diff_same, "diff")?;
    assert!(
        patch_same.contains("same_old.txt") && patch_same.contains("same_new.txt"),
        "{patch_same}"
    );
    assert!(!patch_same.contains("same_rival.txt"), "{patch_same}");
    let snap_same = snapshot(&st, &root)?;
    let same_view = snap_same["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_same-same_replaced")
        .context("missing s_same-same_replaced")?;
    assert_eq!(
        same_view["view"]["changedFiles"],
        json!([
            {"path": "same_new.txt", "repoPath": "same_new.txt", "kind": "add"},
            {"path": "same_old.txt", "repoPath": "same_old.txt", "kind": "add"},
        ])
    );
    Ok(())
}

#[test]
fn direct_scopes_blocks_competing_session_during_startup_window_before_snapshot() -> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
        move |_, inv, session, _, _, _, emit| {
            let tail: Value =
                serde_json::from_str(inv.prompt.lines().last().context("missing tail json")?)?;
            match field(&tail, "key")? {
                "old" => {
                    ensure!(matches!(session, process::AgentSession::New));
                    fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                    emit(json!({"kind": "thread", "thread": "th-win-old"}));
                    emit(json!({"kind": "turn_received"}));
                    emit(json!({
                        "kind": "turn_status",
                        "thread": "th-win-old",
                        "turnId": "turn-win-old",
                        "status": "completed"
                    }));
                    Ok("原直改完成".into())
                }
                "replaced" => {
                    ensure!(matches!(
                        session,
                        process::AgentSession::Resume {
                            thread: "th-win-old",
                            ..
                        }
                    ));
                    ensure!(!inv.dir.join("rival_side.txt").exists());
                    fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                    emit(json!({"kind": "turn_received"}));
                    Ok("替换直改完成".into())
                }
                "rival" => {
                    ensure!(
                        inv.dir.join("old_a.txt").is_file() && inv.dir.join("new_b.txt").is_file(),
                        "rival must only start after replaced completes"
                    );
                    fs::write(inv.dir.join("rival_side.txt"), "rival\n")?;
                    emit(json!({"kind": "thread", "thread": "th-win-rival"}));
                    emit(json!({"kind": "turn_received"}));
                    Ok("竞争直改完成".into())
                }
                other => bail!("unexpected key {other}"),
            }
        },
    ));

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(20);

    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_win_a",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_win_a-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_win_a")?;
    assert!(st.drain_timeout("s_win_a", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_win_a-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_win_a-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_win_a'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "启动窗口替换直改".into(),
            delivery: "继承 old_a.txt 并新增 new_b.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_win_a-replaced','s_win_a',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_win_b",
            &[(
                "rival",
                TaskWorkspace::Direct,
                &[],
                &["old_a.txt", "rival_side.txt"],
            )],
        )?;
        Ok(())
    })?;

    // Hold the direct-snapshot gate so session A stays in state='running' before writing direct_snapshot.
    let snapshot_gate = st.gate("direct-snapshot", &root);
    let snapshot_guard = snapshot_gate
        .lock()
        .expect("direct snapshot lock poisoned");

    schedule(&st, &root, "s_win_a")?;
    st.read(|db| -> Result<()> {
        let row = one(
            db,
            "SELECT state, stage, current_attempt FROM tasks WHERE id='s_win_a-replaced'",
            [],
        )?;
        assert_eq!(row["state"], "running", "{row}");
        assert_eq!(row["stage"], "捕获主工作区快照", "{row}");
        let att = field(&row, "current_attempt")?;
        assert!(
            !has_attempt_direct_snapshot(db, "s_win_a", "s_win_a-replaced", att)?,
            "new attempt must not have direct_snapshot yet while lock is held"
        );
        Ok(())
    })?;

    // Schedule session B while session A still lacks direct_snapshot: must be blocked on inherited old_a.txt.
    schedule(&st, &root, "s_win_b")?;
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_win_b-rival'",
            [],
        )?;
        assert_eq!(row["state"], "waiting", "{row}");
        assert_eq!(row["stage"], "等待主工作区释放", "{row}");
        Ok(())
    })?;

    drop(snapshot_guard);
    assert!(st.drain_timeout("s_win_a", timeout));
    assert!(st.drain_timeout("s_win_b", timeout));

    st.read(|db| -> Result<()> {
        let a = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_win_a-replaced'",
            [],
        )?;
        assert_eq!(a["state"], "artifact_ready", "{a}");
        let a_att = field(&a, "current_attempt")?;
        let a_snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_win_a' AND task='s_win_a-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [a_att],
            |r| r.get(0),
        )?;
        assert_eq!(a_snap["beforeTree"], initial);
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_win_b-rival'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })?;

    let diff_a = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_win_a", "action": "diff", "task": "s_win_a-replaced"}),
    )?;
    let patch_a = field(&diff_a, "diff")?;
    assert!(
        patch_a.contains("old_a.txt") && patch_a.contains("new_b.txt"),
        "{patch_a}"
    );
    assert!(!patch_a.contains("rival_side.txt"), "{patch_a}");

    let diff_b = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_win_b", "action": "diff", "task": "s_win_b-rival"}),
    )?;
    let patch_b = field(&diff_b, "diff")?;
    assert!(patch_b.contains("rival_side.txt"), "{patch_b}");
    assert!(
        !patch_b.contains("old_a.txt") && !patch_b.contains("new_b.txt"),
        "{patch_b}"
    );

    let snap = snapshot(&st, &root)?;
    let find_task = |tid: &str| -> Result<Value> {
        snap["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == tid)
            .cloned()
            .with_context(|| format!("missing {tid}"))
    };
    assert_eq!(
        find_task("s_win_a-replaced")?["view"]["changedFiles"],
        json!([
            {"path": "new_b.txt", "repoPath": "new_b.txt", "kind": "add"},
            {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
        ])
    );
    assert_eq!(
        find_task("s_win_b-rival")?["view"]["changedFiles"],
        json!([{"path": "rival_side.txt", "repoPath": "rival_side.txt", "kind": "add"}])
    );
    Ok(())
}

#[test]
fn direct_reuse_attempt_interrupted_before_snapshot_retains_source_baseline_on_retry() -> Result<()>
{
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let state_slot = Arc::clone(&state_slot);
        let initial_for_mock = initial.clone();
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
                        fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                        emit(json!({"kind": "thread", "thread": "th-int-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-int-old",
                            "turnId": "turn-int-old",
                            "status": "completed"
                        }));
                        Ok("原任务完成".into())
                    }
                    "replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-int-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_int-replaced'",
                                [],
                                |r| r.get(0),
                            )?;
                            let snap: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_int' AND task='s_int-replaced' AND attempt=?
                                   AND json_extract(event,'$.kind')='direct_snapshot'
                                 ORDER BY id DESC LIMIT 1",
                                [&att],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                snap["beforeTree"] == initial_for_mock,
                                "lost source beforeTree: {snap}"
                            );
                            let clip_paths: Vec<&str> = snap["clipPaths"]
                                .as_array()
                                .context("missing clipPaths on retry")?
                                .iter()
                                .filter_map(Value::as_str)
                                .collect();
                            ensure!(
                                clip_paths.contains(&"old_a.txt")
                                    && clip_paths.contains(&"new_b.txt"),
                                "unexpected clipPaths: {clip_paths:?}"
                            );
                            let files_ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_int' AND task='s_int-replaced' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [&att],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                files_ev["replace"] == true
                                    && files_ev["files"]
                                        == json!([{"path": "old_a.txt", "kind": "add"}]),
                                "unexpected startup files: {files_ev}"
                            );
                            Ok(())
                        })?;
                        fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("中断后重试完成".into())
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
            "s_int",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_int-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_int")?;
    assert!(st.drain_timeout("s_int", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_int-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_int-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_int'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "中断恢复替换直改".into(),
            delivery: "首轮未落盘快照中断后重试仍保留源基线".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_int-replaced','s_int',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;

    // Interrupt first attempt while blocked on direct-snapshot lock (task_runs written, no direct_snapshot yet).
    let snapshot_gate = st.gate("direct-snapshot", &root);
    let snapshot_guard = snapshot_gate
        .lock()
        .expect("direct snapshot lock poisoned");
    schedule(&st, &root, "s_int")?;
    let att1 = st.read(|db| -> Result<String> {
        let row = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_int-replaced'",
            [],
        )?;
        assert_eq!(row["state"], "running", "{row}");
        let att = field(&row, "current_attempt")?.to_owned();
        let runs: i64 = db.query_row(
            "SELECT count(*) FROM task_runs WHERE attempt=? AND task='s_int-replaced'",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(runs, 1, "in-place resume must have written task_runs for att1");
        assert!(!has_attempt_direct_snapshot(
            db,
            "s_int",
            "s_int-replaced",
            &att,
        )?);
        Ok(att)
    })?;

    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_int", "action": "stop-task", "task": "s_int-replaced"}),
    )?;
    drop(snapshot_guard);
    assert!(st.drain_timeout("s_int", timeout));

    st.read(|db| -> Result<()> {
        let row = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_int-replaced'",
            [],
        )?;
        assert_eq!(row["state"], "stopped", "{row}");
        assert_eq!(row["current_attempt"], att1);
        assert!(
            !has_attempt_direct_snapshot(db, "s_int", "s_int-replaced", &att1)?,
            "stopped attempt must still have no direct_snapshot"
        );
        Ok(())
    })?;

    // Retry must skip snapshotless att1 and fall back to reuse_attempt (old_att) baseline, scope, and files.
    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_int", "action": "retry", "task": "s_int-replaced"}),
    )?;
    assert!(st.drain_timeout("s_int", timeout));

    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_int-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att2 = field(&task, "current_attempt")?;
        assert_ne!(att2, att1);
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_int' AND task='s_int-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att2],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_ne!(snap["afterTree"], initial);
        Ok(())
    })?;
    let diff_int = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_int", "action": "diff", "task": "s_int-replaced"}),
    )?;
    let patch_int = field(&diff_int, "diff")?;
    assert!(
        patch_int.contains("old_a.txt") && patch_int.contains("new_b.txt"),
        "{patch_int}"
    );
    let snap_int = snapshot(&st, &root)?;
    let int_view = snap_int["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_int-replaced")
        .context("missing s_int-replaced")?;
    assert_eq!(
        int_view["view"]["changedFiles"],
        json!([
            {"path": "new_b.txt", "repoPath": "new_b.txt", "kind": "add"},
            {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
        ])
    );
    assert_eq!(int_view["view"]["directSafety"]["changedCount"], json!(2));
    assert_eq!(int_view["view"]["directSafety"]["canRollback"], json!(true));
    Ok(())
}

#[test]
fn direct_scopes_retrying_reserves_inherited_paths_after_solo_reuse_attempt_completion()
-> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
        move |_, inv, session, _, _, _, emit| {
            let tail: Value =
                serde_json::from_str(inv.prompt.lines().last().context("missing tail json")?)?;
            match field(&tail, "key")? {
                "old" => {
                    ensure!(matches!(session, process::AgentSession::New));
                    fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                    emit(json!({"kind": "thread", "thread": "th-ret-old"}));
                    emit(json!({"kind": "turn_received"}));
                    emit(json!({
                        "kind": "turn_status",
                        "thread": "th-ret-old",
                        "turnId": "turn-ret-old",
                        "status": "completed"
                    }));
                    Ok("原直改完成".into())
                }
                "replaced" => {
                    ensure!(matches!(
                        session,
                        process::AgentSession::Resume {
                            thread: "th-ret-old",
                            ..
                        }
                    ));
                    fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                    emit(json!({"kind": "turn_received"}));
                    Ok("替换直改单跑完成".into())
                }
                "disjoint" => {
                    fs::write(inv.dir.join("other.txt"), "other\n")?;
                    emit(json!({"kind": "thread", "thread": "th-ret-disjoint"}));
                    emit(json!({"kind": "turn_received"}));
                    Ok("无关路径完成".into())
                }
                "rival" => {
                    fs::write(inv.dir.join("old_a.txt"), "rival-edit\n")?;
                    emit(json!({"kind": "thread", "thread": "th-ret-rival"}));
                    emit(json!({"kind": "turn_received"}));
                    Ok("竞争任务完成".into())
                }
                other => bail!("unexpected key {other}"),
            }
        },
    ));

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(20);

    // 1) Run source direct task solo.
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_ret",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_ret-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_ret")?;
    assert!(st.drain_timeout("s_ret", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_ret-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    // 2) Run narrow reuseAttempt replacement task solo so its completed snapshot omits paths & clipPaths.
    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_ret-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_ret'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "续跑预留替换直改".into(),
            delivery: "继承 old_a.txt 并新增 new_b.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_ret-replaced','s_ret',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_ret")?;
    assert!(st.drain_timeout("s_ret", timeout));

    let (replaced_att, before_tree, after_tree) = st.read(|db| -> Result<(String, String, String)> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_ret-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_ret' AND task='s_ret-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert!(snap.get("paths").is_none(), "solo completion omits paths: {snap}");
        assert!(
            snap.get("clipPaths").is_none(),
            "solo completion omits clipPaths: {snap}"
        );
        Ok((
            att,
            field(&snap, "beforeTree")?.to_owned(),
            field(&snap, "afterTree")?.to_owned(),
        ))
    })?;

    // 3) Place replaced in waiting board-retry state; competing session targeting old_a.txt must be blocked.
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET state='running' WHERE id='s_ret'", [])?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待公告板新帖续跑' WHERE id='s_ret-replaced'",
            [],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_ret_rival",
            &[
                ("rival", TaskWorkspace::Direct, &[], &["old_a.txt"]),
                ("disjoint", TaskWorkspace::Direct, &[], &["other.txt"]),
            ],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_ret_rival")?;
    assert!(st.drain_timeout("s_ret_rival", timeout));
    st.read(|db| {
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_ret_rival-disjoint'", [])?["state"],
            "artifact_ready"
        );
        let rival = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_ret_rival-rival'",
            [],
        )?;
        assert_eq!(rival["state"], "waiting", "{rival}");
        assert_eq!(rival["stage"], "等待主工作区释放", "{rival}");
        Ok(())
    })?;

    // 4) Once replaced's current_attempt has direct_rollback, inherited old_a.txt is no longer reserved.
    st.write(&root, |db| {
        log(
            db,
            "s_ret",
            Some("s_ret-replaced"),
            Some(&replaced_att),
            &json!({
                "kind": "direct_rollback",
                "beforeTree": before_tree,
                "afterTree": after_tree,
                "force": false,
                "paths": ["new_b.txt", "old_a.txt"],
            }),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_ret_rival")?;
    assert!(st.drain_timeout("s_ret_rival", timeout));
    st.read(|db| {
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_ret_rival-rival'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })
}
