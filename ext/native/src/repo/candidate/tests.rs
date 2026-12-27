use super::*;

#[test]
fn merge_requires_a_direct_request_for_the_same_candidate() -> Result<()> {
    let ready = json!({
        "state":"artifact_ready", "candidate":"abc", "rev":3, "branch":"main", "base":"base"
    });
    for input in [
        "合并当前候选",
        "  请把当前候选合并到目标分支。 ",
        "确认合并现有候选到 main！",
        "将这个候选版本合并至主分支",
        "直接合并当前候选吧",
        "Please MERGE the current candidate into main.",
        "merge this candidate",
    ] {
        validate_merge_request(input, &ready, &ready).with_context(|| input)?;
    }
    for input in [
        "直接合并！",
        "不要合并当前候选",
        "合并当前候选，先等等",
        "可以合并当前候选吗",
        "合并当前候选？",
        "如果通过就合并当前候选",
        "合并当前候选前需要做什么",
        "讨论一下如何合并当前候选",
        "合并当前候选方案",
        "按照推荐来，直接合并",
        "合并当前候选到 dev",
        "\"合并当前候选\"",
        "> 合并当前候选",
        "`merge the current candidate`",
        "never merge the current candidate",
        "Merge this candidate?",
        "merge this candidate if all checks pass",
        "Let's discuss how to merge this candidate",
        "git merge main",
    ] {
        assert!(
            validate_merge_request(input, &ready, &ready).is_err(),
            "{input}"
        );
    }
    for (key, value) in [
        ("state", json!("building")),
        ("plan", json!("{}")),
        ("candidate", json!("new")),
        ("rev", json!(4)),
        ("base", json!("other")),
        ("branch", json!("dev")),
    ] {
        let mut current = ready.clone();
        current[key] = value;
        assert!(
            validate_merge_request("合并当前候选", &ready, &current).is_err(),
            "{key}"
        );
    }
    Ok(())
}

#[test]
fn dispatch_verification_repair_writes_board_repair_post_without_static_handoff() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    st.write_silent(|db| {
        db.execute("INSERT INTO projects VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES('s_rep','/repo','验证返修','building',1,'main','base-sha','cand-sha')",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state)
             VALUES('t_orig','s_rep','impl',?1,0,'artifact_ready')",
            [json!({
                "key": "impl",
                "title": "主实现",
                "delivery": "实现逻辑",
                "dependsOn": [],
                "paths": ["src/lib.rs"],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "worktree"
            })
            .to_string()],
        )?;
        let failure = json!({
            "rev": 1,
            "candidate": "cand-sha",
            "scope": "build:1",
            "command": "cargo test --lib",
            "complete": true,
            "full": false,
            "firstFailedCase": "repo::tests::check_board",
            "error": "assertion failed"
        });
        let repair_post = dispatch_verification_repair(
            db,
            "s_rep",
            &failure,
            "修复 check_board 断言失败".into(),
        )?;
        assert_eq!(repair_post.rev, 2);
        assert_eq!(repair_post.author_kind, board::BoardAuthorKind::System);
        assert_eq!(repair_post.kind, board::BoardPostKind::Request);
        assert!(repair_post.body.contains("修复 check_board 断言失败"));
        assert!(repair_post.body.contains("cargo test --lib"));
        assert!(repair_post.body.contains("repo::tests::check_board"));
        assert_eq!(repair_post.mentions.len(), 1);

        let repair_key = &repair_post.mentions[0];
        let repair_task = one(
            db,
            "SELECT id, definition FROM tasks WHERE requirement='s_rep' AND plan_key=?1 AND enabled=1",
            [repair_key],
        )?;
        let raw_def = field(&repair_task, "definition")?;
        let def_val: Value = serde_json::from_str(raw_def)?;
        assert!(def_val.get("handoff").is_none(), "repair task must not contain handoff");
        let parsed: TaskSpec = serde_json::from_str(raw_def)?;
        assert_eq!(parsed.depends_on, vec!["impl"]);

        let worker_ctx =
            board::worker_board_context(db, "s_rep", field(&repair_task, "id")?)?;
        assert_eq!(
            worker_ctx
                .unread_mentions
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            vec![repair_post.id]
        );
        Ok(())
    })
}
