use super::*;

#[tokio::test]
async fn stop_receipt_distinguishes_channel_loss_confirmation_and_user_cancel() {
    use process::TaskControlEvent::*;
    for (confirmed, cancelled) in [(false, false), (true, false), (true, true)] {
        let cancel = Cancellation::default();
        let (tx, mut control) = process::TaskControl::channel(&cancel);
        let mut receipt = tx
            .notify(process::TaskInstruction::Interrupt, &cancel)
            .unwrap();
        control.recv().await.unwrap();
        control.report(WaitingForStop);
        assert_eq!(receipt.recv().await, Some(WaitingForStop));
        control.report(StopUnconfirmed);
        if confirmed {
            control.report(StopConfirmed);
        }
        if cancelled {
            cancel.cancel();
        }
        drop(control);
        let result = await_stop_after_interrupt(receipt).await;
        if cancelled {
            assert!(result.is_none());
        } else if confirmed {
            assert!(matches!(result, Some(AttemptEnd::Retry)));
        } else {
            assert!(matches!(result, Some(AttemptEnd::RecheckStop)));
        }
    }
}

#[test]
fn corrections_retry_only_missing_ids_and_block_completion_until_reported() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../schema.sql"))?;
    db.execute_batch(
        "INSERT INTO projects VALUES('root');
         INSERT INTO sessions(id,root,goal,branch,base,state) VALUES('s','root','','main','base','running');
         INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,current_attempt,dir)
            VALUES('t','s','work','{}',0,'running','first','original');
         INSERT INTO messages(id,requirement,role,content,target_task_id,delivery_status,correction)
            VALUES(1,'s','user','列名','t','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[]}'),
                  (2,'s','user','顺序','t','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[]}');",
    )?;
    let start = |attempt: &str| -> Result<_> {
        db.execute(
            "UPDATE tasks SET state='running',current_attempt=?",
            [attempt],
        )?;
        let inputs = claim_task_inputs(&db, "s", "t", attempt)?;
        acknowledge_task_inputs(&db, "s", "t", attempt)?;
        Ok(inputs)
    };
    let finish = |attempt: &str, end| finish_task_attempt(&db, "s", "t", attempt, false, Ok(end));
    let task = || one(&db, "SELECT * FROM tasks WHERE id='t'", []);
    let report = |attempt: &str, id| {
        let mut reply = format!(
            "完成\n---CORRECTIONS---\n[{{\"id\":{id},\"status\":\"applied\",\"summary\":\"已保留\"}}]"
        );
        check_reports(&db, "s", "t", attempt, &mut reply)
    };
    assert_eq!(start("first")?.len(), 2);
    let retry = report("first", 2)?.unwrap();
    assert!(matches!(retry, AttemptEnd::Retry));
    assert!(finish("first", retry)?.is_none());
    assert_eq!(task()?["state"], "waiting");
    let inputs = start("second")?;
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0]["id"], 1);
    assert_eq!(inputs[0]["correction"]["retryCount"], 1);
    let prior = received_task_inputs(&db, "s", "t", true)?;
    assert_eq!(prior[0]["id"], 2);
    assert_eq!(prior[0]["correction"]["result"]["status"], "applied");
    let pause = report("second", 99)?.unwrap();
    assert!(finish("second", pause)?.unwrap().contains("[1]"));
    assert_eq!(task()?["state"], "resume_failed");
    assert_eq!(task()?["dir"], "original");
    assert!(task()?["artifact"].is_null());
    assert_eq!(start("manual")?.len(), 1);
    assert!(report("manual", 1)?.is_none());
    db.execute("INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
        VALUES('s','user','新增','t','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[]}')", [])?;
    assert!(matches!(report("manual", 3)?, Some(AttemptEnd::Retry)));
    finish("manual", AttemptEnd::Completed(Some("checkpoint".into())))?;
    assert_eq!(task()?["state"], "waiting");
    assert_eq!(task()?["artifact"], "checkpoint");
    assert_eq!(start("late")?.len(), 1);
    finish("late", AttemptEnd::Completed(Some("checkpoint".into())))?;
    assert_eq!(task()?["state"], "waiting");
    assert_eq!(start("resume")?[0]["correction"]["retryCount"], 0);
    assert!(report("resume", 3)?.is_none());
    finish("resume", AttemptEnd::Completed(Some("final".into())))?;
    assert_eq!(task()?["state"], "artifact_ready");
    Ok(())
}

#[test]
fn rerun_rebuilds_dependents_in_order_and_keeps_the_simplified_candidate() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    fs::write(repo.join("simplified"), "keep")?;
    git(&repo, &["add", "simplified"])?;
    git(&repo, &["commit", "-m", "simplification"])?;
    let simplified = git(&repo, &["rev-parse", "HEAD"])?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let mut st = State::open(&tmp.path().join("db"))?;
    let (ran, runs) = std::sync::mpsc::channel();
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        let spec: Value =
            serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
        let key = field(&spec, "key")?;
        for dependency in spec["dependsOn"].as_array().unwrap() {
            ensure!(
                invocation.dir.join(dependency.as_str().unwrap()).is_file(),
                "missing rebuilt dependency"
            );
        }
        fs::write(invocation.dir.join(key), key)?;
        ran.send(key.to_owned())?;
        Ok(format!("完成\n---COMMIT---\n更新导出模块 {key}"))
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute("INSERT INTO sessions(id,root,goal,branch,base,candidate,state,question,skip_module_verification,skip_full_verification)
                VALUES('s',?,'导出','main',?,?,'paused',?,1,1)",
            params![root, base, simplified, json!({"mergeCandidate":simplified,"rev":0})])?;
        delivery::save_simplification_checkpoint(db, "s", 0, &simplified)?;
        db.execute("INSERT INTO messages(requirement,role,content) VALUES('s','user','实现导出')", [])?;
        let source = db.last_insert_rowid();
        for (key, deps, state) in [
            ("a", json!([]), "artifact_ready"), ("b", json!(["a"]), "artifact_ready"),
            ("c", json!(["b"]), "running"), ("independent", json!([]), "artifact_ready"),
        ] {
            let spec = json!({"key":key,"title":key,"delivery":key,"dependsOn":deps,"paths":[],
                "reusePaths":[],"reuseAttempt":null});
            db.execute("INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,current_attempt,artifact)
                    VALUES(?1,'s',?2,?1,?3,0,?4,?5,?6)",
                params![key, source, spec, state, format!("old-{key}"), (state=="artifact_ready").then_some(&base)])?;
        }
        db.execute("INSERT INTO worktrees(id,requirement,dir,base,task) VALUES('old-c','s','old-dir',?,'c')", [&base])?;
        db.execute("INSERT INTO messages(requirement,role,content,target_task_id,delivery_status)
                VALUES('s','user','更新接口','a','coordinatorReceived')", [])?;
        let decision = serde_json::from_value(json!({"intent":"execute","title":"导出","message":"更新接口","tasks":[],"cancelTasks":[],"boardPosts":[]}))?;
        let stopped = route_task_message(db, "s", db.last_insert_rowid(), "a", &decision)?;
        assert!(stopped.contains(&"old-c".to_owned()));
        assert!(stopped.contains(&"candidate".to_owned()));
        finish_task_attempt(db, "s", "c", "old-c", false, Ok(AttemptEnd::Completed(Some("obsolete".to_owned()))))?;
        assert!(one(db, "SELECT artifact FROM worktrees WHERE id='old-c'", [])?["artifact"].is_null());
        for dep in rows(db, "SELECT * FROM tasks WHERE id IN ('b','c')", [])? {
            assert_eq!(dep["state"], "stopped");
            assert!(dep["artifact"].is_null());
            assert!(dep["current_attempt"].is_null());
            assert_eq!(dep["fresh_session"], 1);
        }
        let session = session(db, "s")?;
        assert_eq!(session["rev"], 1);
        assert!(session["candidate"].is_null());
        assert!(session["question"].is_null());
        assert_eq!(delivery::simplification_checkpoint(db, "s", 1)?.as_ref(), Some(&simplified));
        Ok(())
    })?;
    let snap = snapshot(&st, &root)?;
    assert_eq!(snap["requirements"][0]["canResume"], true);
    request(
        &st,
        "/coordinator",
        &json!({"root":root,"requirement":"s","action":"resume"}),
    )?;
    st.drain("s");
    assert_eq!(runs.try_iter().collect::<Vec<_>>(), ["a", "b", "c"]);
    let session = st.read(|db| session(db, "s"))?;
    assert_eq!(session["state"], "artifact_ready", "{}", session["error"]);
    let sha = field(&session, "candidate")?;
    git(&repo, &["merge-base", "--is-ancestor", &simplified, sha])?;
    for file in ["a", "b", "c", "simplified"] {
        git(&repo, &["cat-file", "-e", &format!("{sha}:{file}")])?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_batch_error_rolls_back_and_cancels_without_later_writes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    let cancel = Cancellation::default();
    let mut notifications = st.events.subscribe();
    let (sender, writer) = WorkerEvents::spawn_with(
        Arc::clone(&st),
        "root".into(),
        Some(cancel.clone()),
        |db: &Connection, event: &mut Value| {
            db.execute("INSERT INTO projects VALUES (?)", [field(event, "root")?])?;
            Ok(())
        },
        WORKER_EVENT_CHANNEL_CAPACITY,
        std::time::Duration::from_secs(60),
    );
    sender.push(json!({"root":"duplicate"}));
    sender.push(json!({"root":"duplicate"}));
    sender.push(json!({"kind":"thread","root":"later"}));
    sender.push(json!({"root":"skipped"}));
    drop(sender);
    assert!(writer.finish().await.is_err());
    assert!(cancel.is_cancelled());
    assert!(notifications.try_recv().is_err());
    st.read(|db| {
        assert_eq!(one(db, "SELECT count(*) AS n FROM projects", [])?["n"], 0);
        Ok(())
    })
}

