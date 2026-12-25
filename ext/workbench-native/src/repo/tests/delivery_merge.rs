use super::*;

#[test]
fn delivery_interrupted_resume_reaches_recovery_and_verifies() -> Result<()> {
    let (_tmp, repo, root, base, candidate, st) = init_candidate_test_repo()?;
    let wt_dir = worktree_dir(&st, Path::new(&root), "candidate", "candidate", "wt-init");
    fs::create_dir_all(wt_dir.parent().context("missing worktrees parent")?)?;
    let wt_str = wt_dir.to_str().context("worktree path")?.to_owned();
    git(&repo, &["worktree", "add", "--detach", &wt_str, &candidate])?;

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,error)
             VALUES('s',?,'','main',?,'delivery_interrupted',1,?,?,?)",
            params![
                root,
                base,
                candidate,
                wt_str,
                "交付期间应用已退出，请核对目标分支和工作区后再处理"
            ],
        )?;
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES('wt-init','s',?,?,?)",
            params![wt_str, base, candidate],
        )?;
        log(
            db,
            "s",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":candidate,"rev":1,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        Ok(())
    })?;

    let blocked = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s","action":"merge"}),
    )
    .unwrap_err();
    assert!(blocked.to_string().contains("请先核对工作区的交付结果"));

    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s","action":"resume"}),
    )?;
    st.drain("s");
    st.read(|db| {
        let r = session(db, "s")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert!(r["error"].is_null());
        assert_eq!(r["candidate"], candidate);
        let passed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM timeline WHERE requirement='s'
                AND json_extract(event,'$.kind')='verification'
                AND json_extract(event,'$.status')='passed'
                AND json_extract(event,'$.candidate')=?
                AND json_extract(event,'$.command')='git rev-parse HEAD')",
            [&candidate],
            |row| row.get(0),
        )?;
        assert!(passed, "expected passed verification after resume");
        Ok(())
    })?;

    // Branch mismatch must not converge to merged even when HEAD contains candidate.
    git(&repo, &["checkout", "-b", "other", &candidate])?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,error)
             VALUES('s_other',?,'','main',?,'delivery_interrupted',1,?,?,?)",
            params![
                root,
                base,
                candidate,
                wt_str,
                "交付期间应用已退出，请核对目标分支和工作区后再处理"
            ],
        )?;
        log(
            db,
            "s_other",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":candidate,"rev":1,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        Ok(())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_other","action":"resume"}),
    )?;
    st.drain("s_other");
    st.read(|db| {
        let r = session(db, "s_other")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert!(r["error"].is_null());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn delivery_interrupted_resume_converges_to_merged_when_included_on_target_branch() -> Result<()> {
    let (_tmp, repo, root, base, candidate, st) = init_candidate_test_repo()?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,error)
             VALUES('s',?,'','main',?,'delivery_interrupted',1,?,?)",
            params![
                root,
                base,
                candidate,
                "交付期间应用已退出，请核对目标分支和工作区后再处理"
            ],
        )?;
        Ok(())
    })?;
    let wt_dir = insert_candidate_worktree(&st, &repo, &root, "s", "wt-clean", &base, &candidate)?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s'",
            [wt_dir.to_str().context("worktree path")?],
        )?;
        Ok(())
    })?;

    // Merge candidate into target branch while cached repo metadata still points at base.
    git(&repo, &["merge", "--ff-only", &candidate])?;
    assert_eq!(st.repos.lock().unwrap().get(&root).unwrap()["head"], base);

    let resp = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s","action":"resume"}),
    )?;
    st.drain("s");

    st.read(|db| {
        let r = session(db, "s")?;
        assert_eq!(r["state"], "merged", "{}", r["error"]);
        assert!(r["error"].is_null());
        assert!(r["question"].is_null());
        assert!(r["dir"].is_null());
        assert!(
            rows(db, "SELECT id FROM worktrees WHERE requirement='s'", [])?.is_empty(),
            "expected worktrees rows to be cleaned up"
        );
        Ok(())
    })?;
    assert!(!wt_dir.exists(), "expected worktree directory to be removed");
    assert_eq!(resp["repo"]["head"], candidate);
    assert_eq!(
        st.repos.lock().unwrap().get(&root).unwrap()["head"],
        candidate
    );
    Ok(())
}

