use super::*;

#[test]
fn legacy_choice_keeps_its_reason_without_an_index() -> Result<()> {
    let choice: Choice = serde_json::from_value(json!({
        "mode":"single","prompt":"范围","options":["全部","部分"],"recommendation":"覆盖全部场景"
    }))?;
    assert_eq!(choice.recommended_index, None);
    assert_eq!(choice.recommendation.as_deref(), Some("覆盖全部场景"));
    Ok(())
}

#[test]
fn rejected_decisions_preserve_the_candidate_tasks_and_question() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut st = State::open(tmp.path())?;
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(|_, invocation, _| {
        let ctx: Value =
            serde_json::from_str(invocation.prompt.lines().last().context("context")?)?;
        let mut decision = json!({
            "intent":"clarify","title":"","message":"确认范围","tasks":[],"cancelTasks":[],"boardPosts":[],
            "fullTest":false,"reviewTests":false,
            "question":{"mode":"single","prompt":"范围","options":["全部","部分"],"recommendedIndex":null,"recommendation":null}
        });
        match field(&ctx["session"], "id")? {
            "add" => {
                decision["tasks"] = json!([{
                    "key":"new","title":"新增","delivery":"新增功能",
                    "dependsOn":[],"paths":[],"reusePaths":[],"reuseAttempt":null
                }])
            }
            "cancel" => decision["cancelTasks"] = json!(["cancel"]),
            "target" => {
                decision["intent"] = json!("execute");
                decision["question"] = Value::Null;
                decision["cancelTasks"] = json!(["target"]);
            }
            "merge" => {
                decision["intent"] = json!("merge");
                decision["question"] = Value::Null;
                decision["boardPosts"] = json!([]);
            }
            other => bail!("unexpected session {other}"),
        }
        Ok(decision.to_string())
    }));
    st.repos
        .lock()
        .unwrap()
        .insert("root".into(), json!({"root":"root"}));
    st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        Ok(())
    })?;
    let question = json!({"mode":"single","prompt":"原问题","options":["A","B"]});
    for sid in ["add", "cancel", "target", "merge"] {
        let mid = st.write("root", |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,rev,candidate,dir,question)
                     VALUES(?,'root','','main','base','artifact_ready',3,'sha','dir',?)",
                params![sid, question],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,artifact)
                     VALUES(?1,?1,'old',?2,0,'artifact_ready','old-sha')",
                params![sid, json!({"key":"old","title":"原任务","delivery":"保留",
                    "dependsOn":[],"paths":[],"reusePaths":[]})],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content,discussion) VALUES(?,'lead','共识',?)",
                params![sid, json!({"status":"confirmed","confirmedItems":[],"summary":"共识"})],
            )?;
            Ok(db.last_insert_rowid())
        })?;
        let mut body = json!({"action":"discuss","root":"root","requirement":sid});
        let expected = match sid {
            "target" => {
                body["targetTaskId"] = json!(sid);
                body["text"] = json!("补充要求");
                "Decision JSON Schema"
            }
            "merge" => {
                body["text"] = json!("先不要合并当前候选");
                "请明确指定"
            }
            _ => {
                body["action"] = json!("plan-discussion");
                body["discussionMessage"] = json!(mid);
                "本轮澄清不能"
            }
        };
        request(&st, "/coordinator", &body)?;
        st.drain(sid);
        st.read(|db| {
            let r = session(db, sid)?;
            assert!(field(&r, "error")?.contains(expected), "{sid}: {}", r["error"]);
            assert_eq!(r["analyzing"], 0);
            assert_eq!(r["state"], "artifact_ready");
            assert_eq!(r["rev"], 3);
            assert_eq!(r["candidate"], "sha");
            assert_eq!(r["dir"], "dir");
            assert_eq!(r["question"], question);
            assert!(r["plan"].is_null() && r["candidate_run"].is_null());
            assert_eq!(
                rows(db, "SELECT plan_key,state,enabled,artifact FROM tasks WHERE requirement=?", [sid])?,
                [json!({"plan_key":"old","state":"artifact_ready","enabled":1,"artifact":"old-sha"})]
            );
            assert!(!db.prepare("SELECT 1 FROM messages WHERE requirement=? AND
                    (delivery_status='queuedForNextRun' OR (role='lead' AND id>?))")?
                .exists(params![sid, mid])?);
            Ok(())
        })?;
    }
    Ok(())
}

fn init_candidate_test_repo() -> Result<(tempfile::TempDir, PathBuf, String, String, String, Arc<State>)> {
    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    fs::write(repo.join("change.txt"), "candidate")?;
    git(&repo, &["add", "change.txt"])?;
    git(&repo, &["commit", "-m", "candidate"])?;
    let candidate = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["tag", "candidate", &candidate])?;
    git(&repo, &["reset", "--hard", &base])?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let st = State::open(&tmp.path().join("db"))?;
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        Ok(())
    })?;
    Ok((tmp, repo, root, base, candidate, st))
}

fn insert_candidate_worktree(
    st: &State,
    repo: &Path,
    root: &str,
    sid: &str,
    token: &str,
    base: &str,
    candidate: &str,
) -> Result<PathBuf> {
    let wt_dir = worktree_dir(st, Path::new(root), "candidate", "candidate", token);
    fs::create_dir_all(wt_dir.parent().context("missing worktrees parent")?)?;
    let wt_str = wt_dir.to_str().context("worktree path")?;
    git(repo, &["worktree", "add", "--detach", wt_str, candidate])?;
    st.write(root, |db| {
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES(?,?,?,?,?)",
            params![token, sid, wt_str, base, candidate],
        )?;
        Ok(())
    })?;
    Ok(wt_dir)
}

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

fn install_review_mock(st: &mut Arc<State>) -> Arc<std::sync::atomic::AtomicUsize> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    Arc::get_mut(st)
        .expect("fresh state is unique")
        .agent
        .review_mock = Some(Box::new(move |_, _, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(json!({
            "verdict": "correct",
            "justification": "审查完成",
            "findings": []
        })
        .to_string())
    }));
    calls
}

