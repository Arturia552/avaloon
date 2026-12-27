use super::*;

#[test]
fn diff_and_delete_handle_readonly_and_direct_snapshots() -> Result<()> {
    use std::sync::{Condvar, Mutex, mpsc};

    let (_tmp, repo, root, base, _candidate_sha, mut st) = init_candidate_test_repo()?;
    fs::write(repo.join("tracked.txt"), "line1\n")?;
    fs::write(repo.join("dirty.txt"), "base-dirty\n")?;
    git(&repo, &["add", "tracked.txt", "dirty.txt"])?;
    git(&repo, &["commit", "-m", "seed diff files"])?;
    let head = git(&repo, &["rev-parse", "HEAD"])?;
    assert_ne!(head, base);

    // Pre-existing dirty and untracked files in main working tree.
    fs::write(repo.join("dirty.txt"), "pre-existing-dirty\n")?;
    fs::write(repo.join("pre_untracked.txt"), "untouched\n")?;

    let release_direct = Arc::new((Mutex::new(false), Condvar::new()));
    let (live_tx, live_rx) = mpsc::channel();
    {
        let release_direct = Arc::clone(&release_direct);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, invocation, cancel| {
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            match field(&spec, "key")? {
                "ro" => Ok("只读检查完成".into()),
                "direct_live" => {
                    fs::write(invocation.dir.join("tracked.txt"), "line1\nline2\n")?;
                    fs::write(invocation.dir.join("live.txt"), "live-content\n")?;
                    live_tx.send(())?;
                    let (lock, cv) = &*release_direct;
                    let mut done = lock.lock().unwrap();
                    while !*done {
                        if cancel.is_cancelled() {
                            bail!("cancelled");
                        }
                        let (next, _) = cv
                            .wait_timeout(done, std::time::Duration::from_millis(10))
                            .unwrap();
                        done = next;
                    }
                    Ok("直改完成".into())
                }
                other => bail!("unexpected key {other}"),
            }
        }));
    }

    refresh_meta(&st, &root)?;
    let ro_spec = json!({
        "key": "ro",
        "title": "只读任务",
        "delivery": "只读调研",
        "dependsOn": [],
        "paths": [],
        "reusePaths": [],
        "reuseAttempt": null,
        "workspace": "readonly"
    });
    let direct_spec = json!({
        "key": "direct_live",
        "title": "直改任务",
        "delivery": "原地修改",
        "dependsOn": [],
        "paths": ["tracked.txt", "live.txt"],
        "reusePaths": [],
        "reuseAttempt": null,
        "workspace": "direct"
    });
    let other_snap = project::snapshot_working_tree(&repo)?;
    git(
        &repo,
        &["update-ref", "refs/avalonz/direct/other-att-before", &other_snap],
    )?;
    git(
        &repo,
        &["update-ref", "refs/avalonz/direct/other-att-after", &other_snap],
    )?;

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
             VALUES('s_diff',?,'测试 diff','main',?,'running',1,1)",
            params![root, head],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_diff','user','执行')",
            [],
        )?;
        let src = db.last_insert_rowid();
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('t_ro','s_diff',?,'ro',?,0,'waiting'),
                   ('t_direct','s_diff',?,'direct_live',?,1,'waiting')",
            params![src, ro_spec.to_string(), src, direct_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state)
             VALUES('s_other',?,'其他会话','main',?,'completed')",
            params![root, head],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,current_attempt)
             VALUES('t_other','s_other','other',?,0,'artifact_ready','other-att')",
            [direct_spec.to_string()],
        )?;
        log(
            db,
            "s_other",
            Some("t_other"),
            Some("other-att"),
            &json!({"kind":"direct_snapshot","beforeTree":other_snap,"afterTree":other_snap}),
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_diff")?;
    live_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .context("direct worker did not start")?;

    // Readonly task always returns empty diff.
    let ro_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_diff", "action": "diff", "task": "t_ro"}),
    )?;
    assert_eq!(ro_diff["diff"], "");
    assert_eq!(ro_diff["files"], json!([]));
    assert_eq!(ro_diff["totalAdded"], 0);
    assert_eq!(ro_diff["totalRemoved"], 0);

    // Running direct task returns live diff (beforeTree..workingTree) excluding pre-existing dirty files.
    let live_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_diff", "action": "diff", "task": "t_direct"}),
    )?;
    let live_patch = field(&live_diff, "diff")?;
    assert!(live_patch.contains("tracked.txt"));
    assert!(live_patch.contains("+line2"));
    assert!(live_patch.contains("live.txt"));
    assert!(live_patch.contains("+live-content"));
    assert!(!live_patch.contains("dirty.txt"));
    assert!(!live_patch.contains("pre_untracked.txt"));

    let live_index = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_diff", "action": "diff", "task": "t_direct", "indexOnly": true}),
    )?;
    assert_eq!(live_index["diff"], "");
    let live_paths: Vec<&str> = live_index["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    assert_eq!(live_paths, vec!["live.txt", "tracked.txt"]);

    let single_file = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_diff", "action": "diff", "task": "t_direct", "file": "live.txt"}),
    )?;
    assert_eq!(single_file["file"], "live.txt");
    assert!(field(&single_file, "diff")?.contains("+live-content"));
    assert!(!field(&single_file, "diff")?.contains("tracked.txt"));

    // Finish direct task, then mutate another file in working tree; completed diff stays frozen at beforeTree..afterTree.
    {
        let (lock, cv) = &*release_direct;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    st.drain("s_diff");
    let attempt = st.read(|db| -> Result<String> {
        assert_eq!(session(db, "s_diff")?["state"], "completed");
        Ok(field(
            &one(
                db,
                "SELECT current_attempt FROM tasks WHERE id='t_direct'",
                [],
            )?,
            "current_attempt",
        )?
        .to_owned())
    })?;

    fs::write(repo.join("after_unrelated.txt"), "later\n")?;
    let done_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_diff", "action": "diff", "task": "t_direct"}),
    )?;
    let done_patch = field(&done_diff, "diff")?;
    assert!(done_patch.contains("tracked.txt"));
    assert!(done_patch.contains("live.txt"));
    assert!(!done_patch.contains("after_unrelated.txt"));
    assert!(!done_patch.contains("dirty.txt"));

    let before_ref = format!("refs/avalonz/direct/{attempt}-before");
    let after_ref = format!("refs/avalonz/direct/{attempt}-after");
    assert!(git(&repo, &["rev-parse", "--verify", &before_ref]).is_ok());
    assert!(git(&repo, &["rev-parse", "--verify", &after_ref]).is_ok());

    // Deleting s_diff cleans up its direct snapshot refs without touching s_other's refs.
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_diff", "action": "delete"}),
    )?;
    assert!(git(&repo, &["rev-parse", "--verify", &before_ref]).is_err());
    assert!(git(&repo, &["rev-parse", "--verify", &after_ref]).is_err());
    assert!(git(&repo, &["rev-parse", "--verify", "refs/avalonz/direct/other-att-before"]).is_ok());
    assert!(git(&repo, &["rev-parse", "--verify", "refs/avalonz/direct/other-att-after"]).is_ok());
    Ok(())
}

