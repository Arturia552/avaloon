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
