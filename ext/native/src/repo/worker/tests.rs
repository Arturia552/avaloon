//! Thin test facade and shared fixtures for repository worker tests.
//!
//! Splits worker tests across `worker/tests/{scheduling,board_stop,rollover_compact,fork_reuse,direct_isolation,unit}.rs`.

use super::*;

mod board_stop;
mod direct_isolation;
mod fork_reuse;
mod rollover_compact;
mod scheduling;
mod unit;

fn init_worker_test_repo() -> Result<(tempfile::TempDir, PathBuf, String, String, Arc<State>)> {
    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let st = State::open(&tmp.path().join("db"))?;
    Ok((tmp, repo, root, base, st))
}

fn seed_running_session(
    db: &Connection,
    root: &str,
    base: &str,
    sid: &str,
    tasks: &[(&str, &[&str])],
) -> Result<()> {
    db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [root])?;
    db.execute(
        "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
         VALUES(?1,?2,'测试','main',?3,'running',1,1)",
        params![sid, root, base],
    )?;
    db.execute(
        "INSERT INTO messages(requirement,role,content) VALUES(?,'user','执行任务')",
        [sid],
    )?;
    let source = db.last_insert_rowid();
    for (ordinal, (key, deps)) in tasks.iter().enumerate() {
        let spec = json!({
            "key": key,
            "title": key,
            "delivery": key,
            "dependsOn": deps,
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES(?1,?2,?3,?4,?5,?6,'waiting')",
            params![
                format!("{sid}-{key}"),
                sid,
                source,
                key,
                spec.to_string(),
                ordinal as i64
            ],
        )?;
    }
    Ok(())
}

struct MockGate {
    released: std::sync::Mutex<HashSet<String>>,
    cv: std::sync::Condvar,
}

impl MockGate {
    fn new() -> Self {
        Self {
            released: std::sync::Mutex::new(HashSet::new()),
            cv: std::sync::Condvar::new(),
        }
    }

    fn release(&self, key: &str) {
        self.released.lock().unwrap().insert(key.to_owned());
        self.cv.notify_all();
    }

    fn wait(&self, key: &str, cancel: &Cancellation) -> Result<()> {
        let mut released = self.released.lock().unwrap();
        while !released.contains(key) {
            if cancel.is_cancelled() {
                bail!("cancelled {key}");
            }
            let (next, _) = self
                .cv
                .wait_timeout(released, std::time::Duration::from_millis(10))
                .unwrap();
            released = next;
        }
        Ok(())
    }
}

struct ActiveCounterGuard(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for ActiveCounterGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn seed_workspace_session(
    db: &Connection,
    root: &str,
    base: &str,
    sid: &str,
    tasks: &[(&str, TaskWorkspace, &[&str], &[&str])],
) -> Result<()> {
    db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [root])?;
    db.execute(
        "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
         VALUES(?1,?2,'多模式测试','main',?3,'running',1,1)",
        params![sid, root, base],
    )?;
    db.execute(
        "INSERT INTO messages(requirement,role,content) VALUES(?,'user','执行多模式任务')",
        [sid],
    )?;
    let source = db.last_insert_rowid();
    for (ordinal, (key, workspace, deps, paths)) in tasks.iter().enumerate() {
        let spec = TaskSpec {
            key: (*key).to_owned(),
            title: format!("任务-{key}"),
            delivery: format!("交付 {key}"),
            depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
            paths: paths.iter().map(|s| (*s).to_owned()).collect(),
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: *workspace,
            canvas_slug: None,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES(?1,?2,?3,?4,?5,?6,'waiting')",
            params![
                format!("{sid}-{key}"),
                sid,
                source,
                key,
                serde_json::to_string(&spec)?,
                ordinal as i64
            ],
        )?;
    }
    Ok(())
}

fn coordinator_post(kind: board::BoardPostKind, body: &str) -> board::BoardPostInput {
    board::BoardPostInput {
        requirement: "s".into(),
        rev: None,
        author_kind: board::BoardAuthorKind::Coordinator,
        author_task_id: None,
        author_key: "coordinator".into(),
        author_attempt: None,
        kind,
        body: body.into(),
        mentions: vec!["work".into()],
        reply_to: None,
        supersedes: None,
        pinned: false,
    }
}