#[test]
fn targeted_supplement_and_intervention_wake_and_schedule_non_ready_tasks() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let mut st = State::open(&tmp.path().join("db"))?;
    let (ran, runs) = std::sync::mpsc::channel();
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        if invocation.schema.is_some() {
            let ctx: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("context")?)?;
            let content = field(
                ctx["messages"]
                    .as_array()
                    .and_then(|items| items.last())
                    .context("last message")?,
                "content",
            )?;
            let intervene = content.starts_with("干预");
            let decision = if ctx["targetTask"]["id"].is_string() {
                json!({
                    "intent": if intervene { "intervene" } else { "execute" },
                    "fullTest": false,
                    "reviewTests": false,
                    "title": "导出",
                    "message": content,
                    "question": null
                })
            } else {
                let target_id = field(&ctx["tasks"][0], "id")?;
                json!({
                    "intent": if intervene { "intervene" } else { "supplement" },
                    "targetTaskId": target_id,
                    "fullTest": false,
                    "reviewTests": false,
                    "title": "导出",
                    "message": content,
                    "question": null,
                    "cancelTasks": [],
                    "tasks": [],
                    "boardPosts": []
                })
            };
            return Ok(decision.to_string());
        }
        let spec: Value =
            serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
        let source_line = invocation
            .prompt
            .lines()
            .rev()
            .nth(1)
            .and_then(|line| line.strip_prefix("派工来源 "))
            .context("worker source message")?;
        let source: Value = serde_json::from_str(source_line)?;
        let inputs = source["taskInputs"].as_array().context("task inputs")?;
        ensure!(!inputs.is_empty(), "missing claimed task input");
        let key = field(&spec, "key")?;
        fs::write(invocation.dir.join(key), key)?;
        ran.send(key.to_owned())?;
        if let Some(ids) = source["correctionIds"].as_array() {
            ensure!(!ids.is_empty(), "missing correction ids");
            let reports: Vec<_> = ids
                .iter()
                .map(|id| json!({"id": id, "status": "applied", "summary": "已按修正更新"}))
                .collect();
            Ok(format!(
                "完成\n---CORRECTIONS---\n{}\n---COMMIT---\n更新导出模块 {key}",
                Value::Array(reports)
            ))
        } else {
            Ok(format!("完成\n---COMMIT---\n更新导出模块 {key}"))
        }
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        Ok(())
    })?;
    let cases = [
        ("failed-supplement", "failed", "failed", true, false),
        ("failed-intervene", "failed", "failed", true, true),
        ("stopped-supplement", "stopped", "stopped", true, false),
        ("stopped-intervene", "stopped", "stopped", true, true),
        (
            "resume-failed-supplement",
            "paused",
            "resume_failed",
            true,
            false,
        ),
        (
            "resume-failed-intervene",
            "paused",
            "resume_failed",
            true,
            true,
        ),
        (
            "resume-failed-main-supplement",
            "paused",
            "resume_failed",
            false,
            false,
        ),
    ];
    for (sid, session_state, task_state, targeted, intervene) in cases {
        let tid = format!("task-{sid}");
        let key = format!("work-{sid}");
        let spec = json!({
            "key": key,
            "title": key,
            "delivery": key,
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null
        });
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,error,skip_module_verification,skip_full_verification)
                 VALUES(?1,?2,'导出','main',?3,?4,'旧会话错误',1,1)",
                params![sid, root, base, session_state],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?,'user','实现导出')",
                [sid],
            )?;
            let source = db.last_insert_rowid();
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,stage,error)
                 VALUES(?1,?2,?3,?4,?5,0,?6,'阻塞','任务旧错误')",
                params![tid, sid, source, key, spec, task_state],
            )?;
            Ok(())
        })?;
        let text = if intervene {
            format!("干预：修复 {sid}")
        } else {
            format!("补充：完善 {sid}")
        };
        let mut body = json!({
            "root": root,
            "requirement": sid,
            "action": "discuss",
            "text": text
        });
        if targeted {
            body["targetTaskId"] = json!(tid);
        }
        request(&st, "/coordinator", &body)?;
        st.drain(sid);
        assert_eq!(runs.try_iter().collect::<Vec<_>>(), [key.clone()], "{sid}");
        st.read(|db| {
            let sess = session(db, sid)?;
            assert_eq!(sess["state"], "artifact_ready", "{sid}: {}", sess["error"]);
            assert!(sess["error"].is_null(), "{sid}: {}", sess["error"]);
            assert_eq!(sess["analyzing"], 0, "{sid}");
            let task = one(db, "SELECT * FROM tasks WHERE id=?", [&tid])?;
            assert_eq!(task["state"], "artifact_ready", "{sid}: {}", task["error"]);
            assert!(task["error"].is_null(), "{sid}: {}", task["error"]);
            let msg = one(
                db,
                "SELECT delivery_status,analysis_state,correction AS 'correction:json'
                 FROM messages WHERE requirement=? AND role='user' AND content=?",
                params![sid, text],
            )?;
            assert_eq!(msg["delivery_status"], "agentReceived", "{sid}");
            assert!(msg["analysis_state"].is_null(), "{sid}");
            if intervene {
                assert_eq!(msg["correction"]["result"]["status"], "applied", "{sid}");
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn route_task_message_respects_manual_pause_and_wakes_waiting_sessions() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Case<'a> {
        sid: &'a str,
        session_state: &'a str,
        session_error: Option<&'a str>,
        task_state: &'a str,
        task_stage: &'a str,
        task_error: Option<&'a str>,
        intent: &'a str,
        from_main: bool,
        expected_task_state: &'a str,
        expected_task_stage: &'a str,
        expected_session_state: &'a str,
        expect_session_error_null: bool,
    }

    let tmp = tempfile::tempdir()?;
    let mut st = State::open(tmp.path())?;
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, _, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        bail!("paused session should not start analysis")
    }));
    st.repos
        .lock()
        .unwrap()
        .insert("root".into(), json!({"root":"root"}));
    st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,error)
             VALUES('manual-pause','root','导出','main','base','paused','手动暂停')",
            [],
        )?;
        for (tid, state) in [("failed-task", "failed"), ("stopped-task", "stopped")] {
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,stage,error)
                 VALUES(?1,'manual-pause',?1,'{}',0,?2,'阻塞','旧错误')",
                params![tid, state],
            )?;
        }
        Ok(())
    })?;
    for tid in ["failed-task", "stopped-task"] {
        request(
            &st,
            "/coordinator",
            &json!({
                "root": "root",
                "requirement": "manual-pause",
                "action": "discuss",
                "targetTaskId": tid,
                "text": format!("暂停期间补充 {tid}")
            }),
        )?;
    }
    st.drain("manual-pause");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    st.read(|db| {
        let sess = session(db, "manual-pause")?;
        assert_eq!(sess["state"], "paused");
        assert_eq!(sess["analyzing"], 0);
        let states: Vec<String> = rows(
            db,
            "SELECT analysis_state FROM messages WHERE requirement='manual-pause' AND role='user' ORDER BY id",
            [],
        )?
        .into_iter()
        .map(|row| field(&row, "analysis_state").map(str::to_owned))
        .collect::<Result<_>>()?;
        assert_eq!(states, ["queued", "queued"]);
        Ok(())
    })?;

    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../schema.sql"))?;
    db.execute("INSERT INTO projects VALUES('root')", [])?;
    let cases = [
        Case {
            sid: "paused-failed",
            session_state: "paused",
            session_error: Some("手动暂停"),
            task_state: "failed",
            task_stage: "失败",
            task_error: Some("任务失败"),
            intent: "execute",
            from_main: false,
            expected_task_state: "stopped",
            expected_task_stage: "已停止",
            expected_session_state: "paused",
            expect_session_error_null: false,
        },
        Case {
            sid: "paused-stopped",
            session_state: "paused",
            session_error: Some("手动暂停"),
            task_state: "stopped",
            task_stage: "已停止",
            task_error: Some("遗留错误"),
            intent: "supplement",
            from_main: true,
            expected_task_state: "stopped",
            expected_task_stage: "已停止",
            expected_session_state: "paused",
            expect_session_error_null: false,
        },
        Case {
            sid: "paused-resume-failed",
            session_state: "paused",
            session_error: Some("恢复失败"),
            task_state: "resume_failed",
            task_stage: "会话恢复暂停",
            task_error: Some("原会话不可用"),
            intent: "intervene",
            from_main: false,
            expected_task_state: "waiting",
            expected_task_stage: "等待依赖",
            expected_session_state: "running",
            expect_session_error_null: true,
        },
        Case {
            sid: "running-failed",
            session_state: "running",
            session_error: None,
            task_state: "failed",
            task_stage: "失败",
            task_error: Some("任务失败"),
            intent: "execute",
            from_main: false,
            expected_task_state: "waiting",
            expected_task_stage: "等待依赖",
            expected_session_state: "running",
            expect_session_error_null: true,
        },
        Case {
            sid: "failed-waiting",
            session_state: "failed",
            session_error: Some("会话失败"),
            task_state: "waiting",
            task_stage: "等待依赖",
            task_error: None,
            intent: "execute",
            from_main: false,
            expected_task_state: "waiting",
            expected_task_stage: "等待依赖",
            expected_session_state: "running",
            expect_session_error_null: true,
        },
        Case {
            sid: "stopped-waiting",
            session_state: "stopped",
            session_error: Some("会话停止"),
            task_state: "waiting",
            task_stage: "等待依赖",
            task_error: None,
            intent: "intervene",
            from_main: false,
            expected_task_state: "waiting",
            expected_task_stage: "等待依赖",
            expected_session_state: "running",
            expect_session_error_null: true,
        },
        Case {
            sid: "paused-waiting",
            session_state: "paused",
            session_error: Some("手动暂停"),
            task_state: "waiting",
            task_stage: "等待依赖",
            task_error: None,
            intent: "execute",
            from_main: false,
            expected_task_state: "waiting",
            expected_task_stage: "等待依赖",
            expected_session_state: "paused",
            expect_session_error_null: false,
        },
        Case {
            sid: "running-running",
            session_state: "running",
            session_error: None,
            task_state: "running",
            task_stage: "执行中",
            task_error: None,
            intent: "intervene",
            from_main: false,
            expected_task_state: "running",
            expected_task_stage: "执行中",
            expected_session_state: "running",
            expect_session_error_null: true,
        },
    ];
    for case in cases {
        let tid = format!("t-{}", case.sid);
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,error)
             VALUES(?1,'root','导出','main','base',?2,?3)",
            params![case.sid, case.session_state, case.session_error],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,stage,error)
             VALUES(?1,?2,'work','{}',0,?3,?4,?5)",
            params![
                tid,
                case.sid,
                case.task_state,
                case.task_stage,
                case.task_error
            ],
        )?;
        if case.from_main {
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?,'user','补充要求')",
                [case.sid],
            )?;
        } else {
            db.execute(
                "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status)
                 VALUES(?1,'user','补充要求',?2,'coordinatorReceived')",
                params![case.sid, tid],
            )?;
        }
        let mid = db.last_insert_rowid();
        let mut decision_json = json!({
            "intent": case.intent,
            "title": "导出",
            "message": "按新要求处理",
            "tasks": [],
            "cancelTasks": [],
            "boardPosts": []
        });
        if case.from_main {
            decision_json["targetTaskId"] = json!(tid);
        }
        let decision: Decision = serde_json::from_value(decision_json)?;
        let stopped = route_task_message(&db, case.sid, mid, &tid, &decision)?;
        assert!(stopped.is_empty(), "{}", case.sid);
        let task = one(
            &db,
            "SELECT state,stage,error FROM tasks WHERE id=?",
            [&tid],
        )?;
        assert_eq!(task["state"], case.expected_task_state, "{}", case.sid);
        assert_eq!(task["stage"], case.expected_task_stage, "{}", case.sid);
        assert!(task["error"].is_null(), "{}", case.sid);
        let sess = session(&db, case.sid)?;
        assert_eq!(sess["state"], case.expected_session_state, "{}", case.sid);
        assert_eq!(
            sess["error"].is_null(),
            case.expect_session_error_null,
            "{}",
            case.sid
        );
        let msg = one(
            &db,
            "SELECT target_task_id,delivery_status FROM messages WHERE id=?",
            [mid],
        )?;
        assert_eq!(msg["target_task_id"], tid, "{}", case.sid);
        assert_eq!(msg["delivery_status"], "queuedForNextRun", "{}", case.sid);
    }
    Ok(())
}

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