fn seed_merge_review_session(
    st: &State,
    root: &str,
    sid: &str,
    base: &str,
    artifact: &str,
    skip_module: bool,
    full_test: bool,
) -> Result<()> {
    let task_def = json!({
        "key": "t1",
        "title": "任务1",
        "delivery": "交付改动",
        "dependsOn": [],
        "paths": ["change.txt"],
        "reusePaths": [],
        "reuseAttempt": null
    });
    st.write(root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,rev,reviewer_enabled,skip_module_verification)
             VALUES(?,?,'','main',?,'running',1,1,?)",
            params![sid, root, base, i64::from(skip_module)],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,artifact)
             VALUES(?,?,'t1',?,0,'artifact_ready',?)",
            params![format!("task-{sid}"), sid, task_def, artifact],
        )?;
        if full_test {
            log(
                db,
                sid,
                None,
                None,
                &json!({"kind":"full_test_requested","rev":1}),
            )?;
        }
        Ok(())
    })
}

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
fn build_coordinator_context_protects_latest_lead_in_scope() -> Result<()> {
    let labeled = |head: &str, fill: char, tail: &str, total: usize| {
        let pad = total.saturating_sub(head.chars().count() + tail.chars().count());
        let mut out = String::with_capacity(head.len() + tail.len() + pad * fill.len_utf8());
        out.push_str(head);
        for _ in 0..pad {
            out.push(fill);
        }
        out.push_str(tail);
        out
    };

    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    let older_main = labeled("OLD_MAIN:", 'a', ":OLD_MAIN_TAIL", 5_200);
    let latest_main = labeled("LATEST_MAIN:", 'b', ":MAIN_RECOMMENDATION", 5_200);
    let task1_old = labeled("TASK1_OLD:", 'c', ":TASK1_OLD_TAIL", 5_200);
    let task1_mid = labeled("TASK1_MID:", 'd', ":TASK1_MID_END", 3_000);
    let task2_newer = labeled("TASK2_NEW:", 'e', ":TASK2_NEW_END", 5_200);

    let (older_id, latest_main_id, source_main, task1_mid_id, task2_id, source_task1) =
        st.write("root", |db| {
            db.execute("INSERT INTO projects VALUES('root')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base) VALUES('s','root','测试','main','base')",
                [],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal) VALUES('task-1','s','k1','{\"key\":\"k1\"}',0)",
                [],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal) VALUES('task-2','s','k2','{\"key\":\"k2\"}',1)",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s','lead',?)",
                [&older_main],
            )?;
            let older_id = db.last_insert_rowid();
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s','user','继续讨论')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s','lead',?)",
                [&latest_main],
            )?;
            let latest_main_id = db.last_insert_rowid();
            db.execute(
                "INSERT INTO messages(requirement,role,content,target_task_id) VALUES('s','lead',?,'task-1')",
                [&task1_old],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES('s','user','按推荐方案执行')",
                [],
            )?;
            let source_main = db.last_insert_rowid();
            db.execute(
                "INSERT INTO messages(requirement,role,content,target_task_id) VALUES('s','lead',?,'task-1')",
                [&task1_mid],
            )?;
            let task1_mid_id = db.last_insert_rowid();
            db.execute(
                "INSERT INTO messages(requirement,role,content,target_task_id) VALUES('s','lead',?,'task-2')",
                [&task2_newer],
            )?;
            let task2_id = db.last_insert_rowid();
            db.execute(
                "INSERT INTO messages(requirement,role,content,target_task_id) VALUES('s','user','按上述建议改','task-1')",
                [],
            )?;
            let source_task1 = db.last_insert_rowid();
            Ok((
                older_id,
                latest_main_id,
                source_main,
                task1_mid_id,
                task2_id,
                source_task1,
            ))
        })?;

    st.read(|db| {
        let r = session(db, "s")?;

        let main_ctx = build_coordinator_context(db, "s", &r, source_main, &AnalysisKind::Normal)?;
        let main_msgs = main_ctx["messages"].as_array().context("main messages")?;
        assert_eq!(main_msgs.len(), 4);
        let main_latest = main_msgs
            .iter()
            .find(|m| m["id"] == latest_main_id)
            .context("latest main lead")?["content"]
            .as_str()
            .context("content")?;
        assert_eq!(
            main_latest.chars().count(),
            crate::prompts::LATEST_LEAD_MESSAGE_MAX_CHARS
        );
        assert!(main_latest.starts_with("LATEST_MAIN:"));
        assert!(main_latest.contains("\n...[已截断]...\n"));
        assert!(main_latest.ends_with(":MAIN_RECOMMENDATION"));
        let main_older = main_msgs
            .iter()
            .find(|m| m["id"] == older_id)
            .context("older main lead")?["content"]
            .as_str()
            .context("content")?;
        assert_eq!(
            main_older.chars().count(),
            crate::prompts::HISTORY_MESSAGE_MAX_CHARS
        );
        assert!(main_older.starts_with("OLD_MAIN:"));
        assert!(main_older.ends_with("...[已截断]"));
        assert!(!main_older.contains(":OLD_MAIN_TAIL"));

        let task_ctx = build_coordinator_context(db, "s", &r, source_task1, &AnalysisKind::Normal)?;
        assert_eq!(task_ctx["targetTask"]["id"], "task-1");
        let task_msgs = task_ctx["messages"].as_array().context("task messages")?;
        assert!(!task_msgs.iter().any(|m| m["id"] == task2_id));
        let mid_content = task_msgs
            .iter()
            .find(|m| m["id"] == task1_mid_id)
            .context("task1 mid lead")?["content"]
            .as_str()
            .context("content")?;
        assert_eq!(mid_content, task1_mid);
        let prev_main = task_msgs
            .iter()
            .find(|m| m["id"] == latest_main_id)
            .context("previous main lead")?["content"]
            .as_str()
            .context("content")?;
        assert_eq!(
            prev_main.chars().count(),
            crate::prompts::HISTORY_MESSAGE_MAX_CHARS
        );
        assert!(prev_main.ends_with("...[已截断]"));
        assert!(!prev_main.contains(":MAIN_RECOMMENDATION"));
        Ok(())
    })?;
    Ok(())
}

fn find_requirement<'a>(snapshot: &'a Value, sid: &str) -> Result<&'a Value> {
    snapshot["requirements"]
        .as_array()
        .context("missing requirements array")?
        .iter()
        .find(|r| r["id"] == sid)
        .with_context(|| format!("missing requirement {sid}"))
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