#[test]
fn verify_and_resume_restore_missing_or_cleaned_worktree_from_candidate() -> Result<()> {
    let (tmp, _repo, root, base, candidate, st) = init_candidate_test_repo()?;
    let cleaned_dir = tmp.path().join("cleaned-worktree");
    let cleaned_str = cleaned_dir.to_str().context("cleaned path")?.to_owned();
    assert!(!cleaned_dir.exists());

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,error)
             VALUES('s_resume_null',?,'','main',?,'delivery_interrupted',2,?,NULL,?)",
            params![
                root,
                base,
                candidate,
                "交付期间应用已退出，请核对目标分支和工作区后再处理"
            ],
        )?;
        log(
            db,
            "s_resume_null",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":candidate,"rev":2,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,error)
             VALUES('s_verify_cleaned',?,'','main',?,'failed',2,?,?,'previous failure')",
            params![root, base, candidate, cleaned_str],
        )?;
        log(
            db,
            "s_verify_cleaned",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":candidate,"rev":2,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir)
             VALUES('s_missing_commit',?,'','main',?,'failed',2,'deadbeefdeadbeefdeadbeefdeadbeefdeadbeef',NULL)",
            params![root, base],
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_resume_null","action":"resume"}),
    )?;
    st.drain("s_resume_null");
    st.read(|db| {
        let r = session(db, "s_resume_null")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert!(r["error"].is_null());
        let restored = field(&r, "dir")?;
        let restored_path = Path::new(restored);
        assert!(restored_path.is_dir(), "restored worktree must exist");
        assert_eq!(git(restored_path, &["rev-parse", "HEAD"])?, candidate);
        let wt_rows = rows(
            db,
            "SELECT dir,base,artifact FROM worktrees WHERE requirement='s_resume_null'",
            [],
        )?;
        assert_eq!(
            wt_rows,
            [json!({"dir":restored,"base":base,"artifact":candidate})]
        );
        let restored_stage: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM timeline WHERE requirement='s_resume_null'
                AND json_extract(event,'$.kind')='stage'
                AND json_extract(event,'$.text')='从保存的候选提交恢复工作区')",
            [],
            |row| row.get(0),
        )?;
        assert!(restored_stage);
        let passed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM timeline WHERE requirement='s_resume_null'
                AND json_extract(event,'$.kind')='verification'
                AND json_extract(event,'$.status')='passed'
                AND json_extract(event,'$.candidate')=?)",
            [&candidate],
            |row| row.get(0),
        )?;
        assert!(passed);
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_verify_cleaned","action":"verify"}),
    )?;
    st.drain("s_verify_cleaned");
    st.read(|db| {
        let r = session(db, "s_verify_cleaned")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert!(r["error"].is_null());
        let restored = field(&r, "dir")?;
        assert_ne!(restored, cleaned_str);
        let restored_path = Path::new(restored);
        assert!(restored_path.is_dir(), "rebuilt worktree must exist");
        assert_eq!(git(restored_path, &["rev-parse", "HEAD"])?, candidate);
        let wt_rows = rows(
            db,
            "SELECT dir,base,artifact FROM worktrees WHERE requirement='s_verify_cleaned'",
            [],
        )?;
        assert_eq!(
            wt_rows,
            [json!({"dir":restored,"base":base,"artifact":candidate})]
        );
        let passed: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM timeline WHERE requirement='s_verify_cleaned'
                AND json_extract(event,'$.kind')='verification'
                AND json_extract(event,'$.status')='passed'
                AND json_extract(event,'$.candidate')=?)",
            [&candidate],
            |row| row.get(0),
        )?;
        assert!(passed);
        Ok(())
    })?;

    let err = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_missing_commit","action":"verify"}),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("候选提交不存在"),
        "unexpected error: {err:#}"
    );
    st.read(|db| {
        let r = session(db, "s_missing_commit")?;
        assert_eq!(r["state"], "failed");
        assert!(r["dir"].is_null());
        assert!(rows(db, "SELECT id FROM worktrees WHERE requirement='s_missing_commit'", [])?.is_empty());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn candidate_task_inputs_ignores_non_worktree_dependents_and_keeps_retained_checkpoint() -> Result<()>
{
    let (_tmp, repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    Arc::get_mut(&mut st)
        .expect("fresh state is unique")
        .agent
        .mock = Some(Box::new(|_, _, _| Ok("只读补充复核完成".into())));

    // 1. Direct/readonly dependents never mask upstream worktree commits in task_inputs.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state) VALUES('s_inputs',?,'','main',?,'running')",
            params![root, base],
        )?;
        let insert_task = |id: &str, key: &str, title: &str, ws: &str, deps: Value, ordinal: i64, artifact: Option<&str>| -> Result<()> {
            let def = json!({
                "key": key,
                "title": title,
                "delivery": title,
                "dependsOn": deps,
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": ws
            });
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,artifact)
                 VALUES(?1,'s_inputs',?2,?3,?4,'artifact_ready',?5)",
                params![id, key, def.to_string(), ordinal, artifact],
            )?;
            Ok(())
        };
        // w1 -> ro_mid -> w2 (w2 does NOT directly depend on w1, so both w1 and w2 are inputs)
        // w3 -> w4 -> direct_leaf (w4 contains w3; direct_leaf does NOT mask w4)
        insert_task("t1", "w1", "隔离1", "worktree", json!([]), 0, Some("sha-w1"))?;
        insert_task("t2", "ro_mid", "中间只读", "readonly", json!(["w1"]), 1, None)?;
        insert_task("t3", "w2", "隔离2", "worktree", json!(["ro_mid"]), 2, Some("sha-w2"))?;
        insert_task("t4", "w3", "隔离3", "worktree", json!([]), 3, Some("sha-w3"))?;
        insert_task("t5", "w4", "隔离4", "worktree", json!(["w3"]), 4, Some("sha-w4"))?;
        insert_task("t6", "direct_leaf", "下游直改", "direct", json!(["w4"]), 5, None)?;

        let inputs = task_inputs(db, "s_inputs")?;
        assert_eq!(
            inputs,
            vec![
                ("隔离1".to_owned(), "sha-w1".to_owned()),
                ("隔离2".to_owned(), "sha-w2".to_owned()),
                ("隔离4".to_owned(), "sha-w4".to_owned()),
            ]
        );
        Ok(())
    })?;

    // 2. Session with only readonly tasks plus a retained simplification checkpoint still synthesizes candidate.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,skip_module_verification,skip_full_verification)
             VALUES('s_retained',?,'','main',?,'running',1,1,1)",
            params![root, base],
        )?;
        delivery::save_simplification_checkpoint(db, "s_retained", 1, &candidate_sha)?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_retained','user','复核')",
            [],
        )?;
        let src = db.last_insert_rowid();
        let ro_def = json!({
            "key": "audit_only",
            "title": "只读复核",
            "delivery": "复核简化候选",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('t_ret_ro','s_retained',?,'audit_only',?,0,'waiting')",
            params![src, ro_def.to_string()],
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_retained")?;
    st.drain("s_retained");
    st.read(|db| {
        let sess = session(db, "s_retained")?;
        assert_eq!(sess["state"], "artifact_ready", "{}", sess["error"]);
        let built = field(&sess, "candidate")?;
        assert_eq!(
            git(&repo, &["show", &format!("{built}:change.txt")])?,
            "candidate"
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn merge_squashes_multi_commit_candidate_including_simplification_into_single_commit() -> Result<()> {
    let (_tmp, repo, root, base, st) = init_empty_delivery_repo()?;

    fs::write(repo.join("a.txt"), "v1\n")?;
    git(&repo, &["add", "a.txt"])?;
    git(&repo, &["commit", "-m", "实现功能A"])?;
    fs::write(repo.join("b.txt"), "b1\n")?;
    git(&repo, &["add", "b.txt"])?;
    git(&repo, &["commit", "-m", "补充功能B"])?;
    fs::write(repo.join("a.txt"), "v2-simplified\n")?;
    git(&repo, &["add", "a.txt"])?;
    git(&repo, &["commit", "-m", commit::SIMPLIFICATION])?;
    let cand_sha = git(&repo, &["rev-parse", "HEAD"])?;
    let cand_tree = git(&repo, &["rev-parse", &format!("{cand_sha}^{{tree}}")])?;
    git(&repo, &["tag", "cand-multi", &cand_sha])?;
    git(&repo, &["reset", "--hard", &base])?;
    refresh_meta(&st, &root)?;

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate)
             VALUES('s_multi',?,'交付统一压缩','main',?,'artifact_ready',1,?)",
            params![root, base, cand_sha],
        )?;
        Ok(())
    })?;
    let wt_dir = insert_candidate_worktree(&st, &repo, &root, "s_multi", "wt-multi", &base, &cand_sha)?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_multi'",
            [wt_dir.to_str().context("worktree path")?],
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_multi", "action": "merge"}),
    )?;
    st.drain("s_multi");

    let head = git(&repo, &["rev-parse", "HEAD"])?;
    assert_ne!(head, cand_sha);
    assert_eq!(
        git(&repo, &["rev-list", "--count", &format!("{base}..HEAD")])?,
        "1"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD^{tree}"])?, cand_tree);
    assert_eq!(fs::read_to_string(repo.join("a.txt"))?, "v2-simplified\n");
    assert_eq!(fs::read_to_string(repo.join("b.txt"))?, "b1\n");
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%B", "HEAD"])?,
        format!("交付统一压缩\n\n- 实现功能A\n- 补充功能B\n- {}", commit::SIMPLIFICATION)
    );

    st.read(|db| {
        let r = session(db, "s_multi")?;
        assert_eq!(r["state"], "merged", "{}", r["error"]);
        assert_eq!(r["candidate"], head);
        assert_eq!(r["base"], base);
        let (task, attempt, event): (Option<String>, Option<String>, Value) = db.query_row(
            "SELECT task, attempt, event FROM timeline
             WHERE requirement='s_multi' AND json_extract(event,'$.kind')='delivery_squash'
             ORDER BY id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert!(task.is_none());
        assert!(
            attempt.as_deref().is_some_and(|a| a.starts_with("build:")),
            "unexpected attempt: {attempt:?}"
        );
        assert_eq!(event["rev"], 1);
        assert_eq!(event["candidate"], cand_sha);
        assert_eq!(event["base"], base);
        assert_eq!(event["squash"], head);
        Ok(())
    })?;

    let diff_resp = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_multi", "action": "diff"}),
    )?;
    let patch = field(&diff_resp, "diff")?;
    assert!(patch.contains("a.txt"));
    assert!(patch.contains("v2-simplified"));
    assert!(patch.contains("b.txt"));
    Ok(())
}

