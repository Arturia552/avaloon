use super::*;

#[derive(Debug)]
pub(crate) struct ScheduleTask {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) title: String,
}

impl ScheduleTask {
    fn from_row(row: &Value, title: &str) -> Result<Self> {
        Ok(Self {
            id: field(row, "id")?.into(),
            key: field(row, "plan_key")?.into(),
            title: title.into(),
        })
    }
}

impl fmt::Display for ScheduleTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} (key={}, id={})", self.title, self.key, self.id)
    }
}

#[derive(Debug)]
pub(crate) struct ScheduleDependencyConflict {
    pub(crate) retained: ScheduleTask,
    pub(crate) replaced: ScheduleTask,
}

#[derive(Debug)]
pub(crate) struct ScheduleDependencyConflicts {
    pub(crate) conflicts: Vec<ScheduleDependencyConflict>,
}

impl fmt::Display for ScheduleDependencyConflicts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "保留的任务依赖了需要替换的任务")?;
        for conflict in &self.conflicts {
            write!(
                f,
                "\n- 保留的任务 {} 依赖被替换的任务 {}",
                conflict.retained, conflict.replaced
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for ScheduleDependencyConflicts {}

pub(super) fn validate_schedule(db: &Connection, s: &str, d: &Decision) -> Result<()> {
    let expanded = d.expanded_tasks()?;
    validate_schedule_expanded(db, s, d, &expanded)
}

fn validate_schedule_expanded(
    db: &Connection,
    s: &str,
    d: &Decision,
    expanded: &[TaskSpec],
) -> Result<()> {
    let existing = rows(
        db,
        "SELECT id,plan_key,definition,state FROM tasks WHERE requirement=? AND enabled=1 ORDER BY ordinal,id",
        [s],
    )?;
    let mut cancelled = HashMap::new();
    for id in &d.cancel_tasks {
        let task = existing
            .iter()
            .find(|r| r["id"] == *id)
            .context("撤回的任务已失效")?;
        ensure!(
            cancelled.insert(field(task, "plan_key")?, task).is_none(),
            "重复撤回任务"
        );
    }
    let retained: Vec<_> = existing
        .iter()
        .filter(|t| !cancelled.contains_key(t["plan_key"].as_str().unwrap_or_default()))
        .collect();
    let mut keys = HashSet::new();
    for task in &retained {
        keys.insert(field(task, "plan_key")?);
    }
    let mut conflicts = Vec::new();
    let mut missing_dependency = false;
    for task in &retained {
        let spec: TaskSpec = serde_json::from_str(field(task, "definition")?)?;
        let mut reported = HashSet::new();
        for key in &spec.depends_on {
            if keys.contains(key.as_str()) || !reported.insert(key) {
                continue;
            }
            let Some(replaced) = cancelled.get(key.as_str()) else {
                missing_dependency = true;
                continue;
            };
            let definition: Value = serde_json::from_str(field(replaced, "definition")?)?;
            conflicts.push(ScheduleDependencyConflict {
                retained: ScheduleTask::from_row(task, &spec.title)?,
                replaced: ScheduleTask::from_row(replaced, field(&definition, "title")?)?,
            });
        }
    }
    if !conflicts.is_empty() {
        return Err(ScheduleDependencyConflicts { conflicts }.into());
    }
    ensure!(!missing_dependency, "保留的任务依赖了需要替换的任务");
    for t in expanded {
        t.validate()?;
        ensure!(
            !t.key.is_empty()
                && !t.title.trim().is_empty()
                && !t.delivery.trim().is_empty()
                && keys.insert(t.key.as_str()),
            "任务标识重复或缺少交付目标"
        );
    }
    ensure!(!keys.is_empty() || !cancelled.is_empty(), "计划没有任务");
    let mut done: HashSet<&str> = retained
        .iter()
        .filter_map(|r| r["plan_key"].as_str())
        .collect();
    loop {
        let n = done.len();
        for t in expanded {
            if t.depends_on.iter().all(|k| done.contains(k.as_str())) {
                done.insert(t.key.as_str());
            }
        }
        if n == done.len() {
            break;
        }
    }
    ensure!(done == keys, "依赖缺失或存在循环");

    let mut completed_keys: HashSet<String> = retained
        .iter()
        .filter(|r| r["state"] == "artifact_ready")
        .filter_map(|r| r["plan_key"].as_str().map(str::to_owned))
        .collect();
    let needs_historical_fork_check = expanded.iter().any(|t| {
        t.fork_from.as_deref().is_some_and(|fork_from| {
            fork_from != board::COORDINATOR_KEY
                && !t.depends_on.iter().any(|dep| dep == fork_from)
                && !completed_keys.contains(fork_from)
        })
    });
    if needs_historical_fork_check {
        let new_keys: HashSet<&str> = expanded.iter().map(|t| t.key.as_str()).collect();
        for row in rows(
            db,
            "SELECT plan_key FROM (
                 SELECT plan_key, state,
                        ROW_NUMBER() OVER (PARTITION BY plan_key ORDER BY enabled DESC, rowid DESC) AS rn
                 FROM tasks
                 WHERE requirement = ?1
             ) WHERE rn = 1 AND state = 'artifact_ready'",
            [s],
        )? {
            let key = field(&row, "plan_key")?;
            if !cancelled.contains_key(key) && !new_keys.contains(key) {
                completed_keys.insert(key.to_owned());
            }
        }
    }
    for t in expanded {
        if let Some(fork_from) = t.fork_from.as_deref()
            && fork_from != board::COORDINATOR_KEY
        {
            let in_depends_on = t.depends_on.iter().any(|dep| dep == fork_from);
            let is_completed = completed_keys.contains(fork_from);
            ensure!(
                in_depends_on || is_completed,
                "任务 {} 的 forkFrom ({fork_from}) 必须在 dependsOn 中或为同会话已完成任务",
                t.key
            );
        }
    }
    Ok(())
}
pub(super) fn pending_plan(db: &Connection, session: &Value) -> Result<(Decision, i64)> {
    let mut plan: Value = serde_json::from_str(field(session, "plan")?)?;
    let plan_fields = plan.as_object_mut().context("无效计划")?;
    let source = plan_fields
        .remove("sourceMessage")
        .and_then(|v| v.as_i64())
        .context("计划来源无效")?;
    if let Some(keep) = plan_fields.remove("keep") {
        let keep: HashSet<String> = serde_json::from_value(keep)?;
        let active = rows(
            db,
            "SELECT id FROM tasks WHERE requirement=? AND enabled=1",
            [field(session, "id")?],
        )?;
        ensure!(
            keep.iter().all(|id| active.iter().any(|t| t["id"] == *id)),
            "旧计划保留的任务已失效"
        );
        plan["cancelTasks"] = json!(
            active
                .iter()
                .filter_map(|t| t["id"].as_str())
                .filter(|id| !keep.contains(*id))
                .collect::<Vec<_>>()
        );
    }
    let mut decision: Decision = serde_json::from_value(plan)?;
    ensure!(decision.intent == Intent::Plan, "无效计划");
    decision.validate_payload()?;
    decision.materialize_fan_out()?;
    if let Some(round) = &decision.discussion {
        ensure!(
            round.status != DiscussionStatus::AwaitingAnswer && round.started != Some(true),
            "请重新查看当前讨论计划"
        );
    }
    Ok((decision, source))
}

pub(super) fn validate_decision_board_posts_in_db(
    db: &Connection,
    s: &str,
    posts: &[DecisionBoardPost],
) -> Result<()> {
    for post in posts {
        post.validate()?;
        board::validate_post_refs_in_db(db, s, post.reply_to, post.supersedes)?;
    }
    Ok(())
}

pub(super) fn publish_decision_board_posts(
    db: &Connection,
    s: &str,
    rev: Option<i64>,
    posts: &[DecisionBoardPost],
) -> Result<Vec<board::BoardPost>> {
    if posts.is_empty() {
        return Ok(Vec::new());
    }
    let limits = board::BoardCircuitLimits::default();
    let mut created = Vec::with_capacity(posts.len());
    for post in posts {
        let input = board::BoardPostInput {
            requirement: s.to_owned(),
            rev,
            author_kind: board::BoardAuthorKind::Coordinator,
            author_task_id: None,
            author_key: String::new(),
            author_attempt: None,
            kind: post.kind.into(),
            body: post.body.clone(),
            mentions: post.mentions.clone(),
            reply_to: post.reply_to,
            supersedes: post.supersedes,
            pinned: post.pinned,
        };
        created.push(board::create_post(db, &input, &limits)?);
    }
    Ok(created)
}

pub(super) fn install_with_posts(
    db: &Connection,
    s: &str,
    d: &Decision,
    source: i64,
) -> Result<(Vec<String>, Vec<board::BoardPost>)> {
    const NEED_COMMIT: &str = "请先在目标分支创建提交，再开始执行";
    let session = session(db, s)?;
    ensure!(!session_read_only(&session), "原生对话会话不支持创建任务");
    let expanded = d.expanded_tasks()?;
    let has_worktree = expanded
        .iter()
        .any(|t| t.workspace == TaskWorkspace::Worktree);
    if has_worktree {
        let branch = field(&session, "branch")?;
        ensure!(!branch.is_empty(), NEED_COMMIT);
        if field(&session, "base")?.is_empty() {
            let repo = Path::new(field(&session, "root")?);
            let head = git(
                repo,
                &[
                    "branch",
                    "--list",
                    "--no-column",
                    "--format=%(objectname)",
                    "--",
                    branch,
                ],
            )?;
            ensure!(!head.is_empty(), NEED_COMMIT);
            let base = git(
                repo,
                &["rev-parse", "--verify", &format!("{head}^{{commit}}")],
            )?;
            db.execute("UPDATE sessions SET base=? WHERE id=?", params![base, s])?;
        }
    }
    validate_schedule_expanded(db, s, d, &expanded)?;
    validate_decision_board_posts_in_db(db, s, &d.board_posts)?;
    let active = rows(
        db,
        "SELECT id,current_attempt FROM tasks WHERE requirement=? AND enabled=1",
        [s],
    )?;
    let mut stop = vec![];
    for t in active {
        if !d.cancel_tasks.iter().any(|k| t["id"] == *k) {
            continue;
        }
        db.execute(
            "UPDATE tasks SET enabled=0,state='superseded',stage='已替换' WHERE id=?",
            [field(&t, "id")?],
        )?;
        if let Some(a) = t["current_attempt"].as_str() {
            stop.push(a.to_owned())
        }
    }
    let rev = if !d.changes_tasks() {
        db.execute("UPDATE sessions SET plan=NULL WHERE id=?", [s])?;
        session["rev"].as_i64().context("缺少会话版本")?
    } else {
        stop.push("candidate".to_owned());
        append_task_revision(db, s, &expanded, &d.cancel_tasks, source)?
    };
    let created_posts = publish_decision_board_posts(db, s, Some(rev), &d.board_posts)?;
    record_verification_requests(db, s, d, rev)?;
    Ok((stop, created_posts))
}

#[cfg(test)]
pub(super) fn install(db: &Connection, s: &str, d: &Decision, source: i64) -> Result<Vec<String>> {
    Ok(install_with_posts(db, s, d, source)?.0)
}

pub(super) fn record_verification_requests(
    db: &Connection,
    s: &str,
    d: &Decision,
    rev: i64,
) -> Result<()> {
    if d.full_test == Some(true) {
        log(
            db,
            s,
            None,
            None,
            &json!({"kind":"full_test_requested","rev":rev}),
        )?;
    }
    if d.review_tests == Some(true) {
        log(
            db,
            s,
            None,
            None,
            &json!({"kind":"test_review_requested","rev":rev}),
        )?;
    }
    Ok(())
}

pub(super) fn append_task_revision(
    db: &Connection,
    s: &str,
    tasks: &[TaskSpec],
    cancelled: &[String],
    source: i64,
) -> Result<i64> {
    let base_ordinal: i64 = db.query_row(
        "SELECT coalesce(max(ordinal)+1,0) FROM tasks WHERE requirement=? AND enabled=1",
        [s],
        |r| r.get(0),
    )?;
    let created_at = now();
    for (i, t) in tasks.iter().enumerate() {
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,source,created_at) VALUES(?,?,?,?,?,?,?)",
            params![id(), s, t.key, serde_json::to_string(t)?, base_ordinal + i as i64, source, created_at],
        )?;
    }
    let rev: i64 = db.query_row(
        "UPDATE sessions SET rev=rev+1,plan=NULL,state='running',candidate=NULL,dir=NULL,error=NULL WHERE id=? RETURNING rev",
        [s],
        |row| row.get(0),
    )?;
    if cancelled.is_empty() {
        inherit_simplification(db, s, rev)?;
    }
    Ok(rev)
}