#[test]
fn critical_path_priority_ranks_depth_then_dedup_descendants_then_ordinal_with_cycle_guard() {
    let make_task = |key: &str, deps: &[&str]| {
        json!({
            "plan_key": key,
            "definition": json!({
                "key": key,
                "title": key,
                "delivery": key,
                "dependsOn": deps,
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null
            }).to_string()
        })
    };

    let tasks = vec![
        make_task("leaf_a", &[]),
        make_task("leaf_b", &[]),
        make_task("fanout_root", &[]),
        make_task("f1", &["fanout_root"]),
        make_task("f2", &["fanout_root"]),
        make_task("f3", &["fanout_root"]),
        make_task("diamond_root", &[]),
        make_task("d1", &["diamond_root"]),
        make_task("d2", &["diamond_root"]),
        make_task("d3", &["diamond_root"]),
        make_task("d_sink", &["d1", "d2", "d3"]),
        make_task("wide_deep_root", &[]),
        make_task("w1", &["wide_deep_root"]),
        make_task("w2", &["w1"]),
        make_task("w3", &["wide_deep_root"]),
        make_task("w4", &["wide_deep_root"]),
        make_task("w5", &["wide_deep_root"]),
        make_task("deep_chain_root", &[]),
        make_task("c1", &["deep_chain_root"]),
        make_task("c2", &["c1"]),
        make_task("c3", &["c2"]),
    ];

    let priorities = task_priorities(&tasks);
    let idx = |key: &str| -> usize {
        tasks
            .iter()
            .position(|t| t["plan_key"] == key)
            .expect("task exists")
    };

    assert_eq!(priorities[idx("deep_chain_root")].max_depth, 3);
    assert_eq!(priorities[idx("deep_chain_root")].descendants, 3);
    assert_eq!(priorities[idx("wide_deep_root")].max_depth, 2);
    assert_eq!(priorities[idx("wide_deep_root")].descendants, 5);
    assert_eq!(priorities[idx("diamond_root")].max_depth, 2);
    assert_eq!(priorities[idx("diamond_root")].descendants, 4);
    assert_eq!(priorities[idx("fanout_root")].max_depth, 1);
    assert_eq!(priorities[idx("fanout_root")].descendants, 3);
    assert_eq!(priorities[idx("leaf_a")].max_depth, 0);
    assert_eq!(priorities[idx("leaf_a")].descendants, 0);

    let mut roots = vec![
        idx("leaf_a"),
        idx("leaf_b"),
        idx("fanout_root"),
        idx("diamond_root"),
        idx("wide_deep_root"),
        idx("deep_chain_root"),
    ];
    roots.sort_by_key(|&i| priorities[i].sort_key());
    let ordered: Vec<&str> = roots
        .into_iter()
        .map(|i| tasks[i]["plan_key"].as_str().unwrap())
        .collect();
    assert_eq!(
        ordered,
        vec![
            "deep_chain_root",
            "wide_deep_root",
            "diamond_root",
            "fanout_root",
            "leaf_a",
            "leaf_b",
        ]
    );

    let cyclic = vec![
        make_task("self_loop", &["self_loop"]),
        make_task("cyc_a", &["cyc_b"]),
        make_task("cyc_b", &["cyc_a"]),
        make_task("entry", &[]),
        make_task("into_cyc", &["entry", "cyc_a"]),
    ];
    let cyc_priorities = task_priorities(&cyclic);
    assert_eq!(cyc_priorities[0].max_depth, 0);
    assert_eq!(cyc_priorities[0].descendants, 0);
    assert_eq!(cyc_priorities[3].descendants, 1);
}

#[test]
fn schedule_prioritizes_critical_path_and_fanout_with_diamond_dedup_over_leaves() -> Result<()> {
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    st.set_max_global_workers(1);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        let spec: Value =
            serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
        let key = field(&spec, "key")?;
        fs::write(invocation.dir.join(key), key)?;
        started_tx.send(key.to_owned())?;
        Ok(format!("完成\n---COMMIT---\n更新导出模块 {key}"))
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_running_session(
            db,
            &root,
            &base,
            "s",
            &[
                ("leaf", &[]),
                ("fanout", &[]),
                ("diamond", &[]),
                ("deep_wide", &[]),
                ("f1", &["fanout"]),
                ("f2", &["fanout"]),
                ("f3", &["fanout"]),
                ("f4", &["fanout"]),
                ("d1", &["diamond"]),
                ("d2", &["diamond"]),
                ("d_sink", &["d1", "d2"]),
                ("w1", &["deep_wide"]),
                ("w2", &["w1"]),
                ("w3", &["deep_wide"]),
                ("w4", &["deep_wide"]),
            ],
        )
    })?;

    schedule(&st, &root, "s")?;
    st.drain("s");

    let started: Vec<String> = started_rx.try_iter().collect();
    assert_eq!(started.len(), 15, "{started:?}");
    assert_eq!(
        &started[..6],
        ["deep_wide", "diamond", "fanout", "d1", "d2", "w1"].as_slice(),
        "{started:?}"
    );
    assert_eq!(started[6], "leaf", "{started:?}");
    let sess = st.read(|db| session(db, "s"))?;
    assert_eq!(sess["state"], "artifact_ready", "{}", sess["error"]);
    assert_eq!(st.active_worker_slots(), 0);
    Ok(())
}