#[test]
fn merge_fast_forwards_single_commit_preserving_sha_and_message() -> Result<()> {
    let (_tmp, repo, root, base, st) = init_empty_delivery_repo()?;

    let original_msg = "修复单个问题\n\n保留原始正文说明";
    fs::write(repo.join("single.txt"), "only-one\n")?;
    git(&repo, &["add", "single.txt"])?;
    git(&repo, &["commit", "-m", original_msg])?;
    let cand_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["tag", "cand-single", &cand_sha])?;
    git(&repo, &["reset", "--hard", &base])?;
    refresh_meta(&st, &root)?;

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate)
             VALUES('s_single',?,'不同会话标题','main',?,'artifact_ready',1,?)",
            params![root, base, cand_sha],
        )?;
        Ok(())
    })?;
    let wt_dir = insert_candidate_worktree(&st, &repo, &root, "s_single", "wt-single", &base, &cand_sha)?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_single'",
            [wt_dir.to_str().context("worktree path")?],
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_single", "action": "merge"}),
    )?;
    st.drain("s_single");

    assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, cand_sha);
    assert_eq!(
        git(&repo, &["rev-list", "--count", &format!("{base}..HEAD")])?,
        "1"
    );
    assert_eq!(git(&repo, &["log", "-1", "--format=%B", "HEAD"])?, original_msg);

    st.read(|db| {
        let r = session(db, "s_single")?;
        assert_eq!(r["state"], "merged", "{}", r["error"]);
        assert_eq!(r["candidate"], cand_sha);
        assert_eq!(r["base"], base);
        let squash_count: i64 = db.query_row(
            "SELECT count(*) FROM timeline
             WHERE requirement='s_single' AND json_extract(event,'$.kind')='delivery_squash'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(squash_count, 0);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn merge_after_target_branch_divergence_integrates_and_squashes_to_single_commit() -> Result<()> {
    let (_tmp, repo, root, base, st) = init_empty_delivery_repo()?;

    fs::write(repo.join("feat1.txt"), "one\n")?;
    git(&repo, &["add", "feat1.txt"])?;
    git(&repo, &["commit", "-m", "新增特性一"])?;
    fs::write(repo.join("feat2.txt"), "two\n")?;
    git(&repo, &["add", "feat2.txt"])?;
    git(&repo, &["commit", "-m", "新增特性二"])?;
    let cand_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["tag", "cand-div", &cand_sha])?;

    // Advance main with an independent non-conflicting commit so target branch diverges from base.
    git(&repo, &["reset", "--hard", &base])?;
    fs::write(repo.join("other.txt"), "upstream\n")?;
    git(&repo, &["add", "other.txt"])?;
    git(&repo, &["commit", "-m", "上游并发提交"])?;
    let diverged_head = git(&repo, &["rev-parse", "HEAD"])?;
    refresh_meta(&st, &root)?;

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate)
             VALUES('s_div',?,'分叉后压缩合并','main',?,'artifact_ready',1,?)",
            params![root, base, cand_sha],
        )?;
        Ok(())
    })?;
    let wt_dir = insert_candidate_worktree(&st, &repo, &root, "s_div", "wt-div", &base, &cand_sha)?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_div'",
            [wt_dir.to_str().context("worktree path")?],
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_div", "action": "merge"}),
    )?;
    st.drain("s_div");

    let head = git(&repo, &["rev-parse", "HEAD"])?;
    assert_eq!(
        git(
            &repo,
            &["rev-list", "--count", &format!("{diverged_head}..HEAD")]
        )?,
        "1"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD^"])?, diverged_head);
    assert_eq!(fs::read_to_string(repo.join("other.txt"))?, "upstream\n");
    assert_eq!(fs::read_to_string(repo.join("feat1.txt"))?, "one\n");
    assert_eq!(fs::read_to_string(repo.join("feat2.txt"))?, "two\n");
    assert_eq!(
        git(&repo, &["log", "-1", "--format=%B", "HEAD"])?,
        "分叉后压缩合并\n\n- 新增特性一\n- 新增特性二"
    );

    st.read(|db| {
        let r = session(db, "s_div")?;
        assert_eq!(r["state"], "merged", "{}", r["error"]);
        assert_eq!(r["base"], diverged_head);
        assert_eq!(r["candidate"], head);
        Ok(())
    })?;

    let diff_resp = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_div", "action": "diff"}),
    )?;
    let patch = field(&diff_resp, "diff")?;
    assert!(patch.contains("feat1.txt"));
    assert!(patch.contains("feat2.txt"));
    assert!(!patch.contains("other.txt"));
    Ok(())
}

