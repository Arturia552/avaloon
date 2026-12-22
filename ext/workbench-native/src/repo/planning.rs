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
    let existing = rows(
        db,
        "SELECT id,plan_key,definition FROM tasks WHERE requirement=? AND enabled=1 ORDER BY ordinal,id",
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
    for t in &d.tasks {
        t.validate()?;
        ensure!(
            !t.key.is_empty()
                && !t.title.trim().is_empty()
                && !t.delivery.trim().is_empty()
                && keys.insert(&t.key),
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
        for t in &d.tasks {
            if t.depends_on.iter().all(|k| done.contains(k.as_str())) {
                done.insert(&t.key);
            }
        }
        if n == done.len() {
            break;
        }
    }
    ensure!(done == keys, "依赖缺失或存在循环");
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
    let decision: Decision = serde_json::from_value(plan)?;
    ensure!(decision.intent == Intent::Plan, "无效计划");
    decision.validate_payload()?;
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
        if let Some(reply_to) = post.reply_to {
            ensure!(
                db.prepare_cached("SELECT 1 FROM board_posts WHERE id = ?1 AND requirement = ?2")?
                    .exists(params![reply_to, s])?,
                "回复的目标帖子不存在或不属于当前会话"
            );
        }
        if let Some(supersedes) = post.supersedes {
            ensure!(
                db.prepare_cached("SELECT 1 FROM board_posts WHERE id = ?1 AND requirement = ?2")?
                    .exists(params![supersedes, s])?,
                "替代的目标帖子不存在或不属于当前会话"
            );
        }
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
    let has_worktree = d
        .tasks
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
    validate_schedule(db, s, d)?;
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
        append_task_revision(db, s, &d.tasks, &d.cancel_tasks, source)?
    };
    let created_posts = publish_decision_board_posts(db, s, Some(rev), &d.board_posts)?;
    record_verification_requests(db, s, d, rev)?;
    Ok((stop, created_posts))
}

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
}
