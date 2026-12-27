//! Worker direct-workspace concurrent path isolation, snapshot baselines, and scope clipping tests.

use super::*;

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