#[test]
fn delivery_interrupted_and_dirty_merge_converge_via_delivery_squash_with_branch_guards()
-> Result<()> {
    let (_tmp, repo, root, base, st) = init_empty_delivery_repo()?;

    fs::write(repo.join("part1.txt"), "p1\n")?;
    git(&repo, &["add", "part1.txt"])?;
    git(&repo, &["commit", "-m", "提交一"])?;
    fs::write(repo.join("part2.txt"), "p2\n")?;
    git(&repo, &["add", "part2.txt"])?;
    git(&repo, &["commit", "-m", "提交二"])?;
    let cand_sha = git(&repo, &["rev-parse", "HEAD"])?;
    let cand_tree = git(&repo, &["rev-parse", &format!("{cand_sha}^{{tree}}")])?;
    git(&repo, &["tag", "cand-sq", &cand_sha])?;
    git(&repo, &["reset", "--hard", &base])?;

    let squash_msg = commit::build_squash_message(
        Some("中断恢复验证"),
        &["提交一".into(), "提交二".into()],
    )?;
    let squash_sha = project::commit_tree(&repo, &cand_tree, &base, &squash_msg)?;
    refresh_meta(&st, &root)?;

    // 1) Recorded delivery_squash not yet merged into main must NOT falsely converge to merged.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,error)
             VALUES('s_unmerged',?,'中断恢复验证','main',?,'delivery_interrupted',1,?,?)",
            params![
                root,
                base,
                cand_sha,
                "交付期间应用已退出，请核对目标分支和工作区后再处理"
            ],
        )?;
        log(
            db,
            "s_unmerged",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":cand_sha,"rev":1,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        log(
            db,
            "s_unmerged",
            None,
            Some("build:prev"),
            &json!({
                "kind":"delivery_squash","rev":1,"candidate":cand_sha,"base":base,"squash":squash_sha
            }),
        )?;
        Ok(())
    })?;
    let wt_unmerged = insert_candidate_worktree(
        &st,
        &repo,
        &root,
        "s_unmerged",
        "wt-unmerged",
        &base,
        &cand_sha,
    )?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_unmerged'",
            [wt_unmerged.to_str().context("wt path")?],
        )?;
        Ok(())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_unmerged", "action": "resume"}),
    )?;
    st.drain("s_unmerged");
    st.read(|db| {
        let r = session(db, "s_unmerged")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(r["candidate"], cand_sha);
        Ok(())
    })?;

    // 2) Branch mismatch: squash exists on `other`, but session targets `main` -> must NOT converge.
    git(&repo, &["checkout", "-b", "other", &squash_sha])?;
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,error)
             VALUES('s_wrong',?,'中断恢复验证','main',?,'delivery_interrupted',1,?,?)",
            params![
                root,
                base,
                cand_sha,
                "交付期间应用已退出，请核对目标分支和工作区后再处理"
            ],
        )?;
        log(
            db,
            "s_wrong",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":cand_sha,"rev":1,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        log(
            db,
            "s_wrong",
            None,
            Some("build:prev"),
            &json!({
                "kind":"delivery_squash","rev":1,"candidate":cand_sha,"base":base,"squash":squash_sha
            }),
        )?;
        Ok(())
    })?;
    let wt_wrong =
        insert_candidate_worktree(&st, &repo, &root, "s_wrong", "wt-wrong", &base, &cand_sha)?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_wrong'",
            [wt_wrong.to_str().context("wt path")?],
        )?;
        Ok(())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_wrong", "action": "resume"}),
    )?;
    st.drain("s_wrong");
    st.read(|db| {
        let r = session(db, "s_wrong")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(r["candidate"], cand_sha);
        Ok(())
    })?;

    // 3) Target branch `main` includes squash_sha -> delivery_interrupted resume converges to merged.
    git(&repo, &["checkout", "main"])?;
    git(&repo, &["merge", "--ff-only", &squash_sha])?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,error)
             VALUES('s_landed',?,'中断恢复验证','main',?,'delivery_interrupted',1,?,?)",
            params![
                root,
                base,
                cand_sha,
                "交付期间应用已退出，请核对目标分支和工作区后再处理"
            ],
        )?;
        log(
            db,
            "s_landed",
            None,
            Some("build:prev"),
            &json!({
                "kind":"delivery_squash","rev":1,"candidate":cand_sha,"base":base,"squash":squash_sha
            }),
        )?;
        Ok(())
    })?;
    let wt_landed =
        insert_candidate_worktree(&st, &repo, &root, "s_landed", "wt-landed", &base, &cand_sha)?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_landed'",
            [wt_landed.to_str().context("wt path")?],
        )?;
        Ok(())
    })?;

    let resp = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_landed", "action": "resume"}),
    )?;
    st.drain("s_landed");
    st.read(|db| {
        let r = session(db, "s_landed")?;
        assert_eq!(r["state"], "merged", "{}", r["error"]);
        assert!(r["error"].is_null());
        assert!(r["dir"].is_null());
        assert_eq!(r["candidate"], squash_sha);
        assert_eq!(r["base"], base);
        assert!(rows(db, "SELECT id FROM worktrees WHERE requirement='s_landed'", [])?.is_empty());
        Ok(())
    })?;
    assert!(!wt_landed.exists());
    assert_eq!(resp["repo"]["head"], squash_sha);

    let diff_resp = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_landed", "action": "diff"}),
    )?;
    let patch = field(&diff_resp, "diff")?;
    assert!(patch.contains("part1.txt"));
    assert!(patch.contains("part2.txt"));

    // 4) Dirty working tree on main with recorded delivery_squash already landed passes merge guard
    //    and converges to merged via Outcome::AlreadyIncluded (skipping pruned squash OIDs).
    fs::write(repo.join("untracked-dirty.txt"), "local-wip\n")?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate)
             VALUES('s_dirty',?,'中断恢复验证','main',?,'artifact_ready',1,?)",
            params![root, base, cand_sha],
        )?;
        log(
            db,
            "s_dirty",
            None,
            Some("build:prev"),
            &json!({
                "kind":"delivery_squash","rev":1,"candidate":cand_sha,"base":base,"squash":squash_sha
            }),
        )?;
        log(
            db,
            "s_dirty",
            None,
            Some("build:later"),
            &json!({
                "kind":"delivery_squash","rev":1,"candidate":cand_sha,"base":base,
                "squash":"deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
            }),
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_dirty", "action": "merge"}),
    )?;
    st.drain("s_dirty");
    st.read(|db| {
        let r = session(db, "s_dirty")?;
        assert_eq!(r["state"], "merged", "{}", r["error"]);
        assert_eq!(r["candidate"], squash_sha);
        assert_eq!(r["base"], base);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn merge_rejects_target_branch_rolled_back_before_session_base() -> Result<()> {
    let (_tmp, repo, root, rolled_back_head, st) = init_empty_delivery_repo()?;

    fs::write(repo.join("upstream.txt"), "upstream\n")?;
    git(&repo, &["add", "upstream.txt"])?;
    git(&repo, &["commit", "-m", "上游基线提交"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    fs::write(repo.join("single.txt"), "one\n")?;
    git(&repo, &["add", "single.txt"])?;
    git(&repo, &["commit", "-m", "单提交候选"])?;
    let single_cand = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["tag", "cand-rb-single", &single_cand])?;

    fs::write(repo.join("extra.txt"), "two\n")?;
    git(&repo, &["add", "extra.txt"])?;
    git(&repo, &["commit", "-m", "补充改动"])?;
    let multi_cand = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["tag", "cand-rb-multi", &multi_cand])?;

    // Roll main back to an ancestor before sessions.base so head -> base -> candidate.
    git(&repo, &["reset", "--hard", &rolled_back_head])?;
    refresh_meta(&st, &root)?;

    for (sid, wt_id, cand) in [
        ("s_rb_single", "wt-rb-single", &single_cand),
        ("s_rb_multi", "wt-rb-multi", &multi_cand),
    ] {
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate)
                 VALUES(?,?,'基线回退拦截','main',?,'artifact_ready',1,?)",
                params![sid, root, base, cand],
            )?;
            Ok(())
        })?;
        let wt_dir = insert_candidate_worktree(&st, &repo, &root, sid, wt_id, &base, cand)?;
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET dir=? WHERE id=?",
                params![wt_dir.to_str().context("wt path")?, sid],
            )?;
            Ok(())
        })?;

        request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": sid, "action": "merge"}),
        )?;
        st.drain(sid);

        assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, rolled_back_head);
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"])?, "1");
        st.read(|db| {
            let r = session(db, sid)?;
            assert_eq!(r["state"], "artifact_ready");
            assert!(
                field(&r, "error")?.contains("目标分支历史已改写"),
                "{sid}: unexpected error {}",
                r["error"]
            );
            assert_eq!(r["base"], base);
            assert_eq!(r["candidate"], *cand);
            let squash_count: i64 = db.query_row(
                "SELECT count(*) FROM timeline
                 WHERE requirement=? AND json_extract(event,'$.kind')='delivery_squash'",
                [sid],
                |row| row.get(0),
            )?;
            assert_eq!(squash_count, 0);
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn deliver_locked_rejects_target_branch_rolled_back_during_verification() -> Result<()> {
    let (_tmp, repo, root, rolled_back_head, st) = init_empty_delivery_repo()?;

    fs::write(repo.join("upstream.txt"), "upstream\n")?;
    git(&repo, &["add", "upstream.txt"])?;
    git(&repo, &["commit", "-m", "上游基线提交"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    fs::write(repo.join("single.txt"), "one\n")?;
    git(&repo, &["add", "single.txt"])?;
    git(&repo, &["commit", "-m", "单提交候选"])?;
    let single_cand = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["tag", "cand-dl-single", &single_cand])?;

    fs::write(repo.join("second.txt"), "two\n")?;
    git(&repo, &["add", "second.txt"])?;
    git(&repo, &["commit", "-m", "第二提交"])?;
    let multi_cand = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["tag", "cand-dl-multi", &multi_cand])?;

    // Simulate main being reset before sessions.base after prepare/verification already finished.
    git(&repo, &["reset", "--hard", &rolled_back_head])?;
    refresh_meta(&st, &root)?;

    for (sid, cand) in [
        ("s_dl_single", &single_cand),
        ("s_dl_multi", &multi_cand),
    ] {
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,candidate_run)
                 VALUES(?,?,'验证期间回退拦截','main',?,'building',1,?,'run-1')",
                params![sid, root, base, cand],
            )?;
            Ok(())
        })?;
        let r = st.read(|db| session(db, sid))?;

        let err = deliver_locked(&st, &root, sid, &r, false)
            .expect_err("merge_target must reject target branch rolled back before sessions.base");
        assert!(
            err.to_string().contains("目标分支历史已改写"),
            "{sid}: unexpected error {err:#}"
        );
        assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, rolled_back_head);
        assert_eq!(git(&repo, &["rev-list", "--count", "HEAD"])?, "1");
        st.read(|db| {
            let after = session(db, sid)?;
            assert_eq!(after["state"], "building");
            assert_eq!(after["base"], base);
            assert_eq!(after["candidate"], *cand);
            let squash_count: i64 = db.query_row(
                "SELECT count(*) FROM timeline
                 WHERE requirement=? AND json_extract(event,'$.kind')='delivery_squash'",
                [sid],
                |row| row.get(0),
            )?;
            assert_eq!(squash_count, 0);
            Ok(())
        })?;
    }
    Ok(())
}
