use super::*;

#[test]
fn candidate_review_defers_until_verification_passes_and_retries_via_verify_without_duplicates()
-> Result<()> {
    use std::sync::atomic::Ordering;

    let (_tmp, repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_review_mock(&mut st);
    Arc::get_mut(&mut st)
        .expect("fresh state is unique")
        .agent
        .mock = Some(Box::new(|_, invocation, _| {
        if invocation.schema.is_some() {
            return Ok(json!({"action":"blocked","reason":"验证前置条件失败"}).to_string());
        }
        bail!("unexpected worker call")
    }));

    git(
        &repo,
        &[
            "config",
            "workbench.verify",
            "git rev-parse --verify missing-ref",
        ],
    )?;
    seed_merge_review_session(&st, &root, "s_fail", &base, &candidate_sha, false, true)?;
    candidate(&st, &root, "s_fail", CandidateAction::Merge)?;
    st.drain("s_fail");

    let failed_sha = st.read(|db| {
        let r = session(db, "s_fail")?;
        assert_eq!(r["state"], "failed");
        let built = field(&r, "candidate")?.to_owned();
        assert!(!built.is_empty());
        assert!(
            rows(
                db,
                "SELECT version FROM candidate_reviews WHERE requirement='s_fail'",
                []
            )?
            .is_empty(),
            "failed verification must not create candidate_reviews row"
        );
        assert!(
            rows(
                db,
                "SELECT id FROM timeline WHERE requirement='s_fail' AND json_extract(event,'$.phase')='candidate_ready'",
                []
            )?
            .is_empty()
        );
        Ok(built)
    })?;
    assert_eq!(review_calls.load(Ordering::SeqCst), 0);

    git(&repo, &["config", "workbench.verify", "git rev-parse HEAD"])?;
    seed_merge_review_session(&st, &root, "s_pass", &base, &candidate_sha, false, true)?;
    candidate(&st, &root, "s_pass", CandidateAction::Merge)?;
    st.drain("s_pass");

    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    st.read(|db| {
        let r = session(db, "s_pass")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        let pass_sha = field(&r, "candidate")?;
        assert_eq!(
            rows(
                db,
                "SELECT status,rev,base,candidate FROM candidate_reviews WHERE requirement='s_pass'",
                []
            )?,
            [json!({"status":"succeeded","rev":1,"base":base,"candidate":pass_sha})]
        );
        let verify_id: i64 = db.query_row(
            "SELECT id FROM timeline WHERE requirement='s_pass'
                AND json_extract(event,'$.kind')='verification'
                AND json_extract(event,'$.status')='passed'
             ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )?;
        let ready_id: i64 = db.query_row(
            "SELECT id FROM timeline WHERE requirement='s_pass'
                AND json_extract(event,'$.kind')='stage'
                AND json_extract(event,'$.phase')='candidate_ready'
             ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )?;
        assert!(
            verify_id < ready_id,
            "review claim must occur after verification passes"
        );
        Ok(())
    })?;

    // Re-verifying the previously failed candidate should claim and run review once.
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_fail","action":"verify"}),
    )?;
    st.drain("s_fail");
    assert_eq!(review_calls.load(Ordering::SeqCst), 2);
    st.read(|db| {
        let r = session(db, "s_fail")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(
            rows(
                db,
                "SELECT status,rev,base,candidate FROM candidate_reviews WHERE requirement='s_fail'",
                []
            )?,
            [json!({"status":"succeeded","rev":1,"base":base,"candidate":failed_sha})]
        );
        Ok(())
    })?;

    // Re-verifying the same already-reviewed candidate must not trigger a duplicate review.
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_fail","action":"verify"}),
    )?;
    st.drain("s_fail");
    assert_eq!(review_calls.load(Ordering::SeqCst), 2);
    st.read(|db| {
        let r = session(db, "s_fail")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(
            rows(
                db,
                "SELECT version FROM candidate_reviews WHERE requirement='s_fail'",
                []
            )?
            .len(),
            1
        );
        assert_eq!(
            rows(
                db,
                "SELECT id FROM timeline WHERE requirement='s_fail' AND json_extract(event,'$.phase')='candidate_ready'",
                []
            )?
            .len(),
            1
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn candidate_review_is_not_triggered_on_verification_repair() -> Result<()> {
    use std::sync::atomic::Ordering;

    let (_tmp, repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_review_mock(&mut st);
    Arc::get_mut(&mut st)
        .expect("fresh state is unique")
        .agent
        .mock = Some(Box::new(|_, invocation, _| {
        if invocation.schema.is_some() {
            return Ok(json!({"action":"repair","reason":"修复验证失败"}).to_string());
        }
        bail!("halt repair worker after dispatch")
    }));

    git(
        &repo,
        &[
            "config",
            "workbench.verify",
            "git rev-parse --verify missing-ref",
        ],
    )?;
    seed_merge_review_session(&st, &root, "s_repair", &base, &candidate_sha, false, true)?;
    candidate(&st, &root, "s_repair", CandidateAction::Merge)?;
    st.drain("s_repair");

    assert_eq!(review_calls.load(Ordering::SeqCst), 0);
    st.read(|db| {
        let r = session(db, "s_repair")?;
        assert_eq!(r["rev"], 2);
        let repair_logged: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM timeline WHERE requirement='s_repair'
                AND json_extract(event,'$.kind')='verification_repair')",
            [],
            |row| row.get(0),
        )?;
        assert!(
            repair_logged,
            "expected automatic verification repair dispatch"
        );
        assert!(
            rows(
                db,
                "SELECT version FROM candidate_reviews WHERE requirement='s_repair'",
                []
            )?
            .is_empty(),
            "repair dispatch must not create candidate_reviews row"
        );
        assert!(
            rows(
                db,
                "SELECT id FROM timeline WHERE requirement='s_repair' AND json_extract(event,'$.phase')='candidate_ready'",
                []
            )?
            .is_empty()
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn candidate_review_triggers_directly_when_skip_module_verification_is_enabled() -> Result<()> {
    use std::sync::atomic::Ordering;

    let (_tmp, _repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_review_mock(&mut st);

    seed_merge_review_session(&st, &root, "s_skip", &base, &candidate_sha, true, false)?;
    candidate(&st, &root, "s_skip", CandidateAction::Merge)?;
    st.drain("s_skip");

    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    st.read(|db| {
        let r = session(db, "s_skip")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert!(r["error"].is_null());
        let built = field(&r, "candidate")?;
        assert_eq!(
            rows(
                db,
                "SELECT status,rev,base,candidate FROM candidate_reviews WHERE requirement='s_skip'",
                []
            )?,
            [json!({"status":"succeeded","rev":1,"base":base,"candidate":built})]
        );
        let skip_id: i64 = db.query_row(
            "SELECT id FROM timeline WHERE requirement='s_skip'
                AND json_extract(event,'$.kind')='stage'
                AND json_extract(event,'$.text')='已跳过模块检查'",
            [],
            |row| row.get(0),
        )?;
        let ready_id: i64 = db.query_row(
            "SELECT id FROM timeline WHERE requirement='s_skip'
                AND json_extract(event,'$.kind')='stage'
                AND json_extract(event,'$.phase')='candidate_ready'",
            [],
            |row| row.get(0),
        )?;
        assert!(skip_id < ready_id);
        let unverified: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM timeline WHERE requirement='s_skip'
                AND json_extract(event,'$.kind')='verification'
                AND json_extract(event,'$.status')='unverified')",
            [],
            |row| row.get(0),
        )?;
        assert!(unverified);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn candidate_review_triggers_on_resume_without_duplicates_and_keeps_rebase_semantics() -> Result<()> {
    use std::sync::atomic::Ordering;

    let (_tmp, repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_review_mock(&mut st);

    // Defensive check: review::claim ignores sessions whose candidate is NULL.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,reviewer_enabled,candidate)
             VALUES('s_null',?,'','main',?,'building',1,1,NULL)",
            params![root, base],
        )?;
        assert_eq!(review::claim(db, "s_null", "build:null")?, None);
        assert!(
            rows(
                db,
                "SELECT version FROM candidate_reviews WHERE requirement='s_null'",
                []
            )?
            .is_empty()
        );
        Ok(())
    })?;

    // Resume after a failed verification should trigger review once verification passes.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,reviewer_enabled,error)
             VALUES('s_resume',?,'','main',?,'failed',1,?,1,'previous failure')",
            params![root, base, candidate_sha],
        )?;
        Ok(())
    })?;
    let wt_resume = insert_candidate_worktree(
        &st,
        &repo,
        &root,
        "s_resume",
        "wt-resume",
        &base,
        &candidate_sha,
    )?;
    let wt_resume_str = wt_resume.to_str().context("worktree path")?.to_owned();
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_resume'",
            [wt_resume_str],
        )?;
        log(
            db,
            "s_resume",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":candidate_sha,"rev":1,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_resume","action":"resume"}),
    )?;
    st.drain("s_resume");
    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    st.read(|db| {
        let r = session(db, "s_resume")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(
            rows(
                db,
                "SELECT status,rev,base,candidate FROM candidate_reviews WHERE requirement='s_resume'",
                []
            )?,
            [json!({"status":"succeeded","rev":1,"base":base,"candidate":candidate_sha})]
        );
        Ok(())
    })?;

    // Resuming the same already-reviewed candidate again must not create a duplicate review.
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET state='stopped' WHERE id='s_resume'", [])?;
        Ok(())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_resume","action":"resume"}),
    )?;
    st.drain("s_resume");
    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    st.read(|db| {
        let r = session(db, "s_resume")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(
            rows(
                db,
                "SELECT version FROM candidate_reviews WHERE requirement='s_resume'",
                []
            )?
            .len(),
            1
        );
        assert_eq!(
            rows(
                db,
                "SELECT id FROM timeline WHERE requirement='s_resume' AND json_extract(event,'$.phase')='candidate_ready'",
                []
            )?
            .len(),
            1
        );
        Ok(())
    })?;

    // Rebase preserves original semantics and does not trigger candidate review.
    fs::write(repo.join("other.txt"), "upstream")?;
    git(&repo, &["add", "other.txt"])?;
    git(&repo, &["commit", "-m", "upstream"])?;
    let head = git(&repo, &["rev-parse", "HEAD"])?;
    refresh_meta(&st, &root)?;

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,reviewer_enabled)
             VALUES('s_rebase',?,'','main',?,'artifact_ready',1,?,1)",
            params![root, base, candidate_sha],
        )?;
        Ok(())
    })?;
    let wt_rebase = insert_candidate_worktree(
        &st,
        &repo,
        &root,
        "s_rebase",
        "wt-rebase",
        &base,
        &candidate_sha,
    )?;
    let wt_rebase_str = wt_rebase.to_str().context("worktree path")?.to_owned();
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_rebase'",
            [wt_rebase_str],
        )?;
        Ok(())
    })?;

    candidate(
        &st,
        &root,
        "s_rebase",
        CandidateAction::Rebase { head: head.clone() },
    )?;
    st.drain("s_rebase");
    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    st.read(|db| {
        let r = session(db, "s_rebase")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(r["base"], head);
        assert!(
            rows(
                db,
                "SELECT version FROM candidate_reviews WHERE requirement='s_rebase'",
                []
            )?
            .is_empty(),
            "rebase must keep original semantics and not trigger review"
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn auto_review_triggers_on_resume_shortcut_skip_verification_and_enable_switch() -> Result<()> {
    use std::sync::atomic::Ordering;

    let (_tmp, repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_review_mock(&mut st);

    // 1. resume shortcut skipping module verification directly enters artifact_ready and triggers review.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,reviewer_enabled,skip_module_verification,error)
             VALUES('s_resume_skip',?,'','main',?,'failed',1,?,1,1,'module check failed')",
            params![root, base, candidate_sha],
        )?;
        log(
            db,
            "s_resume_skip",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":candidate_sha,"rev":1,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        Ok(())
    })?;
    let wt_resume = insert_candidate_worktree(
        &st,
        &repo,
        &root,
        "s_resume_skip",
        "wt-resume-skip",
        &base,
        &candidate_sha,
    )?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_resume_skip'",
            [wt_resume.to_str().context("worktree path")?],
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_resume_skip","action":"resume"}),
    )?;
    st.drain("s_resume_skip");
    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    st.read(|db| {
        let r = session(db, "s_resume_skip")?;
        assert_eq!(r["state"], "artifact_ready");
        assert!(r["error"].is_null());
        assert_eq!(
            rows(
                db,
                "SELECT status,rev,base,candidate FROM candidate_reviews WHERE requirement='s_resume_skip'",
                []
            )?,
            [json!({"status":"succeeded","rev":1,"base":base,"candidate":candidate_sha})]
        );
        let verify_count: i64 = db.query_row(
            "SELECT count(*) FROM timeline WHERE requirement='s_resume_skip' AND json_extract(event,'$.kind')='verification'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(verify_count, 1, "shortcut resume should not rerun verification");
        Ok(())
    })?;

    // 2. set-skip-verification restoring artifact_ready triggers review.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,reviewer_enabled,skip_module_verification,error)
             VALUES('s_skip_restore',?,'','main',?,'failed',1,?,1,0,'module check failed')",
            params![root, base, candidate_sha],
        )?;
        log(
            db,
            "s_skip_restore",
            None,
            Some("build:prev"),
            &json!({
                "kind":"verification","candidate":candidate_sha,"rev":1,"command":"git rev-parse HEAD",
                "complete":true,"full":false,"status":"failed","passed":false
            }),
        )?;
        Ok(())
    })?;
    let wt_skip = insert_candidate_worktree(
        &st,
        &repo,
        &root,
        "s_skip_restore",
        "wt-skip-restore",
        &base,
        &candidate_sha,
    )?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_skip_restore'",
            [wt_skip.to_str().context("worktree path")?],
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_skip_restore","action":"set-skip-verification","module":true}),
    )?;
    st.drain("s_skip_restore");
    assert_eq!(review_calls.load(Ordering::SeqCst), 2);
    st.read(|db| {
        let r = session(db, "s_skip_restore")?;
        assert_eq!(r["state"], "artifact_ready");
        assert!(r["error"].is_null());
        assert_eq!(
            rows(
                db,
                "SELECT status,rev,base,candidate FROM candidate_reviews WHERE requirement='s_skip_restore'",
                []
            )?,
            [json!({"status":"succeeded","rev":1,"base":base,"candidate":candidate_sha})]
        );
        Ok(())
    })?;

    // 3. set-reviewer-enabled on artifact_ready triggers once and never overwrites existing reviews.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,reviewer_enabled)
             VALUES('s_enable',?,'','main',?,'artifact_ready',1,?,0)",
            params![root, base, candidate_sha],
        )?;
        Ok(())
    })?;
    let wt_enable = insert_candidate_worktree(
        &st,
        &repo,
        &root,
        "s_enable",
        "wt-enable",
        &base,
        &candidate_sha,
    )?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_enable'",
            [wt_enable.to_str().context("worktree path")?],
        )?;
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_enable","action":"set-reviewer-enabled","enabled":true}),
    )?;
    st.drain("s_enable");
    assert_eq!(review_calls.load(Ordering::SeqCst), 3);
    let first_version = st.read(|db| {
        let list = rows(
            db,
            "SELECT version,status FROM candidate_reviews WHERE requirement='s_enable'",
            [],
        )?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["status"], "succeeded");
        Ok(field(&list[0], "version")?.to_owned())
    })?;

    // Re-enabling after disabling must not trigger again or replace existing review.
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_enable","action":"set-reviewer-enabled","enabled":false}),
    )?;
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_enable","action":"set-reviewer-enabled","enabled":true}),
    )?;
    st.drain("s_enable");
    assert_eq!(review_calls.load(Ordering::SeqCst), 3);
    st.read(|db| {
        let list = rows(
            db,
            "SELECT version,status FROM candidate_reviews WHERE requirement='s_enable'",
            [],
        )?;
        assert_eq!(
            list,
            [json!({"version":first_version,"status":"succeeded"})]
        );
        Ok(())
    })?;

    // Also must not overwrite an existing failed record.
    st.write(&root, |db| {
        db.execute(
            "UPDATE candidate_reviews SET status='failed',error='旧错误',finished_at=1 WHERE version=?",
            [&first_version],
        )?;
        Ok(())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_enable","action":"set-reviewer-enabled","enabled":false}),
    )?;
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_enable","action":"set-reviewer-enabled","enabled":true}),
    )?;
    st.drain("s_enable");
    assert_eq!(review_calls.load(Ordering::SeqCst), 3);
    st.read(|db| {
        let list = rows(
            db,
            "SELECT version,status,error FROM candidate_reviews WHERE requirement='s_enable'",
            [],
        )?;
        assert_eq!(
            list,
            [json!({"version":first_version,"status":"failed","error":"旧错误"})]
        );
        Ok(())
    })?;

    // Must not auto-trigger when analyzing, holding a pending plan, or read-only.
    let wt_path = wt_enable.to_str().context("worktree path")?.to_owned();
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,reviewer_enabled,analyzing)
             VALUES('s_analyzing',?,'','main',?,'artifact_ready',1,?,?,0,1)",
            params![root, base, candidate_sha, wt_path],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,reviewer_enabled,plan)
             VALUES('s_planned',?,'','main',?,'artifact_ready',1,?,?,0,'{}')",
            params![root, base, candidate_sha, wt_path],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,reviewer_enabled,read_only)
             VALUES('s_readonly',?,'','main',?,'artifact_ready',1,?,?,0,1)",
            params![root, base, candidate_sha, wt_path],
        )?;
        Ok(())
    })?;
    for sid in ["s_analyzing", "s_planned", "s_readonly"] {
        request(
            &st,
            "/coordinator",
            &json!({"root":root,"requirement":sid,"action":"set-reviewer-enabled","enabled":true}),
        )?;
        st.drain(sid);
        st.read(|db| {
            assert!(
                rows(
                    db,
                    "SELECT version FROM candidate_reviews WHERE requirement=?",
                    [sid]
                )?
                .is_empty(),
                "{sid} must not auto-trigger review"
            );
            Ok(())
        })?;
    }
    assert_eq!(review_calls.load(Ordering::SeqCst), 3);
    Ok(())
}