#[test]
fn global_concurrency_caps_cross_session_workers_and_wakes_on_completion() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    st.set_max_global_workers(2);
    let gate = Arc::new(MockGate::new());
    let active = Arc::new(AtomicUsize::new(0));
    let max_observed = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        let active = Arc::clone(&active);
        let max_observed = Arc::clone(&max_observed);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, cancel| {
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let key = field(&spec, "key")?;
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_observed.fetch_max(current, Ordering::SeqCst);
            let _counter = ActiveCounterGuard(Arc::clone(&active));
            started_tx.send(key.to_owned())?;
            gate.wait(key, cancel)?;
            fs::write(invocation.dir.join(key), key)?;
            Ok(format!("完成\n---COMMIT---\n更新导出模块 {key}"))
        }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_running_session(db, &root, &base, "s1", &[("s1_a", &[]), ("s1_b", &[])])?;
        seed_running_session(db, &root, &base, "s_paused", &[("sp_a", &[])])?;
        seed_running_session(db, &root, &base, "s2", &[("s2_a", &[])])?;
        seed_running_session(db, &root, &base, "s3", &[("s3_a", &[])])?;
        Ok(())
    })?;

    schedule(&st, &root, "s1")?;
    let timeout = std::time::Duration::from_secs(10);
    let mut initial = HashSet::new();
    initial.insert(started_rx.recv_timeout(timeout)?);
    initial.insert(started_rx.recv_timeout(timeout)?);
    assert_eq!(
        initial,
        HashSet::from(["s1_a".to_owned(), "s1_b".to_owned()])
    );
    assert_eq!(st.active_worker_slots(), 2);
    assert_eq!(max_observed.load(Ordering::SeqCst), 2);

    schedule(&st, &root, "s_paused")?;
    schedule(&st, &root, "s2")?;
    schedule(&st, &root, "s3")?;
    st.read(|db| {
        for sid in ["s_paused", "s2", "s3"] {
            assert_eq!(session(db, sid)?["state"], "running", "{sid}");
        }
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s2-s2_a'", [])?["state"],
            "waiting"
        );
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s3-s3_a'", [])?["state"],
            "waiting"
        );
        Ok(())
    })?;
    assert!(started_rx.try_recv().is_err());

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_paused", "action": "pause"}),
    )?;

    gate.release("s1_a");
    assert_eq!(started_rx.recv_timeout(timeout)?, "s2_a");
    assert!(max_observed.load(Ordering::SeqCst) <= 2);
    st.read(|db| {
        assert_eq!(session(db, "s3")?["state"], "running");
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s3-s3_a'", [])?["state"],
            "waiting"
        );
        Ok(())
    })?;

    gate.release("s1_b");
    assert_eq!(started_rx.recv_timeout(timeout)?, "s3_a");
    assert!(max_observed.load(Ordering::SeqCst) <= 2);

    gate.release("s2_a");
    gate.release("s3_a");
    st.drain("s1");
    st.drain("s2");
    st.drain("s3");

    st.read(|db| {
        for sid in ["s1", "s2", "s3"] {
            let sess = session(db, sid)?;
            assert_eq!(sess["state"], "artifact_ready", "{sid}: {}", sess["error"]);
        }
        assert_eq!(session(db, "s_paused")?["state"], "paused");
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_paused-sp_a'", [])?["state"],
            "stopped"
        );
        Ok(())
    })?;
    assert_eq!(max_observed.load(Ordering::SeqCst), 2);
    assert_eq!(st.active_worker_slots(), 0);
    Ok(())
}

#[test]
fn throttled_session_wakes_when_active_session_is_cancelled_and_skips_deleted() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    st.set_max_global_workers(1);
    let gate = Arc::new(MockGate::new());
    let active = Arc::new(AtomicUsize::new(0));
    let max_observed = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        let active = Arc::clone(&active);
        let max_observed = Arc::clone(&max_observed);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, cancel| {
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let key = field(&spec, "key")?;
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_observed.fetch_max(current, Ordering::SeqCst);
            let _counter = ActiveCounterGuard(Arc::clone(&active));
            started_tx.send(key.to_owned())?;
            gate.wait(key, cancel)?;
            fs::write(invocation.dir.join(key), key)?;
            Ok(format!("完成\n---COMMIT---\n更新导出模块 {key}"))
        }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_running_session(db, &root, &base, "s1", &[("s1_a", &[])])?;
        seed_running_session(db, &root, &base, "s_deleted", &[("sd_a", &[])])?;
        seed_running_session(db, &root, &base, "s2", &[("s2_a", &[])])?;
        Ok(())
    })?;

    let timeout = std::time::Duration::from_secs(10);
    schedule(&st, &root, "s1")?;
    assert_eq!(started_rx.recv_timeout(timeout)?, "s1_a");
    assert_eq!(st.active_worker_slots(), 1);

    schedule(&st, &root, "s_deleted")?;
    schedule(&st, &root, "s2")?;
    st.read(|db| {
        assert_eq!(session(db, "s2")?["state"], "running");
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s2-s2_a'", [])?["state"],
            "waiting"
        );
        Ok(())
    })?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_deleted", "action": "delete"}),
    )?;

    request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s1", "action": "stop"}),
    )?;
    st.drain("s1");

    assert_eq!(started_rx.recv_timeout(timeout)?, "s2_a");
    assert_eq!(max_observed.load(Ordering::SeqCst), 1);

    gate.release("s2_a");
    st.drain("s2");

    st.read(|db| {
        assert_eq!(session(db, "s1")?["state"], "stopped");
        let s2 = session(db, "s2")?;
        assert_eq!(s2["state"], "artifact_ready", "{}", s2["error"]);
        Ok(())
    })?;
    assert_eq!(st.active_worker_slots(), 0);
    Ok(())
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
            skills: Vec::new(),
            workspace: *workspace,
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

#[test]
fn important_board_post_during_commit_keeps_checkpoint_until_received() -> Result<()> {
    let (_tmp, _repo, root, base, st) = init_worker_test_repo()?;
    st.write(&root, |db| {
        seed_running_session(db, &root, &base, "s", &[("work", &[])])?;
        db.execute(
            "UPDATE tasks SET state='running', current_attempt='first'",
            [],
        )?;
        let post = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Decision,
                body: "收尾期间新裁决".into(),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &st.board_limits(),
        )?;
        let result = finish_task_attempt_detailed(
            db,
            "s",
            "s-work",
            "first",
            false,
            Ok(AttemptEnd::Completed(Some("checkpoint".into()))),
        )?;
        assert!(result.auto_handoff.is_none());
        let task = one(db, "SELECT state,artifact FROM tasks WHERE id='s-work'", [])?;
        assert_eq!(task["state"], "waiting");
        assert_eq!(task["artifact"], "checkpoint");
        db.execute(
            "UPDATE tasks SET state='running',current_attempt='second'",
            [],
        )?;
        let ctx = board::worker_board_context(db, "s", "s-work")?;
        assert_eq!(ctx.unread_mentions[0].id, post.id);
        board::mark_live_mentions_delivered(db, "s", "s-work", "second", post.id)?;
        finish_task_attempt(
            db,
            "s",
            "s-work",
            "second",
            false,
            Ok(AttemptEnd::Completed(None)),
        )?;
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s-work'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })
}

#[test]
fn startup_evidence_controls_retry_and_unresolved_append_blocks_delivery() -> Result<()> {
    use process::TaskRunError;
    use std::sync::atomic::{AtomicUsize, Ordering};

    for error in [
        Some(TaskRunError::NotStarted),
        None,
        Some(TaskRunError::RecheckStop),
    ] {
        let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
        let state = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
        let shared = state.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, inv, _| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                if error != Some(TaskRunError::RecheckStop) {
                    shared.get().unwrap().upgrade().unwrap().write_silent(|db| {
                        db.execute(
                            "INSERT INTO messages(id,requirement,role,content,target_task_id,delivery_status,correction)
                             VALUES(90,'s','user','新的修正','s-t','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[]}')", [],
                        )?;
                        Ok(())
                    })?;
                }
                let cause = anyhow::anyhow!("任务轮次未启动");
                return Err(match error {
                    Some(kind) => cause.context(kind),
                    None => cause,
                });
            }
            ensure!(inv.prompt.contains("新的修正"));
            Ok("已完成\n---CORRECTIONS---\n[{\"id\":90,\"status\":\"applied\",\"summary\":\"已应用\"}]".into())
        }));
        state.set(Arc::downgrade(&st)).unwrap();
        refresh_meta(&st, &root)?;
        st.write(&root, |db| {
            seed_workspace_session(
                db,
                &root,
                &base,
                "s",
                &[("t", TaskWorkspace::Readonly, &[], &[])],
            )
        })?;
        schedule(&st, &root, "s")?;
        assert!(st.drain_timeout("s", std::time::Duration::from_secs(15)));
        st.read(|db| {
            let task = one(db, "SELECT state,stage,error FROM tasks WHERE id='s-t'", [])?;
            if error == Some(TaskRunError::NotStarted) {
                assert_eq!(calls.load(Ordering::SeqCst), 2);
                assert_eq!(task["state"], "artifact_ready", "{task}");
            } else {
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert_eq!(task["state"], "resume_failed", "{task}");
                assert_eq!(task["stage"], "停止核验暂停");
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn stop_check_separates_bad_targets_from_database_errors() -> Result<()> {
    let (_tmp, _repo, root, base, st) = init_worker_test_repo()?;
    st.write(&root, |db| {
        seed_running_session(db, &root, &base, "s", &[("work", &[])])?;
        db.execute("UPDATE tasks SET state='running',stage='自动核验执行者停止',current_attempt='a'", [])?;
        let check = || stop_check(db, "s", "s-work", "a");
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        db.execute("INSERT INTO task_stop_targets(task,attempt,provider,target) VALUES('s-work','a','codex','{')", [])?;
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        db.execute("UPDATE task_stop_targets SET target=?", [json!({"thread":"t"}).to_string()])?;
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        db.execute("UPDATE task_stop_targets SET confirmed=1", [])?;
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        db.execute("UPDATE task_stop_targets SET confirmed=0,target=?", [json!({"thread":"t","turn_id":"turn"}).to_string()])?;
        assert!(matches!(check()?, Some(StopCheck::Pending(process::Cli::Codex, _))));
        db.execute("UPDATE task_stop_targets SET provider='antigravity',target=?", [json!({"thread":"t","instance":"invalid"}).to_string()])?;
        assert!(matches!(check()?, Some(StopCheck::Missing)));
        let nonce = uuid::Uuid::new_v4();
        let instance = if cfg!(windows) { format!("job:{nonce}") } else { format!("pg:42:{nonce}") };
        db.execute("UPDATE task_stop_targets SET target=?", [json!({"thread":"session","instance":instance}).to_string()])?;
        assert!(matches!(check()?, Some(StopCheck::Pending(process::Cli::Antigravity, _))));
        db.execute("ALTER TABLE task_stop_targets RENAME TO unavailable", [])?;
        assert!(check().is_err());
        Ok(())
    })
}

#[test]
fn restart_preserves_stop_target_and_manual_stop_overrides_recovery() -> Result<()> {
    use TaskWorkspace::Readonly;
    let (tmp, _repo, root, base, st) = init_worker_test_repo()?;
    let target = process::StopTarget {
        thread: "session".into(),
        turn_id: Some("turn".into()),
        instance: None,
    };
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s",
            &[
                ("up", Readonly, &["blocked"], &[]),
                ("blocked", Readonly, &[], &[]),
                ("cancelled", Readonly, &[], &[]),
                ("legacy", Readonly, &[], &[]),
                ("no-attempt", Readonly, &[], &[]),
            ],
        )?;
        db.execute("UPDATE tasks SET state='running',current_attempt=id", [])?;
        db.execute("UPDATE tasks SET stage='等待执行者停止' WHERE id='s-legacy'", [])?;
        db.execute(
            "UPDATE tasks SET stage='等待执行者停止',current_attempt=NULL WHERE id='s-no-attempt'",
            [],
        )?;
        for id in ["s-up", "s-cancelled"] {
            record_stop_target(
                db,
                id,
                id,
                "codex",
                &target,
                Some(process::TaskControlEvent::WaitingForStop),
            )?;
            record_stop_target(
                db,
                id,
                id,
                "codex",
                &target,
                Some(process::TaskControlEvent::StopConfirmed),
            )?;
        }
        db.execute(
            "UPDATE tasks SET state='stopped',stage='已停止' WHERE id='s-cancelled'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='resume_failed',stage='修正待确认' WHERE id='s-blocked'",
            [],
        )?;
        Ok(())
    })?;
    drop(st);
    let st = State::open(&tmp.path().join("db"))?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(10)));
    st.read(|db| {
        let row = one(db,"SELECT t.state,r.provider,r.target FROM tasks t JOIN task_stop_targets r ON r.task=t.id WHERE t.id='s-up'",[])?;
        assert_eq!(row["state"],"waiting");
        assert_eq!(row["provider"],"codex");
        assert_eq!(serde_json::from_str::<process::StopTarget>(field(&row,"target")?)?,target);
        assert_eq!(one(db,"SELECT state FROM tasks WHERE id='s-cancelled'",[])?["state"],"stopped");
        assert!(!finish_stop_check(db,"s","s-cancelled","s-cancelled",true)?);
        for id in ["s-legacy", "s-no-attempt"] {
            assert_eq!(one(db, "SELECT state FROM tasks WHERE id=?", [id])?["state"], "resume_failed");
        }
        Ok(())
    })
}