#[test]
fn concurrent_direct_diff_isolates_full_index_and_single_file_queries() -> Result<()> {
    use std::sync::{Condvar, Mutex, mpsc};

    let (_tmp, repo, root, _base, _candidate_sha, mut st) = init_candidate_test_repo()?;
    fs::create_dir_all(repo.join("dir_a"))?;
    fs::create_dir_all(repo.join("dir_b"))?;
    fs::create_dir_all(repo.join("dir_ab"))?;
    fs::write(repo.join("dir_a/a.txt"), "a1\n")?;
    fs::write(repo.join("dir_b/b.txt"), "b1\n")?;
    fs::write(repo.join("dir_ab/sibling.txt"), "ab1\n")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-m", "seed concurrent direct diff"])?;
    let head = git(&repo, &["rev-parse", "HEAD"])?;
    let before_all = project::snapshot_working_tree(&repo)?;

    let allow_write = Arc::new((Mutex::new(false), Condvar::new()));
    let allow_finish = Arc::new((Mutex::new(false), Condvar::new()));
    let (a_started_tx, a_started_rx) = mpsc::channel();
    let (b_started_tx, b_started_rx) = mpsc::channel();
    let (a_written_tx, a_written_rx) = mpsc::channel();
    let (b_written_tx, b_written_rx) = mpsc::channel();
    {
        let allow_write = Arc::clone(&allow_write);
        let allow_finish = Arc::clone(&allow_finish);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, invocation, cancel| {
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let wait = |gate: &(Mutex<bool>, Condvar)| -> Result<()> {
                let (lock, cv) = gate;
                let mut done = lock.lock().unwrap();
                while !*done {
                    if cancel.is_cancelled() {
                        bail!("cancelled");
                    }
                    let (next, _) = cv
                        .wait_timeout(done, std::time::Duration::from_millis(10))
                        .unwrap();
                    done = next;
                }
                Ok(())
            };
            match field(&spec, "key")? {
                "da" => {
                    a_started_tx.send(())?;
                    wait(&allow_write)?;
                    fs::write(invocation.dir.join("dir_a/a.txt"), "a1\na2\n")?;
                    a_written_tx.send(())?;
                    wait(&allow_finish)?;
                    Ok("更新 dir_a/a.txt 完成".into())
                }
                "db" => {
                    b_started_tx.send(())?;
                    wait(&allow_write)?;
                    fs::write(invocation.dir.join("dir_b/b.txt"), "b1\nb2\n")?;
                    fs::write(invocation.dir.join("dir_ab/sibling.txt"), "ab1\nab2\n")?;
                    b_written_tx.send(())?;
                    wait(&allow_finish)?;
                    Ok("更新 dir_b/b.txt 完成".into())
                }
                other => bail!("unexpected key {other}"),
            }
        }));
    }

    refresh_meta(&st, &root)?;
    let spec_a = json!({
        "key": "da",
        "title": "直改A",
        "delivery": "修改 dir_a",
        "dependsOn": [],
        "paths": ["./dir_a\\"],
        "reusePaths": [],
        "reuseAttempt": null,
        "workspace": "direct"
    });
    let spec_b = json!({
        "key": "db",
        "title": "直改B",
        "delivery": "修改 dir_b",
        "dependsOn": [],
        "paths": ["dir_b/"],
        "reusePaths": [],
        "reuseAttempt": null,
        "workspace": "direct"
    });
    st.write(&root, |db| {
        for (sid, tid, key, spec) in [
            ("s_conc_a", "t_conc_a", "da", &spec_a),
            ("s_conc_b", "t_conc_b", "db", &spec_b),
        ] {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
                 VALUES(?1,?2,'并发直改','main',?3,'running',1,1)",
                params![sid, root, head],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?,'user','执行')",
                [sid],
            )?;
            let src = db.last_insert_rowid();
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES(?1,?2,?3,?4,?5,0,'waiting')",
                params![tid, sid, src, key, spec.to_string()],
            )?;
        }
        Ok(())
    })?;

    let timeout = std::time::Duration::from_secs(10);
    let open_gate = |gate: &(Mutex<bool>, Condvar)| {
        let (lock, cv) = gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    };
    // Start s_conc_a alone first so its initial direct_snapshot has no paths field yet.
    schedule(&st, &root, "s_conc_a")?;
    a_started_rx
        .recv_timeout(timeout)
        .context("direct task A did not start")?;
    st.read(|db| {
        let snap_a: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_conc_a' AND task='t_conc_a'
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert!(snap_a.get("paths").is_none());
        Ok(())
    })?;

    // Start s_conc_b in a second session while s_conc_a is still running (before either edits files).
    schedule(&st, &root, "s_conc_b")?;
    b_started_rx
        .recv_timeout(timeout)
        .context("direct task B did not start")?;
    st.read(|db| {
        let snap_b: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_conc_b' AND task='t_conc_b'
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(snap_b["paths"], json!(["dir_b"]));
        Ok(())
    })?;

    open_gate(&allow_write);
    a_written_rx
        .recv_timeout(timeout)
        .context("direct task A did not write files")?;
    b_written_rx
        .recv_timeout(timeout)
        .context("direct task B did not write files")?;

    let assert_isolated = |sid: &str,
                           tid: &str,
                           own_file: &str,
                           own_line: &str,
                           other_file: &str,
                           phase: &str|
     -> Result<()> {
        let full = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "diff", "task": tid}),
        )?;
        let patch = field(&full, "diff")?;
        assert!(patch.contains(own_file), "{phase} {tid}: {patch}");
        assert!(patch.contains(own_line), "{phase} {tid}: {patch}");
        assert!(!patch.contains(other_file), "{phase} {tid}: {patch}");
        assert!(!patch.contains("dir_ab/sibling.txt"), "{phase} {tid}: {patch}");
        let full_paths: Vec<&str> = full["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["path"].as_str())
            .collect();
        assert_eq!(full_paths, vec![own_file], "{phase} {tid}");
        assert_eq!(full["totalAdded"], 1, "{phase} {tid}");
        assert_eq!(full["totalRemoved"], 0, "{phase} {tid}");

        let index = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "diff", "task": tid, "indexOnly": true}),
        )?;
        assert_eq!(index["diff"], "", "{phase} {tid}");
        let index_paths: Vec<&str> = index["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["path"].as_str())
            .collect();
        assert_eq!(index_paths, vec![own_file], "{phase} {tid}");
        assert_eq!(index["totalAdded"], 1, "{phase} {tid}");

        let own_single = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "diff", "task": tid, "file": own_file}),
        )?;
        assert_eq!(own_single["file"], own_file, "{phase} {tid}");
        assert!(
            field(&own_single, "diff")?.contains(own_line),
            "{phase} {tid}"
        );
        assert_eq!(own_single["totalAdded"], 1, "{phase} {tid}");

        for leaked in [other_file, "dir_ab/sibling.txt"] {
            let leaked_full = request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "diff", "task": tid, "file": leaked}),
            )?;
            assert_eq!(leaked_full["file"], leaked, "{phase} {tid}");
            assert_eq!(leaked_full["diff"], "", "{phase} {tid} {leaked}");
            assert_eq!(leaked_full["files"], json!([]), "{phase} {tid} {leaked}");
            assert_eq!(leaked_full["totalAdded"], 0, "{phase} {tid} {leaked}");
            assert_eq!(leaked_full["totalRemoved"], 0, "{phase} {tid} {leaked}");

            let leaked_index = request(
                &st,
                "/coordinator",
                &json!({"root": root, "requirement": sid, "action": "diff", "task": tid, "file": leaked, "indexOnly": true}),
            )?;
            assert_eq!(leaked_index["files"], json!([]), "{phase} {tid} {leaked}");
            assert_eq!(leaked_index["totalAdded"], 0, "{phase} {tid} {leaked}");
        }
        Ok(())
    };

    // Live DirectWorkingTree diff isolates both task A (fallback to definition.paths) and task B (snapshot paths).
    assert_isolated("s_conc_a", "t_conc_a", "dir_a/a.txt", "+a2", "dir_b/b.txt", "live")?;
    assert_isolated("s_conc_b", "t_conc_b", "dir_b/b.txt", "+b2", "dir_a/a.txt", "live")?;

    // Complete both tasks and verify final direct_snapshot paths and Trees diff isolation.
    open_gate(&allow_finish);
    st.drain("s_conc_a");
    st.drain("s_conc_b");

    st.read(|db| {
        assert_eq!(session(db, "s_conc_a")?["state"], "completed");
        assert_eq!(session(db, "s_conc_b")?["state"], "completed");
        let snap_a: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_conc_a' AND task='t_conc_a'
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let snap_b: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_conc_b' AND task='t_conc_b'
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(snap_a["paths"], json!(["dir_a"]));
        assert_eq!(snap_b["paths"], json!(["dir_b"]));
        Ok(())
    })?;

    assert_isolated("s_conc_a", "t_conc_a", "dir_a/a.txt", "+a2", "dir_b/b.txt", "done")?;
    assert_isolated("s_conc_b", "t_conc_b", "dir_b/b.txt", "+b2", "dir_a/a.txt", "done")?;

    // Legacy completed direct_snapshot without paths field stays unrestricted.
    let after_all = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state) VALUES('s_legacy',?,'旧记录','main',?,'completed')",
            params![root, head],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,current_attempt)
             VALUES('t_legacy','s_legacy','da',?,0,'artifact_ready','legacy-att')",
            [spec_a.to_string()],
        )?;
        log(
            db,
            "s_legacy",
            Some("t_legacy"),
            Some("legacy-att"),
            &json!({"kind": "direct_snapshot", "beforeTree": before_all, "afterTree": after_all}),
        )
    })?;
    let legacy_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_legacy", "action": "diff", "task": "t_legacy"}),
    )?;
    let legacy_patch = field(&legacy_diff, "diff")?;
    assert!(legacy_patch.contains("dir_a/a.txt"));
    assert!(legacy_patch.contains("dir_b/b.txt"));
    assert!(legacy_patch.contains("dir_ab/sibling.txt"));
    Ok(())
}