fn install_finding_review_mock(st: &mut Arc<State>) -> Arc<std::sync::atomic::AtomicUsize> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    Arc::get_mut(st)
        .expect("fresh state is unique")
        .agent
        .review_mock = Some(Box::new(move |_, _, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Ok(json!({
            "verdict": "incorrect",
            "justification": "发现需修复问题",
            "findings": [{
                "priority": "P1",
                "title": "修复边界处理缺陷",
                "body": "change.txt 缺少边界处理，请补充修复。",
                "path": "change.txt",
                "startLine": 1,
                "endLine": 1
            }]
        })
        .to_string())
    }));
    calls
}

fn review_decision(intent: &str) -> Value {
    match intent {
        "execute" | "plan" => json!({
            "intent": intent,
            "title": "",
            "message": "已受理审查问题",
            "question": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "boardPosts": [],
            "tasks": [{
                "key": "fix",
                "title": "修复审查问题",
                "delivery": "修复 change.txt 的边界处理缺陷",
                "dependsOn": [],
                "paths": ["fix.txt"],
                "reusePaths": [],
                "reuseAttempt": null
            }]
        }),
        "clarify" => json!({
            "intent": "clarify",
            "title": "",
            "message": "请确认修复方式",
            "question": {
                "mode": "single",
                "prompt": "请选择修复策略",
                "options": ["保守修复", "重构修复"],
                "recommendedIndex": null,
                "recommendation": null
            },
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "boardPosts": [],
            "tasks": []
        }),
        "reply" => json!({
            "intent": "reply",
            "title": "",
            "message": "该问题无需返修",
            "question": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "boardPosts": [],
            "tasks": []
        }),
        other => unreachable!("unsupported review decision intent {other}"),
    }
}

fn prepare_reviewed_session(
    st: &Arc<State>,
    root: &str,
    sid: &str,
    base: &str,
    candidate_sha: &str,
) -> Result<()> {
    seed_merge_review_session(st, root, sid, base, candidate_sha, true, false)?;
    candidate(st, root, sid, CandidateAction::Merge)?;
    st.drain(sid);
    Ok(())
}

fn submit_first_finding(st: &Arc<State>, root: &str, sid: &str) -> Result<(String, String)> {
    let (rev, candidate_sha, version, finding_id) = st.read(|db| {
        let r = session(db, sid)?;
        let rev = r["rev"].as_i64().context("missing rev")?;
        let candidate_sha = field(&r, "candidate")?.to_owned();
        let current = review::current(db, &r)?;
        let version = field(&current, "version")?.to_owned();
        let finding_id = field(&current["findings"][0], "id")?.to_owned();
        Ok((rev, candidate_sha, version, finding_id))
    })?;
    let resp = review::handle_route(
        st,
        "/review/submit",
        &json!({
            "root": root,
            "requirement": sid,
            "expectedRev": rev,
            "candidate": candidate_sha,
            "candidateVersion": version,
            "findingIds": [finding_id]
        }),
        None,
    )?;
    assert_eq!(resp["submission"], "submitted");
    Ok((candidate_sha, version))
}