#[test]
fn confirmed_stop_requeues_once_while_unrelated_tasks_can_run() -> Result<()> {
    use TaskWorkspace::Readonly;
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    st.set_max_global_workers(1);
    let (tx, rx) = std::sync::mpsc::channel();
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        let spec: Value = serde_json::from_str(invocation.prompt.lines().last().unwrap())?;
        tx.send(field(&spec, "key")?.to_owned())?;
        Ok("完成".into())
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(db,&root,&base,"s",&[
            ("up",Readonly,&[],&[]),
            ("down",Readonly,&["up"],&[]),
            ("other",Readonly,&[],&[]),
            ("paused",Readonly,&[],&[]),
        ])?;
        db.execute("UPDATE tasks SET state='running',current_attempt='run',stage='等待执行者停止' WHERE id='s-up'", [])?;
        db.execute("UPDATE tasks SET state='resume_failed',stage='提交文本待修正' WHERE id='s-paused'", [])?;
        Ok(())
    })?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(10)));
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["other"]);
    st.write(&root, |db| {
        record_stop_target(
            db,
            "s-up",
            "run",
            "codex",
            &process::StopTarget {
                thread: "thread".into(),
                turn_id: Some("turn".into()),
                instance: None,
            },
            Some(process::TaskControlEvent::StopConfirmed),
        )?;
        finish_task_attempt(db, "s", "s-up", "run", false, Ok(AttemptEnd::RecheckStop))?;
        assert!(!finish_stop_check(db, "s", "s-up", "stale", true)?);
        Ok(())
    })?;
    schedule(&st, &root, "s")?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(15)));
    assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["up", "down"]);
    st.read(|db| {
        assert!(!finish_stop_check(db, "s", "s-up", "run", true)?);
        assert_eq!(
            one(db, "SELECT stage FROM tasks WHERE id='s-paused'", [])?["stage"],
            "提交文本待修正"
        );
        assert_eq!(session(db, "s")?["state"], "paused");
        Ok(())
    })
}

#[test]
fn direct_paths_conflict_normalizes_prefixes_and_empty_scopes() {
    let paths = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert!(direct_paths_conflict(&paths(&[]), &paths(&["src/a.rs"])));
    assert!(direct_paths_conflict(&paths(&["src/a.rs"]), &paths(&[])));
    assert!(direct_paths_conflict(&paths(&[]), &paths(&[])));
    assert!(direct_paths_conflict(&paths(&["."]), &paths(&["src/a.rs"])));
    assert!(direct_paths_conflict(&paths(&["./"]), &paths(&["src/a.rs"])));
    assert!(direct_paths_conflict(
        &paths(&["./src\\a.rs"]),
        &paths(&["src/a.rs"])
    ));
    assert!(direct_paths_conflict(
        &paths(&["src/sub/"]),
        &paths(&["src/sub/file.rs"])
    ));
    assert!(direct_paths_conflict(
        &paths(&["src/sub/file.rs"]),
        &paths(&["./src\\sub"])
    ));
    assert!(!direct_paths_conflict(
        &paths(&["src/foo"]),
        &paths(&["src/foobar"])
    ));
    assert!(!direct_paths_conflict(
        &paths(&["dir_a/a.rs"]),
        &paths(&["dir_b/b.rs"])
    ));
}

