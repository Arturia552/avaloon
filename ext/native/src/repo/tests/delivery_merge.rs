use super::*;

#[test]
fn merge_squashes_multi_commit_candidate_including_simplification_into_single_commit() -> Result<()> {
    const MESSAGE: &str = "feat: 新增两个示例文件";
    let (_tmp, repo, root, base, mut st) = init_empty_delivery_repo()?;
    Arc::get_mut(&mut st)
        .expect("fresh state is unique")
        .agent
        .mock = Some(Box::new(|_, _, _| Ok(MESSAGE.into())));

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
        "chore: 新增 a.txt、b.txt"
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