fn review_submission(db: &Connection, version: &str) -> Result<Value> {
    Ok(one(
        db,
        "SELECT submission AS 'submission:json' FROM candidate_reviews WHERE version=?",
        [version],
    )?["submission"]
        .clone())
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
fn session_mode_bridge_round_trip_and_context_continuity() -> Result<()> {
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let mut st = State::open(&tmp.path().join("state"))?;

    let long_native_reply = format!(
        "NATIVE_LONG_HEAD:{}::NATIVE_LONG_TAIL",
        "详".repeat(crate::prompts::HISTORY_MESSAGE_MAX_CHARS + 300)
    );
    let captured_native = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_coordinator = Arc::new(Mutex::new(Vec::<Value>::new()));

    {
        let long_native_reply = long_native_reply.clone();
        let captured_native = Arc::clone(&captured_native);
        let captured_coordinator = Arc::clone(&captured_coordinator);
        let runner = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        runner.mock_models = Some(json!([{
            "model": "fixture-predict",
            "displayName": "Predict",
            "hidden": false,
            "isDefault": true,
            "defaultReasoningEffort": "medium",
            "inputModalities": ["text"],
            "supportedReasoningEfforts": [
                { "reasoningEffort": "low", "description": "Low" }
            ]
        }]));
        let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
        let state_for_mock = Arc::clone(&state_slot);
        runner.mock = Some(Box::new(move |_, invocation, _| {
            if let Some(schema) = invocation.schema {
                if schema.contains("\"suggestion\"") {
                    ensure!(
                        invocation.prompt.contains("\"state\":\"completed\""),
                        "predict prompt missing completed state: {}",
                        invocation.prompt
                    );
                    ensure!(
                        invocation.prompt.contains("原地修改完成：已在 app.txt 追加 patched"),
                        "predict prompt missing direct task summary: {}",
                        invocation.prompt
                    );
                    return Ok(json!({ "suggestion": "切回原生对话总结改动" }).to_string());
                }
                let ctx: Value = serde_json::from_str(
                    invocation
                        .prompt
                        .lines()
                        .last()
                        .context("coordinator context line")?,
                )?;
                captured_coordinator
                    .lock()
                    .expect("coordinator capture lock poisoned")
                    .push(ctx.clone());
                let last_text = ctx["messages"]
                    .as_array()
                    .and_then(|msgs| msgs.last())
                    .and_then(|msg| msg["content"].as_str())
                    .unwrap_or("");
                if last_text.contains("执行只读调研并原地修改") {
                    return Ok(json!({
                        "intent": "execute",
                        "title": "模式互切测试",
                        "message": "已派发只读调研与原地修改任务。",
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "boardPosts": [
                            {
                                "kind": "contract",
                                "body": "共享契约：app.txt 保留 v1 并追加 patched",
                                "mentions": ["audit", "patch"],
                                "replyTo": null,
                                "supersedes": null,
                                "pinned": true
                            }
                        ],
                        "tasks": [
                            {
                                "key": "audit",
                                "title": "调研现状",
                                "delivery": "只读排查 app.txt",
                                "dependsOn": [],
                                "paths": ["app.txt"],
                                "workspace": "readonly"
                            },
                            {
                                "key": "patch",
                                "title": "原地修改",
                                "delivery": "原地更新 app.txt",
                                "dependsOn": ["audit"],
                                "paths": ["app.txt"],
                                "workspace": "direct"
                            }
                        ]
                    })
                    .to_string());
                }
                if last_text.contains("刚才改了什么") {
                    return Ok(json!({
                        "intent": "reply",
                        "title": "模式互切测试",
                        "message": "刚才完成了只读调研并原地更新了 app.txt。",
                        "question": null,
                        "targetTaskId": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "cancelTasks": [],
                        "boardPosts": [],
                        "tasks": []
                    })
                    .to_string());
                }
                if last_text.contains("再做一次只读复核") {
                    return Ok(json!({
                        "intent": "execute",
                        "title": "模式互切测试",
                        "message": "已派发只读复核任务。",
                        "question": null,
                        "targetTaskId": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "cancelTasks": [],
                        "boardPosts": [],
                        "tasks": [
                            {
                                "key": "recheck",
                                "title": "只读复核",
                                "delivery": "复核 app.txt 修改结果",
                                "dependsOn": [],
                                "paths": ["app.txt"],
                                "reusePaths": [],
                                "reuseAttempt": null,
                                "workspace": "readonly"
                            }
                        ]
                    })
                    .to_string());
                }
                bail!("unexpected coordinator prompt: {last_text}");
            }

            if invocation.prompt.contains("\n派工来源 ") {
                let spec: Value = serde_json::from_str(
                    invocation.prompt.lines().last().context("worker task spec")?,
                )?;
                return match field(&spec, "key")? {
                    "audit" => {
                        ensure!(
                            invocation.prompt.contains("共享契约：app.txt 保留 v1 并追加 patched"),
                            "audit worker missing seeded board contract: {}",
                            invocation.prompt
                        );
                        let st_ref = state_for_mock
                            .get()
                            .and_then(std::sync::Weak::upgrade)
                            .context("missing test state")?;
                        st_ref.write_silent(|db| {
                            let (req_id, tid): (String, String) = db.query_row(
                                "SELECT requirement, id FROM tasks WHERE plan_key='audit' AND enabled=1 ORDER BY rowid DESC LIMIT 1",
                                [],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )?;
                            board::create_post(
                                db,
                                &board::BoardPostInput {
                                    requirement: req_id,
                                    rev: None,
                                    author_kind: board::BoardAuthorKind::Worker,
                                    author_task_id: Some(tid),
                                    author_key: "audit".into(),
                                    author_attempt: None,
                                    kind: board::BoardPostKind::Handoff,
                                    body: "只读调研结论：确认 app.txt 需要追加 patched".into(),
                                    mentions: vec!["patch".into()],
                                    reply_to: None,
                                    supersedes: None,
                                    pinned: false,
                                },
                                &board::BoardCircuitLimits::default(),
                            )?;
                            Ok(())
                        })?;
                        Ok("只读调研结论：确认 app.txt 需要追加 patched".into())
                    }
                    "patch" => {
                        ensure!(
                            invocation.prompt.contains("共享契约：app.txt 保留 v1 并追加 patched"),
                            "direct worker missing seeded board contract: {}",
                            invocation.prompt
                        );
                        ensure!(
                            invocation.prompt.contains("只读调研结论：确认 app.txt 需要追加 patched"),
                            "direct worker missing board handoff: {}",
                            invocation.prompt
                        );
                        ensure!(
                            !invocation.prompt.contains("upstreamSummaries"),
                            "direct worker must not receive legacy upstreamSummaries"
                        );
                        fs::write(invocation.dir.join("app.txt"), "v1\npatched\n")?;
                        Ok("原地修改完成：已在 app.txt 追加 patched".into())
                    }
                    "recheck" => Ok("复核通过：app.txt 内容符合预期".into()),
                    other => bail!("unexpected worker key {other}"),
                };
            }

            captured_native
                .lock()
                .expect("native capture lock poisoned")
                .push(invocation.prompt.to_owned());
            if invocation.prompt.contains("先聊聊模块划分")
                && !invocation.prompt.contains("再确认下边界")
            {
                Ok("原生回复1：建议先做只读调研再原地改代码".into())
            } else if invocation.prompt.contains("再确认下边界")
                && !invocation.prompt.contains("总结下刚才子代理做的改动")
            {
                Ok(long_native_reply.clone())
            } else if invocation.prompt.contains("总结下刚才子代理做的改动") {
                Ok("原生总结：已知悉调研、原地修改与复核结果".into())
            } else {
                bail!("unexpected native prompt: {}", invocation.prompt);
            }
        }));
        let _ = state_slot.set(Arc::downgrade(&st));
    }

    request(&st, "/open", &json!({"path": root}))?;

    // 1. Multi-turn native direct conversation on an unborn repo (base is initially empty).
    let first = request(
        &st,
        "/coordinator",
        &json!({"root": root, "action": "discuss", "readOnly": true, "text": "先聊聊模块划分"}),
    )?;
    let sid = field(&first, "requirement")?.to_owned();
    st.drain(&sid);

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "readOnly": true, "text": "再确认下边界"}),
    )?;
    st.drain(&sid);

    st.read(|db| {
        let sess = session(db, &sid)?;
        assert_eq!(sess["read_only"], 1);
        assert_eq!(sess["state"], "draft");
        assert_eq!(sess["branch"], "main");
        assert_eq!(sess["base"], "");
        Ok(())
    })?;

    // Create an initial commit and seed a native provider thread to verify branch/base refresh and thread cleanup.
    fs::write(repo.join("app.txt"), "v1\n")?;
    git(&repo, &["add", "app.txt"])?;
    git(&repo, &["commit", "-m", "initial commit"])?;
    let head = git(&repo, &["rev-parse", "HEAD"])?;
    st.write(&root, |db| {
        let thread = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES(?1,'codex',NULL,?2,-1,1,'{}',1)",
            params![sid, thread],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES(?1,'codex',?2,'{}')",
            params![sid, thread],
        )?;
        Ok(())
    })?;

    // 2. Switch from native direct to orchestration mode.
    let switched_to_orch = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "set-read-only", "readOnly": false}),
    )?;
    let orch_req = find_requirement(&switched_to_orch, &sid)?;
    assert_eq!(orch_req["readOnly"], false);
    assert_eq!(orch_req["branch"], "main");
    assert_eq!(orch_req["base"], head);
    st.read(|db| {
        assert!(coordinator::storage::load(db, &sid)?.is_none());
        let usage_rows: i64 = db.query_row(
            "SELECT count(*) FROM coordinator_usage WHERE session_id=?",
            [&sid],
            |r| r.get(0),
        )?;
        assert_eq!(usage_rows, 0);
        Ok(())
    })?;

    // 3. Execute readonly + direct tasks in orchestration mode -> converges to completed.
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "readOnly": false, "text": "执行只读调研并原地修改 app.txt"}),
    )?;
    st.drain(&sid);

    assert_eq!(fs::read_to_string(repo.join("app.txt"))?, "v1\npatched\n");
    {
        let coord_ctxs = captured_coordinator
            .lock()
            .expect("coordinator capture lock poisoned");
        assert_eq!(coord_ctxs.len(), 1);
        let msgs = coord_ctxs[0]["messages"]
            .as_array()
            .context("coordinator messages")?;
        assert!(msgs.iter().any(|m| {
            m["role"] == "lead" && m["content"] == "原生回复1：建议先做只读调研再原地改代码"
        }));
        assert!(msgs.iter().any(|m| {
            m["role"] == "lead" && m["content"].as_str() == Some(long_native_reply.as_str())
        }));
    }

    st.write(&root, |db| {
        let sess = session(db, &sid)?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        assert!(sess["candidate"].is_null());
        // Seed an old session-level analysis event to verify compact snapshots treat completed as settled.
        log(
            db,
            &sid,
            None,
            Some("stale-analysis"),
            &json!({"kind": "stage", "text": "旧分析阶段"}),
        )?;
        Ok(())
    })?;

    let compact_snap = snapshot_response(&st, &root, &json!({"compact": true}), false)?;
    let completed_req = find_requirement(&compact_snap, &sid)?;
    assert_eq!(completed_req["state"], "completed");
    assert_eq!(completed_req["executionState"], "completed");
    let timeline_rows = compact_snap["timeline"]
        .as_array()
        .context("compact timeline")?;
    assert!(
        !timeline_rows
            .iter()
            .any(|row| row["requirement"] == sid && row["attempt"] == "stale-analysis"),
        "completed session should compact stale session-level analysis events"
    );
    assert!(
        timeline_rows
            .iter()
            .any(|row| row["requirement"] == sid && row["task"].is_string()),
        "completed session should retain task timeline events"
    );

    let predicted = predict::request(
        &st,
        predict::PREDICT_ROUTE,
        &json!({"root": root, "requirement": sid}),
    )?;
    assert_eq!(predicted["suggestion"], "切回原生对话总结改动");

    // 4. Continue asking follow-up questions and dispatching a new task from completed state.
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "readOnly": false, "text": "刚才改了什么"}),
    )?;
    st.drain(&sid);
    st.read(|db| {
        assert_eq!(session(db, &sid)?["state"], "completed");
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "readOnly": false, "text": "再做一次只读复核"}),
    )?;
    st.drain(&sid);
    st.read(|db| {
        let sess = session(db, &sid)?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        let done_count: i64 = db.query_row(
            "SELECT count(*) FROM tasks WHERE requirement=? AND enabled=1 AND state='artifact_ready'",
            [&sid],
            |r| r.get(0),
        )?;
        assert_eq!(done_count, 3);
        Ok(())
    })?;

    // Seed a coordinator thread and switch back to native direct mode despite historical completed tasks.
    st.write(&root, |db| {
        let thread = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES(?1,'codex',NULL,?2,6,1,'{}',1)",
            params![sid, thread],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES(?1,'codex',?2,'{}')",
            params![sid, thread],
        )?;
        Ok(())
    })?;

    let switched_back = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "set-read-only", "readOnly": true}),
    )?;
    let native_req = find_requirement(&switched_back, &sid)?;
    assert_eq!(native_req["readOnly"], true);
    assert_eq!(native_req["state"], "draft");
    st.read(|db| {
        assert!(coordinator::storage::load(db, &sid)?.is_none());
        let usage_rows: i64 = db.query_row(
            "SELECT count(*) FROM coordinator_usage WHERE session_id=?",
            [&sid],
            |r| r.get(0),
        )?;
        assert_eq!(usage_rows, 0);
        Ok(())
    })?;

    // 5. Continue chatting in native direct mode; fallback prompt includes conversation history and completed task summaries.
    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": sid, "action": "discuss", "readOnly": true, "text": "总结下刚才子代理做的改动"}),
    )?;
    st.drain(&sid);

    {
        let native_prompts = captured_native
            .lock()
            .expect("native capture lock poisoned");
        let last_native = native_prompts.last().context("missing final native prompt")?;
        assert!(last_native.contains("近期对话历史：\n"));
        assert!(last_native.contains("近期已完成任务摘要：\n"));
        assert!(last_native.contains("[readonly] 调研现状（audit）：只读调研结论：确认 app.txt 需要追加 patched"));
        assert!(last_native.contains("[direct] 原地修改（patch）：原地修改完成：已在 app.txt 追加 patched"));
        assert!(last_native.contains("[readonly] 只读复核（recheck）：复核通过：app.txt 内容符合预期"));
        assert!(last_native.ends_with("\n\n总结下刚才子代理做的改动"));
    }

    st.read(|db| {
        let last_reply: String = db.query_row(
            "SELECT content FROM messages WHERE requirement=? AND role='lead' ORDER BY id DESC LIMIT 1",
            [&sid],
            |r| r.get(0),
        )?;
        assert_eq!(last_reply, "原生总结：已知悉调研、原地修改与复核结果");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn set_read_only_enforces_idle_and_candidate_guards() -> Result<()> {
    let (_tmp, repo, root, base, candidate_sha, st) = init_candidate_test_repo()?;
    let task_def = json!({
        "key": "t1",
        "title": "任务1",
        "delivery": "交付1",
        "dependsOn": [],
        "paths": [],
        "reusePaths": [],
        "reuseAttempt": null,
        "workspace": "readonly"
    })
    .to_string();

    let reset_session = |read_only: i64, state: &str, candidate: Option<&str>| -> Result<()> {
        st.write(&root, |db| {
            db.execute("DELETE FROM tasks WHERE requirement='s_guard'", [])?;
            db.execute("DELETE FROM messages WHERE requirement='s_guard'", [])?;
            db.execute("DELETE FROM sessions WHERE id='s_guard'", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,candidate,read_only)
                 VALUES('s_guard',?1,'测试边界','main',?2,?3,?4,?5)",
                params![root, base, state, candidate, read_only],
            )?;
            Ok(())
        })
    };

    let switch = |target_read_only: bool| {
        request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_guard",
                "action": "set-read-only",
                "readOnly": target_read_only
            }),
        )
    };

    // Busy / non-idle conditions must reject switching in both directions.
    reset_session(0, "draft", None)?;
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET analyzing=1,analysis='a1' WHERE id='s_guard'", [])?;
        Ok(())
    })?;
    assert!(switch(true).is_err(), "analyzing=1 must block switching");

    reset_session(0, "draft", None)?;
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET plan='{\"intent\":\"plan\"}' WHERE id='s_guard'", [])?;
        Ok(())
    })?;
    assert!(switch(true).is_err(), "pending plan must block switching");

    reset_session(0, "draft", None)?;
    let active_candidate = st.register_candidate(&root, "s_guard", "run-1");
    assert!(
        switch(true).is_err(),
        "active candidate job must block switching"
    );
    drop(active_candidate);

    reset_session(0, "draft", None)?;
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET candidate_run='run-1' WHERE id='s_guard'", [])?;
        Ok(())
    })?;
    assert!(
        switch(true).is_ok(),
        "stale candidate_run on idle session must not block switching"
    );

    for analysis_state in ["queued", "running"] {
        reset_session(1, "draft", None)?;
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO messages(requirement,role,content,analysis_state) VALUES('s_guard','user','hi',?)",
                [analysis_state],
            )?;
            Ok(())
        })?;
        assert!(
            switch(false).is_err(),
            "message analysis_state={analysis_state} must block switching"
        );
    }

    for blocked_state in [
        "running",
        "building",
        "delivering",
        "delivery_interrupted",
        "deleting",
        "handing_off",
        "handed_off",
    ] {
        reset_session(0, blocked_state, None)?;
        assert!(
            switch(true).is_err(),
            "state={blocked_state} must block switching"
        );
    }

    for active_task_state in ["running", "waiting"] {
        reset_session(0, "draft", None)?;
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled)
                 VALUES('t_active','s_guard','t1',?1,0,?2,1)",
                params![task_def, active_task_state],
            )?;
            Ok(())
        })?;
        assert!(
            switch(true).is_err(),
            "enabled task state={active_task_state} must block switching"
        );
    }

    // Disabled running/waiting task must NOT block switching.
    reset_session(0, "draft", None)?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled)
             VALUES('t_disabled','s_guard','t1',?1,0,'running',0)",
            [&task_def],
        )?;
        Ok(())
    })?;
    assert!(switch(true).is_ok(), "disabled task must not block switching");

    // Undelivered candidates must block switching to read_only=true.
    for undelivered_state in [
        "artifact_ready",
        "failed",
        "stopped",
        "paused",
        "integration_conflict",
    ] {
        reset_session(0, undelivered_state, Some(&candidate_sha))?;
        assert!(
            switch(true).is_err(),
            "undelivered candidate in state={undelivered_state} must block read_only=true"
        );
    }

    // Delivered sessions (merged/applied) can switch bidirectionally even with residual candidate_run.
    for delivered_state in ["merged", "applied"] {
        reset_session(0, delivered_state, Some(&candidate_sha))?;
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET candidate_run='stale-run' WHERE id='s_guard'",
                [],
            )?;
            Ok(())
        })?;
        switch(true)?;
        st.read(|db| {
            let sess = session(db, "s_guard")?;
            assert_eq!(sess["read_only"], 1);
            assert_eq!(sess["state"], delivered_state);
            assert_eq!(sess["candidate"], candidate_sha);
            Ok(())
        })?;
        switch(false)?;
        switch(true)?;
        st.read(|db| {
            let sess = session(db, "s_guard")?;
            assert_eq!(sess["read_only"], 1);
            assert_eq!(sess["state"], delivered_state);
            Ok(())
        })?;
    }

    // Idle sessions with historical tasks, residual candidate_run, and no candidate can switch to read_only=true.
    for idle_state in ["completed", "failed", "stopped", "paused"] {
        reset_session(0, idle_state, None)?;
        let q = json!({"mode":"single","prompt":"继续?","options":["是","否"],"recommendedIndex":null,"recommendation":null});
        st.write(&root, |db| {
            db.execute(
                "UPDATE sessions SET question=?,candidate_run='stale-run' WHERE id='s_guard'",
                [q],
            )?;
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled)
                 VALUES('t_hist','s_guard','t1',?1,0,'artifact_ready',1)",
                [&task_def],
            )?;
            Ok(())
        })?;
        switch(true)?;
        st.read(|db| {
            let sess = session(db, "s_guard")?;
            assert_eq!(sess["read_only"], 1);
            assert_eq!(sess["state"], "draft");
            assert!(sess["question"].is_null());
            Ok(())
        })?;
    }

    // Switching to read_only=false refreshes empty branch/base when candidate is absent,
    // and preserves non-empty branch/base when already populated.
    fs::write(repo.join("next.txt"), "next\n")?;
    git(&repo, &["add", "next.txt"])?;
    git(&repo, &["commit", "-m", "advance main"])?;
    let latest_head = git(&repo, &["rev-parse", "HEAD"])?;
    assert_ne!(latest_head, base);

    reset_session(1, "draft", None)?;
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET branch='', base='' WHERE id='s_guard'", [])?;
        Ok(())
    })?;
    switch(false)?;
    st.read(|db| {
        let sess = session(db, "s_guard")?;
        assert_eq!(sess["read_only"], 0);
        assert_eq!(sess["branch"], "main");
        assert_eq!(sess["base"], latest_head);
        Ok(())
    })?;

    reset_session(1, "draft", None)?;
    switch(false)?;
    st.read(|db| {
        let sess = session(db, "s_guard")?;
        assert_eq!(sess["read_only"], 0);
        assert_eq!(sess["branch"], "main");
        assert_eq!(sess["base"], base);
        Ok(())
    })?;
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