#[test]
fn pure_readonly_session_runs_in_root_without_worktree_resumes_in_place_and_completes() -> Result<()>
{
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempfile::tempdir()?;
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo)?;
    git(&repo, &["init", "-b", "main"])?;
    fs::write(repo.join("notes.txt"), "initial\n")?;
    let root = git(&repo, &["rev-parse", "--show-toplevel"])?;
    let mut st = State::open(&tmp.path().join("db"))?;

    let gate = Arc::new(MockGate::new());
    let active = Arc::new(AtomicUsize::new(0));
    let max_parallel = Arc::new(AtomicUsize::new(0));
    let prompts_seen = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let root_path = PathBuf::from(&root);
        let gate = Arc::clone(&gate);
        let active = Arc::clone(&active);
        let max_parallel = Arc::clone(&max_parallel);
        let prompts_seen = Arc::clone(&prompts_seen);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, cancel| {
            ensure!(
                invocation.dir == root_path.as_path(),
                "readonly task must run in repo root, got {}",
                invocation.dir.display()
            );
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let key = field(&spec, "key")?.to_owned();
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_parallel.fetch_max(current, Ordering::SeqCst);
            let _counter = ActiveCounterGuard(Arc::clone(&active));
            prompts_seen
                .lock()
                .unwrap()
                .insert(key.clone(), invocation.prompt.to_owned());
            started_tx.send(key.clone())?;
            if matches!(key.as_str(), "ro_a" | "ro_b") {
                gate.wait(&key, cancel)?;
            }
            Ok(format!("只读结论:{key}"))
        }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            "",
            "s_ro",
            &[
                ("ro_a", TaskWorkspace::Readonly, &[], &[]),
                ("ro_b", TaskWorkspace::Readonly, &[], &[]),
                ("ro_c", TaskWorkspace::Readonly, &["ro_a"], &[]),
            ],
        )
    })?;

    schedule(&st, &root, "s_ro")?;
    let timeout = std::time::Duration::from_secs(10);
    let mut initial = HashSet::new();
    initial.insert(started_rx.recv_timeout(timeout)?);
    initial.insert(started_rx.recv_timeout(timeout)?);
    assert_eq!(initial, HashSet::from(["ro_a".into(), "ro_b".into()]));
    assert_eq!(max_parallel.load(Ordering::SeqCst), 2);

    gate.release("ro_a");
    gate.release("ro_b");
    assert_eq!(started_rx.recv_timeout(timeout)?, "ro_c");
    st.drain("s_ro");

    let ro_c_prompt = prompts_seen.lock().unwrap().get("ro_c").cloned().unwrap();
    assert!(ro_c_prompt.contains("上游任务摘要"));
    assert!(ro_c_prompt.contains("[ro_a | readonly]"));
    assert!(ro_c_prompt.contains("只读结论:ro_a"));

    let ro_a_attempt = st.read(|db| -> Result<String> {
        let sess = session(db, "s_ro")?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        assert!(sess["candidate"].is_null());
        assert!(sess["error"].is_null());
        assert!(rows(db, "SELECT id FROM worktrees WHERE requirement='s_ro'", [])?.is_empty());
        let tasks = rows(
            db,
            "SELECT id,plan_key,state,artifact,dir,current_attempt FROM tasks WHERE requirement='s_ro' ORDER BY ordinal",
            [],
        )?;
        assert_eq!(tasks.len(), 3);
        for t in &tasks {
            assert_eq!(t["state"], "artifact_ready");
            assert!(t["artifact"].is_null());
            assert_eq!(t["dir"], root);
        }
        let summary: String = db.query_row(
            "SELECT json_extract(event,'$.text') FROM timeline
             WHERE requirement='s_ro' AND task='s_ro-ro_a' AND json_extract(event,'$.kind')='summary'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(summary, "只读结论:ro_a");
        Ok(field(&tasks[0], "current_attempt")?.to_owned())
    })?;
    assert!(git(&repo, &["rev-parse", "--verify", "HEAD"]).is_err());

    // Verify readonly task supports in-place session resume in repo root without worktree.
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES(?1,'s_ro-ro_a','th-ro-1','','[]','codex')",
            [&ro_a_attempt],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting',stage='等待依赖' WHERE id='s_ro-ro_a'",
            [],
        )?;
        db.execute("UPDATE sessions SET state='running' WHERE id='s_ro'", [])?;
        Ok(())
    })?;
    gate.release("ro_a");
    schedule(&st, &root, "s_ro")?;
    st.drain("s_ro");

    let resumed_prompt = prompts_seen.lock().unwrap().get("ro_a").cloned().unwrap();
    assert!(resumed_prompt.contains("继续在当前仓库目录以只读方式完成本轮任务"));
    st.read(|db| {
        let sess = session(db, "s_ro")?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        assert!(rows(db, "SELECT id FROM worktrees WHERE requirement='s_ro'", [])?.is_empty());
        let new_attempt: String = db.query_row(
            "SELECT current_attempt FROM tasks WHERE id='s_ro-ro_a'",
            [],
            |r| r.get(0),
        )?;
        assert_ne!(new_attempt, ro_a_attempt);
        let thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [&new_attempt],
            |r| r.get(0),
        )?;
        assert_eq!(thread, "th-ro-1");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn direct_retry_reserves_paths_until_the_original_writer_is_safe() -> Result<()> {
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(|_, _, _| Ok("完成".into())));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s", &[
            ("owner", TaskWorkspace::Direct, &[], &["shared"]),
        ])?;
        seed_workspace_session(db, &root, &base, "peer", &[
            ("conflict", TaskWorkspace::Direct, &[], &["shared/a"]),
            ("other", TaskWorkspace::Direct, &[], &["other"]),
        ])?;
        db.execute("UPDATE tasks SET stage='等待公告板新帖续跑',current_attempt='first' WHERE id='s-owner'", [])?;
        db.execute("UPDATE tasks SET enabled=0 WHERE id='peer-other'", [])?;
        Ok(())
    })?;
    schedule(&st, &root, "peer")?;
    st.write(&root, |db| {
        db.execute("UPDATE tasks SET enabled=1 WHERE id='peer-other'", [])?;
        assert_eq!(
            one(db, "SELECT stage FROM tasks WHERE id='peer-conflict'", [])?["stage"],
            "等待主工作区释放"
        );
        db.execute(
            "UPDATE tasks SET state='resume_failed',stage='停止核验暂停' WHERE id='s-owner'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "peer")?;
    assert!(st.drain_timeout("peer", std::time::Duration::from_secs(15)));
    st.read(|db| {
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='peer-other'", [])?["state"],
            "artifact_ready"
        );
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='peer-conflict'", [])?["state"],
            "waiting"
        );
        Ok(())
    })
}

#[test]
fn direct_board_retries_keep_scoped_diff_when_last_attempt_edits_nothing() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let initial = project::snapshot_working_tree(&repo)?;
    let state = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let shared = state.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    Arc::get_mut(&mut st).unwrap().agent.mock_session =
        Some(Box::new(move |_, inv, _, _, _, _, emit| {
            let round = counter.fetch_add(1, Ordering::SeqCst);
            emit(json!({"kind":"turn_received"}));
            if round > 0 {
                ensure!(inv.prompt.contains(&format!("更新要求 {round}")));
            }
            if round == 2 {
                return Ok("收尾无新增修改".into());
            }
            ensure!(round < 2);
            fs::write(inv.dir.join(format!("own{round}.txt")), "ours\n")?;
            let st = shared.get().unwrap().upgrade().unwrap();
            st.write_silent(|db| {
                if round == 0 {
                    fs::write(inv.dir.join("peer.txt"), "theirs\n")?;
                    log(
                        db,
                        "s",
                        Some("peer"),
                        Some("peer-run"),
                        &json!({"kind":"direct_snapshot"}),
                    )?;
                }
                board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Coordinator,
                        author_task_id: None,
                        author_key: "coordinator".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Request,
                        body: format!("更新要求 {}", round + 1),
                        mentions: vec!["work".into()],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &st.board_limits(),
                )?;
                Ok(())
            })?;
            Ok("准备完成".into())
        }));
    state.set(Arc::downgrade(&st)).unwrap();
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s",
            &[(
                "work",
                TaskWorkspace::Direct,
                &[],
                &["own0.txt", "own1.txt"],
            )],
        )
    })?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    st.read(|db| {
        let task = one(db, "SELECT state,current_attempt FROM tasks WHERE id='s-work'", [])?;
        assert_eq!(task["state"], "artifact_ready");
        let attempt = field(&task, "current_attempt")?;
        let event = |kind: &str| -> Result<Value> {
            Ok(db.query_row("SELECT event FROM timeline WHERE task='s-work' AND attempt=? AND event->>'$.kind'=?",
                params![attempt,kind], |r| r.get(0))?)
        };
        let snapshot = event("direct_snapshot")?;
        assert_eq!(snapshot["beforeTree"], initial);
        assert_eq!(snapshot["paths"], json!(["own0.txt","own1.txt"]));
        assert_eq!(git(&repo, &["rev-parse", &direct_snapshot_ref(attempt,"before")])?, initial);
        assert_eq!(event("files")?["files"], json!([
            {"path":"own0.txt","kind":"add"}, {"path":"own1.txt","kind":"add"}
        ]));
        assert_eq!(board::cursor(db, "s", "s-work")?.unwrap().last_read_post_id, 0);
        assert!(!board::pending_important(db, "s", "s-work")?);
        Ok(())
    })?;
    let diff = request(
        &st,
        "/coordinator",
        &json!({
            "root":root, "requirement":"s", "action":"diff", "task":"s-work"
        }),
    )?;
    let patch = field(&diff, "diff")?;
    assert!(patch.contains("own0.txt") && patch.contains("own1.txt"));
    assert!(!patch.contains("peer.txt"));
    Ok(())
}