pub(super) fn inherit_simplification(db: &Connection, s: &str, rev: i64) -> Result<()> {
    if let Some(sha) = delivery::simplification_checkpoint(db, s, rev - 1)? {
        delivery::save_simplification_checkpoint(db, s, rev, &sha)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(key: &str, workspace: TaskWorkspace, reuse_paths: Vec<String>) -> TaskSpec {
        TaskSpec {
            key: key.into(),
            title: key.into(),
            delivery: format!("交付 {key}"),
            depends_on: vec![],
            paths: vec![],
            reuse_paths,
            reuse_attempt: None,
            fork_from: None,
            skills: vec![],
            workspace,
        }
    }

    fn execute_decision(tasks: Vec<TaskSpec>) -> Decision {
        Decision {
            intent: Intent::Execute,
            target_task_id: None,
            full_test: Some(false),
            review_tests: Some(false),
            title: "测试".into(),
            message: "开始执行".into(),
            question: None,
            discussion: None,
            cancel_tasks: vec![],
            tasks,
            fan_out: vec![],
            board_posts: vec![],
        }
    }

    #[test]
    fn install_only_requires_branch_and_base_for_worktree_tasks() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        let root = repo.to_string_lossy().into_owned();
        let st = State::open(&tmp.path().join("state"))?;

        st.write_silent(|db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            // Unborn branch: branch="main", base=""
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base) VALUES('unborn',?,'','main','')",
                [&root],
            )?;
            // Detached HEAD: branch="", base=""
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base) VALUES('detached',?,'','','')",
                [&root],
            )?;
            db.execute(
                "INSERT INTO messages(id,requirement,role,content) VALUES(1,'unborn','user','req'),(2,'detached','user','req')",
                [],
            )?;

            // Pure readonly + direct plans succeed on unborn branch and detached HEAD without base commit.
            let non_worktree = execute_decision(vec![
                task("audit", TaskWorkspace::Readonly, vec![]),
                task("patch", TaskWorkspace::Direct, vec![]),
            ]);
            install(db, "unborn", &non_worktree, 1)?;
            assert_eq!(field(&session(db, "unborn")?, "base")?, "");
            assert_eq!(
                rows(db, "SELECT plan_key FROM tasks WHERE requirement='unborn' ORDER BY ordinal", [])?.len(),
                2
            );

            install(db, "detached", &non_worktree, 2)?;
            assert_eq!(field(&session(db, "detached")?, "base")?, "");

            // Non-worktree tasks with non-empty reuse_paths fail validate_schedule.
            for (key, ws) in [
                ("bad_ro", TaskWorkspace::Readonly),
                ("bad_direct", TaskWorkspace::Direct),
            ] {
                let bad_task = execute_decision(vec![task(key, ws, vec!["src/lib.rs".into()])]);
                let err = validate_schedule(db, "unborn", &bad_task).unwrap_err();
                assert!(err.to_string().contains("仅隔离工作区任务支持 reusePaths"));
            }

            // Adding a worktree task still fails without a branch commit or on detached HEAD.
            let mixed_worktree = execute_decision(vec![
                task("audit2", TaskWorkspace::Readonly, vec![]),
                task("iso", TaskWorkspace::Worktree, vec![]),
            ]);
            let err_unborn = install(db, "unborn", &mixed_worktree, 1).unwrap_err();
            assert!(err_unborn.to_string().contains("请先在目标分支创建提交"));
            let err_detached = install(db, "detached", &mixed_worktree, 2).unwrap_err();
            assert!(err_detached.to_string().contains("请先在目标分支创建提交"));

            // Once a commit exists on main, worktree task resolves and stores sessions.base.
            git(
                &repo,
                &[
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "init",
                ],
            )?;
            let head = git(&repo, &["rev-parse", "HEAD"])?;
            install(db, "unborn", &mixed_worktree, 1)?;
            assert_eq!(field(&session(db, "unborn")?, "base")?, head);
            Ok(())
        })
    }

    #[test]
    fn install_with_posts_publishes_seed_board_posts_and_validates_references() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let st = State::open(&tmp.path().join("state"))?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base) VALUES('s','/repo','','main','')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(id,requirement,role,content) VALUES(1,'s','user','拆分实现')",
                [],
            )?;

            let mut first = execute_decision(vec![task("api", TaskWorkspace::Readonly, vec![])]);
            first.board_posts = vec![
                DecisionBoardPost {
                    kind: DecisionBoardPostKind::Contract,
                    body: "接口契约 v1".into(),
                    mentions: vec!["@api".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                DecisionBoardPost {
                    kind: DecisionBoardPostKind::Decision,
                    body: "使用 UTC 毫秒时间戳".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
            ];
            let (_, created) = install_with_posts(db, "s", &first, 1)?;
            assert_eq!(created.len(), 2);
            assert_eq!(created[0].rev, 1);
            assert_eq!(created[0].kind, board::BoardPostKind::Contract);
            assert_eq!(created[0].mentions, vec!["api"]);
            assert!(created[0].pinned);
            assert_eq!(created[1].kind, board::BoardPostKind::Decision);

            // Second revision can supersede an existing contract post.
            let mut second = execute_decision(vec![task("ui", TaskWorkspace::Readonly, vec![])]);
            second.board_posts = vec![DecisionBoardPost {
                kind: DecisionBoardPostKind::Contract,
                body: "接口契约 v2".into(),
                mentions: vec!["api".into(), "ui".into()],
                reply_to: None,
                supersedes: Some(created[0].id),
                pinned: true,
            }];
            let (_, updated) = install_with_posts(db, "s", &second, 1)?;
            assert_eq!(updated.len(), 1);
            assert_eq!(updated[0].rev, 2);
            assert_eq!(updated[0].supersedes, Some(created[0].id));
            let active = board::active_contracts(db, "s")?;
            assert_eq!(active.len(), 1);
            assert_eq!(active[0].id, updated[0].id);

            // Invalid supersedes ID is rejected before inserting tasks.
            let mut bad = execute_decision(vec![task("broken", TaskWorkspace::Readonly, vec![])]);
            bad.board_posts = vec![DecisionBoardPost {
                kind: DecisionBoardPostKind::Notice,
                body: "引用不存在帖子".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: Some(999_999),
                pinned: false,
            }];
            assert!(install_with_posts(db, "s", &bad, 1).is_err());
            assert!(
                rows(
                    db,
                    "SELECT id FROM tasks WHERE requirement='s' AND plan_key='broken'",
                    []
                )?
                .is_empty()
            );
            Ok(())
        })
    }

    #[test]
    fn fork_from_schedule_validation_enforces_depends_on_or_completed_history() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let st = State::open(&tmp.path().join("state"))?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base) VALUES('s','/repo','','main','base1')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(id,requirement,role,content) VALUES(1,'s','user','需求')",
                [],
            )?;
            let seed_spec = |key: &str| {
                serde_json::to_string(&task(key, TaskWorkspace::Readonly, vec![]))
                    .expect("serialize task")
            };
            // Seed: active completed (`done_active`), active running (`running_active`), historical completed (`done_hist`).
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
                 VALUES('t-done','s',1,'done_active',?1,0,'artifact_ready',1),
                       ('t-run','s',1,'running_active',?2,1,'running',1),
                       ('t-hist','s',1,'done_hist',?3,2,'artifact_ready',0)",
                params![
                    seed_spec("done_active"),
                    seed_spec("running_active"),
                    seed_spec("done_hist"),
                ],
            )?;

            // 1. forkFrom="coordinator" is valid without dependsOn.
            let mut from_coord = task("c1", TaskWorkspace::Readonly, vec![]);
            from_coord.fork_from = Some("coordinator".into());
            validate_schedule(db, "s", &execute_decision(vec![from_coord]))?;

            // 2. forkFrom pointing to retained artifact_ready task is valid without dependsOn.
            let mut from_done = task("c2", TaskWorkspace::Readonly, vec![]);
            from_done.fork_from = Some("done_active".into());
            validate_schedule(db, "s", &execute_decision(vec![from_done]))?;

            // 3. forkFrom pointing to historical (enabled=0, artifact_ready) task is valid without dependsOn.
            let mut from_hist = task("c3", TaskWorkspace::Readonly, vec![]);
            from_hist.fork_from = Some("done_hist".into());
            validate_schedule(db, "s", &execute_decision(vec![from_hist]))?;

            // 4. forkFrom pointing to still-running task without dependsOn is rejected, but allowed when in dependsOn.
            let mut from_running = task("c4", TaskWorkspace::Readonly, vec![]);
            from_running.fork_from = Some("running_active".into());
            let err = validate_schedule(db, "s", &execute_decision(vec![from_running.clone()]))
                .unwrap_err();
            assert!(err.to_string().contains("必须在 dependsOn 中或为同会话已完成任务"));
            from_running.depends_on = vec!["running_active".into()];
            validate_schedule(db, "s", &execute_decision(vec![from_running]))?;

            // 5. forkFrom pointing to a new task in the same decision requires dependsOn.
            let upstream_new = task("audit_new", TaskWorkspace::Readonly, vec![]);
            let mut child_new = task("impl_new", TaskWorkspace::Worktree, vec![]);
            child_new.fork_from = Some("audit_new".into());
            assert!(
                validate_schedule(
                    db,
                    "s",
                    &execute_decision(vec![upstream_new.clone(), child_new.clone()])
                )
                .is_err()
            );
            child_new.depends_on = vec!["audit_new".into()];
            validate_schedule(db, "s", &execute_decision(vec![upstream_new, child_new]))?;

            // 6. Cancelling done_active invalidates forking from it without replacing & depending on it.
            let mut from_cancelled = task("c5", TaskWorkspace::Readonly, vec![]);
            from_cancelled.fork_from = Some("done_active".into());
            let mut cancel_decision = execute_decision(vec![from_cancelled]);
            cancel_decision.cancel_tasks = vec!["t-done".into()];
            assert!(validate_schedule(db, "s", &cancel_decision).is_err());

            // 7. Unknown forkFrom key is rejected.
            let mut from_missing = task("c6", TaskWorkspace::Readonly, vec![]);
            from_missing.fork_from = Some("no_such_task".into());
            assert!(validate_schedule(db, "s", &execute_decision(vec![from_missing])).is_err());
            Ok(())
        })
    }

    #[test]
    fn fan_out_expands_deterministically_validates_dag_uniqueness_and_installs_standard_tasks()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-b", "main"])?;
        let root = repo.to_string_lossy().into_owned();
        let st = State::open(&tmp.path().join("state"))?;

        st.write_silent(|db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base) VALUES('s',?,'','main','')",
                [&root],
            )?;
            db.execute(
                "INSERT INTO messages(id,requirement,role,content) VALUES(1,'s','user','批量分片')",
                [],
            )?;

            let mut aggregate = task("aggregate", TaskWorkspace::Worktree, vec![]);
            aggregate.depends_on = vec!["shard-auth".into(), "shard-2".into()];
            let mut decision = execute_decision(vec![
                task("audit", TaskWorkspace::Readonly, vec![]),
                aggregate,
            ]);
            decision.fan_out = vec![FanOutGroup {
                key_prefix: "shard".into(),
                title_prefix: "实现分片".into(),
                delivery_template: "实现 {target}（{key}），涉及 {paths}".into(),
                items: vec![
                    FanOutItem {
                        key: Some("auth".into()),
                        target: "认证模块".into(),
                        paths: vec!["src/auth.rs".into()],
                        note: None,
                    },
                    FanOutItem {
                        key: None,
                        target: "权限模块".into(),
                        paths: vec!["src/rbac.rs".into()],
                        note: Some("注意只读兼容".into()),
                    },
                ],
                workspace: TaskWorkspace::Worktree,
                depends_on: vec!["audit".into()],
                fork_from: Some("audit".into()),
                shared_paths: vec!["src/shared.rs".into()],
                skills: vec![],
            }];

            // Worktree fanOut on unborn branch requires initial commit just like explicit worktree tasks.
            let err = install(db, "s", &decision, 1).unwrap_err();
            assert!(err.to_string().contains("请先在目标分支创建提交"));

            git(
                &repo,
                &[
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.com",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "init",
                ],
            )?;
            install(db, "s", &decision, 1)?;

            let inserted = rows(
                db,
                "SELECT plan_key, definition FROM tasks WHERE requirement='s' AND enabled=1 ORDER BY ordinal",
                [],
            )?;
            let keys: Vec<&str> = inserted
                .iter()
                .map(|r| field(r, "plan_key").unwrap())
                .collect();
            assert_eq!(keys, vec!["audit", "aggregate", "shard-auth", "shard-2"]);

            let shard_auth: TaskSpec = serde_json::from_str(field(&inserted[2], "definition")?)?;
            assert_eq!(shard_auth.title, "实现分片：认证模块");
            assert_eq!(shard_auth.depends_on, vec!["audit"]);
            assert_eq!(shard_auth.fork_from.as_deref(), Some("audit"));
            assert_eq!(shard_auth.paths, vec!["src/auth.rs", "src/shared.rs"]);
            assert_eq!(shard_auth.workspace, TaskWorkspace::Worktree);

            let shard_2: TaskSpec = serde_json::from_str(field(&inserted[3], "definition")?)?;
            assert_eq!(shard_2.title, "实现分片：权限模块");
            assert!(shard_2.delivery.contains("补充说明：注意只读兼容"));

            // Colliding with an already-installed task key via fanOut fails validate_schedule.
            let mut dup_decision = execute_decision(vec![]);
            dup_decision.fan_out = vec![FanOutGroup {
                key_prefix: "shard".into(),
                title_prefix: "重复分片".into(),
                delivery_template: "处理 {target}".into(),
                items: vec![FanOutItem {
                    key: Some("auth".into()),
                    target: "重复认证".into(),
                    paths: vec![],
                    note: None,
                }],
                workspace: TaskWorkspace::Readonly,
                depends_on: vec![],
                fork_from: None,
                shared_paths: vec![],
                skills: vec![],
            }];
            let dup_err = validate_schedule(db, "s", &dup_decision).unwrap_err();
            assert!(dup_err.to_string().contains("任务标识重复"));

            // Cyclic dependency between tasks and fanOut expanded keys is rejected.
            let mut cyc_task = task("cyc_a", TaskWorkspace::Readonly, vec![]);
            cyc_task.depends_on = vec!["cyc_f-1".into()];
            let mut cyc_decision = execute_decision(vec![cyc_task]);
            cyc_decision.fan_out = vec![FanOutGroup {
                key_prefix: "cyc_f".into(),
                title_prefix: "环分片".into(),
                delivery_template: "处理 {target}".into(),
                items: vec![FanOutItem {
                    key: None,
                    target: "节点".into(),
                    paths: vec![],
                    note: None,
                }],
                workspace: TaskWorkspace::Readonly,
                depends_on: vec!["cyc_a".into()],
                fork_from: None,
                shared_paths: vec![],
                skills: vec![],
            }];
            let cyc_err = validate_schedule(db, "s", &cyc_decision).unwrap_err();
            assert!(cyc_err.to_string().contains("依赖缺失或存在循环"));

            // pending_plan materializes raw unexpanded fanOut stored in sessions.plan.
            let raw_plan = json!({
                "intent": "plan",
                "title": "待确认扇出计划",
                "message": "请确认",
                "question": null,
                "discussion": null,
                "fullTest": false,
                "reviewTests": false,
                "cancelTasks": [],
                "tasks": [],
                "fanOut": [{
                    "keyPrefix": "plan_ro",
                    "titlePrefix": "调研",
                    "deliveryTemplate": "检查 {target}",
                    "items": [{"key": "x", "target": "模块X", "paths": ["src/x.rs"], "note": null}],
                    "workspace": "readonly",
                    "dependsOn": [],
                    "forkFrom": "coordinator",
                    "sharedPaths": [],
                    "skills": []
                }],
                "boardPosts": [],
                "sourceMessage": 1
            });
            db.execute(
                "UPDATE sessions SET plan=? WHERE id='s'",
                [raw_plan.to_string()],
            )?;
            let sess = session(db, "s")?;
            let (materialized, source) = pending_plan(db, &sess)?;
            assert_eq!(source, 1);
            assert!(materialized.fan_out.is_empty());
            assert_eq!(materialized.tasks.len(), 1);
            assert_eq!(materialized.tasks[0].key, "plan_ro-x");
            assert_eq!(
                materialized.tasks[0].fork_from.as_deref(),
                Some("coordinator")
            );
            Ok(())
        })
    }
}
