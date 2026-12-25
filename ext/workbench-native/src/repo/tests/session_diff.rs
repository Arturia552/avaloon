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