#[test]
fn dirty_workspace_direct_task_snapshots_without_committing_and_preserves_index() -> Result<()> {
    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("staged.txt"), "base-staged\n")?;
    fs::write(repo.join("dirty.txt"), "base-dirty\n")?;
    fs::write(repo.join("target.txt"), "base-target\n")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-m", "seed files"])?;
    let head_before = git(&repo, &["rev-parse", "HEAD"])?;
    assert_ne!(head_before, base);

    // Pre-existing dirty state in main working tree and real index.
    fs::write(repo.join("staged.txt"), "staged-v1\n")?;
    git(&repo, &["add", "staged.txt"])?;
    fs::write(repo.join("staged.txt"), "worktree-v2\n")?;
    fs::write(repo.join("dirty.txt"), "local-dirty\n")?;
    fs::write(repo.join("pre_untracked.txt"), "keep-untracked\n")?;
    let real_index_before = git(&repo, &["write-tree"])?;

    let root_path = PathBuf::from(&root);
    Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
        ensure!(
            invocation.dir == root_path.as_path(),
            "direct task must run in repo root"
        );
        fs::write(invocation.dir.join("target.txt"), "edited-by-direct\n")?;
        fs::write(invocation.dir.join("added.txt"), "created-by-direct\n")?;
        Ok("已在主工作区原地更新 target.txt 并新增 added.txt".into())
    }));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &head_before,
            "s_direct",
            &[("d1", TaskWorkspace::Direct, &[], &["target.txt"])],
        )
    })?;

    schedule(&st, &root, "s_direct")?;
    st.drain("s_direct");

    assert_eq!(git(&repo, &["rev-parse", "HEAD"])?, head_before);
    assert_eq!(git(&repo, &["write-tree"])?, real_index_before);
    assert_eq!(git(&repo, &["show", ":staged.txt"])?, "staged-v1");
    assert_eq!(fs::read_to_string(repo.join("staged.txt"))?, "worktree-v2\n");
    assert_eq!(fs::read_to_string(repo.join("dirty.txt"))?, "local-dirty\n");
    assert_eq!(
        fs::read_to_string(repo.join("pre_untracked.txt"))?,
        "keep-untracked\n"
    );

    st.read(|db| {
        let sess = session(db, "s_direct")?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        assert!(sess["candidate"].is_null());
        assert!(sess["error"].is_null());
        assert!(rows(db, "SELECT id FROM worktrees WHERE requirement='s_direct'", [])?.is_empty());

        let task = one(db, "SELECT * FROM tasks WHERE id='s_direct-d1'", [])?;
        assert_eq!(task["state"], "artifact_ready");
        assert!(task["artifact"].is_null());
        assert_eq!(task["dir"], root);
        let attempt = field(&task, "current_attempt")?;

        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_direct' AND task='s_direct-d1' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        let before_tree = field(&snap, "beforeTree")?;
        let after_tree = field(&snap, "afterTree")?;
        assert!(snap.get("paths").is_none());
        assert_ne!(before_tree, after_tree);
        assert_eq!(
            git(&repo, &["rev-parse", &direct_snapshot_ref(attempt, "before")])?,
            before_tree
        );
        assert_eq!(
            git(&repo, &["rev-parse", &direct_snapshot_ref(attempt, "after")])?,
            after_tree
        );

        let files_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_direct' AND task='s_direct-d1' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(
            files_ev["files"],
            json!([
                {"path": "added.txt", "kind": "add"},
                {"path": "target.txt", "kind": "update"},
            ])
        );
        let summary: String = db.query_row(
            "SELECT json_extract(event,'$.text') FROM timeline
             WHERE requirement='s_direct' AND task='s_direct-d1' AND attempt=?
               AND json_extract(event,'$.kind')='summary'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert!(summary.contains("原地更新 target.txt"));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn direct_concurrency_runs_disjoint_paths_in_parallel_and_serializes_overlapping_across_sessions()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let gate = Arc::new(MockGate::new());
    let active = Arc::new(AtomicUsize::new(0));
    let max_observed = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        let active = Arc::clone(&active);
        let max_observed = Arc::clone(&max_observed);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, cancel| {
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let key = field(&spec, "key")?.to_owned();
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_observed.fetch_max(current, Ordering::SeqCst);
            let _counter = ActiveCounterGuard(Arc::clone(&active));
            started_tx.send(key.clone())?;
            gate.wait(&key, cancel)?;
            match key.as_str() {
                "da" => {
                    fs::create_dir_all(invocation.dir.join("dir_a"))?;
                    fs::write(invocation.dir.join("dir_a/a.txt"), "from-da\n")?;
                }
                "db" => {
                    fs::create_dir_all(invocation.dir.join("dir_b"))?;
                    fs::write(invocation.dir.join("dir_b/b.txt"), "from-db\n")?;
                }
                "dh" => {
                    fs::create_dir_all(invocation.dir.join("shared"))?;
                    fs::write(invocation.dir.join("shared/root.txt"), "from-dh\n")?;
                }
                "dw_child" => {
                    fs::create_dir_all(invocation.dir.join("shared/sub"))?;
                    fs::write(invocation.dir.join("shared/sub/file.txt"), "from-child\n")?;
                }
                "dw_empty" => {
                    fs::write(invocation.dir.join("whole.txt"), "from-empty\n")?;
                }
                other => bail!("unexpected key {other}"),
            }
            Ok(format!("完成 {key}"))
        }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_par",
            &[
                ("da", TaskWorkspace::Direct, &[], &["dir_a/"]),
                ("db", TaskWorkspace::Direct, &[], &["dir_b/"]),
            ],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_hold",
            &[("dh", TaskWorkspace::Direct, &[], &["shared/"])],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_wait",
            &[
                (
                    "dw_child",
                    TaskWorkspace::Direct,
                    &[],
                    &["shared/sub/file.txt"],
                ),
                ("dw_empty", TaskWorkspace::Direct, &[], &[]),
            ],
        )?;
        Ok(())
    })?;

    let timeout = std::time::Duration::from_secs(10);

    // Part A: disjoint direct paths run in parallel and filter files attribution by spec.paths.
    schedule(&st, &root, "s_par")?;
    let mut par_started = HashSet::new();
    par_started.insert(started_rx.recv_timeout(timeout)?);
    par_started.insert(started_rx.recv_timeout(timeout)?);
    assert_eq!(par_started, HashSet::from(["da".into(), "db".into()]));
    assert_eq!(max_observed.load(Ordering::SeqCst), 2);
    gate.release("da");
    gate.release("db");
    st.drain("s_par");

    st.read(|db| {
        assert_eq!(session(db, "s_par")?["state"], "completed");
        let da_files: Value = db.query_row(
            "SELECT event->'$.files' FROM timeline
             WHERE requirement='s_par' AND task='s_par-da' AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let db_files: Value = db.query_row(
            "SELECT event->'$.files' FROM timeline
             WHERE requirement='s_par' AND task='s_par-db' AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(da_files, json!([{"path": "dir_a/a.txt", "kind": "add"}]));
        assert_eq!(db_files, json!([{"path": "dir_b/b.txt", "kind": "add"}]));
        let da_snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_par' AND task='s_par-da' AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let db_snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_par' AND task='s_par-db' AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(da_snap["paths"], json!(["dir_a"]));
        assert_eq!(db_snap["paths"], json!(["dir_b"]));
        Ok(())
    })?;

    // Part B: overlapping / empty paths across two sessions serialize with stage '等待主工作区释放'.
    max_observed.store(0, Ordering::SeqCst);
    schedule(&st, &root, "s_hold")?;
    assert_eq!(started_rx.recv_timeout(timeout)?, "dh");

    schedule(&st, &root, "s_wait")?;
    assert!(started_rx.try_recv().is_err());
    st.read(|db| {
        assert_eq!(session(db, "s_wait")?["state"], "running");
        for tid in ["s_wait-dw_child", "s_wait-dw_empty"] {
            let t = one(db, "SELECT state,stage FROM tasks WHERE id=?", [tid])?;
            assert_eq!(t["state"], "waiting", "{tid}");
            assert_eq!(t["stage"], "等待主工作区释放", "{tid}");
        }
        Ok(())
    })?;

    gate.release("dh");
    st.drain("s_hold");

    let first_waiter = started_rx.recv_timeout(timeout)?;
    assert_eq!(first_waiter, "dw_child");
    assert!(started_rx.try_recv().is_err());
    st.read(|db| {
        let second = one(
            db,
            "SELECT state,stage FROM tasks WHERE id='s_wait-dw_empty'",
            [],
        )?;
        assert_eq!(second["state"], "waiting");
        assert_eq!(second["stage"], "等待主工作区释放");
        Ok(())
    })?;

    gate.release("dw_child");
    assert_eq!(started_rx.recv_timeout(timeout)?, "dw_empty");
    gate.release("dw_empty");
    st.drain("s_wait");

    assert_eq!(max_observed.load(Ordering::SeqCst), 1);
    st.read(|db| {
        assert_eq!(session(db, "s_hold")?["state"], "completed");
        assert_eq!(session(db, "s_wait")?["state"], "completed");
        Ok(())
    })?;
    assert!(repo.join("shared/root.txt").is_file());
    assert!(repo.join("shared/sub/file.txt").is_file());
    assert!(repo.join("whole.txt").is_file());
    Ok(())
}

#[test]
fn mixed_three_mode_session_injects_board_context_and_synthesizes_only_worktree_commits()
-> Result<()> {
    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let root_path = PathBuf::from(&root);
    let prompts_seen = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let root_path = root_path.clone();
        let prompts_seen = Arc::clone(&prompts_seen);
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, invocation, _| {
            let spec: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("task spec")?)?;
            let key = field(&spec, "key")?.to_owned();
            prompts_seen
                .lock()
                .unwrap()
                .insert(key.clone(), invocation.prompt.to_owned());
            let post_handoff = |task_key: &str, body: &str, mentions: Vec<String>| -> Result<()> {
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                st_ref.write_silent(|db| {
                    board::create_post(
                        db,
                        &board::BoardPostInput {
                            requirement: "s_mix".into(),
                            rev: None,
                            author_kind: board::BoardAuthorKind::Worker,
                            author_task_id: Some(format!("s_mix-{task_key}")),
                            author_key: task_key.to_owned(),
                            author_attempt: None,
                            kind: board::BoardPostKind::Handoff,
                            body: body.to_owned(),
                            mentions,
                            reply_to: None,
                            supersedes: None,
                            pinned: false,
                        },
                        &board::BoardCircuitLimits::default(),
                    )?;
                    Ok(())
                })
            };
            match key.as_str() {
                "audit" => {
                    ensure!(invocation.dir == root_path.as_path());
                    post_handoff(
                        "audit",
                        "调研结论：需要在 feature.txt 中增加校验",
                        vec!["work".into()],
                    )?;
                    Ok("调研结论：需要在 feature.txt 中增加校验".into())
                }
                "work" => {
                    ensure!(invocation.dir != root_path.as_path());
                    fs::write(invocation.dir.join("feature.txt"), "validated\n")?;
                    post_handoff("work", "已实现 feature.txt", vec!["patch".into()])?;
                    Ok("已实现 feature.txt\n---COMMIT---\n新增特性校验文件".into())
                }
                "patch" => {
                    ensure!(invocation.dir == root_path.as_path());
                    fs::write(invocation.dir.join("local_note.txt"), "direct-only\n")?;
                    post_handoff(
                        "patch",
                        "已在主工作区补充 local_note.txt",
                        vec!["verify_ro".into()],
                    )?;
                    Ok("已在主工作区补充 local_note.txt".into())
                }
                "verify_ro" => {
                    ensure!(invocation.dir == root_path.as_path());
                    Ok("最终复核通过".into())
                }
                other => bail!("unexpected key {other}"),
            }
        }));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_mix",
            &[
                ("audit", TaskWorkspace::Readonly, &[], &[]),
                ("work", TaskWorkspace::Worktree, &["audit"], &["feature.txt"]),
                ("patch", TaskWorkspace::Direct, &["work"], &["local_note.txt"]),
                (
                    "verify_ro",
                    TaskWorkspace::Readonly,
                    &["work", "patch"],
                    &[],
                ),
            ],
        )?;
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_mix".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: board::BoardPostKind::Contract,
                body: "全局契约：feature.txt 写入 validated".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &board::BoardCircuitLimits::default(),
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_mix")?;
    st.drain("s_mix");

    let prompts = prompts_seen.lock().unwrap();
    for key in ["audit", "work", "patch", "verify_ro"] {
        assert!(prompts[key].contains("全局契约：feature.txt 写入 validated"), "{key}");
        assert!(prompts[key].contains("board_read"), "{key}");
        assert!(prompts[key].contains("board_post"), "{key}");
        assert!(prompts[key].contains("board_sleep"), "{key}");
        assert!(!prompts[key].contains("上游任务摘要"), "{key}");
        assert!(!prompts[key].contains("upstreamSummaries"), "{key}");
    }
    assert!(prompts["work"].contains("handoff | by audit"));
    assert!(prompts["work"].contains("调研结论：需要在 feature.txt 中增加校验"));
    assert!(prompts["patch"].contains("handoff | by work"));
    assert!(prompts["patch"].contains("已实现 feature.txt"));
    assert!(prompts["verify_ro"].contains("handoff | by work"));
    assert!(prompts["verify_ro"].contains("handoff | by patch"));
    assert!(prompts["verify_ro"].contains("已在主工作区补充 local_note.txt"));

    st.read(|db| {
        let sess = session(db, "s_mix")?;
        assert_eq!(sess["state"], "artifact_ready", "{}", sess["error"]);
        let cand = field(&sess, "candidate")?;
        assert!(!cand.is_empty());
        assert_eq!(
            git(&repo, &["show", &format!("{cand}:feature.txt")])?,
            "validated"
        );
        assert!(git(&repo, &["cat-file", "-e", &format!("{cand}:local_note.txt")]).is_err());

        for (key, expect_artifact) in [
            ("audit", false),
            ("work", true),
            ("patch", false),
            ("verify_ro", false),
        ] {
            let t = one(
                db,
                "SELECT state,artifact FROM tasks WHERE id=?",
                [format!("s_mix-{key}")],
            )?;
            assert_eq!(t["state"], "artifact_ready", "{key}");
            assert_eq!(t["artifact"].is_string(), expect_artifact, "{key}");
        }
        Ok(())
    })?;
    assert_eq!(
        fs::read_to_string(repo.join("local_note.txt"))?,
        "direct-only\n"
    );
    Ok(())
}

