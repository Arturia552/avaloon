//! Worker scheduling, critical-path priority, reruns, and global concurrency tests.

use super::*;

#[test]
fn rerun_rebuilds_dependents_in_order_and_keeps_the_simplified_candidate() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    fs::write(repo.join("simplified"), "keep")?;
    git(&repo, &["add", "simplified"])?;
    git(&repo, &["commit", "-m", "simplification"])?;
    let simplified = git(&repo, &["rev-parse", "HEAD"])?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let mut st = State::open(&tmp.path().join("db"))?;
    let (ran, runs) = std::sync::mpsc::channel();
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        let spec: Value =
            serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
        let key = field(&spec, "key")?;
        for dependency in spec["dependsOn"].as_array().unwrap() {
            ensure!(
                invocation.dir.join(dependency.as_str().unwrap()).is_file(),
                "missing rebuilt dependency"
            );
        }
        fs::write(invocation.dir.join(key), key)?;
        ran.send(key.to_owned())?;
        Ok(format!("完成\n---COMMIT---\n更新导出模块 {key}"))
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute("INSERT INTO sessions(id,root,goal,branch,base,candidate,state,question,skip_module_verification,skip_full_verification)
                VALUES('s',?,'导出','main',?,?,'paused',?,1,1)",
            params![root, base, simplified, json!({"mergeCandidate":simplified,"rev":0})])?;
        delivery::save_simplification_checkpoint(db, "s", 0, &simplified)?;
        db.execute("INSERT INTO messages(requirement,role,content) VALUES('s','user','实现导出')", [])?;
        let source = db.last_insert_rowid();
        for (key, deps, state) in [
            ("a", json!([]), "artifact_ready"), ("b", json!(["a"]), "artifact_ready"),
            ("c", json!(["b"]), "running"), ("independent", json!([]), "artifact_ready"),
        ] {
            let spec = json!({"key":key,"title":key,"delivery":key,"dependsOn":deps,"paths":[],
                "reusePaths":[],"reuseAttempt":null});
            db.execute("INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,current_attempt,artifact)
                    VALUES(?1,'s',?2,?1,?3,0,?4,?5,?6)",
                params![key, source, spec, state, format!("old-{key}"), (state=="artifact_ready").then_some(&base)])?;
        }
        db.execute("INSERT INTO worktrees(id,requirement,dir,base,task) VALUES('old-c','s','old-dir',?,'c')", [&base])?;
        db.execute("INSERT INTO messages(requirement,role,content,target_task_id,delivery_status)
                VALUES('s','user','更新接口','a','coordinatorReceived')", [])?;
        let decision = serde_json::from_value(json!({"intent":"execute","title":"导出","message":"更新接口","tasks":[],"cancelTasks":[],"boardPosts":[]}))?;
        let stopped = route_task_message(db, "s", db.last_insert_rowid(), "a", &decision)?;
        assert!(stopped.contains(&"old-c".to_owned()));
        assert!(stopped.contains(&"candidate".to_owned()));
        finish_task_attempt(db, "s", "c", "old-c", false, Ok(AttemptEnd::Completed(Some("obsolete".to_owned()))))?;
        assert!(one(db, "SELECT artifact FROM worktrees WHERE id='old-c'", [])?["artifact"].is_null());
        for dep in rows(db, "SELECT * FROM tasks WHERE id IN ('b','c')", [])? {
            assert_eq!(dep["state"], "stopped");
            assert!(dep["artifact"].is_null());
            assert!(dep["current_attempt"].is_null());
            assert_eq!(dep["fresh_session"], 1);
        }
        let session = session(db, "s")?;
        assert_eq!(session["rev"], 1);
        assert!(session["candidate"].is_null());
        assert!(session["question"].is_null());
        assert_eq!(delivery::simplification_checkpoint(db, "s", 1)?.as_ref(), Some(&simplified));
        Ok(())
    })?;
    let snap = snapshot(&st, &root)?;
    assert_eq!(snap["requirements"][0]["canResume"], true);
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s","action":"resume"}),
    )?;
    st.drain("s");
    assert_eq!(runs.try_iter().collect::<Vec<_>>(), ["a", "b", "c"]);
    let session = st.read(|db| session(db, "s"))?;
    assert_eq!(session["state"], "artifact_ready", "{}", session["error"]);
    let sha = field(&session, "candidate")?;
    git(&repo, &["merge-base", "--is-ancestor", &simplified, sha])?;
    for file in ["a", "b", "c", "simplified"] {
        git(&repo, &["cat-file", "-e", &format!("{sha}:{file}")])?;
    }
    Ok(())
}

#[test]
fn schedule_prioritizes_critical_path_and_fanout_with_diamond_dedup_over_leaves() -> Result<()> {
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    st.set_max_global_workers(1);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        let spec: Value =
            serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
        let key = field(&spec, "key")?;
        fs::write(invocation.dir.join(key), key)?;
        started_tx.send(key.to_owned())?;
        Ok(format!("完成\n---COMMIT---\n更新导出模块 {key}"))
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_running_session(
            db,
            &root,
            &base,
            "s",
            &[
                ("leaf", &[]),
                ("fanout", &[]),
                ("diamond", &[]),
                ("deep_wide", &[]),
                ("f1", &["fanout"]),
                ("f2", &["fanout"]),
                ("f3", &["fanout"]),
                ("f4", &["fanout"]),
                ("d1", &["diamond"]),
                ("d2", &["diamond"]),
                ("d_sink", &["d1", "d2"]),
                ("w1", &["deep_wide"]),
                ("w2", &["w1"]),
                ("w3", &["deep_wide"]),
                ("w4", &["deep_wide"]),
            ],
        )
    })?;

    schedule(&st, &root, "s")?;
    st.drain("s");

    let started: Vec<String> = started_rx.try_iter().collect();
    assert_eq!(started.len(), 15, "{started:?}");
    assert_eq!(
        &started[..6],
        ["deep_wide", "diamond", "fanout", "d1", "d2", "w1"].as_slice(),
        "{started:?}"
    );
    assert_eq!(started[6], "leaf", "{started:?}");
    let sess = st.read(|db| session(db, "s"))?;
    assert_eq!(sess["state"], "artifact_ready", "{}", sess["error"]);
    assert_eq!(st.active_worker_slots(), 0);
    Ok(())
}