#[test]
fn manual_review_runs_when_disabled_replaces_terminal_versions_and_rejects_pending_submission()
-> Result<()> {
    use std::sync::atomic::Ordering;

    let (_tmp, repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_review_mock(&mut st);

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,reviewer_enabled)
             VALUES('s_manual',?,'','main',?,'artifact_ready',2,?,0)",
            params![root, base, candidate_sha],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,reviewer_enabled,read_only)
             VALUES('s_ro',?,'','main',?,'artifact_ready',1,?,0,1)",
            params![root, base, candidate_sha],
        )?;
        Ok(())
    })?;
    let wt_dir = insert_candidate_worktree(
        &st,
        &repo,
        &root,
        "s_manual",
        "wt-manual",
        &base,
        &candidate_sha,
    )?;
    let wt_str = wt_dir.to_str().context("worktree path")?.to_owned();
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET dir=? WHERE id='s_manual'", [&wt_str])?;
        Ok(())
    })?;

    // Read-only session is rejected.
    let ro_err = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_ro","action":"review"}),
    )
    .unwrap_err();
    assert!(ro_err.to_string().contains("原生对话会话不支持操作 review"));

    // Non-ready, analyzing, and pending-plan states are rejected.
    for (sql, label) in [
        ("UPDATE sessions SET state='failed' WHERE id='s_manual'", "failed"),
        ("UPDATE sessions SET state='artifact_ready',analyzing=1 WHERE id='s_manual'", "analyzing"),
        ("UPDATE sessions SET analyzing=0,plan='{}' WHERE id='s_manual'", "plan"),
    ] {
        st.write(&root, |db| {
            db.execute(sql, [])?;
            Ok(())
        })?;
        let err = request(
            &st,
            "/coordinator",
            &json!({"root":root,"requirement":"s_manual","action":"review","rev":2,"expectedRev":2,"candidate":candidate_sha}),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("当前候选不可审查"),
            "{label}: unexpected error: {err:#}"
        );
    }
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='artifact_ready',analyzing=0,plan=NULL WHERE id='s_manual'",
            [],
        )?;
        Ok(())
    })?;

    // Mismatched candidate is rejected.
    let cand_err = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_manual","action":"review","rev":2,"expectedRev":2,"candidate":"wrong-sha"}),
    )
    .unwrap_err();
    assert!(cand_err.to_string().contains("候选已更新"));

    // Manual review succeeds even when reviewer_enabled=0.
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_manual","action":"review","rev":2,"expectedRev":2,"candidate":candidate_sha}),
    )?;
    st.drain("s_manual");
    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    let v1 = st.read(|db| {
        let r = session(db, "s_manual")?;
        assert_eq!(r["reviewer_enabled"], 0);
        let list = rows(
            db,
            "SELECT version,status,rev,base,candidate FROM candidate_reviews WHERE requirement='s_manual'",
            [],
        )?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["status"], "succeeded");
        Ok(field(&list[0], "version")?.to_owned())
    })?;

    // Manual re-review after succeeded replaces the row with a new version.
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_manual","action":"review","rev":2,"expectedRev":2,"candidate":candidate_sha}),
    )?;
    st.drain("s_manual");
    assert_eq!(review_calls.load(Ordering::SeqCst), 2);
    let v2 = st.read(|db| {
        let list = rows(
            db,
            "SELECT version,status FROM candidate_reviews WHERE requirement='s_manual'",
            [],
        )?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["status"], "succeeded");
        let ver = field(&list[0], "version")?.to_owned();
        assert_ne!(ver, v1);
        Ok(ver)
    })?;

    // Manual re-review after failed replaces the row with a new version.
    st.write(&root, |db| {
        db.execute(
            "UPDATE candidate_reviews SET status='failed',error='执行失败',finished_at=1 WHERE version=?",
            [&v2],
        )?;
        Ok(())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_manual","action":"review","rev":2,"expectedRev":2,"candidate":candidate_sha}),
    )?;
    st.drain("s_manual");
    assert_eq!(review_calls.load(Ordering::SeqCst), 3);
    let v3 = st.read(|db| {
        let list = rows(
            db,
            "SELECT version,status,error FROM candidate_reviews WHERE requirement='s_manual'",
            [],
        )?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["status"], "succeeded");
        assert!(list[0]["error"].is_null());
        let ver = field(&list[0], "version")?.to_owned();
        assert_ne!(ver, v2);
        Ok(ver)
    })?;

    // Pending submission blocks manual re-review.
    st.write(&root, |db| {
        db.execute(
            "UPDATE candidate_reviews SET submission=? WHERE version=?",
            params![json!({"status":"pending","messageId":1,"findingIds":["f1"]}), v3],
        )?;
        Ok(())
    })?;
    let pending_err = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_manual","action":"review","rev":2,"expectedRev":2,"candidate":candidate_sha}),
    )
    .unwrap_err();
    assert!(
        pending_err
            .to_string()
            .contains("请等待协调员处理当前候选的审查问题"),
        "unexpected error: {pending_err:#}"
    );
    assert_eq!(review_calls.load(Ordering::SeqCst), 3);
    st.read(|db| {
        let list = rows(
            db,
            "SELECT version,status FROM candidate_reviews WHERE requirement='s_manual'",
            [],
        )?;
        assert_eq!(list, [json!({"version":v3,"status":"succeeded"})]);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn stop_review_halts_immediately_even_during_analysis_and_allows_re_review() -> Result<()> {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};

    let (_tmp, repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let block_next = Arc::new(AtomicBool::new(true));
    let completed_calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    {
        let block_next = block_next.clone();
        let completed_calls = completed_calls.clone();
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .review_mock = Some(Box::new(move |_, _, cancel| {
            if block_next.load(Ordering::SeqCst) {
                let _ = entered_tx.send(());
                let deadline = Instant::now() + Duration::from_secs(5);
                while !cancel.is_cancelled() {
                    if Instant::now() >= deadline {
                        bail!("timed out waiting for review cancellation");
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                bail!("cancelled");
            }
            completed_calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!({
                "verdict": "correct",
                "justification": "重审通过",
                "findings": []
            })
            .to_string())
        }));
    }

    st.write(&root, |db| {
        db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO remote_devices(id,name,public_key,kind,created_at,last_seen_at)
             VALUES('phone','Phone','pk','mobile',1,1)",
            [],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,reviewer_enabled)
             VALUES('s_stop',?,'','main',?,'artifact_ready',1,?,0)",
            params![root, base, candidate_sha],
        )?;
        Ok(())
    })?;
    let wt_dir = insert_candidate_worktree(
        &st,
        &repo,
        &root,
        "s_stop",
        "wt-stop",
        &base,
        &candidate_sha,
    )?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET dir=? WHERE id='s_stop'",
            [wt_dir.to_str().context("worktree path")?],
        )?;
        Ok(())
    })?;

    let phone = crate::remote_storage::Device {
        id: "phone",
        public_key: "pk",
    };
    let started = crate::remote_storage::request(
        &st,
        &phone,
        "/coordinator",
        json!({
            "root": root,
            "requirement": "s_stop",
            "action": "review",
            "rev": 1,
            "expectedRev": 1,
            "candidate": candidate_sha
        }),
    )?;
    let started_req = find_requirement(&started, "s_stop")?;
    assert_eq!(started_req["candidateReview"]["status"], "running");
    let v1 = field(&started_req["candidateReview"], "version")?.to_owned();

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .context("review mock did not start")?;

    // Reject duplicate manual review while already running.
    let dup_err = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_stop","action":"review","rev":1,"expectedRev":1,"candidate":candidate_sha}),
    )
    .unwrap_err();
    assert!(dup_err.to_string().contains("正在审查中"));

    // Reject stop-review with mismatched candidateVersion.
    let mismatch_err = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_stop","action":"stop-review","rev":1,"candidateVersion":"stale-version"}),
    )
    .unwrap_err();
    assert!(mismatch_err.to_string().contains("候选审查已更新"));

    // Allow stop-review without expectedRev even while analyzing and holding a plan.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET analyzing=1,plan='{}' WHERE id='s_stop'",
            [],
        )?;
        Ok(())
    })?;
    let stopped = crate::remote_storage::request(
        &st,
        &phone,
        "/coordinator",
        json!({
            "root": root,
            "requirement": "s_stop",
            "action": "stop-review",
            "rev": 1,
            "candidateVersion": v1
        }),
    )?;
    let stopped_req = find_requirement(&stopped, "s_stop")?;
    assert_eq!(stopped_req["candidateReview"]["status"], "failed");
    assert_eq!(stopped_req["candidateReview"]["error"], "候选审查已停止");
    assert!(stopped_req["candidateReview"]["finishedAt"].is_i64());

    st.drain("s_stop");
    st.read(|db| {
        let list = rows(
            db,
            "SELECT version,status,error,finished_at FROM candidate_reviews WHERE requirement='s_stop'",
            [],
        )?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["version"], v1);
        assert_eq!(list[0]["status"], "failed");
        assert_eq!(list[0]["error"], "候选审查已停止");
        assert!(list[0]["finished_at"].is_i64());
        Ok(())
    })?;

    // Stopping again when no review is running fails.
    let no_running_err = request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_stop","action":"stop-review"}),
    )
    .unwrap_err();
    assert!(no_running_err.to_string().contains("没有进行中的候选审查"));

    // Clear analyzing/plan and allow a fresh manual review to succeed.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET analyzing=0,plan=NULL WHERE id='s_stop'",
            [],
        )?;
        Ok(())
    })?;
    block_next.store(false, Ordering::SeqCst);
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_stop","action":"review","rev":1,"expectedRev":1,"candidate":candidate_sha}),
    )?;
    st.drain("s_stop");
    assert_eq!(completed_calls.load(Ordering::SeqCst), 1);
    st.read(|db| {
        let list = rows(
            db,
            "SELECT version,status,error FROM candidate_reviews WHERE requirement='s_stop'",
            [],
        )?;
        assert_eq!(list.len(), 1);
        assert_ne!(list[0]["version"], v1);
        assert_eq!(list[0]["status"], "succeeded");
        assert!(list[0]["error"].is_null());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn review_restores_missing_candidate_worktree_and_updates_session_dir() -> Result<()> {
    use std::sync::atomic::Ordering;

    let (tmp, _repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_review_mock(&mut st);
    let gone_dir = tmp.path().join("gone-review-worktree");
    let gone_str = gone_dir.to_str().context("gone path")?.to_owned();
    assert!(!gone_dir.exists());

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,reviewer_enabled)
             VALUES('s_null_dir',?,'','main',?,'artifact_ready',1,?,NULL,0)",
            params![root, base, candidate_sha],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,reviewer_enabled)
             VALUES('s_gone_dir',?,'','main',?,'artifact_ready',1,?,?,0)",
            params![root, base, candidate_sha, gone_str],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,reviewer_enabled)
             VALUES('s_missing_sha',?,'','main',?,'artifact_ready',1,'deadbeefdeadbeefdeadbeefdeadbeefdeadbeef',NULL,0)",
            params![root, base],
        )?;
        Ok(())
    })?;

    for sid in ["s_null_dir", "s_gone_dir"] {
        request(
            &st,
            "/coordinator",
            &json!({"root":root,"requirement":sid,"action":"review","rev":1,"expectedRev":1,"candidate":candidate_sha}),
        )?;
        st.drain(sid);
        st.read(|db| {
            let r = session(db, sid)?;
            let reviews = rows(
                db,
                "SELECT version,status,error FROM candidate_reviews WHERE requirement=?",
                [sid],
            )?;
            assert_eq!(reviews.len(), 1);
            assert_eq!(reviews[0]["status"], "succeeded", "{}", reviews[0]["error"]);
            let version = field(&reviews[0], "version")?;
            let expected_dir = worktree_dir(&st, Path::new(&root), "review", "review", version);
            let expected_str = expected_dir.to_str().context("expected worktree path")?;
            let restored = field(&r, "dir")?;
            assert_eq!(restored, expected_str);
            let restored_path = Path::new(restored);
            assert!(restored_path.is_dir(), "{sid}: restored worktree must exist");
            assert_eq!(git(restored_path, &["rev-parse", "HEAD"])?, candidate_sha);
            let wt_rows = rows(
                db,
                "SELECT id,dir,base,artifact FROM worktrees WHERE requirement=?",
                [sid],
            )?;
            assert_eq!(
                wt_rows,
                [json!({"id":version,"dir":restored,"base":base,"artifact":candidate_sha})]
            );
            Ok(())
        })?;
    }
    assert_eq!(review_calls.load(Ordering::SeqCst), 2);

    // Missing candidate commit fails cleanly without creating worktree rows or updating sessions.dir.
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s_missing_sha","action":"review","rev":1,"expectedRev":1}),
    )?;
    st.drain("s_missing_sha");
    st.read(|db| {
        let r = session(db, "s_missing_sha")?;
        assert!(r["dir"].is_null());
        let reviews = rows(
            db,
            "SELECT status,error FROM candidate_reviews WHERE requirement='s_missing_sha'",
            [],
        )?;
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0]["status"], "failed");
        assert!(
            field(&reviews[0], "error")?.contains("候选提交不存在"),
            "unexpected error: {}",
            reviews[0]["error"]
        );
        assert!(
            rows(db, "SELECT id FROM worktrees WHERE requirement='s_missing_sha'", [])?.is_empty()
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn submit_findings_accepted_disables_auto_review_and_skips_rework_auto_review() -> Result<()> {
    use std::sync::atomic::Ordering;

    let (_tmp, _repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_finding_review_mock(&mut st);
    Arc::get_mut(&mut st)
        .expect("fresh state is unique")
        .agent
        .mock = Some(Box::new(|_, invocation, _| {
        if invocation.schema.is_some() {
            let ctx: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("context")?)?;
            let decision = match field(&ctx["session"], "id")? {
                "s_exec" => review_decision("execute"),
                "s_plan" => review_decision("plan"),
                "s_clarify" => review_decision("clarify"),
                other => bail!("unexpected session {other}"),
            };
            return Ok(decision.to_string());
        }
        fs::write(invocation.dir.join("fix.txt"), "fixed")?;
        Ok("已完成修复\n---COMMIT---\n修复审查问题".into())
    }));

    // Execute consumes reviewer_enabled and reworked candidate does not auto-trigger review.
    prepare_reviewed_session(&st, &root, "s_exec", &base, &candidate_sha)?;
    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    let (first_sha, v_exec) = submit_first_finding(&st, &root, "s_exec")?;
    st.drain("s_exec");
    assert_eq!(
        review_calls.load(Ordering::SeqCst),
        1,
        "reworked candidate must not auto-trigger review after submission"
    );
    st.read(|db| {
        let r = session(db, "s_exec")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert!(r["error"].is_null());
        assert_eq!(r["rev"], 2);
        assert_eq!(r["reviewer_enabled"], 0);
        assert_ne!(field(&r, "candidate")?, first_sha);
        assert!(
            review::current(db, &r)?.is_null(),
            "reworked candidate must not have an auto review row"
        );
        assert_eq!(review_submission(db, &v_exec)?["status"], "submitted");
        Ok(())
    })?;
    let snap = snapshot(&st, &root)?;
    assert_eq!(find_requirement(&snap, "s_exec")?["reviewerEnabled"], false);

    // Plan and Clarify also consume reviewer_enabled when accepting findings.
    for (sid, expected_calls) in [("s_plan", 2), ("s_clarify", 3)] {
        prepare_reviewed_session(&st, &root, sid, &base, &candidate_sha)?;
        assert_eq!(review_calls.load(Ordering::SeqCst), expected_calls);
        let (_, version) = submit_first_finding(&st, &root, sid)?;
        st.drain(sid);
        st.read(|db| {
            let r = session(db, sid)?;
            assert!(r["error"].is_null(), "{sid}: {}", r["error"]);
            assert_eq!(r["analyzing"], 0);
            assert_eq!(r["state"], "artifact_ready");
            assert_eq!(r["reviewer_enabled"], 0, "{sid} must disable auto review");
            if sid == "s_plan" {
                assert!(r["plan"].is_string());
            } else {
                assert!(r["question"].is_object());
            }
            assert_eq!(review_submission(db, &version)?["status"], "submitted");
            Ok(())
        })?;
        let snap = snapshot(&st, &root)?;
        assert_eq!(find_requirement(&snap, sid)?["reviewerEnabled"], false);
    }
    assert_eq!(review_calls.load(Ordering::SeqCst), 3);
    Ok(())
}

#[test]
fn disabled_auto_review_after_submit_still_allows_manual_review_and_reenabling() -> Result<()> {
    use std::sync::atomic::Ordering;

    let (_tmp, _repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let review_calls = install_finding_review_mock(&mut st);
    Arc::get_mut(&mut st)
        .expect("fresh state is unique")
        .agent
        .mock = Some(Box::new(|_, invocation, _| {
        if invocation.schema.is_some() {
            let ctx: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("context")?)?;
            let decision = match field(&ctx["session"], "id")? {
                "s_manual" | "s_reenable_ready" => review_decision("execute"),
                "s_reenable_plan" => review_decision("plan"),
                other => bail!("unexpected session {other}"),
            };
            return Ok(decision.to_string());
        }
        fs::write(invocation.dir.join("fix.txt"), "fixed")?;
        Ok("已完成修复\n---COMMIT---\n修复审查问题".into())
    }));

    // 1. After auto-review is turned off, manual review still works on the new candidate.
    prepare_reviewed_session(&st, &root, "s_manual", &base, &candidate_sha)?;
    submit_first_finding(&st, &root, "s_manual")?;
    st.drain("s_manual");
    assert_eq!(review_calls.load(Ordering::SeqCst), 1);
    let manual_new_sha = st.read(|db| {
        let r = session(db, "s_manual")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(r["rev"], 2);
        assert_eq!(r["reviewer_enabled"], 0);
        assert!(review::current(db, &r)?.is_null());
        Ok(field(&r, "candidate")?.to_owned())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_manual",
            "action": "review",
            "rev": 2,
            "expectedRev": 2,
            "candidate": manual_new_sha
        }),
    )?;
    st.drain("s_manual");
    assert_eq!(review_calls.load(Ordering::SeqCst), 2);
    st.read(|db| {
        let r = session(db, "s_manual")?;
        assert_eq!(r["reviewer_enabled"], 0);
        let current = review::current(db, &r)?;
        assert_eq!(current["status"], "succeeded");
        assert_eq!(current["rev"], 2);
        assert_eq!(current["candidate"], manual_new_sha);
        Ok(())
    })?;

    // 2. Re-enabling set-reviewer-enabled on an unreviewed ready candidate triggers auto-review.
    prepare_reviewed_session(&st, &root, "s_reenable_ready", &base, &candidate_sha)?;
    submit_first_finding(&st, &root, "s_reenable_ready")?;
    st.drain("s_reenable_ready");
    assert_eq!(review_calls.load(Ordering::SeqCst), 3);
    st.read(|db| {
        let r = session(db, "s_reenable_ready")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(r["rev"], 2);
        assert_eq!(r["reviewer_enabled"], 0);
        assert!(review::current(db, &r)?.is_null());
        Ok(())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_reenable_ready",
            "action": "set-reviewer-enabled",
            "enabled": true
        }),
    )?;
    st.drain("s_reenable_ready");
    assert_eq!(review_calls.load(Ordering::SeqCst), 4);
    st.read(|db| {
        let r = session(db, "s_reenable_ready")?;
        assert_eq!(r["reviewer_enabled"], 1);
        let current = review::current(db, &r)?;
        assert_eq!(current["status"], "succeeded");
        assert_eq!(current["rev"], 2);
        Ok(())
    })?;
    let snap = snapshot(&st, &root)?;
    assert_eq!(
        find_requirement(&snap, "s_reenable_ready")?["reviewerEnabled"],
        true
    );

    // 3. Re-enabling set-reviewer-enabled before starting a repair plan auto-reviews the next merge.
    prepare_reviewed_session(&st, &root, "s_reenable_plan", &base, &candidate_sha)?;
    submit_first_finding(&st, &root, "s_reenable_plan")?;
    st.drain("s_reenable_plan");
    assert_eq!(review_calls.load(Ordering::SeqCst), 5);
    st.read(|db| {
        let r = session(db, "s_reenable_plan")?;
        assert_eq!(r["reviewer_enabled"], 0);
        assert!(r["plan"].is_string());
        Ok(())
    })?;
    request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_reenable_plan",
            "action": "set-reviewer-enabled",
            "enabled": true
        }),
    )?;
    st.drain("s_reenable_plan");
    assert_eq!(review_calls.load(Ordering::SeqCst), 5);
    request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_reenable_plan",
            "action": "start"
        }),
    )?;
    st.drain("s_reenable_plan");
    assert_eq!(review_calls.load(Ordering::SeqCst), 6);
    st.read(|db| {
        let r = session(db, "s_reenable_plan")?;
        assert_eq!(r["state"], "artifact_ready", "{}", r["error"]);
        assert_eq!(r["rev"], 2);
        assert_eq!(r["reviewer_enabled"], 1);
        let current = review::current(db, &r)?;
        assert_eq!(current["status"], "succeeded");
        assert_eq!(current["rev"], 2);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn submit_findings_reply_failure_and_stop_preserve_auto_review_until_accepted() -> Result<()> {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};

    let (_tmp, _repo, root, base, candidate_sha, mut st) = init_candidate_test_repo()?;
    let _review_calls = install_finding_review_mock(&mut st);
    let reply_first = Arc::new(AtomicBool::new(true));
    let fail_first = Arc::new(AtomicBool::new(true));
    let block_stop = Arc::new(AtomicBool::new(true));
    let (stop_entered_tx, stop_entered_rx) = mpsc::channel();
    {
        let reply_first = reply_first.clone();
        let fail_first = fail_first.clone();
        let block_stop = block_stop.clone();
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, invocation, cancel| {
            let ctx: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("context")?)?;
            match field(&ctx["session"], "id")? {
                "s_reply" => {
                    let intent = if reply_first.swap(false, Ordering::SeqCst) {
                        "reply"
                    } else {
                        "plan"
                    };
                    Ok(review_decision(intent).to_string())
                }
                "s_fail" => {
                    if fail_first.swap(false, Ordering::SeqCst) {
                        bail!("模拟协调员分析失败");
                    }
                    Ok(review_decision("clarify").to_string())
                }
                "s_stop" => {
                    if block_stop.load(Ordering::SeqCst) {
                        let _ = stop_entered_tx.send(());
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while !cancel.is_cancelled() {
                            if Instant::now() >= deadline {
                                bail!("timed out waiting for stop-analysis cancellation");
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        bail!("stopped");
                    }
                    Ok(review_decision("plan").to_string())
                }
                other => bail!("unexpected session {other}"),
            }
        }));
    }

    // 1. Reply clears submission and keeps reviewer_enabled=1 until a resubmission is accepted.
    prepare_reviewed_session(&st, &root, "s_reply", &base, &candidate_sha)?;
    let (_, v_reply) = submit_first_finding(&st, &root, "s_reply")?;
    st.drain("s_reply");
    st.read(|db| {
        let r = session(db, "s_reply")?;
        assert!(r["error"].is_null(), "{}", r["error"]);
        assert_eq!(r["analyzing"], 0);
        assert_eq!(r["reviewer_enabled"], 1);
        assert!(review_submission(db, &v_reply)?.is_null());
        Ok(())
    })?;
    assert_eq!(
        find_requirement(&snapshot(&st, &root)?, "s_reply")?["reviewerEnabled"],
        true
    );
    submit_first_finding(&st, &root, "s_reply")?;
    st.drain("s_reply");
    st.read(|db| {
        let r = session(db, "s_reply")?;
        assert!(r["error"].is_null(), "{}", r["error"]);
        assert_eq!(r["reviewer_enabled"], 0);
        assert_eq!(review_submission(db, &v_reply)?["status"], "submitted");
        Ok(())
    })?;
    assert_eq!(
        find_requirement(&snapshot(&st, &root)?, "s_reply")?["reviewerEnabled"],
        false
    );

    // 2. Analysis failure marks submission failed and keeps reviewer_enabled=1 until accepted.
    prepare_reviewed_session(&st, &root, "s_fail", &base, &candidate_sha)?;
    let (_, v_fail) = submit_first_finding(&st, &root, "s_fail")?;
    st.drain("s_fail");
    st.read(|db| {
        let r = session(db, "s_fail")?;
        assert_eq!(r["analyzing"], 0);
        assert!(
            field(&r, "error")?.contains("协调员未完成审查问题处理"),
            "unexpected error: {}",
            r["error"]
        );
        assert_eq!(r["reviewer_enabled"], 1);
        assert_eq!(review_submission(db, &v_fail)?["status"], "failed");
        Ok(())
    })?;
    submit_first_finding(&st, &root, "s_fail")?;
    st.drain("s_fail");
    st.read(|db| {
        let r = session(db, "s_fail")?;
        assert!(r["error"].is_null(), "{}", r["error"]);
        assert_eq!(r["analyzing"], 0);
        assert_eq!(r["reviewer_enabled"], 0);
        assert_eq!(review_submission(db, &v_fail)?["status"], "submitted");
        Ok(())
    })?;

    // 3. Manual stop-analysis marks submission failed and keeps reviewer_enabled=1 until accepted.
    prepare_reviewed_session(&st, &root, "s_stop", &base, &candidate_sha)?;
    let (_, v_stop) = submit_first_finding(&st, &root, "s_stop")?;
    stop_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .context("review findings analysis did not start")?;
    request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_stop",
            "action": "stop-analysis"
        }),
    )?;
    st.drain("s_stop");
    st.read(|db| {
        let r = session(db, "s_stop")?;
        assert_eq!(r["analyzing"], 0);
        assert_eq!(r["reviewer_enabled"], 1);
        assert_eq!(review_submission(db, &v_stop)?["status"], "failed");
        Ok(())
    })?;
    block_stop.store(false, Ordering::SeqCst);
    submit_first_finding(&st, &root, "s_stop")?;
    st.drain("s_stop");
    st.read(|db| {
        let r = session(db, "s_stop")?;
        assert!(r["error"].is_null(), "{}", r["error"]);
        assert_eq!(r["analyzing"], 0);
        assert_eq!(r["reviewer_enabled"], 0);
        assert_eq!(review_submission(db, &v_stop)?["status"], "submitted");
        Ok(())
    })?;
    Ok(())
}