#[test]
fn non_worktree_fresh_run_rejects_reuse_paths_and_unresolved_reuse_attempt() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock = Some(Box::new(move |_, _, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok("非隔离任务执行完成".into())
        }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
        Ok(())
    })?;

    let seed_task = |sid: &str,
                     tid: &str,
                     handoff_from_pc: Option<&str>,
                     fresh_session: bool,
                     spec: &TaskSpec|
     -> Result<()> {
        st.write(&root, |db| {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,state,handoff_from_pc,skip_module_verification,skip_full_verification)
                 VALUES(?1,?2,'复用校验','main',?3,'running',?4,1,1)",
                params![sid, root, base, handoff_from_pc],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?,'user','返修')",
                [sid],
            )?;
            let src = db.last_insert_rowid();
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,fresh_session)
                 VALUES(?1,?2,?3,?4,?5,0,'waiting',?6)",
                params![
                    tid,
                    sid,
                    src,
                    spec.key,
                    serde_json::to_string(spec)?,
                    i64::from(fresh_session)
                ],
            )?;
            Ok(())
        })
    };

    let make_spec = |key: &str,
                     workspace: TaskWorkspace,
                     reuse_paths: Vec<&str>,
                     reuse_attempt: Option<&str>| TaskSpec {
        key: key.into(),
        title: format!("任务-{key}"),
        delivery: format!("交付 {key}"),
        depends_on: Vec::new(),
        paths: Vec::new(),
        reuse_paths: reuse_paths.into_iter().map(str::to_owned).collect(),
        reuse_attempt: reuse_attempt.map(str::to_owned),
        skills: Vec::new(),
        workspace,
    };

    // 1. Direct and Readonly tasks with non-empty reuse_paths fail before running agent or taking snapshots.
    for (sid, ws) in [
        ("s_direct_rp", TaskWorkspace::Direct),
        ("s_ro_rp", TaskWorkspace::Readonly),
    ] {
        let tid = format!("t_{sid}");
        seed_task(
            sid,
            &tid,
            None,
            false,
            &make_spec("k1", ws, vec!["a.txt"], Some("prev-att")),
        )?;
        schedule(&st, &root, sid)?;
        st.drain(sid);
        st.read(|db| {
            let t = one(db, "SELECT state,error FROM tasks WHERE id=?", [&tid])?;
            assert_eq!(t["state"], "failed", "{sid}");
            assert!(
                field(&t, "error")?.contains("仅隔离工作区任务支持 reusePaths"),
                "{sid}: {}",
                t["error"]
            );
            let snap_count: i64 = db.query_row(
                "SELECT count(*) FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')='direct_snapshot'",
                [sid],
                |r| r.get(0),
            )?;
            assert_eq!(snap_count, 0, "{sid}");
            Ok(())
        })?;
    }

    // 2. Direct and Readonly tasks with unresolvable reuse_attempt (and no handoff_from_pc) fail without silent fallback.
    for (sid, ws) in [
        ("s_direct_ra", TaskWorkspace::Direct),
        ("s_ro_ra", TaskWorkspace::Readonly),
    ] {
        let tid = format!("t_{sid}");
        seed_task(
            sid,
            &tid,
            None,
            false,
            &make_spec("k2", ws, vec![], Some("missing-attempt")),
        )?;
        schedule(&st, &root, sid)?;
        st.drain(sid);
        st.read(|db| {
            let t = one(db, "SELECT state,error FROM tasks WHERE id=?", [&tid])?;
            assert_eq!(t["state"], "failed", "{sid}");
            assert!(
                field(&t, "error")?.contains("原任务没有可复用的本地会话"),
                "{sid}: {}",
                t["error"]
            );
            let snap_count: i64 = db.query_row(
                "SELECT count(*) FROM timeline WHERE requirement=? AND json_extract(event,'$.kind')='direct_snapshot'",
                [sid],
                |r| r.get(0),
            )?;
            assert_eq!(snap_count, 0, "{sid}");
            Ok(())
        })?;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 3. Handed-off session allows missing local task_runs for reuse_attempt, but still rejects non-empty reuse_paths.
    seed_task(
        "s_handoff_bad_rp",
        "t_handoff_bad_rp",
        Some("pc-origin"),
        false,
        &make_spec("k3", TaskWorkspace::Direct, vec!["a.txt"], Some("remote-att")),
    )?;
    schedule(&st, &root, "s_handoff_bad_rp")?;
    st.drain("s_handoff_bad_rp");
    st.read(|db| {
        let t = one(db, "SELECT state,error FROM tasks WHERE id='t_handoff_bad_rp'", [])?;
        assert_eq!(t["state"], "failed");
        assert!(field(&t, "error")?.contains("仅隔离工作区任务支持 reusePaths"));
        Ok(())
    })?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    seed_task(
        "s_handoff_ok",
        "t_handoff_ok",
        Some("pc-origin"),
        false,
        &make_spec("k4", TaskWorkspace::Direct, vec![], Some("remote-att")),
    )?;
    schedule(&st, &root, "s_handoff_ok")?;
    st.drain("s_handoff_ok");
    st.read(|db| {
        assert_eq!(session(db, "s_handoff_ok")?["state"], "completed");
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='t_handoff_ok'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })?;
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 4. Direct task with fresh_session=1 and a valid local task_runs row for reuse_attempt still succeeds.
    seed_task(
        "s_fresh_valid",
        "t_fresh_valid",
        None,
        true,
        &make_spec("k5", TaskWorkspace::Direct, vec![], Some("local-prev")),
    )?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled,current_attempt)
             VALUES('t_old_local','s_fresh_valid','old','{}',0,'superseded',0,'local-prev')",
            [],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('local-prev','t_old_local','th-local','','[]','codex')",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_fresh_valid")?;
    st.drain("s_fresh_valid");
    st.read(|db| {
        assert_eq!(session(db, "s_fresh_valid")?["state"], "completed");
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='t_fresh_valid'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    Ok(())
}
