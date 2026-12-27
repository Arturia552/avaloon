use super::*;

mod candidate_review;
mod delivery_merge;
mod session_diff;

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

fn find_requirement<'a>(snapshot: &'a Value, sid: &str) -> Result<&'a Value> {
    snapshot["requirements"]
        .as_array()
        .context("missing requirements array")?
        .iter()
        .find(|r| r["id"] == sid)
        .with_context(|| format!("missing requirement {sid}"))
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