fn init_empty_delivery_repo() -> Result<(tempfile::TempDir, PathBuf, String, String, Arc<State>)> {
    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "初始基线"])?;
    git(&repo, &["config", "workbench.verify", "git rev-parse HEAD"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let st = State::open(&tmp.path().join("db"))?;
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        Ok(())
    })?;
    Ok((tmp, repo, root, base, st))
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

#[test]
fn worktree_resume_diff_returns_live_changes_while_running_and_paused_with_existing_artifact()
-> Result<()> {
    use std::sync::{
        Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    let (_tmp, repo, root, _base, _cand, mut st) = init_candidate_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed worktree diff base"])?;
    let head = git(&repo, &["rev-parse", "HEAD"])?;

    let rounds = Arc::new(AtomicUsize::new(0));
    let release_round2 = Arc::new((Mutex::new(false), Condvar::new()));
    let (live_tx, live_rx) = mpsc::channel();
    {
        let rounds = Arc::clone(&rounds);
        let release_round2 = Arc::clone(&release_round2);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, inv, session, _, _, cancel, emit| {
            let round = rounds.fetch_add(1, Ordering::SeqCst);
            match round {
                0 => {
                    ensure!(matches!(session, process::AgentSession::New));
                    fs::write(inv.dir.join("first.txt"), "round1\n")?;
                    emit(json!({"kind": "thread", "thread": "th-wt-diff"}));
                    emit(json!({"kind": "turn_received"}));
                    emit(json!({
                        "kind": "turn_status",
                        "thread": "th-wt-diff",
                        "turnId": "turn-0",
                        "status": "completed"
                    }));
                    Ok("首轮完成\n---COMMIT---\n新增首轮文件".into())
                }
                1 => {
                    ensure!(matches!(
                        session,
                        process::AgentSession::Resume {
                            thread: "th-wt-diff",
                            ..
                        }
                    ));
                    fs::write(inv.dir.join("first.txt"), "round1\nround2-live\n")?;
                    fs::write(inv.dir.join("live_untracked.txt"), "live-untracked\n")?;
                    emit(json!({"kind": "turn_received"}));
                    live_tx.send(())?;
                    let (lock, cv) = &*release_round2;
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
                    // Fail while resuming=true so task transitions to resume_failed without committing.
                    bail!("模拟恢复中断暂停")
                }
                other => bail!("unexpected round {other}"),
            }
        }));
    }

    refresh_meta(&st, &root)?;
    let wt_spec = json!({
        "key": "wt",
        "title": "工作区任务",
        "delivery": "更新工作区文件",
        "dependsOn": [],
        "paths": [],
        "reusePaths": [],
        "reuseAttempt": null,
        "workspace": "worktree"
    });
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
             VALUES('s_wt_diff',?,'测试恢复 diff','main',?,'running',1,1)",
            params![root, head],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_wt_diff','user','执行')",
            [],
        )?;
        let src = db.last_insert_rowid();
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('t_wt','s_wt_diff',?,'wt',?,0,'waiting')",
            params![src, wt_spec.to_string()],
        )?;
        Ok(())
    })?;

    // Round 1 completes and records tasks.artifact + worktrees.artifact.
    schedule(&st, &root, "s_wt_diff")?;
    assert!(st.drain_timeout("s_wt_diff", std::time::Duration::from_secs(20)));
    let (sha1, wt_dir) = st.read(|db| -> Result<(String, PathBuf)> {
        let t = one(
            db,
            "SELECT state, artifact, dir FROM tasks WHERE id='t_wt'",
            [],
        )?;
        assert_eq!(t["state"], "artifact_ready", "{t}");
        Ok((
            field(&t, "artifact")?.to_owned(),
            PathBuf::from(field(&t, "dir")?),
        ))
    })?;
    let committed_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_wt_diff", "action": "diff", "task": "t_wt"}),
    )?;
    assert!(field(&committed_diff, "diff")?.contains("+round1"));

    // Start Round 2 in-place resume: worktrees.artifact is cleared while tasks.artifact stays sha1.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_diff'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待依赖', error=NULL WHERE id='t_wt'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_diff")?;
    live_rx
        .recv_timeout(std::time::Duration::from_secs(15))
        .context("round 2 worktree worker did not start")?;

    // While running with existing tasks.artifact, /diff must return live worktree changes.
    let running_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_wt_diff", "action": "diff", "task": "t_wt"}),
    )?;
    let running_patch = field(&running_diff, "diff")?;
    assert!(running_patch.contains("first.txt"), "{running_patch}");
    assert!(running_patch.contains("+round2-live"), "{running_patch}");
    assert!(
        running_patch.contains("live_untracked.txt"),
        "{running_patch}"
    );
    assert!(running_patch.contains("+live-untracked"), "{running_patch}");

    let running_index = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_wt_diff",
            "action": "diff",
            "task": "t_wt",
            "indexOnly": true
        }),
    )?;
    let mut running_paths: Vec<&str> = running_index["files"]
        .as_array()
        .context("missing files array")?
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    running_paths.sort();
    assert_eq!(running_paths, vec!["first.txt", "live_untracked.txt"]);

    // Release Round 2 so it pauses in resume_failed without committing.
    {
        let (lock, cv) = &*release_round2;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(st.drain_timeout("s_wt_diff", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let row = one(
            db,
            "SELECT t.state, t.artifact AS task_artifact, w.artifact AS wt_artifact
             FROM tasks t LEFT JOIN worktrees w ON w.id=t.current_attempt
             WHERE t.id='t_wt'",
            [],
        )?;
        assert_eq!(row["state"], "resume_failed", "{row}");
        assert_eq!(row["task_artifact"], sha1);
        assert!(row["wt_artifact"].is_null(), "{row}");
        Ok(())
    })?;

    // While paused and uncommitted with existing tasks.artifact, /diff must still return live worktree changes.
    let paused_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_wt_diff", "action": "diff", "task": "t_wt"}),
    )?;
    let paused_patch = field(&paused_diff, "diff")?;
    assert!(paused_patch.contains("first.txt"), "{paused_patch}");
    assert!(paused_patch.contains("+round2-live"), "{paused_patch}");
    assert!(paused_patch.contains("live_untracked.txt"), "{paused_patch}");
    assert!(paused_patch.contains("+live-untracked"), "{paused_patch}");

    let paused_index = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_wt_diff",
            "action": "diff",
            "task": "t_wt",
            "indexOnly": true
        }),
    )?;
    let mut paused_paths: Vec<&str> = paused_index["files"]
        .as_array()
        .context("missing files array")?
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    paused_paths.sort();
    assert_eq!(paused_paths, vec!["first.txt", "live_untracked.txt"]);

    // When the worktree directory is absent, /diff falls back to tasks.artifact.
    git(
        &repo,
        &[
            "worktree",
            "remove",
            "--force",
            wt_dir.to_str().context("wt_dir")?,
        ],
    )?;
    let fallback_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_wt_diff", "action": "diff", "task": "t_wt"}),
    )?;
    let fallback_patch = field(&fallback_diff, "diff")?;
    assert!(fallback_patch.contains("+round1"), "{fallback_patch}");
    assert!(!fallback_patch.contains("round2-live"), "{fallback_patch}");
    assert!(
        !fallback_patch.contains("live_untracked.txt"),
        "{fallback_patch}"
    );
    Ok(())
}

#[test]
fn routes_live_direct_diff_honors_clip_paths_and_turn_before_tree() -> Result<()> {
    let (_tmp, repo, root, base, st) = init_empty_delivery_repo()?;
    let before_tree = project::snapshot_working_tree(&repo)?;

    fs::write(repo.join("old_a.txt"), "old-a\n")?;
    fs::write(repo.join("peer.txt"), "historical-peer\n")?;
    let turn_tree = project::snapshot_working_tree(&repo)?;

    fs::write(repo.join("new_b.txt"), "new-b\n")?;
    fs::write(repo.join("outside_new.txt"), "outside-edit\n")?;

    st.write(&root, |db| {
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
             VALUES('s_route_dir',?,'直改实时 diff','main',?,'running',1,1)",
            params![root, base],
        )?;
        let clip_spec = json!({
            "key": "clip_k",
            "title": "裁剪范围任务",
            "delivery": "测试 clipPaths",
            "dependsOn": [],
            "paths": ["new_b.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "direct"
        });
        let turn_spec = json!({
            "key": "turn_k",
            "title": "整仓替换任务",
            "delivery": "测试 turnBeforeTree",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "direct"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,current_attempt,dir)
             VALUES('t_clip','s_route_dir','clip_k',?,0,'running','att-clip',?)",
            params![clip_spec.to_string(), root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,current_attempt,dir)
             VALUES('t_turn','s_route_dir','turn_k',?,1,'running','att-turn',?)",
            params![turn_spec.to_string(), root],
        )?;
        log(
            db,
            "s_route_dir",
            Some("t_clip"),
            Some("att-clip"),
            &json!({
                "kind": "direct_snapshot",
                "beforeTree": before_tree,
                "afterTree": Value::Null,
                "clipPaths": ["old_a.txt", "new_b.txt"],
            }),
        )?;
        log(
            db,
            "s_route_dir",
            Some("t_turn"),
            Some("att-turn"),
            &json!({
                "kind": "direct_snapshot",
                "beforeTree": before_tree,
                "afterTree": Value::Null,
                "paths": ["old_a.txt"],
                "turnBeforeTree": turn_tree,
            }),
        )?;
        Ok(())
    })?;

    // 1) t_clip sees concurrent direct task t_turn and falls back to clipPaths rather than narrow definition.paths.
    let clip_full = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_route_dir", "action": "diff", "task": "t_clip"}),
    )?;
    let clip_patch = field(&clip_full, "diff")?;
    assert!(
        clip_patch.contains("old_a.txt") && clip_patch.contains("new_b.txt"),
        "{clip_patch}"
    );
    assert!(
        !clip_patch.contains("peer.txt") && !clip_patch.contains("outside_new.txt"),
        "{clip_patch}"
    );
    let clip_index = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_route_dir", "action": "diff", "task": "t_clip", "indexOnly": true}),
    )?;
    let mut clip_files: Vec<&str> = clip_index["files"]
        .as_array()
        .context("files array")?
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    clip_files.sort();
    assert_eq!(clip_files, vec!["new_b.txt", "old_a.txt"]);
    let clip_single_old = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_route_dir", "action": "diff", "task": "t_clip", "file": "old_a.txt"}),
    )?;
    assert!(field(&clip_single_old, "diff")?.contains("+old-a"));
    let clip_single_peer = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_route_dir", "action": "diff", "task": "t_clip", "file": "peer.txt"}),
    )?;
    assert_eq!(clip_single_peer["diff"], json!(""));

    // 2) t_turn expands narrow paths with edits after turnBeforeTree without leaking historical peer.txt.
    let turn_full = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_route_dir", "action": "diff", "task": "t_turn"}),
    )?;
    let turn_patch = field(&turn_full, "diff")?;
    assert!(
        turn_patch.contains("old_a.txt")
            && turn_patch.contains("new_b.txt")
            && turn_patch.contains("outside_new.txt"),
        "{turn_patch}"
    );
    assert!(!turn_patch.contains("peer.txt"), "{turn_patch}");
    let turn_index = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_route_dir", "action": "diff", "task": "t_turn", "indexOnly": true}),
    )?;
    let mut turn_files: Vec<&str> = turn_index["files"]
        .as_array()
        .context("files array")?
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    turn_files.sort();
    assert_eq!(turn_files, vec!["new_b.txt", "old_a.txt", "outside_new.txt"]);
    let turn_single_outside = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_route_dir", "action": "diff", "task": "t_turn", "file": "outside_new.txt"}),
    )?;
    assert!(field(&turn_single_outside, "diff")?.contains("+outside-edit"));
    let turn_single_peer = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_route_dir", "action": "diff", "task": "t_turn", "file": "peer.txt"}),
    )?;
    assert_eq!(turn_single_peer["diff"], json!(""));
    Ok(())
}
