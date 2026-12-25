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
            fork_from: None,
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

#[tokio::test]
async fn only_codex_appends_board_posts_while_antigravity_accepts_corrections() -> Result<()> {
    use process::{TaskControlEvent, TaskInstruction};

    let tmp = tempfile::tempdir()?;
    let st = State::open(&tmp.path().join("db"))?;
    st.write_silent(|db| {
        seed_running_session(db, "root", "base", "s", &[("work", &[]), ("peer", &[])])?;
        db.execute("UPDATE tasks SET state='running',current_attempt=id", [])?;
        let mut post = coordinator_post(board::BoardPostKind::Answer, "协调员答复");
        post.mentions.push("peer".into());
        board::create_post(db, &post, &st.board_limits())?;
        Ok(())
    })?;
    let (_work, mut agy) = st.register_task("s", "s-work", "s-work");
    let (_peer, mut codex) = st.register_task("s", "s-peer", "s-peer");
    let (finish_agy, agy_done) = tokio::sync::oneshot::channel();
    let (finish_codex, codex_done) = tokio::sync::oneshot::channel();
    let watch = async |provider: &str, task: &str, key: &str, done| {
        let mut slot = ActiveWorkerSlot {
            state: st.clone(),
            slot: None,
        };
        watch_task_signals(
            &st,
            "root",
            "s",
            task,
            key,
            provider,
            task,
            tmp.path(),
            0,
            &mut slot,
            st.events.subscribe(),
            done,
        )
        .await
    };
    let drive = async {
        st.notify("board_mention:s-work:1");
        // Codex's first sweep is a barrier for the earlier Antigravity watcher.
        let Some(TaskInstruction::AppendBoard { prompt }) = codex.recv().await else {
            panic!("expected Codex board delivery");
        };
        assert!(prompt.contains("协调员答复"));
        codex.report(TaskControlEvent::Appended);
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
                 VALUES('s','user','用户修正','s-work','queuedForNextRun','{}')",
                [],
            )?;
            Ok(())
        })?;
        st.notify("intervention:s-work:1");
        let instruction = agy.recv().await;
        assert!(
            matches!(instruction, Some(TaskInstruction::Append { prompt, .. }) if prompt.contains("用户修正"))
        );
        agy.report(TaskControlEvent::Appended);
        drop((finish_agy, finish_codex));
        Ok::<_, anyhow::Error>(())
    };
    let (agy_end, codex_end, driven) =
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                biased;
                watch("antigravity", "s-work", "work", agy_done),
                watch("codex", "s-peer", "peer", codex_done),
                drive
            )
        })
        .await?;
    driven?;
    assert!(agy_end?.is_none() && codex_end?.is_none());
    st.read(|db| {
        assert!(board::pending_important(db, "s", "s-work")?);
        assert!(!board::pending_important(db, "s", "s-peer")?);
        assert_eq!(
            corrections::for_task(db, "s", "s-work")?[0]["deliveryStatus"],
            "agentReceived"
        );
        Ok(())
    })
}

#[test]
fn antigravity_resumes_once_for_board_backlog_and_mid_turn_answer() -> Result<()> {
    use board::BoardPostKind::{Answer, Notice, Request, Status};
    use process::AgentSession;

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let state = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let shared = state.clone();
    Arc::get_mut(&mut st).unwrap().agent.mock_session =
        Some(Box::new(move |config, inv, mode, board_mcp, _, _, emit| {
            ensure!(config.cli == process::Cli::Antigravity && board_mcp.is_some());
            let st = shared.get().unwrap().upgrade().unwrap();
            let unread =
                st.read(|db| Ok(board::worker_board_context(db, "s", "s-work")?.unread_mentions))?;
            let post = match mode {
                AgentSession::New => {
                    ensure!(unread.len() == 2);
                    ensure!(inv.prompt.contains("首批要求") && !inv.prompt.contains("积压通知"));
                    emit(json!({"kind":"thread","thread":"agy-thread"}));
                    coordinator_post(Answer, "执行中答复")
                }
                AgentSession::Resume {
                    thread: "agy-thread",
                    ..
                } => {
                    ensure!(unread.len() == 2 && unread[1].body == "执行中答复");
                    ensure!(!inv.prompt.contains("首批要求"));
                    ensure!(inv.prompt.contains("积压通知") && inv.prompt.contains("执行中答复"));
                    coordinator_post(Status, "普通进度")
                }
                _ => bail!("unexpected session"),
            };
            emit(json!({"kind":"turn_received"}));
            st.write_silent(|db| board::create_post(db, &post, &st.board_limits()))?;
            Ok("本轮完成".into())
        }));
    state.set(Arc::downgrade(&st)).unwrap();
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s",
            &[("work", TaskWorkspace::Readonly, &[], &[])],
        )?;
        db.execute(
            "UPDATE sessions SET worker_config=json_set(worker_config,'$.provider','antigravity')",
            [],
        )?;
        for (kind, label) in [(Request, "首批要求"), (Notice, "积压通知")] {
            let post = coordinator_post(kind, &label.repeat(400));
            board::create_post(db, &post, &st.board_limits())?;
        }
        Ok(())
    })?;
    schedule(&st, &root, "s")?;
    assert!(st.drain_timeout("s", std::time::Duration::from_secs(20)));
    st.read(|db| {
        let task = one(db, "SELECT state,error FROM tasks WHERE id='s-work'", [])?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        assert_eq!(
            rows(db, "SELECT attempt FROM task_runs WHERE task='s-work'", [])?.len(),
            2
        );
        let ctx = board::worker_board_context(db, "s", "s-work")?;
        assert_eq!(ctx.cursor.unwrap().last_read_post_id, 0);
        assert_eq!(ctx.unread_mentions.len(), 1);
        assert_eq!(ctx.unread_mentions[0].body, "普通进度");
        Ok(())
    })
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
            &coordinator_post(board::BoardPostKind::Decision, "收尾期间新裁决"),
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
            Ok(db.query_row(
                "SELECT event FROM timeline WHERE task='s-work' AND attempt=? AND event->>'$.kind'=? ORDER BY id DESC LIMIT 1",
                params![attempt, kind],
                |r| r.get(0),
            )?)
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
        fork_from: None,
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

#[tokio::test]
async fn state_rebind_task_control_replaces_channel_for_active_attempt_and_rejects_stale_or_cancelled()
-> Result<()> {
    use process::{TaskControlEvent::*, TaskInstruction};

    let tmp = tempfile::tempdir()?;
    let st = State::open(&tmp.path().join("db"))?;
    let (_job, old_control) = st.register_task("s_rebind", "t1", "att-1");
    drop(old_control);
    assert!(
        st.notify_task(
            "s_rebind",
            "t1",
            "att-1",
            TaskInstruction::AppendBoard {
                prompt: "stale".into()
            }
        )
        .is_none()
    );
    assert!(st.rebind_task_control("s_rebind", "t1", "att-other").is_none());

    let mut rebound = st
        .rebind_task_control("s_rebind", "t1", "att-1")
        .context("expected rebound TaskControl for active attempt")?;
    let mut receipt = st
        .notify_task(
            "s_rebind",
            "t1",
            "att-1",
            TaskInstruction::AppendBoard {
                prompt: "live after compact".into(),
            },
        )
        .context("expected notify_task to route to rebound control")?;
    assert_eq!(
        rebound.recv().await,
        Some(TaskInstruction::AppendBoard {
            prompt: "live after compact".into()
        })
    );
    rebound.report(Appended);
    assert_eq!(receipt.recv().await, Some(Appended));

    st.cancel("s_rebind", Some("att-1"));
    assert!(st.rebind_task_control("s_rebind", "t1", "att-1").is_none());
    Ok(())
}

#[test]
fn proactive_75_percent_resume_runs_hot_extract_reloads_full_inputs_and_replaces_task_runs()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    assert!(coordinator::is_context_overflow_error(&anyhow::anyhow!(
        "context_length_exceeded"
    )));
    assert!(coordinator::is_context_overflow_error(
        &anyhow::anyhow!("模型上下文超限").context(process::TaskRunError::NotStarted)
    ));
    assert!(!coordinator::is_context_overflow_error(&anyhow::anyhow!(
        "network timeout"
    )));

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let prev_attempt = "att-prev-75";
    let wt_dir = worktree_dir(&st, Path::new(&root), "work", "task", prev_attempt);
    fs::create_dir_all(wt_dir.parent().expect("wt parent"))?;
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            wt_dir.to_str().context("wt path")?,
            &base,
        ],
    )?;
    fs::write(wt_dir.join("step1.txt"), "phase-1\n")?;
    git(&wt_dir, &["add", "step1.txt"])?;
    git(
        &wt_dir,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "step1 commit",
        ],
    )?;
    let sha1 = git(&wt_dir, &["rev-parse", "HEAD"])?;

    let call_idx = Arc::new(AtomicUsize::new(0));
    let m2_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    {
        let call_idx = Arc::clone(&call_idx);
        let m2_slot = Arc::clone(&m2_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, board_mcp, control, _, emit| {
                let round = call_idx.fetch_add(1, Ordering::SeqCst);
                if round == 0 {
                    ensure!(
                        matches!(session, process::AgentSession::Resume { thread, .. } if thread == "th-old-75"),
                        "expected hot extraction on resumed thread th-old-75"
                    );
                    ensure!(board_mcp.is_none(), "hot extraction must not attach board MCP");
                    ensure!(control.is_none(), "hot extraction must not take TaskControl");
                    let schema_str = inv
                        .schema
                        .context("hot extraction must pass structured JSON schema")?;
                    let schema_doc: Value = serde_json::from_str(schema_str)?;
                    ensure!(schema_doc["properties"].get("remaining").is_some());
                    ensure!(inv.prompt.contains("不要调用任何工具"));
                    Ok(json!({
                        "summary": "已完成 step1 核心实现",
                        "completed": ["已提交 step1.txt"],
                        "keyFindings": ["保留日志前缀约束"],
                        "pitfalls": ["避免重复修改 step1"],
                        "remaining": ["新增 step2.txt 并回报修正"]
                    })
                    .to_string())
                } else {
                    ensure!(round == 1, "unexpected extra call {round}");
                    ensure!(
                        matches!(session, process::AgentSession::New),
                        "expected fresh AgentSession::New after 75% rollover"
                    );
                    ensure!(board_mcp.is_some(), "fresh worker turn must attach board MCP");
                    ensure!(control.is_some(), "fresh worker turn must keep TaskControl");
                    ensure!(inv.prompt.contains("已完成 step1 核心实现"));
                    ensure!(inv.prompt.contains("step1.txt"));
                    ensure!(inv.prompt.contains("context_search"));
                    ensure!(inv.prompt.contains("context_read"));
                    ensure!(inv.prompt.contains("共享契约：保持错误码兼容"));

                    let source_line = inv
                        .prompt
                        .lines()
                        .rev()
                        .nth(1)
                        .and_then(|line| line.strip_prefix("派工来源 "))
                        .context("missing worker source line")?;
                    let source: Value = serde_json::from_str(source_line)?;
                    let prior = source["priorTaskInputs"]
                        .as_array()
                        .context("expected priorTaskInputs reloaded via received_task_inputs(..., false)")?;
                    ensure!(
                        prior
                            .iter()
                            .any(|item| item["content"] == "前序普通要求：保留日志前缀"),
                        "missing ordinary prior input in {prior:?}"
                    );
                    let m2_id = *m2_slot.get().expect("m2 id seeded");
                    ensure!(source["correctionIds"] == json!([m2_id]));
                    ensure!(source["verificationRepair"]["reason"] == "修复边界校验");

                    emit(json!({"kind": "turn_received"}));
                    emit(json!({"kind": "thread", "thread": "th-new-75"}));
                    emit(json!({"kind": "usage", "input": 3200, "cached": 400, "output": 600}));
                    emit(json!({"kind": "context_usage", "used": 4200, "size": 100000}));
                    fs::write(inv.dir.join("step2.txt"), "phase-2\n")?;
                    Ok(format!(
                        "完成交接续作\n---CORRECTIONS---\n[{{\"id\":{m2_id},\"status\":\"applied\",\"summary\":\"已按要求补充错误处理\"}}]\n---COMMIT---\n补充错误处理并完成交接"
                    ))
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let m2_id = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_hot",
            &[("work", TaskWorkspace::Worktree, &[], &["step1.txt", "step2.txt"])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt=?1, artifact=?2, dir=?3 WHERE id='s_hot-work'",
            params![prev_attempt, sha1, wt_dir.to_str()],
        )?;
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base,task,artifact)
             VALUES(?1,'s_hot',?2,?3,'s_hot-work',?4)",
            params![prev_attempt, wt_dir.to_str(), base, sha1],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,usage,provider)
             VALUES(?1,'s_hot-work','th-old-75','','[]',?2,?3,'codex')",
            params![
                prev_attempt,
                sha1,
                json!({"kind":"usage","input":70000,"cached":10000,"output":5000}).to_string()
            ],
        )?;
        log(
            db,
            "s_hot",
            Some("s_hot-work"),
            Some(prev_attempt),
            &json!({"kind": "context_usage", "used": 78_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_hot",
            Some("s_hot-work"),
            None,
            &json!({"kind": "verification_repair", "rev": 0, "candidate": base, "reason": "修复边界校验"}),
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,delivery_attempt)
             VALUES('s_hot','user','前序普通要求：保留日志前缀','s_hot-work','agentReceived',?1)",
            [prev_attempt],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
             VALUES('s_hot','user','本轮修正：补充错误处理','s_hot-work','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
            [],
        )?;
        let m2_id = db.last_insert_rowid();
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_hot".into(),
                rev: Some(0),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Contract,
                body: "共享契约：保持错误码兼容".into(),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &st.board_limits(),
        )?;
        Ok(m2_id)
    })?;
    let _ = m2_slot.set(m2_id);

    schedule(&st, &root, "s_hot")?;
    assert!(st.drain_timeout("s_hot", std::time::Duration::from_secs(20)));
    assert_eq!(call_idx.load(Ordering::SeqCst), 2);

    st.read(|db| {
        let task = one(db, "SELECT * FROM tasks WHERE id='s_hot-work'", [])?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let new_attempt = field(&task, "current_attempt")?;
        assert_ne!(new_attempt, prev_attempt);
        let final_sha = field(&task, "artifact")?;
        git(&repo, &["cat-file", "-e", &format!("{final_sha}:step1.txt")])?;
        git(&repo, &["cat-file", "-e", &format!("{final_sha}:step2.txt")])?;

        let run = one(
            db,
            "SELECT thread, expected_head FROM task_runs WHERE attempt=?",
            [new_attempt],
        )?;
        assert_eq!(run["thread"], "th-new-75");
        assert_eq!(run["expected_head"], final_sha);

        let rollover: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_hot' AND task='s_hot-work' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [new_attempt],
            |r| r.get(0),
        )?;
        assert_eq!(rollover["trigger"], "proactive");
        assert_eq!(rollover["source"], "hot_extract");
        assert_eq!(rollover["previousThread"], "th-old-75");

        let usage_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_hot' AND task='s_hot-work' AND attempt=?
               AND json_extract(event,'$.kind')='usage'
             ORDER BY id DESC LIMIT 1",
            [new_attempt],
            |r| r.get(0),
        )?;
        assert_eq!(usage_ev["input"], 3200);
        assert_eq!(usage_ev["cached"], 400);
        assert_eq!(usage_ev["output"], 600);

        let next_prev = load_previous_run(db, "s_hot", new_attempt)?
            .context("expected load_previous_run for rolled-over attempt")?;
        assert_eq!(next_prev["thread"], "th-new-75");
        assert_eq!(next_prev["last_context_usage"]["used"], 4200);
        assert_eq!(next_prev["already_resumed"], 0);

        let m2 = one(
            db,
            "SELECT correction AS 'correction:json' FROM messages WHERE id=?",
            [m2_id],
        )?;
        assert_eq!(m2["correction"]["result"]["status"], "applied");
        Ok(())
    })
}

#[test]
fn proactive_above_92_percent_and_fork_and_hot_extract_failure_use_deterministic_rollover()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;

    // Commit a parent artifact for Fork sub-case.
    fs::write(repo.join("fork_base.txt"), "parent-work\n")?;
    git(&repo, &["add", "fork_base.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "parent fork commit",
        ],
    )?;
    let parent_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["reset", "--hard", &base])?;

    let ro_calls = Arc::new(AtomicUsize::new(0));
    let fork_calls = Arc::new(AtomicUsize::new(0));
    let direct_calls = Arc::new(AtomicUsize::new(0));
    {
        let ro_calls = Arc::clone(&ro_calls);
        let fork_calls = Arc::clone(&fork_calls);
        let direct_calls = Arc::clone(&direct_calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                // Hot extract turns pass a schema and have no task spec line at the bottom.
                if inv.schema.is_some() {
                    direct_calls.fetch_add(1, Ordering::SeqCst);
                    ensure!(
                        matches!(session, process::AgentSession::Resume { thread, .. } if thread == "th-direct-80"),
                        "only direct 80% sub-case should attempt hot extract"
                    );
                    bail!("simulated hot extract timeout");
                }
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                match field(&spec, "key")? {
                    "ro92" => {
                        ro_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.prompt.contains("前序只读结论：瓶颈在索引扫描"));
                        ensure!(inv.prompt.contains("context_search"));
                        ensure!(inv.prompt.contains("context_read"));
                        emit(json!({"kind": "thread", "thread": "th-ro-new"}));
                        Ok("确定性重开只读任务完成".into())
                    }
                    "fork80" => {
                        fork_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.prompt.contains("fork_base.txt"));
                        ensure!(inv.prompt.contains("父任务已完成核心协议"));
                        emit(json!({"kind": "thread", "thread": "th-fork-new"}));
                        fs::write(inv.dir.join("fork_child.txt"), "child-work\n")?;
                        Ok("完成派生续作\n---COMMIT---\n补充派生任务改动".into())
                    }
                    "direct80" => {
                        direct_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.prompt.contains("直改前序摘要"));
                        ensure!(inv.prompt.contains("direct_a.txt"));
                        emit(json!({"kind": "thread", "thread": "th-direct-new"}));
                        fs::write(inv.dir.join("direct_b.txt"), "b\n")?;
                        Ok("直改降级续作完成".into())
                    }
                    other => bail!("unexpected task key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        // Sub-case A: >= 92% on Readonly Resume skips hot extract completely.
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_ro92",
            &[("ro92", TaskWorkspace::Readonly, &[], &[])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt='att-ro92', dir=?1 WHERE id='s_ro92-ro92'",
            [&root],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-ro92','s_ro92-ro92','th-ro-92','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_ro92",
            Some("s_ro92-ro92"),
            Some("att-ro92"),
            &json!({"kind": "context_usage", "used": 93_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_ro92",
            Some("s_ro92-ro92"),
            Some("att-ro92"),
            &json!({"kind": "summary", "text": "前序只读结论：瓶颈在索引扫描"}),
        )?;

        // Sub-case B: Fork at 80% skips hot extract to avoid polluting parent thread.
        seed_workspace_session(db, &root, &base, "s_fork", &[])?;
        let fork_src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fork' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = json!({
            "key": "old_fork",
            "title": "旧任务",
            "delivery": "旧交付",
            "dependsOn": [],
            "paths": ["fork_base.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "worktree"
        });
        let new_spec = json!({
            "key": "fork80",
            "title": "派生返修",
            "delivery": "基于父产物续作",
            "dependsOn": [],
            "paths": ["fork_child.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-fork-src",
            "workspace": "worktree"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,artifact)
             VALUES('s_fork-old','s_fork',?1,'old_fork',?2,0,'superseded',0,'att-fork-src',?3)",
            params![fork_src_msg, old_spec.to_string(), parent_sha],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_fork-fork80','s_fork',?1,'fork80',?2,1,'waiting',1)",
            params![fork_src_msg, new_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider)
             VALUES('att-fork-src','s_fork-old','th-parent-80','','[]',?1,'codex'),
                   ('att-fork-later','s_fork-old','th-parent-80','','[]',?1,'codex')",
            [&parent_sha],
        )?;
        log(
            db,
            "s_fork",
            Some("s_fork-old"),
            Some("att-fork-src"),
            &json!({"kind": "turn_status", "thread": "th-parent-80", "status": "completed", "turnId": "turn-1"}),
        )?;
        log(
            db,
            "s_fork",
            Some("s_fork-old"),
            Some("att-fork-src"),
            &json!({"kind": "context_usage", "used": 80_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_fork",
            Some("s_fork-old"),
            Some("att-fork-src"),
            &json!({"kind": "summary", "text": "父任务已完成核心协议"}),
        )?;

        // Sub-case C: Direct Resume at 80% attempts hot extract, fails, and degrades deterministically.
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_direct80",
            &[("direct80", TaskWorkspace::Direct, &[], &["direct_a.txt", "direct_b.txt"])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt='att-dir80', dir=?1 WHERE id='s_direct80-direct80'",
            [&root],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-dir80','s_direct80-direct80','th-direct-80','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_direct80",
            Some("s_direct80-direct80"),
            Some("att-dir80"),
            &json!({"kind": "context_usage", "used": 80_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_direct80",
            Some("s_direct80-direct80"),
            Some("att-dir80"),
            &json!({"kind": "summary", "text": "直改前序摘要"}),
        )?;
        log(
            db,
            "s_direct80",
            Some("s_direct80-direct80"),
            Some("att-dir80"),
            &json!({"kind": "files", "files": [{"path": "direct_a.txt", "kind": "add"}]}),
        )?;
        Ok(())
    })?;

    for sid in ["s_ro92", "s_fork", "s_direct80"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(ro_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fork_calls.load(Ordering::SeqCst), 1);
    assert_eq!(direct_calls.load(Ordering::SeqCst), 2);

    st.read(|db| {
        for (sid, tid, expected_reason) in [
            ("s_ro92", "s_ro92-ro92", "above_hot_ceiling"),
            ("s_fork", "s_fork-fork80", "fork_threshold"),
            ("s_direct80", "s_direct80-direct80", "proactive_threshold_fallback"),
        ] {
            let task = one(db, "SELECT state, current_attempt FROM tasks WHERE id=?", [tid])?;
            assert_eq!(task["state"], "artifact_ready", "{sid}");
            let att = field(&task, "current_attempt")?;
            let ev: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement=?1 AND task=?2 AND attempt=?3
                   AND json_extract(event,'$.kind')='worker_context_rollover'
                 ORDER BY id DESC LIMIT 1",
                params![sid, tid, att],
                |r| r.get(0),
            )?;
            assert_eq!(ev["trigger"], "proactive", "{sid}");
            assert_eq!(ev["source"], "deterministic", "{sid}");
            assert_eq!(ev["reason"], expected_reason, "{sid}");
        }
        Ok(())
    })
}

#[test]
fn runtime_compact_recovery_preserves_worktree_diff_board_and_live_correction_via_rebound_control()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, _base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("tracked.txt"), "orig\n")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "seed tracked",
        ],
    )?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let m1_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let m2_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let m1_slot = Arc::clone(&m1_slot);
        let m2_slot = Arc::clone(&m2_slot);
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, mut control, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                let rt = tokio::runtime::Handle::current();
                let ctrl = control.as_mut().context("missing TaskControl")?;
                if round == 0 {
                    emit(json!({"kind": "turn_received"}));
                    emit(json!({"kind": "thread", "thread": "th-overflow-0"}));
                    emit(json!({"kind": "usage", "input": 90_000, "cached": 0, "output": 1_000}));
                    emit(json!({"kind": "context_usage", "used": 99_000, "size": 100_000}));
                    emit(json!({"kind": "commentary", "text": "已修改 part1.txt 与 tracked.txt"}));
                    fs::write(inv.dir.join("part1.txt"), "from-round-0\n")?;
                    fs::write(inv.dir.join("tracked.txt"), "edited-in-round-0\n")?;

                    let p2 = st_ref.write_silent(|db| {
                        board::create_post(
                            db,
                            &board::BoardPostInput {
                                requirement: "s_cmp".into(),
                                rev: Some(0),
                                author_kind: board::BoardAuthorKind::Coordinator,
                                author_task_id: None,
                                author_key: "coordinator".into(),
                                author_attempt: None,
                                kind: board::BoardPostKind::Request,
                                body: "首轮实时提及：保留关键注释".into(),
                                mentions: vec!["work".into()],
                                reply_to: None,
                                supersedes: None,
                                pinned: false,
                            },
                            &st_ref.board_limits(),
                        )
                    })?;
                    st_ref.notify(&format!("board_mention:s_cmp-work:{}", p2.id));
                    let instr = rt
                        .block_on(tokio::time::timeout(
                            std::time::Duration::from_secs(10),
                            ctrl.recv(),
                        ))?
                        .context("expected live board mention in round 0")?;
                    match instr {
                        process::TaskInstruction::AppendBoard { prompt } => {
                            ensure!(prompt.contains("首轮实时提及：保留关键注释"));
                            ctrl.report(process::TaskControlEvent::Appended);
                        }
                        other => bail!("unexpected instruction in round 0: {other:?}"),
                    }
                    // Post #3 remains unread when round 0 hits context overflow.
                    st_ref.write_silent(|db| {
                        board::create_post(
                            db,
                            &board::BoardPostInput {
                                requirement: "s_cmp".into(),
                                rev: Some(0),
                                author_kind: board::BoardAuthorKind::Coordinator,
                                author_task_id: None,
                                author_key: "coordinator".into(),
                                author_attempt: None,
                                kind: board::BoardPostKind::Request,
                                body: "超限后新帖：补充收尾文件".into(),
                                mentions: vec!["work".into()],
                                reply_to: None,
                                supersedes: None,
                                pinned: false,
                            },
                            &st_ref.board_limits(),
                        )?;
                        Ok(())
                    })?;
                    bail!("context_length_exceeded: maximum context length reached");
                }

                ensure!(round == 1, "unexpected round {round}");
                ensure!(matches!(session, process::AgentSession::New));
                ensure!(inv.prompt.contains("part1.txt"));
                ensure!(inv.prompt.contains("tracked.txt"));
                ensure!(inv.prompt.contains("已修改 part1.txt 与 tracked.txt"));
                ensure!(inv.prompt.contains("首轮实时提及：保留关键注释"));
                ensure!(inv.prompt.contains("超限后新帖：补充收尾文件"));
                ensure!(inv.prompt.contains("context_search"));
                ensure!(inv.prompt.contains("context_read"));

                let source_line = inv
                    .prompt
                    .lines()
                    .rev()
                    .nth(1)
                    .and_then(|line| line.strip_prefix("派工来源 "))
                    .context("missing source line")?;
                let source: Value = serde_json::from_str(source_line)?;
                let m1_id = *m1_slot.get().expect("m1 id");
                ensure!(source["correctionIds"] == json!([m1_id]));

                // Deliver a live correction after Recovery::Compact via rebound TaskControl.
                let m2_id = st_ref.write_silent(|db| -> Result<i64> {
                    db.execute(
                        "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
                         VALUES('s_cmp','user','恢复后实时修正 M2','s_cmp-work','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
                        [],
                    )?;
                    Ok(db.last_insert_rowid())
                })?;
                let _ = m2_slot.set(m2_id);
                st_ref.notify(&format!("intervention:s_cmp-work:{m2_id}"));
                let live = rt
                    .block_on(tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        ctrl.recv(),
                    ))?
                    .context("expected live correction via rebound TaskControl")?;
                match live {
                    process::TaskInstruction::Append { prompt, .. } => {
                        ensure!(prompt.contains("恢复后实时修正 M2"));
                        ctrl.report(process::TaskControlEvent::Appended);
                    }
                    other => bail!("unexpected instruction in round 1: {other:?}"),
                }

                emit(json!({"kind": "turn_received"}));
                emit(json!({"kind": "thread", "thread": "th-recovered-1"}));
                emit(json!({"kind": "usage", "input": 4_000, "cached": 200, "output": 500}));
                emit(json!({"kind": "context_usage", "used": 4_700, "size": 100_000}));
                fs::write(inv.dir.join("part2.txt"), "from-round-1\n")?;
                Ok(format!(
                    "超限恢复完成\n---CORRECTIONS---\n[{{\"id\":{m1_id},\"status\":\"applied\",\"summary\":\"已落实M1\"}},{{\"id\":{m2_id},\"status\":\"applied\",\"summary\":\"已落实M2\"}}]\n---COMMIT---\n完成上下文超限恢复后的全部改动"
                ))
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    let m1_id = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_cmp",
            &[("work", TaskWorkspace::Worktree, &[], &["tracked.txt", "part1.txt", "part2.txt"])],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
             VALUES('s_cmp','user','初始修正 M1','s_cmp-work','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
            [],
        )?;
        Ok(db.last_insert_rowid())
    })?;
    let _ = m1_slot.set(m1_id);

    schedule(&st, &root, "s_cmp")?;
    assert!(st.drain_timeout("s_cmp", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let m2_id = *m2_slot.get().context("m2 was not created")?;
    st.read(|db| {
        let task = one(db, "SELECT * FROM tasks WHERE id='s_cmp-work'", [])?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let attempt = field(&task, "current_attempt")?;
        let sha = field(&task, "artifact")?;
        assert_eq!(
            git(&repo, &["show", &format!("{sha}:tracked.txt")])?,
            "edited-in-round-0"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{sha}:part1.txt")])?,
            "from-round-0"
        );
        assert_eq!(
            git(&repo, &["show", &format!("{sha}:part2.txt")])?,
            "from-round-1"
        );

        let run = one(
            db,
            "SELECT thread, expected_head FROM task_runs WHERE attempt=?",
            [attempt],
        )?;
        assert_eq!(run["thread"], "th-recovered-1");
        assert_eq!(run["expected_head"], sha);

        let rollover: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_cmp' AND task='s_cmp-work' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(rollover["trigger"], "compact_recovery");
        assert_eq!(rollover["source"], "deterministic");
        assert_eq!(rollover["recoveryCount"], 1);
        assert_eq!(rollover["previousThread"], "th-overflow-0");

        let usages = rows(
            db,
            "SELECT event AS 'event:json' FROM timeline
             WHERE requirement='s_cmp' AND task='s_cmp-work' AND attempt=?
               AND json_extract(event,'$.kind')='usage'
             ORDER BY id ASC",
            [attempt],
        )?;
        assert_eq!(usages.len(), 2);
        assert_eq!(usages[0]["event"]["input"], 90_000);
        assert_eq!(usages[1]["event"]["input"], 4_000);
        assert_eq!(usages[1]["event"]["cached"], 200);
        assert_eq!(usages[1]["event"]["output"], 500);

        let next_prev = load_previous_run(db, "s_cmp", attempt)?.context("previous run")?;
        assert_eq!(next_prev["thread"], "th-recovered-1");
        assert_eq!(next_prev["last_context_usage"]["used"], 4_700);

        for mid in [m1_id, m2_id] {
            let msg = one(
                db,
                "SELECT correction AS 'correction:json' FROM messages WHERE id=?",
                [mid],
            )?;
            assert_eq!(msg["correction"]["result"]["status"], "applied", "msg {mid}");
        }
        Ok(())
    })
}

#[test]
fn runtime_compact_recovery_direct_mode_preserves_direct_baseline_diff() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session =
            Some(Box::new(move |_, inv, session, _, _, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                if round == 0 {
                    emit(json!({"kind": "thread", "thread": "th-dir-0"}));
                    fs::write(inv.dir.join("direct_part1.txt"), "p1\n")?;
                    bail!("ContextWindowExceeded");
                }
                ensure!(round == 1);
                ensure!(matches!(session, process::AgentSession::New));
                ensure!(inv.prompt.contains("direct_part1.txt"));
                emit(json!({"kind": "thread", "thread": "th-dir-1"}));
                fs::write(inv.dir.join("direct_part2.txt"), "p2\n")?;
                Ok("直改超限恢复完成".into())
            }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_dir_cmp",
            &[(
                "dwork",
                TaskWorkspace::Direct,
                &[],
                &["direct_part1.txt", "direct_part2.txt"],
            )],
        )
    })?;

    schedule(&st, &root, "s_dir_cmp")?;
    assert!(st.drain_timeout("s_dir_cmp", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_cmp-dwork'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        let attempt = field(&task, "current_attempt")?;
        let files_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_cmp' AND task='s_dir_cmp-dwork' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(
            files_ev["files"],
            json!([
                {"path": "direct_part1.txt", "kind": "add"},
                {"path": "direct_part2.txt", "kind": "add"},
            ])
        );
        let thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(thread, "th-dir-1");
        Ok(())
    })
}

#[test]
fn runtime_compact_recovery_caps_at_max_retries_and_rejects_codex_thread_reuse() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Part A: Retry cap prevents infinite Recovery::Compact loop.
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session =
            Some(Box::new(move |_, _, _, _, _, _, emit| {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                emit(json!({"kind": "thread", "thread": format!("th-cap-{n}")}));
                bail!("context_length_exceeded attempt {n}");
            }));
    }
    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_cap",
            &[("ro_cap", TaskWorkspace::Readonly, &[], &[])],
        )
    })?;
    schedule(&st, &root, "s_cap")?;
    assert!(st.drain_timeout("s_cap", std::time::Duration::from_secs(20)));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1 + MAX_WORKER_COMPACT_RECOVERIES
    );
    st.read(|db| {
        let task = one(
            db,
            "SELECT state, error, current_attempt FROM tasks WHERE id='s_cap-ro_cap'",
            [],
        )?;
        assert_eq!(task["state"], "failed");
        assert!(field(&task, "error")?.contains("context_length_exceeded"));
        let attempt = field(&task, "current_attempt")?;
        let rollovers = rows(
            db,
            "SELECT event AS 'event:json' FROM timeline
             WHERE requirement='s_cap' AND task='s_cap-ro_cap' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id ASC",
            [attempt],
        )?;
        assert_eq!(rollovers.len(), MAX_WORKER_COMPACT_RECOVERIES);
        assert_eq!(rollovers[0]["event"]["recoveryCount"], 1);
        assert_eq!(rollovers[1]["event"]["recoveryCount"], 2);
        Ok(())
    })?;

    // Part B: Codex thread uniqueness rejects reusing an abandoned thread after compact rollover.
    let (_tmp2, _repo2, root2, base2, mut st2) = init_worker_test_repo()?;
    let dup_calls = Arc::new(AtomicUsize::new(0));
    {
        let dup_calls = Arc::clone(&dup_calls);
        Arc::get_mut(&mut st2).unwrap().agent.mock_session =
            Some(Box::new(move |_, _, _, _, _, _, emit| {
                let n = dup_calls.fetch_add(1, Ordering::SeqCst);
                emit(json!({"kind": "thread", "thread": "th-dup-codex"}));
                if n == 0 {
                    bail!("context_length_exceeded");
                }
                Ok("不应接受重复线程".into())
            }));
    }
    refresh_meta(&st2, &root2)?;
    st2.write(&root2, |db| {
        seed_workspace_session(
            db,
            &root2,
            &base2,
            "s_dup",
            &[("ro_dup", TaskWorkspace::Readonly, &[], &[])],
        )
    })?;
    schedule(&st2, &root2, "s_dup")?;
    assert!(st2.drain_timeout("s_dup", std::time::Duration::from_secs(20)));
    assert_eq!(dup_calls.load(Ordering::SeqCst), 2);
    st2.read(|db| {
        let task = one(
            db,
            "SELECT state, error FROM tasks WHERE id='s_dup-ro_dup'",
            [],
        )?;
        assert_eq!(task["state"], "failed");
        assert!(
            field(&task, "error")?.contains("Codex 返回了已被使用的会话标识"),
            "{}",
            task["error"]
        );
        Ok(())
    })
}

#[test]
fn proactive_cross_task_direct_rollover_and_in_flight_correction_window_deliver_cleanly()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let m_hot_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let xdir_calls = Arc::new(AtomicUsize::new(0));
    let hotcorr_calls = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let m_hot_slot = Arc::clone(&m_hot_slot);
        let xdir_calls = Arc::clone(&xdir_calls);
        let hotcorr_calls = Arc::clone(&hotcorr_calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, mut control, _, emit| {
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                if inv.schema.is_some() {
                    hotcorr_calls.fetch_add(1, Ordering::SeqCst);
                    ensure!(
                        matches!(session, process::AgentSession::Resume { thread, .. } if thread == "th-hotcorr-old"),
                        "expected hot extraction on th-hotcorr-old"
                    );
                    let mid = st_ref.write_silent(|db| -> Result<i64> {
                        db.execute(
                            "INSERT INTO messages(requirement,role,content,target_task_id,delivery_status,correction)
                             VALUES('s_hotcorr','user','热提取窗口期到达的修正','s_hotcorr-ro','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
                            [],
                        )?;
                        Ok(db.last_insert_rowid())
                    })?;
                    let _ = m_hot_slot.set(mid);
                    st_ref.notify(&format!("intervention:s_hotcorr-ro:{mid}"));
                    return Ok(json!({
                        "summary": "已定位核心模块",
                        "completed": ["排查入口逻辑"],
                        "keyFindings": ["需兼容旧字段"],
                        "pitfalls": [],
                        "remaining": ["完成最终复核"]
                    })
                    .to_string());
                }
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                match field(&spec, "key")? {
                    "xdir_new" => {
                        xdir_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(
                            inv.prompt.contains("旧直改任务前序摘要"),
                            "missing cross-task previous summary in prompt"
                        );
                        ensure!(
                            inv.prompt.contains("legacy_direct.txt"),
                            "missing cross-task previous files fallback in prompt"
                        );
                        emit(json!({"kind": "thread", "thread": "th-xdir-new"}));
                        Ok("跨任务直改续作完成".into())
                    }
                    "ro" => {
                        hotcorr_calls.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.prompt.contains("已定位核心模块"));
                        let rt = tokio::runtime::Handle::current();
                        let ctrl = control.as_mut().context("missing TaskControl")?;
                        let instr = rt
                            .block_on(tokio::time::timeout(
                                std::time::Duration::from_secs(10),
                                ctrl.recv(),
                            ))?
                            .context("expected in-flight correction from hot-extract window")?;
                        match instr {
                            process::TaskInstruction::Append { prompt, .. } => {
                                ensure!(prompt.contains("热提取窗口期到达的修正"));
                                ctrl.report(process::TaskControlEvent::Appended);
                            }
                            other => bail!("unexpected instruction: {other:?}"),
                        }
                        let mid = *m_hot_slot.get().expect("m_hot id seeded");
                        emit(json!({"kind": "thread", "thread": "th-hotcorr-new"}));
                        Ok(format!(
                            "已完成窗口期修正\n---CORRECTIONS---\n[{{\"id\":{mid},\"status\":\"applied\",\"summary\":\"已立即落实窗口期修正\"}}]"
                        ))
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    st.write(&root, |db| {
        // Part A: Cross-task Direct reuse where prev_run["task"] != tid at >= 92%.
        seed_workspace_session(db, &root, &base, "s_xdir", &[])?;
        let xdir_src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_xdir' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_dir_spec = json!({
            "key": "xdir_old",
            "title": "旧直改任务",
            "delivery": "旧直改交付",
            "dependsOn": [],
            "paths": ["legacy_direct.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "direct"
        });
        let new_dir_spec = json!({
            "key": "xdir_new",
            "title": "新直改返修",
            "delivery": "跨任务续作直改",
            "dependsOn": [],
            "paths": ["legacy_direct.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-old-dir",
            "workspace": "direct"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_xdir-old','s_xdir',?1,'xdir_old',?2,0,'superseded',0,'att-old-dir',?3)",
            params![xdir_src_msg, old_dir_spec.to_string(), root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_xdir-new','s_xdir',?1,'xdir_new',?2,1,'waiting',1)",
            params![xdir_src_msg, new_dir_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-old-dir','s_xdir-old','th-old-dir','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_xdir",
            Some("s_xdir-old"),
            Some("att-old-dir"),
            &json!({"kind": "context_usage", "used": 94_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_xdir",
            Some("s_xdir-old"),
            Some("att-old-dir"),
            &json!({"kind": "summary", "text": "旧直改任务前序摘要"}),
        )?;
        log(
            db,
            "s_xdir",
            Some("s_xdir-old"),
            Some("att-old-dir"),
            &json!({"kind": "files", "files": [{"path": "legacy_direct.txt", "kind": "add"}]}),
        )?;

        // Part B: Readonly Resume at 80% receives a correction during hot extraction window.
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_hotcorr",
            &[("ro", TaskWorkspace::Readonly, &[], &[])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt='att-hotcorr-prev', dir=?1 WHERE id='s_hotcorr-ro'",
            [&root],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-hotcorr-prev','s_hotcorr-ro','th-hotcorr-old','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_hotcorr",
            Some("s_hotcorr-ro"),
            Some("att-hotcorr-prev"),
            &json!({"kind": "context_usage", "used": 80_000, "size": 100_000}),
        )?;
        Ok(())
    })?;

    for sid in ["s_xdir", "s_hotcorr"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(xdir_calls.load(Ordering::SeqCst), 1);
    assert_eq!(hotcorr_calls.load(Ordering::SeqCst), 2);
    let m_hot_id = *m_hot_slot.get().context("m_hot was not created")?;

    st.read(|db| {
        let xdir_task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_xdir-new'",
            [],
        )?;
        assert_eq!(xdir_task["state"], "artifact_ready", "{xdir_task}");
        let xdir_att = field(&xdir_task, "current_attempt")?;
        let xdir_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_xdir' AND task='s_xdir-new' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [xdir_att],
            |r| r.get(0),
        )?;
        assert_eq!(xdir_ev["source"], "deterministic");
        assert_eq!(xdir_ev["reason"], "above_hot_ceiling");

        let hot_task = one(db, "SELECT state FROM tasks WHERE id='s_hotcorr-ro'", [])?;
        assert_eq!(hot_task["state"], "artifact_ready", "{hot_task}");
        let m_hot = one(
            db,
            "SELECT correction AS 'correction:json' FROM messages WHERE id=?",
            [m_hot_id],
        )?;
        assert_eq!(m_hot["correction"]["result"]["status"], "applied");
        Ok(())
    })
}

#[test]
fn compact_recovery_inherits_parent_context_and_thread_for_below_threshold_fork_and_cross_task_direct()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("cfork_base.txt"), "fork-parent\n")?;
    git(&repo, &["add", "cfork_base.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "cfork parent commit",
        ],
    )?;
    let parent_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["reset", "--hard", &base])?;

    let cfork_calls = Arc::new(AtomicUsize::new(0));
    let cdir_calls = Arc::new(AtomicUsize::new(0));
    {
        let cfork_calls = Arc::clone(&cfork_calls);
        let cdir_calls = Arc::clone(&cdir_calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                match field(&spec, "key")? {
                    "cfork_new" => {
                        let round = cfork_calls.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(
                                matches!(session, process::AgentSession::Fork { thread, .. } if thread == "th-cfork-parent"),
                                "expected initial Fork session on th-cfork-parent"
                            );
                            // Overflow before writing thread to task_runs or emitting timeline progress.
                            bail!("context_length_exceeded on first fork turn");
                        }
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(
                            inv.prompt.contains("父派生摘要：已完成状态机基础框架"),
                            "round {round} missing parent fork summary"
                        );
                        ensure!(
                            inv.prompt.contains("父派生轨迹：已确认边界不变量"),
                            "round {round} missing parent fork trajectory"
                        );
                        if round == 1 {
                            // Overflow again before opening a thread to confirm 2nd compact recovery
                            // keeps parent fallback summary/trajectory without misattributing previousThread.
                            bail!("context_length_exceeded on second compact turn");
                        }
                        ensure!(round == 2, "unexpected cfork round {round}");
                        emit(json!({"kind": "thread", "thread": "th-cfork-recovered"}));
                        fs::write(inv.dir.join("cfork_done.txt"), "recovered\n")?;
                        Ok("完成派生超限恢复\n---COMMIT---\n补齐派生超限恢复改动".into())
                    }
                    "cdir_new" => {
                        let round = cdir_calls.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(
                                matches!(session, process::AgentSession::Resume { thread, .. } if thread == "th-cdir-parent"),
                                "expected initial Resume session on th-cdir-parent"
                            );
                            bail!("ContextWindowExceeded on direct resume");
                        }
                        ensure!(round == 1, "unexpected cdir round {round}");
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(
                            inv.prompt.contains("direct_parent_file.txt"),
                            "missing cross-task direct parent files fallback"
                        );
                        ensure!(
                            inv.prompt.contains("父直改摘要：已整理配置解析"),
                            "missing cross-task direct parent summary fallback"
                        );
                        ensure!(
                            inv.prompt.contains("cargo check"),
                            "missing cross-task direct parent trajectory fallback"
                        );
                        emit(json!({"kind": "thread", "thread": "th-cdir-recovered"}));
                        fs::write(inv.dir.join("direct_child_file.txt"), "child\n")?;
                        Ok("跨任务直改超限恢复完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        // Sub-case A: Cross-task Fork with missing last_context_usage triggers compact_recovery on round 0.
        seed_workspace_session(db, &root, &base, "s_cfork", &[])?;
        let cfork_src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_cfork' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_fork_spec = json!({
            "key": "cfork_old",
            "title": "旧派生父任务",
            "delivery": "父交付",
            "dependsOn": [],
            "paths": ["cfork_base.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "worktree"
        });
        let new_fork_spec = json!({
            "key": "cfork_new",
            "title": "新派生任务",
            "delivery": "基于父产物续作",
            "dependsOn": [],
            "paths": ["cfork_done.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-cfork-src",
            "workspace": "worktree"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,artifact)
             VALUES('s_cfork-old','s_cfork',?1,'cfork_old',?2,0,'superseded',0,'att-cfork-src',?3)",
            params![cfork_src_msg, old_fork_spec.to_string(), parent_sha],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_cfork-new','s_cfork',?1,'cfork_new',?2,1,'waiting',1)",
            params![cfork_src_msg, new_fork_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider)
             VALUES('att-cfork-src','s_cfork-old','th-cfork-parent','','[]',?1,'codex'),
                   ('att-cfork-later','s_cfork-old','th-cfork-parent','','[]',?1,'codex')",
            [&parent_sha],
        )?;
        log(
            db,
            "s_cfork",
            Some("s_cfork-old"),
            Some("att-cfork-src"),
            &json!({"kind": "turn_status", "thread": "th-cfork-parent", "status": "completed", "turnId": "turn-1"}),
        )?;
        log(
            db,
            "s_cfork",
            Some("s_cfork-old"),
            Some("att-cfork-src"),
            &json!({"kind": "summary", "text": "父派生摘要：已完成状态机基础框架"}),
        )?;
        log(
            db,
            "s_cfork",
            Some("s_cfork-old"),
            Some("att-cfork-src"),
            &json!({"kind": "commentary", "text": "父派生轨迹：已确认边界不变量"}),
        )?;

        // Sub-case B: Cross-task Direct Resume with last_context_usage < 75% triggers compact_recovery on round 0.
        seed_workspace_session(db, &root, &base, "s_cdir", &[])?;
        let cdir_src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_cdir' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_dir_spec = json!({
            "key": "cdir_old",
            "title": "旧直改父任务",
            "delivery": "父直改交付",
            "dependsOn": [],
            "paths": ["direct_parent_file.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "direct"
        });
        let new_dir_spec = json!({
            "key": "cdir_new",
            "title": "新直改子任务",
            "delivery": "跨任务直改续作",
            "dependsOn": [],
            "paths": ["direct_child_file.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-cdir-src",
            "workspace": "direct"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_cdir-old','s_cdir',?1,'cdir_old',?2,0,'superseded',0,'att-cdir-src',?3)",
            params![cdir_src_msg, old_dir_spec.to_string(), root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_cdir-new','s_cdir',?1,'cdir_new',?2,1,'waiting',1)",
            params![cdir_src_msg, new_dir_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-cdir-src','s_cdir-old','th-cdir-parent','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_cdir",
            Some("s_cdir-old"),
            Some("att-cdir-src"),
            &json!({"kind": "context_usage", "used": 40_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_cdir",
            Some("s_cdir-old"),
            Some("att-cdir-src"),
            &json!({"kind": "summary", "text": "父直改摘要：已整理配置解析"}),
        )?;
        log(
            db,
            "s_cdir",
            Some("s_cdir-old"),
            Some("att-cdir-src"),
            &json!({"kind": "command", "command": "cargo check", "exit": 0}),
        )?;
        log(
            db,
            "s_cdir",
            Some("s_cdir-old"),
            Some("att-cdir-src"),
            &json!({"kind": "files", "files": [{"path": "direct_parent_file.txt", "kind": "add"}]}),
        )?;
        Ok(())
    })?;

    for sid in ["s_cfork", "s_cdir"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(cfork_calls.load(Ordering::SeqCst), 3);
    assert_eq!(cdir_calls.load(Ordering::SeqCst), 2);

    st.read(|db| {
        let cfork_task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_cfork-new'",
            [],
        )?;
        assert_eq!(cfork_task["state"], "artifact_ready", "{cfork_task}");
        let cfork_att = field(&cfork_task, "current_attempt")?;
        let cfork_rollovers = rows(
            db,
            "SELECT event AS 'event:json' FROM timeline
             WHERE requirement='s_cfork' AND task='s_cfork-new' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id ASC",
            [cfork_att],
        )?;
        assert_eq!(cfork_rollovers.len(), 2);
        assert_eq!(cfork_rollovers[0]["event"]["recoveryCount"], 1);
        assert_eq!(
            cfork_rollovers[0]["event"]["previousThread"],
            "th-cfork-parent"
        );
        assert_eq!(cfork_rollovers[1]["event"]["recoveryCount"], 2);
        assert!(
            cfork_rollovers[1]["event"].get("previousThread").is_none(),
            "2nd compact recovery must not misattribute previousThread to original parent: {}",
            cfork_rollovers[1]["event"]
        );
        let cfork_thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [cfork_att],
            |r| r.get(0),
        )?;
        assert_eq!(cfork_thread, "th-cfork-recovered");

        let cdir_task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_cdir-new'",
            [],
        )?;
        assert_eq!(cdir_task["state"], "artifact_ready", "{cdir_task}");
        let cdir_att = field(&cdir_task, "current_attempt")?;
        let cdir_rollover: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_cdir' AND task='s_cdir-new' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [cdir_att],
            |r| r.get(0),
        )?;
        assert_eq!(cdir_rollover["trigger"], "compact_recovery");
        assert_eq!(cdir_rollover["previousThread"], "th-cdir-parent");
        let cdir_thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [cdir_att],
            |r| r.get(0),
        )?;
        assert_eq!(cdir_thread, "th-cdir-recovered");
        Ok(())
    })
}

#[test]
fn compact_recovery_prefers_current_attempt_progress_and_opened_thread_over_parent() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("cur_base.txt"), "parent\n")?;
    git(&repo, &["add", "cur_base.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "cur parent commit",
        ],
    )?;
    let parent_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["reset", "--hard", &base])?;

    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                if round == 0 {
                    ensure!(
                        matches!(session, process::AgentSession::Fork { thread, .. } if thread == "th-cur-parent"),
                        "expected initial Fork session on th-cur-parent"
                    );
                    emit(json!({"kind": "thread", "thread": "th-cur-opened-0"}));
                    emit(json!({"kind": "commentary", "text": "本轮新增进展：已重构核心函数"}));
                    bail!("context_length_exceeded after opening forked thread");
                }
                ensure!(round == 1, "unexpected round {round}");
                ensure!(matches!(session, process::AgentSession::New));
                ensure!(
                    inv.prompt.contains("本轮新增进展：已重构核心函数"),
                    "missing current attempt trajectory"
                );
                ensure!(
                    !inv.prompt.contains("父任务旧轨迹不应覆盖本轮进展"),
                    "parent trajectory must not override current attempt progress"
                );
                ensure!(
                    inv.prompt.contains("父任务旧摘要"),
                    "summary should still fall back to parent when current attempt has no summary yet"
                );
                emit(json!({"kind": "thread", "thread": "th-cur-recovered-1"}));
                fs::write(inv.dir.join("cur_done.txt"), "done\n")?;
                Ok("保留本轮进展完成恢复\n---COMMIT---\n保留本轮进展并完成超限恢复".into())
            },
        ));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s_cur", &[])?;
        let src_msg: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_cur' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = json!({
            "key": "cur_old",
            "title": "父任务",
            "delivery": "父交付",
            "dependsOn": [],
            "paths": ["cur_base.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "worktree"
        });
        let new_spec = json!({
            "key": "cur_new",
            "title": "子任务",
            "delivery": "子交付",
            "dependsOn": [],
            "paths": ["cur_done.txt"],
            "reusePaths": [],
            "reuseAttempt": "att-cur-src",
            "workspace": "worktree"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,artifact)
             VALUES('s_cur-old','s_cur',?1,'cur_old',?2,0,'superseded',0,'att-cur-src',?3)",
            params![src_msg, old_spec.to_string(), parent_sha],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_cur-new','s_cur',?1,'cur_new',?2,1,'waiting',1)",
            params![src_msg, new_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,provider)
             VALUES('att-cur-src','s_cur-old','th-cur-parent','','[]',?1,'codex'),
                   ('att-cur-later','s_cur-old','th-cur-parent','','[]',?1,'codex')",
            [&parent_sha],
        )?;
        log(
            db,
            "s_cur",
            Some("s_cur-old"),
            Some("att-cur-src"),
            &json!({"kind": "turn_status", "thread": "th-cur-parent", "status": "completed", "turnId": "turn-1"}),
        )?;
        log(
            db,
            "s_cur",
            Some("s_cur-old"),
            Some("att-cur-src"),
            &json!({"kind": "context_usage", "used": 50_000, "size": 100_000}),
        )?;
        log(
            db,
            "s_cur",
            Some("s_cur-old"),
            Some("att-cur-src"),
            &json!({"kind": "summary", "text": "父任务旧摘要"}),
        )?;
        log(
            db,
            "s_cur",
            Some("s_cur-old"),
            Some("att-cur-src"),
            &json!({"kind": "commentary", "text": "父任务旧轨迹不应覆盖本轮进展"}),
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_cur")?;
    assert!(st.drain_timeout("s_cur", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_cur-new'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let attempt = field(&task, "current_attempt")?;
        let rollover: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_cur' AND task='s_cur-new' AND attempt=?
               AND json_extract(event,'$.kind')='worker_context_rollover'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(rollover["trigger"], "compact_recovery");
        assert_eq!(rollover["previousThread"], "th-cur-opened-0");
        let thread: String = db.query_row(
            "SELECT thread FROM task_runs WHERE attempt=?",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(thread, "th-cur-recovered-1");
        Ok(())
    })
}

#[test]
fn cross_task_hot_fork_supports_readonly_upstream_and_coordinator_for_codex_and_antigravity()
-> Result<()> {
    use std::sync::Mutex;

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    // Create an extra commit not in base to verify readonly upstream does not leak source_artifact.
    fs::write(repo.join("poison_readonly.txt"), "must-not-inherit\n")?;
    git(&repo, &["add", "poison_readonly.txt"])?;
    git(
        &repo,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "poison commit",
        ],
    )?;
    let poison_sha = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["reset", "--hard", &base])?;

    let observed = Arc::new(Mutex::new(Vec::<(String, String, String)>::new()));
    {
        let observed = Arc::clone(&observed);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                let key = field(&spec, "key")?.to_owned();
                let (mode_kind, parent_thread) = match session {
                    process::AgentSession::Fork { thread, .. } => ("fork", thread.to_owned()),
                    process::AgentSession::New => ("new", String::new()),
                    process::AgentSession::Resume { thread, .. } => ("resume", thread.to_owned()),
                    process::AgentSession::Ephemeral => ("ephemeral", String::new()),
                };
                observed
                    .lock()
                    .unwrap()
                    .push((key.clone(), mode_kind.to_owned(), parent_thread.clone()));
                match key.as_str() {
                    "impl_from_ro" => {
                        ensure!(mode_kind == "fork" && parent_thread == "th-ro-audit");
                        ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                        ensure!(inv.prompt.contains("上游任务 audit（只读排查）"));
                        ensure!(!inv.prompt.contains("继续在原工作区完成本轮任务"));
                        ensure!(
                            !inv.dir.join("poison_readonly.txt").exists(),
                            "must not inherit source_artifact from readonly upstream"
                        );
                        emit(json!({"kind": "thread", "thread": "th-impl-from-ro-forked"}));
                        fs::write(inv.dir.join("impl_from_ro.txt"), "ok\n")?;
                        Ok("完成基于只读上游热派生实现\n---COMMIT---\n完成基于只读上游热派生实现".into())
                    }
                    "impl_from_coord" => {
                        ensure!(mode_kind == "fork" && parent_thread == "th-coord-codex");
                        ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                        ensure!(inv.prompt.contains("协调员会话"));
                        emit(json!({"kind": "thread", "thread": "th-impl-from-coord-forked"}));
                        fs::write(inv.dir.join("impl_from_coord.txt"), "ok\n")?;
                        Ok("完成基于协调员热派生实现\n---COMMIT---\n完成基于协调员热派生实现".into())
                    }
                    "agy_child" => {
                        ensure!(mode_kind == "fork" && parent_thread == "th-agy-audit");
                        ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                        ensure!(inv.prompt.contains("上游任务 agy_audit"));
                        emit(json!({"kind": "thread", "thread": "th-agy-child-forked"}));
                        Ok("Antigravity 热派生只读核验完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        // Session 1 (Codex): readonly upstream `audit` -> worktree `impl_from_ro` + `impl_from_coord`.
        seed_workspace_session(db, &root, &base, "s_xfork", &[])?;
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_xfork' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let audit_spec = json!({
            "key": "audit",
            "title": "只读排查",
            "delivery": "只读排查",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        let impl_ro_spec = json!({
            "key": "impl_from_ro",
            "title": "只读上游热派生实现",
            "delivery": "基于调研结果实现",
            "dependsOn": ["audit"],
            "paths": ["impl_from_ro.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "forkFrom": "audit",
            "workspace": "worktree"
        });
        let impl_coord_spec = json!({
            "key": "impl_from_coord",
            "title": "协调员热派生实现",
            "delivery": "基于协调员分析实现",
            "dependsOn": [],
            "paths": ["impl_from_coord.txt"],
            "reusePaths": [],
            "reuseAttempt": null,
            "forkFrom": "coordinator",
            "workspace": "worktree"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_xfork-audit','s_xfork',?1,'audit',?2,0,'artifact_ready',1,'att-audit',?3)",
            params![src, audit_spec.to_string(), root],
        )?;
        // Intentionally populate expected_head on readonly task_runs to ensure it is NOT inherited.
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,expected_head,usage,provider)
             VALUES('att-audit','s_xfork-audit','th-ro-audit','','[]',?1,'{\"input\":100,\"cached\":20,\"output\":30}','codex')",
            [&poison_sha],
        )?;
        log(
            db,
            "s_xfork",
            Some("s_xfork-audit"),
            Some("att-audit"),
            &json!({"kind": "turn_status", "thread": "th-ro-audit", "status": "completed", "turnId": "turn-ro-1"}),
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_xfork-impl-ro','s_xfork',?1,'impl_from_ro',?2,1,'waiting',1),
                   ('s_xfork-impl-coord','s_xfork',?1,'impl_from_coord',?3,2,'waiting',1)",
            params![src, impl_ro_spec.to_string(), impl_coord_spec.to_string()],
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_xfork','codex',NULL,'th-coord-codex',7,1,'{}',1)",
            [],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('s_xfork','codex','th-coord-codex','{\"used\":12000,\"size\":100000}')",
            [],
        )?;
        log(
            db,
            "s_xfork",
            None,
            Some("coord-tok"),
            &json!({"kind": "turn_status", "thread": "th-coord-codex", "status": "completed", "turnId": "turn-coord-1"}),
        )?;
        log(
            db,
            "s_xfork",
            None,
            Some("coord-tok"),
            &json!({"kind": "coordinator_call", "provider": "codex", "thread": "th-coord-codex", "turnId": "turn-coord-1", "threadTotal": {"input": 500, "cached": 100, "output": 80}}),
        )?;

        // Session 2 (Antigravity): readonly upstream with messageId -> readonly child fork.
        let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,lead_config,worker_config,skip_module_verification,skip_full_verification)
             VALUES('s_agy_xfork',?,'Agy热派生','main',?,'running',?3,?3,1,1)",
            params![root, base, agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_agy_xfork','user','agy fork')",
            [],
        )?;
        let agy_src = db.last_insert_rowid();
        let agy_audit_spec = json!({
            "key": "agy_audit",
            "title": "Agy调研",
            "delivery": "调研",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        let agy_child_spec = json!({
            "key": "agy_child",
            "title": "Agy核验",
            "delivery": "基于调研核验",
            "dependsOn": ["agy_audit"],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "forkFrom": "agy_audit",
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_agy_xfork-audit','s_agy_xfork',?1,'agy_audit',?2,0,'artifact_ready',1,'att-agy-audit',?3),
                   ('s_agy_xfork-child','s_agy_xfork',?1,'agy_child',?4,1,'waiting',1,NULL,NULL)",
            params![
                agy_src,
                agy_audit_spec.to_string(),
                root,
                agy_child_spec.to_string()
            ],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-agy-audit','s_agy_xfork-audit','th-agy-audit','','[]','antigravity')",
            [],
        )?;
        log(
            db,
            "s_agy_xfork",
            Some("s_agy_xfork-audit"),
            Some("att-agy-audit"),
            &json!({"kind": "turn_status", "thread": "th-agy-audit", "status": "completed", "messageId": "msg-agy-1"}),
        )?;
        Ok(())
    })?;

    for sid in ["s_xfork", "s_agy_xfork"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(observed.lock().unwrap().len(), 3);
    st.read(|db| {
        for (sid, tid, expected_source_kind, expected_from) in [
            ("s_xfork", "s_xfork-impl-ro", "task", "audit"),
            ("s_xfork", "s_xfork-impl-coord", "coordinator", "coordinator"),
            ("s_agy_xfork", "s_agy_xfork-child", "task", "agy_audit"),
        ] {
            let task = one(db, "SELECT state, current_attempt FROM tasks WHERE id=?", [tid])?;
            assert_eq!(task["state"], "artifact_ready", "{tid}: {task}");
            let attempt = field(&task, "current_attempt")?;
            let fork_ev: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement=?1 AND task=?2 AND attempt=?3
                   AND json_extract(event,'$.kind')='cross_task_fork'
                 ORDER BY id DESC LIMIT 1",
                params![sid, tid, attempt],
                |r| r.get(0),
            )?;
            assert_eq!(fork_ev["sourceKind"], expected_source_kind);
            assert_eq!(fork_ev["forkFrom"], expected_from);
        }
        // Coordinator thread remains valid and untouched.
        let coord = coordinator::storage::load(db, "s_xfork")?.context("missing coord thread")?;
        assert!(coord.valid);
        assert_eq!(coord.thread, "th-coord-codex");
        Ok(())
    })
}

#[test]
fn cross_task_hot_fork_degrades_gracefully_to_new_with_timeline_event_without_blocking()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let runtime_fb_calls = Arc::new(AtomicUsize::new(0));
    {
        let runtime_fb_calls = Arc::clone(&runtime_fb_calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let spec: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing task spec")?,
                )?;
                let key = field(&spec, "key")?;
                if key == "rt_fail" {
                    let round = runtime_fb_calls.fetch_add(1, Ordering::SeqCst);
                    if round == 0 {
                        ensure!(matches!(session, process::AgentSession::Fork { .. }));
                        ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                        bail!("Antigravity ACP 不支持 session/fork");
                    }
                    ensure!(matches!(session, process::AgentSession::New));
                    ensure!(
                        !inv.prompt.contains("【跨任务上下文切换】"),
                        "fallback fresh turn must not include cross-task fork header"
                    );
                    emit(json!({"kind": "thread", "thread": "th-rt-fail-recovered"}));
                    return Ok("运行时降级新会话完成".into());
                }
                ensure!(
                    matches!(session, process::AgentSession::New),
                    "key {key} should have degraded to New before invocation"
                );
                ensure!(
                    !inv.prompt.contains("【跨任务上下文切换】"),
                    "degraded key {key} must not include cross-task fork header"
                );
                emit(json!({"kind": "thread", "thread": format!("th-new-{key}")}));
                Ok(format!("降级完成:{key}"))
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let agy_cfg = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    st.write(&root, |db| {
        // 1. Provider mismatch (coordinator is codex, worker is antigravity) + missing messageId on agy upstream.
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,lead_config,worker_config,skip_module_verification,skip_full_verification)
             VALUES('s_fb_agy',?,'降级测试Agy','main',?,'running',?3,?3,1,1)",
            params![root, base, agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_fb_agy','user','fallback')",
            [],
        )?;
        let src_agy = db.last_insert_rowid();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_fb_agy','codex',NULL,'th-codex-coord',7,1,'{}',1)",
            [],
        )?;
        let make_ro = |key: &str, deps: Vec<&str>, fork_from: Option<&str>| {
            json!({
                "key": key,
                "title": key,
                "delivery": key,
                "dependsOn": deps,
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "forkFrom": fork_from,
                "workspace": "readonly"
            })
            .to_string()
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('fb-up-no-msg','s_fb_agy',?1,'up_no_msg',?2,0,'artifact_ready',1,'att-up-no-msg',?3),
                   ('fb-up-ok','s_fb_agy',?1,'up_ok',?4,1,'artifact_ready',1,'att-up-ok',?3),
                   ('fb-mismatch','s_fb_agy',?1,'coord_mismatch',?5,2,'waiting',1,NULL,NULL),
                   ('fb-no-turn','s_fb_agy',?1,'missing_msg_id',?6,3,'waiting',1,NULL,NULL),
                   ('fb-rt','s_fb_agy',?1,'rt_fail',?7,4,'waiting',1,NULL,NULL)",
            params![
                src_agy,
                make_ro("up_no_msg", vec![], None),
                root,
                make_ro("up_ok", vec![], None),
                make_ro("coord_mismatch", vec![], Some("coordinator")),
                make_ro("missing_msg_id", vec!["up_no_msg"], Some("up_no_msg")),
                make_ro("rt_fail", vec!["up_ok"], Some("up_ok")),
            ],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-up-no-msg','fb-up-no-msg','th-agy-no-msg','','[]','antigravity'),
                   ('att-up-ok','fb-up-ok','th-agy-ok','','[]','antigravity')",
            [],
        )?;
        log(
            db,
            "s_fb_agy",
            Some("fb-up-ok"),
            Some("att-up-ok"),
            &json!({"kind": "turn_status", "thread": "th-agy-ok", "status": "completed", "messageId": "msg-ok-1"}),
        )?;

        // 2. Invalid coordinator thread (valid = 0) on Codex session.
        seed_workspace_session(db, &root, &base, "s_fb_codex", &[])?;
        let src_codex: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fb_codex' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_fb_codex','codex',NULL,'th-invalid',7,1,'{}',0)",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('fb-invalid-coord','s_fb_codex',?1,'invalid_coord',?2,0,'waiting',1)",
            params![src_codex, make_ro("invalid_coord", vec![], Some("coordinator"))],
        )?;
        Ok(())
    })?;

    for sid in ["s_fb_agy", "s_fb_codex"] {
        schedule(&st, &root, sid)?;
        assert!(st.drain_timeout(sid, std::time::Duration::from_secs(20)), "{sid}");
    }

    assert_eq!(runtime_fb_calls.load(Ordering::SeqCst), 2);
    st.read(|db| {
        for (sid, tid, expected_reason) in [
            ("s_fb_agy", "fb-mismatch", "provider_mismatch"),
            ("s_fb_agy", "fb-no-turn", "missing_fork_turn"),
            ("s_fb_agy", "fb-rt", "fork_runtime_failed"),
            ("s_fb_codex", "fb-invalid-coord", "coordinator_thread_invalid"),
        ] {
            let task = one(db, "SELECT state, current_attempt FROM tasks WHERE id=?", [tid])?;
            assert_eq!(task["state"], "artifact_ready", "{tid}: {task}");
            let attempt = field(&task, "current_attempt")?;
            let fb: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement=?1 AND task=?2 AND attempt=?3
                   AND json_extract(event,'$.kind')='cross_task_fork_fallback'
                 ORDER BY id DESC LIMIT 1",
                params![sid, tid, attempt],
                |r| r.get(0),
            )?;
            assert_eq!(fb["reason"], expected_reason, "{tid}: {fb}");
        }
        assert_eq!(session(db, "s_fb_agy")?["state"], "completed");
        assert_eq!(session(db, "s_fb_codex")?["state"], "completed");
        Ok(())
    })
}

#[test]
fn board_upper_contract_and_handoff_pointers_do_not_trigger_spurious_retry_board() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session =
            Some(Box::new(move |_, inv, session, _, _, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                ensure!(
                    round == 0 && matches!(session, process::AgentSession::New),
                    "upper-section folded pointers must fit in round 0 without triggering RetryBoard (round={round})"
                );
                ensure!(inv.prompt.contains("CONTRACT_HEAD_MARKER"));
                ensure!(inv.prompt.contains("HANDOFF_HEAD_MARKER"));
                ensure!(inv.prompt.contains("REAL_MENTION_REQUEST_MARKER"));
                ensure!(inv.prompt.contains("（内容见上方，已 @提及或回复你）"));
                emit(json!({"kind": "thread", "thread": "th-no-spurious-retry"}));
                emit(json!({"kind": "turn_received"}));
                Ok("单轮完成全部公告板提及".into())
            }));
    }

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_fold",
            &[
                ("up", TaskWorkspace::Readonly, &[], &[]),
                ("work", TaskWorkspace::Readonly, &["up"], &[]),
            ],
        )?;
        db.execute(
            "UPDATE tasks SET state='artifact_ready', current_attempt='att-up', dir=?1 WHERE id='s_fold-up'",
            [&root],
        )?;
        let limits = st.board_limits();
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_fold".into(),
                rev: Some(0),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Contract,
                body: format!("CONTRACT_HEAD_MARKER {}", "c".repeat(1_850)),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &limits,
        )?;
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_fold".into(),
                rev: Some(0),
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("s_fold-up".into()),
                author_key: "up".into(),
                author_attempt: Some("att-up".into()),
                kind: board::BoardPostKind::Handoff,
                body: format!("HANDOFF_HEAD_MARKER {}", "h".repeat(1_800)),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_fold".into(),
                rev: Some(0),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Request,
                body: format!("REAL_MENTION_REQUEST_MARKER {}", "r".repeat(1_500)),
                mentions: vec!["work".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;

        // Also verify compact mention batching charges pointer costs for displayed upper posts.
        let ctx = board::worker_board_context(db, "s_fold", "s_fold-work")?;
        let compact_upper =
            ctx.displayed_upper_post_ids(crate::prompts::WorkerBudgetMode::Compact);
        assert_eq!(compact_upper.len(), 2);
        let mut compact_posts = ctx.unread_mentions.clone();
        crate::prompts::trim_worker_board_mentions(
            &mut compact_posts,
            crate::prompts::WorkerBudgetMode::Compact,
            &compact_upper,
        );
        assert_eq!(compact_posts.len(), 3);
        Ok(())
    })?;

    schedule(&st, &root, "s_fold")?;
    assert!(st.drain_timeout("s_fold", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    st.read(|db| {
        let task = one(db, "SELECT state FROM tasks WHERE id='s_fold-work'", [])?;
        assert_eq!(task["state"], "artifact_ready");
        assert!(!board::pending_important(db, "s_fold", "s_fold-work")?);
        Ok(())
    })
}

#[test]
fn worker_resume_skips_redecoding_source_images_uses_slim_anchor_and_delivers_new_input_attachments()
-> Result<()> {
    use image::{ImageFormat, Rgb, RgbImage};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let make_png = |r: u8, g: u8, b: u8| -> Vec<u8> {
        let img = RgbImage::from_pixel(12, 12, Rgb([r, g, b]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).expect("encode png");
        out.into_inner()
    };
    let local_orig_png = tmp.path().join("orig_local.png");
    fs::write(&local_orig_png, make_png(10, 20, 30))?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let src_msg_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let corr_msg_slot = Arc::new(std::sync::OnceLock::<i64>::new());
    let new_png_bytes = make_png(200, 100, 50);
    let expected_new_png = new_png_bytes.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let src_msg_slot = Arc::clone(&src_msg_slot);
        let corr_msg_slot = Arc::clone(&corr_msg_slot);
        let local_orig_for_mock = local_orig_png.clone();
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let round = calls.fetch_add(1, Ordering::SeqCst);
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                ensure!(tail["key"] == "slim");

                match round {
                    0 => {
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(
                            inv.images.len() == 2,
                            "round 0 Fresh must deliver both repo-file and local source images, got {:?}",
                            inv.images
                        );
                        ensure!(inv.prompt.contains("派工来源 "));
                        ensure!(inv.prompt.contains("INITIAL_SOURCE_PROMPT_TEXT"));
                        ensure!(inv.prompt.contains("INITIAL_FULL_DELIVERY_SPEC"));

                        // Poison/delete round-0 source image storage after round 0 receives them:
                        // subsequent Resume turns must never re-read or re-decode them.
                        let src_mid = *src_msg_slot.get().expect("src msg id");
                        fs::remove_file(&local_orig_for_mock)?;
                        st_ref.write_silent(|db| {
                            db.execute(
                                "UPDATE message_files SET content='!!!not_valid_base64!!!' WHERE message=?",
                                [src_mid],
                            )?;
                            board::create_post(
                                db,
                                &board::BoardPostInput {
                                    requirement: "s_slim".into(),
                                    rev: Some(0),
                                    author_kind: board::BoardAuthorKind::Coordinator,
                                    author_task_id: None,
                                    author_key: "coordinator".into(),
                                    author_attempt: None,
                                    kind: board::BoardPostKind::Decision,
                                    body: "WAKE_BOARD_DECISION_FOR_ROUND_1".into(),
                                    mentions: vec!["slim".into()],
                                    reply_to: None,
                                    supersedes: None,
                                    pinned: false,
                                },
                                &st_ref.board_limits(),
                            )?;
                            Ok(())
                        })?;

                        emit(json!({"kind": "thread", "thread": "th-slim-warm"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("首轮完成，等待公告板续跑".into())
                    }
                    1 => {
                        ensure!(
                            matches!(session, process::AgentSession::Resume { thread: "th-slim-warm", .. }),
                            "round 1 must resume warm thread"
                        );
                        ensure!(
                            inv.images.is_empty(),
                            "round 1 board-wake Resume must not resend source images: {:?}",
                            inv.images
                        );
                        ensure!(inv.prompt.contains("WAKE_BOARD_DECISION_FOR_ROUND_1"));
                        ensure!(inv.prompt.contains("续跑任务锚点"));
                        ensure!(!inv.prompt.contains("派工来源 "));
                        ensure!(!inv.prompt.contains("本轮新增输入 "));
                        ensure!(!inv.prompt.contains("INITIAL_SOURCE_PROMPT_TEXT"));
                        ensure!(!inv.prompt.contains("INITIAL_FULL_DELIVERY_SPEC"));
                        ensure!(tail.get("delivery").is_none());

                        // Queue a new correction input with both a new repo-file PNG and a new text attachment.
                        let corr_mid = st_ref.write_silent(|db| -> Result<i64> {
                            db.execute(
                                "INSERT INTO messages(requirement,role,content,task_instruction,target_task_id,delivery_status,correction)
                                 VALUES('s_slim','user','补充修正截图与说明','按新附件调整','s_slim-slim','queuedForNextRun','{\"retryCount\":0,\"missedAttempts\":[],\"sourceMessages\":[]}')",
                                [],
                            )?;
                            let mid = db.last_insert_rowid();
                            let img_att = save_message_file(
                                db,
                                mid,
                                "delta.png",
                                "image/png",
                                &STANDARD.encode(&expected_new_png),
                                expected_new_png.len() as i64,
                            )?;
                            let txt_att = save_message_file(
                                db,
                                mid,
                                "delta_note.txt",
                                "text/plain",
                                "DELTA_ATTACHMENT_FILE_CONTENT",
                                29,
                            )?;
                            db.execute(
                                "UPDATE messages SET attachments=?1 WHERE id=?2",
                                params![json!([img_att, txt_att]).to_string(), mid],
                            )?;
                            Ok(mid)
                        })?;
                        let _ = corr_msg_slot.set(corr_mid);

                        emit(json!({"kind": "turn_received"}));
                        Ok("次轮完成公告板处理，等待新补充修正".into())
                    }
                    2 => {
                        ensure!(
                            matches!(session, process::AgentSession::Resume { thread: "th-slim-warm", .. }),
                            "round 2 must resume warm thread"
                        );
                        ensure!(
                            inv.images.len() == 1,
                            "round 2 Resume must deliver only the new taskInputs image, got {:?}",
                            inv.images
                        );
                        ensure!(fs::read(&inv.images[0])? == expected_new_png);
                        ensure!(inv.prompt.contains("本轮新增输入 "));
                        ensure!(inv.prompt.contains("补充修正截图与说明"));
                        ensure!(inv.prompt.contains("续跑任务锚点"));
                        ensure!(!inv.prompt.contains("派工来源 "));
                        ensure!(!inv.prompt.contains("INITIAL_SOURCE_PROMPT_TEXT"));
                        ensure!(!inv.prompt.contains("INITIAL_FULL_DELIVERY_SPEC"));

                        let delta_line = inv
                            .prompt
                            .lines()
                            .find_map(|line| line.strip_prefix("本轮新增输入 "))
                            .context("missing 本轮新增输入 line")?;
                        let delta: Value = serde_json::from_str(delta_line)?;
                        let corr_mid = *corr_msg_slot.get().expect("corr mid");
                        ensure!(delta["correctionIds"] == json!([corr_mid]));
                        let att_list = delta["attachments"]
                            .as_array()
                            .context("missing delta attachments")?;
                        ensure!(att_list.len() == 2);
                        ensure!(att_list.iter().all(|a| a["sourceMessageId"] == corr_mid));
                        let txt_path = att_list
                            .iter()
                            .find(|a| a["name"] == "delta_note.txt")
                            .and_then(|a| a["path"].as_str())
                            .context("missing delta_note.txt path")?;
                        ensure!(fs::read_to_string(txt_path)? == "DELTA_ATTACHMENT_FILE_CONTENT");

                        emit(json!({"kind": "turn_received"}));
                        Ok(format!(
                            "增量续跑全部完成\n---CORRECTIONS---\n[{{\"id\":{corr_mid},\"status\":\"applied\",\"summary\":\"已按新增图片和说明处理\"}}]"
                        ))
                    }
                    other => bail!("unexpected round {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    let orig_png_bytes = make_png(1, 2, 3);
    let src_mid = st.write(&root, |db| -> Result<i64> {
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,skip_module_verification,skip_full_verification)
             VALUES('s_slim',?1,'续跑多模态瘦身','main',?2,'running',1,1)",
            params![root, base],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('s_slim','user','INITIAL_SOURCE_PROMPT_TEXT 初始含图需求')",
            [],
        )?;
        let mid = db.last_insert_rowid();
        let repo_img = save_message_file(
            db,
            mid,
            "orig_repo.png",
            "image/png",
            &STANDARD.encode(&orig_png_bytes),
            orig_png_bytes.len() as i64,
        )?;
        let local_img = json!({
            "path": local_orig_png,
            "name": "orig_local.png"
        });
        db.execute(
            "UPDATE messages SET attachments=?1 WHERE id=?2",
            params![json!([repo_img, local_img]).to_string(), mid],
        )?;
        let spec = TaskSpec {
            key: "slim".into(),
            title: "续跑瘦身核验".into(),
            delivery: "INITIAL_FULL_DELIVERY_SPEC 完整首轮交付说明".into(),
            depends_on: Vec::new(),
            paths: vec!["src/only_in_full_spec.rs".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Readonly,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_slim-slim','s_slim',?1,'slim',?2,0,'waiting')",
            params![mid, serde_json::to_string(&spec)?],
        )?;
        Ok(mid)
    })?;
    let _ = src_msg_slot.set(src_mid);

    schedule(&st, &root, "s_slim")?;
    assert!(st.drain_timeout("s_slim", std::time::Duration::from_secs(20)));
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    st.read(|db| {
        let task = one(db, "SELECT state, error FROM tasks WHERE id='s_slim-slim'", [])?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        assert_eq!(session(db, "s_slim")?["state"], "completed");
        Ok(())
    })
}

#[test]
fn antigravity_coordinator_structured_turn_anchor_enables_worker_fork_from_coordinator()
-> Result<()> {
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let coord_thread = "283efe9a-38da-4fa6-91df-caf472044b13";
    let schema = r#"{"type":"object","required":["intent","message"],"properties":{"intent":{"type":"string","enum":["execute"]},"message":{"type":"string"}},"additionalProperties":false}"#;

    let observed_fork = Arc::new(std::sync::Mutex::new(None::<String>));
    {
        let observed_fork = Arc::clone(&observed_fork);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let process::AgentSession::Fork { thread, .. } = session else {
                    bail!("expected worker to fork from Antigravity coordinator");
                };
                ensure!(thread == coord_thread, "unexpected fork thread {thread}");
                ensure!(inv.prompt.contains("【跨任务上下文切换】"));
                ensure!(inv.prompt.contains("协调员会话"));
                *observed_fork.lock().unwrap() = Some(thread.to_owned());
                emit(json!({"kind": "thread", "thread": "57aa4bf8-c7c5-453d-8017-8b504ba87113"}));
                Ok("Antigravity 协调员热派生核验完成".into())
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let agy_cfg_struct = crate::AgentConfig {
        provider: "antigravity".into(),
        model: None,
        effort: None,
    };
    let agy_cfg = serde_json::to_string(&agy_cfg_struct)?;
    st.write(&root, |db| {
        db.execute("INSERT OR IGNORE INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,lead_config,worker_config,skip_module_verification,skip_full_verification)
             VALUES('s_agy_coord_fork',?,'Agy协调员热派生','main',?,'running',?3,?3,1,1)",
            params![root, base, agy_cfg],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_agy_coord_fork','user','从协调员热派生')",
            [],
        )?;
        Ok(())
    })?;

    // Run a real Antigravity ACP structured turn (including Schema correction retry) and persist
    // its emitted events through log_agent_event into timeline, mirroring coordinator::Analysis::ask.
    let script = r#"
        const assert = require('node:assert/strict');
        const sid = process.argv[1];
        const send = msg => console.log(JSON.stringify({ jsonrpc: '2.0', ...msg }));
        let promptCount = 0;
        require('node:readline').createInterface({ input: process.stdin }).on('line', line => {
            const { id, method, params } = JSON.parse(line);
            if (method === 'initialize') {
                return send({
                    id,
                    result: {
                        protocolVersion: 1,
                        agentCapabilities: { sessionCapabilities: { close: {}, resume: {} } },
                    },
                });
            }
            if (method === 'session/new') {
                return send({ id, result: { sessionId: sid } });
            }
            if (method === 'session/prompt') {
                assert.equal(params.sessionId, sid);
                promptCount += 1;
                if (promptCount === 1) {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: sid,
                            update: {
                                sessionUpdate: 'agent_message_chunk',
                                messageId: 'msg-coord-invalid-1',
                                content: { type: 'text', text: '{"intent":"bad"}' },
                            },
                        },
                    });
                    return send({ id, result: { stopReason: 'end_turn' } });
                }
                assert.equal(promptCount, 2);
                send({
                    method: 'session/update',
                    params: {
                        sessionId: sid,
                        update: {
                            sessionUpdate: 'agent_message_chunk',
                            messageId: 'msg-coord-fixed-2',
                            content: { type: 'text', text: '{"intent":"execute","message":"已派工"}' },
                        },
                    },
                });
                return send({ id, result: { stopReason: 'end_turn' } });
            }
            if (method === 'session/close') {
                return send({ id, result: {} });
            }
            assert.fail(`unexpected method ${method}`);
        });
    "#;
    let mut cmd = std::process::Command::new("node");
    cmd.args(["-e", script, coord_thread]);
    let server = process::antigravity::Config::from_command(Path::new(&root), cmd);
    let mut emitted_events = Vec::new();
    let (reply, _) = process::runtime()?.block_on(st.acp_servers.execute(
        server,
        process::Invocation {
            dir: Path::new(&root),
            system_prompt: None,
            prompt: "规划并派发任务",
            schema: Some(schema),
            images: &[],
        },
        &process::RoleConfig {
            cli: process::Cli::Antigravity,
            model: None,
            effort: None,
        },
        process::AgentSession::New,
        process::CodexPolicy::Coordinator,
        None,
        None,
        None,
        &Cancellation::default(),
        None,
        None,
        |ev| emitted_events.push(ev),
    ));
    assert_eq!(
        serde_json::from_str::<Value>(&reply?)?,
        json!({"intent": "execute", "message": "已派工"})
    );
    assert!(
        emitted_events.iter().any(|ev| {
            ev["kind"] == "turn_status"
                && ev["thread"] == coord_thread
                && ev["messageId"] == "msg-coord-fixed-2"
                && ev["status"] == "completed"
        }),
        "structured Antigravity coordinator turn must emit turn_status(messageId): {emitted_events:?}"
    );
    for ev in &emitted_events {
        crate::repo::log_agent_event(&st, &root, "s_agy_coord_fork", "coord-tok", ev)?;
    }

    st.write(&root, |db| {
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_agy_coord_fork' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_agy_coord_fork','antigravity',NULL,?1,7,?2,'{}',1)",
            params![coord_thread, src],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('s_agy_coord_fork','antigravity',?1,'{\"used\":8000,\"size\":100000}')",
            [coord_thread],
        )?;

        // Verify fork resolution produces Fork with the final corrected messageId, never missing_fork_turn.
        match resolve_cross_task_fork(
            db,
            "s_agy_coord_fork",
            "coordinator",
            &agy_cfg_struct,
            process::Cli::Antigravity,
        )? {
            CrossTaskForkResolution::Fork { run, origin } => {
                assert_eq!(run["thread"], coord_thread);
                assert_eq!(run["last_turn"], "msg-coord-fixed-2");
                assert_eq!(origin.source_kind, "coordinator");
                assert_eq!(origin.from, "coordinator");
            }
            CrossTaskForkResolution::Fallback(fb) => {
                bail!("unexpected cross_task_fork_fallback: {}", fb.reason);
            }
        }

        let worker_spec = json!({
            "key": "agy_from_coord",
            "title": "Agy协调员热派生任务",
            "delivery": "复用协调员热上下文完成核验",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "forkFrom": "coordinator",
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_agy_coord_fork-worker','s_agy_coord_fork',?1,'agy_from_coord',?2,0,'waiting',1)",
            params![src, worker_spec.to_string()],
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_agy_coord_fork")?;
    assert!(st.drain_timeout("s_agy_coord_fork", std::time::Duration::from_secs(20)));
    assert_eq!(observed_fork.lock().unwrap().as_deref(), Some(coord_thread));

    st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_agy_coord_fork-worker'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let attempt = field(&task, "current_attempt")?;
        let fork_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_agy_coord_fork' AND task='s_agy_coord_fork-worker' AND attempt=?1
               AND json_extract(event,'$.kind')='cross_task_fork'
             ORDER BY id DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )?;
        assert_eq!(fork_ev["sourceKind"], "coordinator");
        assert_eq!(fork_ev["forkFrom"], "coordinator");
        assert_eq!(fork_ev["provider"], "antigravity");
        assert_eq!(fork_ev["parentThread"], coord_thread);
        assert_eq!(fork_ev["messageId"], "msg-coord-fixed-2");

        let fallback_count: i64 = db.query_row(
            "SELECT COUNT(*) FROM timeline
             WHERE requirement='s_agy_coord_fork' AND task='s_agy_coord_fork-worker'
               AND json_extract(event,'$.kind')='cross_task_fork_fallback'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(fallback_count, 0);
        Ok(())
    })
}

#[test]
fn worktree_resume_preserves_prior_files_on_noop_and_cumulative_edits_excluding_upstream_deps()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("tracked.txt"), "base-line\n")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(&repo, &["commit", "-m", "seed tracked"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let work_rounds = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let work_rounds = Arc::clone(&work_rounds);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                match field(&tail, "key")? {
                    "dep" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("dep_only.txt"), "dep\n")?;
                        emit(json!({"kind": "thread", "thread": "th-wt-dep"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-wt-dep",
                            "turnId": "turn-dep",
                            "status": "completed"
                        }));
                        Ok("完成上游依赖\n---COMMIT---\n新增上游依赖文件".into())
                    }
                    "work" => {
                        let round = work_rounds.fetch_add(1, Ordering::SeqCst);
                        ensure!(inv.dir.join("dep_only.txt").is_file());
                        let st_ref = state_slot
                            .get()
                            .and_then(std::sync::Weak::upgrade)
                            .context("missing test state")?;
                        match round {
                            0 => {
                                ensure!(matches!(session, process::AgentSession::New));
                                fs::write(inv.dir.join("first.txt"), "v1\n")?;
                                fs::write(inv.dir.join("tracked.txt"), "base-line\nround0\n")?;
                                emit(json!({"kind": "thread", "thread": "th-wt-work"}));
                                emit(json!({"kind": "turn_received"}));
                                emit(json!({
                                    "kind": "turn_status",
                                    "thread": "th-wt-work",
                                    "turnId": "turn-work-0",
                                    "status": "completed"
                                }));
                                Ok("首轮修改完成\n---COMMIT---\n新增首轮工作区改动".into())
                            }
                            1 => {
                                ensure!(matches!(
                                    session,
                                    process::AgentSession::Resume {
                                        thread: "th-wt-work",
                                        ..
                                    }
                                ));
                                // Startup sync must already expose prior task files (excluding dep_only.txt).
                                st_ref.read(|db| -> Result<()> {
                                    let att: String = db.query_row(
                                        "SELECT current_attempt FROM tasks WHERE id='s_wt_res-work'",
                                        [],
                                        |r| r.get(0),
                                    )?;
                                    let latest: Value = db.query_row(
                                        "SELECT event FROM timeline
                                         WHERE requirement='s_wt_res' AND task='s_wt_res-work' AND attempt=?
                                           AND json_extract(event,'$.kind')='files'
                                         ORDER BY id DESC LIMIT 1",
                                        [att],
                                        |r| r.get(0),
                                    )?;
                                    ensure!(latest["replace"] == true, "missing replace: {latest}");
                                    ensure!(
                                        latest["files"]
                                            == json!([
                                                {"path": "first.txt", "kind": "add"},
                                                {"path": "tracked.txt", "kind": "update"},
                                            ]),
                                        "unexpected startup files: {latest}"
                                    );
                                    Ok(())
                                })?;
                                // No new edits (start_head == sha).
                                emit(json!({"kind": "turn_received"}));
                                emit(json!({
                                    "kind": "turn_status",
                                    "thread": "th-wt-work",
                                    "turnId": "turn-work-1",
                                    "status": "completed"
                                }));
                                Ok("本轮核验确认无需新增改动".into())
                            }
                            2 => {
                                ensure!(matches!(
                                    session,
                                    process::AgentSession::Resume {
                                        thread: "th-wt-work",
                                        ..
                                    }
                                ));
                                fs::write(inv.dir.join("second.txt"), "v2\n")?;
                                emit(json!({"kind": "turn_received"}));
                                emit(json!({
                                    "kind": "turn_status",
                                    "thread": "th-wt-work",
                                    "turnId": "turn-work-2",
                                    "status": "completed"
                                }));
                                Ok("补充次轮文件\n---COMMIT---\n新增次轮工作区文件".into())
                            }
                            other => bail!("unexpected work round {other}"),
                        }
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_wt_res",
            &[
                ("dep", TaskWorkspace::Worktree, &[], &[]),
                ("work", TaskWorkspace::Worktree, &["dep"], &[]),
            ],
        )
    })?;

    // Round 0: initial worktree run.
    schedule(&st, &root, "s_wt_res")?;
    assert!(st.drain_timeout("s_wt_res", std::time::Duration::from_secs(20)));
    let (att0, sha0) = st.read(|db| -> Result<(String, String)> {
        let task = one(
            db,
            "SELECT state, current_attempt, artifact FROM tasks WHERE id='s_wt_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let sha = field(&task, "artifact")?.to_owned();
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_res' AND task='s_wt_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(
            ev["files"],
            json!([
                {"path": "first.txt", "kind": "add"},
                {"path": "tracked.txt", "kind": "update"},
            ])
        );
        Ok((att, sha))
    })?;

    // Round 1: in-place resume with no new edits (start_head == sha).
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_res'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待依赖', error=NULL WHERE id='s_wt_res-work'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_res")?;
    assert!(st.drain_timeout("s_wt_res", std::time::Duration::from_secs(20)));
    let (att1, sha1) = st.read(|db| -> Result<(String, String)> {
        let task = one(
            db,
            "SELECT state, current_attempt, artifact FROM tasks WHERE id='s_wt_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let sha = field(&task, "artifact")?.to_owned();
        assert_ne!(att, att0);
        assert_eq!(sha, sha0, "no-op resume must keep start_head == sha");
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_res' AND task='s_wt_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(
            ev["files"],
            json!([
                {"path": "first.txt", "kind": "add"},
                {"path": "tracked.txt", "kind": "update"},
            ])
        );
        Ok((att, sha))
    })?;

    // Round 2: in-place resume editing additional file cumulatively, still excluding dep_only.txt.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_res'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待依赖', error=NULL WHERE id='s_wt_res-work'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_res")?;
    assert!(st.drain_timeout("s_wt_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt, artifact FROM tasks WHERE id='s_wt_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att2 = field(&task, "current_attempt")?;
        let sha2 = field(&task, "artifact")?;
        assert_ne!(att2, att1);
        assert_ne!(sha2, sha1);
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_res' AND task='s_wt_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att2],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(
            ev["files"],
            json!([
                {"path": "first.txt", "kind": "add"},
                {"path": "second.txt", "kind": "add"},
                {"path": "tracked.txt", "kind": "update"},
            ])
        );
        Ok(())
    })?;
    assert_eq!(work_rounds.load(Ordering::SeqCst), 3);

    // Verify carry_forward_changed_files replays incremental + replace:true + empty reset semantics.
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../schema.sql"))?;
    db.execute_batch(
        "INSERT INTO projects VALUES('root');
         INSERT INTO sessions(id,root,goal,branch,base,state) VALUES('s','root','','main','base','running');
         INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state) VALUES('t','s','work','{}',0,'running');",
    )?;
    log(
        &db,
        "s",
        Some("t"),
        Some("src-1"),
        &json!({"kind": "files", "files": [{"path": "a.txt", "kind": "add"}, {"path": "b.txt", "kind": "update"}]}),
    )?;
    log(
        &db,
        "s",
        Some("t"),
        Some("src-1"),
        &json!({"kind": "files", "files": [{"path": "b.txt", "kind": "delete"}, {"path": "c.txt", "kind": "add"}]}),
    )?;
    carry_forward_changed_files(&db, "s", "t", "src-1", "t", "dst-1")?;
    assert!(has_attempt_files_event(&db, "s", "t", "dst-1")?);
    let carried: Value = db.query_row(
        "SELECT event FROM timeline WHERE requirement='s' AND task='t' AND attempt='dst-1'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(carried["replace"], true);
    assert_eq!(
        carried["files"],
        json!([
            {"path": "a.txt", "kind": "add"},
            {"path": "b.txt", "kind": "delete"},
            {"path": "c.txt", "kind": "add"},
        ])
    );
    log(
        &db,
        "s",
        Some("t"),
        Some("src-1"),
        &json!({"kind": "files", "files": [], "replace": true}),
    )?;
    carry_forward_changed_files(&db, "s", "t", "src-1", "t", "dst-empty")?;
    assert!(!has_attempt_files_event(&db, "s", "t", "dst-empty")?);
    Ok(())
}

#[test]
fn worktree_reuse_attempt_fork_and_partial_reuse_paths_preserve_expected_files() -> Result<()> {
    let (_tmp, _repo, root, base, mut st) = init_worker_test_repo()?;
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "dep" => {
                        fs::write(inv.dir.join("dep.txt"), "dep\n")?;
                        emit(json!({"kind": "thread", "thread": "th-reuse-dep"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-reuse-dep",
                            "turnId": "turn-dep",
                            "status": "completed"
                        }));
                        Ok("完成上游\n---COMMIT---\n新增上游依赖".into())
                    }
                    "old" => {
                        ensure!(inv.dir.join("dep.txt").is_file());
                        fs::write(inv.dir.join("old_a.txt"), "a\n")?;
                        fs::write(inv.dir.join("old_b.txt"), "b\n")?;
                        emit(json!({"kind": "thread", "thread": "th-reuse-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-reuse-old",
                            "turnId": "turn-old-1",
                            "status": "completed"
                        }));
                        Ok("原任务完成\n---COMMIT---\n新增原任务文件".into())
                    }
                    "forked" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-reuse-old",
                                ..
                            }
                        ));
                        ensure!(inv.dir.join("dep.txt").is_file());
                        ensure!(inv.dir.join("old_a.txt").is_file());
                        ensure!(inv.dir.join("old_b.txt").is_file());
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_wt_reuse-forked'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-forked' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true, "missing replace: {ev}");
                            ensure!(
                                ev["files"]
                                    == json!([
                                        {"path": "old_a.txt", "kind": "add"},
                                        {"path": "old_b.txt", "kind": "add"},
                                    ]),
                                "unexpected forked startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        // No new edits in forked turn: prior task's files must remain preserved.
                        emit(json!({"kind": "thread", "thread": "th-reuse-forked"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("复用派生确认无新增改动".into())
                    }
                    "partial" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        ensure!(inv.dir.join("dep.txt").is_file());
                        ensure!(inv.dir.join("old_a.txt").is_file());
                        ensure!(!inv.dir.join("old_b.txt").exists());
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_wt_reuse-partial'",
                                [],
                                |r| r.get(0),
                            )?;
                            let file_events = rows(
                                db,
                                "SELECT event AS 'event:json' FROM timeline
                                 WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-partial' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id ASC",
                                [att],
                            )?;
                            ensure!(
                                file_events.len() == 1,
                                "partial reusePaths must not blindly carry forward old_b.txt: {file_events:?}"
                            );
                            ensure!(file_events[0]["event"]["replace"] == true);
                            ensure!(
                                file_events[0]["event"]["files"]
                                    == json!([{"path": "old_a.txt", "kind": "add"}]),
                                "unexpected partial startup files: {file_events:?}"
                            );
                            Ok(())
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-reuse-partial"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("部分恢复完成\n---COMMIT---\n恢复指定文件".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_wt_reuse",
            &[
                ("dep", TaskWorkspace::Worktree, &[], &[]),
                ("old", TaskWorkspace::Worktree, &["dep"], &[]),
            ],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_wt_reuse-old'",
            [],
            |r| r.get(0),
        )?)
    })?;

    // 1) Run dep and old tasks.
    schedule(&st, &root, "s_wt_reuse")?;
    assert!(st.drain_timeout("s_wt_reuse", std::time::Duration::from_secs(20)));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_wt_reuse-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    // 2) Add forked task with reuseAttempt (empty reusePaths) while old remains enabled to force Fork.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_reuse'",
            [],
        )?;
        let forked_spec = TaskSpec {
            key: "forked".into(),
            title: "任务-forked".into(),
            delivery: "复用并派生".into(),
            depends_on: vec!["dep".into()],
            paths: Vec::new(),
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Worktree,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_wt_reuse-forked','s_wt_reuse',?1,'forked',?2,2,'waiting')",
            params![source, serde_json::to_string(&forked_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_reuse")?;
    assert!(st.drain_timeout("s_wt_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_wt_reuse-forked'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-forked' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(
            ev["files"],
            json!([
                {"path": "old_a.txt", "kind": "add"},
                {"path": "old_b.txt", "kind": "add"},
            ])
        );
        Ok(())
    })?;

    // 3) Partial reusePaths only restores old_a.txt without blindly carrying forward old_b.txt.
    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0 WHERE id IN ('s_wt_reuse-old','s_wt_reuse-forked')",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL WHERE id='s_wt_reuse'",
            [],
        )?;
        let partial_spec = TaskSpec {
            key: "partial".into(),
            title: "任务-partial".into(),
            delivery: "部分文件恢复".into(),
            depends_on: vec!["dep".into()],
            paths: Vec::new(),
            reuse_paths: vec!["old_a.txt".into()],
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Worktree,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_wt_reuse-partial','s_wt_reuse',?1,'partial',?2,3,'waiting')",
            params![source, serde_json::to_string(&partial_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_reuse")?;
    assert!(st.drain_timeout("s_wt_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_wt_reuse-partial'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-partial' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(ev["files"], json!([{"path": "old_a.txt", "kind": "add"}]));
        Ok(())
    })?;

    // 4) If check_resume_dir fails during in-place resume, carried-forward files remain on the new attempt.
    let old_dir: String = st.read(|db| {
        Ok(db.query_row(
            "SELECT dir FROM tasks WHERE id='s_wt_reuse-partial'",
            [],
            |r| r.get(0),
        )?)
    })?;
    git(Path::new(&old_dir), &["checkout", "-b", "broken-branch"])?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL,
                 worker_config='{\"provider\":\"antigravity\",\"model\":null,\"effort\":null}'
             WHERE id='s_wt_reuse'",
            [],
        )?;
        db.execute(
            "UPDATE task_runs SET provider='antigravity' WHERE task='s_wt_reuse-partial'",
            [],
        )?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待依赖', error=NULL WHERE id='s_wt_reuse-partial'",
            [],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_wt_reuse")?;
    assert!(st.drain_timeout("s_wt_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_wt_reuse-partial'",
            [],
        )?;
        assert_eq!(task["state"], "resume_failed", "{task}");
        let att = field(&task, "current_attempt")?;
        let ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_wt_reuse' AND task='s_wt_reuse-partial' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(ev["replace"], true);
        assert_eq!(ev["files"], json!([{"path": "old_a.txt", "kind": "add"}]));
        Ok(())
    })
}

#[test]
fn direct_resume_via_retry_resume_and_wake_task_preserves_baseline_diff_files_and_safety()
-> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("tracked.txt"), "base-line\n")?;
    git(&repo, &["add", "tracked.txt"])?;
    git(&repo, &["commit", "-m", "seed tracked"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let rounds = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let rounds = Arc::clone(&rounds);
        let root_for_mock = root.clone();
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let round = rounds.fetch_add(1, Ordering::SeqCst);
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match round {
                    0 => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("first.txt"), "v1\n")?;
                        fs::write(inv.dir.join("tracked.txt"), "base-line\nround0\n")?;
                        emit(json!({"kind": "thread", "thread": "th-dir-res"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-0",
                            "status": "completed"
                        }));
                        bail!("transient direct failure after edits");
                    }
                    1 => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-res",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_dir_res-work'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true, "missing replace: {ev}");
                            ensure!(
                                ev["files"]
                                    == json!([
                                        {"path": "first.txt", "kind": "add"},
                                        {"path": "tracked.txt", "kind": "update"},
                                    ]),
                                "unexpected retry startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        let live_diff = request(
                            &st_ref,
                            "/coordinator",
                            &json!({
                                "root": root_for_mock,
                                "requirement": "s_dir_res",
                                "action": "diff",
                                "task": "s_dir_res-work",
                            }),
                        )?;
                        let patch = field(&live_diff, "diff")?;
                        ensure!(
                            patch.contains("first.txt") && patch.contains("tracked.txt"),
                            "live diff missing prior edits: {patch}"
                        );
                        fs::write(inv.dir.join("second.txt"), "v2\n")?;
                        st_ref.write_silent(|db| {
                            let _ = board::record_sleep_intent(
                                db,
                                &board::BoardSleepInput {
                                    requirement: "s_dir_res".into(),
                                    task_id: "s_dir_res-work".into(),
                                    after_post_id: Some(0),
                                    reason: "等待人工唤醒验证".into(),
                                    wait_for: vec![board::USER_KEY.to_owned()],
                                },
                            )?;
                            Ok(())
                        })?;
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-1",
                            "status": "completed"
                        }));
                        Ok("进入休眠等待唤醒".into())
                    }
                    2 => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-res",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_dir_res-work'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true, "missing replace: {ev}");
                            ensure!(
                                ev["files"]
                                    == json!([
                                        {"path": "first.txt", "kind": "add"},
                                        {"path": "second.txt", "kind": "add"},
                                        {"path": "tracked.txt", "kind": "update"},
                                    ]),
                                "unexpected wake startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        // No new edits in this resumed turn.
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-2",
                            "status": "completed"
                        }));
                        Ok("唤醒后确认无新增改动".into())
                    }
                    3 => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-res",
                                ..
                            }
                        ));
                        fs::write(inv.dir.join("third.txt"), "v3\n")?;
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-3",
                            "status": "completed"
                        }));
                        Ok("返工追加 third.txt".into())
                    }
                    4 => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-res",
                                ..
                            }
                        ));
                        // Revert all previous edits back to initial working tree state.
                        fs::remove_file(inv.dir.join("first.txt"))?;
                        fs::remove_file(inv.dir.join("second.txt"))?;
                        fs::remove_file(inv.dir.join("third.txt"))?;
                        fs::write(inv.dir.join("tracked.txt"), "base-line\n")?;
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-res",
                            "turnId": "turn-dir-4",
                            "status": "completed"
                        }));
                        Ok("已将全部前序改动恢复原状".into())
                    }
                    other => bail!("unexpected direct resume round {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_dir_res",
            &[("work", TaskWorkspace::Direct, &[], &[])],
        )
    })?;

    let find_task = |st: &Arc<State>| -> Result<Value> {
        let snap = snapshot(st, &root)?;
        snap["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == "s_dir_res-work")
            .cloned()
            .context("missing s_dir_res-work in snapshot")
    };

    // Round 0: initial run fails after modifying files.
    schedule(&st, &root, "s_dir_res")?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    st.read(|db| {
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_dir_res-work'", [])?["state"],
            "failed"
        );
        Ok(())
    })?;

    // Round 1: retry -> inherits beforeTree, edits second.txt, enters sleeping.
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "retry",
            "task": "s_dir_res-work",
        }),
    )?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "sleeping", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(snap["afterTree"].is_null());
        Ok(())
    })?;

    // Round 2: wake-task on sleeping -> no new edits, completes artifact_ready keeping prior diff/files/safety.
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "wake-task",
            "task": "s_dir_res-work",
        }),
    )?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_ne!(snap["afterTree"], initial);
        assert_eq!(
            git(&repo, &["rev-parse", &direct_snapshot_ref(att, "before")])?,
            initial
        );
        Ok(())
    })?;
    let diff2 = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "diff",
            "task": "s_dir_res-work",
        }),
    )?;
    let patch2 = field(&diff2, "diff")?;
    assert!(
        patch2.contains("first.txt")
            && patch2.contains("second.txt")
            && patch2.contains("tracked.txt"),
        "{patch2}"
    );
    let view2 = find_task(&st)?;
    assert_eq!(
        view2["view"]["changedFiles"],
        json!([
            {"path": "first.txt", "repoPath": "first.txt", "kind": "add"},
            {"path": "second.txt", "repoPath": "second.txt", "kind": "add"},
            {"path": "tracked.txt", "repoPath": "tracked.txt", "kind": "update"},
        ])
    );
    assert_eq!(
        view2["view"]["directSafety"],
        json!({
            "canRollback": true,
            "canPromote": true,
            "rolledBack": false,
            "promoted": false,
            "changedCount": 3,
            "paths": ["first.txt", "second.txt", "tracked.txt"],
        })
    );

    // Round 3: wake-task on artifact_ready rework -> adds third.txt cumulatively on original beforeTree.
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "wake-task",
            "task": "s_dir_res-work",
        }),
    )?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    let diff3 = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "diff",
            "task": "s_dir_res-work",
        }),
    )?;
    let patch3 = field(&diff3, "diff")?;
    assert!(
        patch3.contains("first.txt")
            && patch3.contains("second.txt")
            && patch3.contains("third.txt")
            && patch3.contains("tracked.txt"),
        "{patch3}"
    );
    let view3 = find_task(&st)?;
    assert_eq!(
        view3["view"]["changedFiles"],
        json!([
            {"path": "first.txt", "repoPath": "first.txt", "kind": "add"},
            {"path": "second.txt", "repoPath": "second.txt", "kind": "add"},
            {"path": "third.txt", "repoPath": "third.txt", "kind": "add"},
            {"path": "tracked.txt", "repoPath": "tracked.txt", "kind": "update"},
        ])
    );
    assert_eq!(view3["view"]["directSafety"]["changedCount"], json!(4));
    assert_eq!(view3["view"]["directSafety"]["canRollback"], json!(true));

    // Round 4: resume from stopped -> reverts all edits back to initial state, clearing changedFiles & directSafety.
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET state='stopped' WHERE id='s_dir_res'", [])?;
        db.execute(
            "UPDATE tasks SET state='stopped', stage='已停止' WHERE id='s_dir_res-work'",
            [],
        )?;
        Ok(())
    })?;
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "resume",
        }),
    )?;
    assert!(st.drain_timeout("s_dir_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_res-work'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_eq!(snap["afterTree"], initial);
        let files_ev: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_res' AND task='s_dir_res-work' AND attempt=?
               AND json_extract(event,'$.kind')='files'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(files_ev["replace"], true);
        assert_eq!(files_ev["files"], json!([]));
        Ok(())
    })?;
    let view4 = find_task(&st)?;
    assert_eq!(view4["view"]["changedFiles"], json!([]));
    assert_eq!(view4["view"]["directSafety"]["changedCount"], json!(0));
    assert_eq!(view4["view"]["directSafety"]["canRollback"], json!(false));
    assert_eq!(view4["view"]["directSafety"]["canPromote"], json!(false));
    let diff4 = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_res",
            "action": "diff",
            "task": "s_dir_res-work",
        }),
    )?;
    assert_eq!(diff4["diff"], json!(""));
    assert_eq!(diff4["files"], json!([]));
    assert_eq!(rounds.load(Ordering::SeqCst), 5);
    Ok(())
}

#[test]
fn direct_reuse_attempt_preserves_prior_edits_merges_scope_and_keeps_cross_task_fork_isolated()
-> Result<()> {
    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let initial = project::snapshot_working_tree(&repo)?;
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("own_a.txt"), "a\n")?;
                        fs::write(inv.dir.join("peer.txt"), "peer\n")?;
                        st_ref.write_silent(|db| {
                            log(
                                db,
                                "s_dir_reuse",
                                Some("peer"),
                                Some("peer-run"),
                                &json!({"kind": "direct_snapshot"}),
                            )
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-dir-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-old",
                            "turnId": "turn-dir-old-1",
                            "status": "completed"
                        }));
                        Ok("原直改任务完成".into())
                    }
                    "replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_dir_reuse-replaced'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_dir_reuse' AND task='s_dir_reuse-replaced' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true, "missing replace: {ev}");
                            ensure!(
                                ev["files"] == json!([{"path": "own_a.txt", "kind": "add"}]),
                                "unexpected replaced startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        fs::write(inv.dir.join("own_b.txt"), "b\n")?;
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-dir-old",
                            "turnId": "turn-dir-replaced-1",
                            "status": "completed"
                        }));
                        Ok("替换任务新增 own_b.txt".into())
                    }
                    "child" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-dir-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_dir_reuse-child'",
                                [],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                !has_attempt_files_event(
                                    db,
                                    "s_dir_reuse",
                                    "s_dir_reuse-child",
                                    &att,
                                )?,
                                "cross-task forkFrom must not carry forward upstream files"
                            );
                            Ok(())
                        })?;
                        fs::write(inv.dir.join("child.txt"), "child\n")?;
                        emit(json!({"kind": "thread", "thread": "th-dir-child"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("跨任务热派生直改完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_dir_reuse",
            &[("old", TaskWorkspace::Direct, &[], &["own_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_dir_reuse-old'",
            [],
            |r| r.get(0),
        )?)
    })?;

    // 1) Initial direct task finishes with scoped paths due to concurrent peer snapshot.
    schedule(&st, &root, "s_dir_reuse")?;
    assert!(st.drain_timeout("s_dir_reuse", std::time::Duration::from_secs(20)));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_reuse-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_reuse' AND task='s_dir_reuse-old' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_eq!(snap["paths"], json!(["own_a.txt"]));
        Ok(att)
    })?;

    // 2) Replacement task with reuseAttempt inherits beforeTree and merges scope paths.
    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_dir_reuse-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_dir_reuse'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "替换直改任务".into(),
            delivery: "继承原直改基线并扩展范围".into(),
            depends_on: Vec::new(),
            paths: vec!["own_b.txt".into(), "./own_a.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_dir_reuse-replaced','s_dir_reuse',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_dir_reuse")?;
    assert!(st.drain_timeout("s_dir_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_reuse-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_reuse' AND task='s_dir_reuse-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_eq!(snap["paths"], json!(["own_a.txt", "own_b.txt"]));
        Ok(())
    })?;
    let replaced_diff = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_reuse",
            "action": "diff",
            "task": "s_dir_reuse-replaced",
        }),
    )?;
    let replaced_patch = field(&replaced_diff, "diff")?;
    assert!(
        replaced_patch.contains("own_a.txt") && replaced_patch.contains("own_b.txt"),
        "{replaced_patch}"
    );
    assert!(!replaced_patch.contains("peer.txt"), "{replaced_patch}");
    let snap_after_replace = snapshot(&st, &root)?;
    let replaced_view = snap_after_replace["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_dir_reuse-replaced")
        .context("missing replaced task")?;
    assert_eq!(
        replaced_view["view"]["changedFiles"],
        json!([
            {"path": "own_a.txt", "repoPath": "own_a.txt", "kind": "add"},
            {"path": "own_b.txt", "repoPath": "own_b.txt", "kind": "add"},
        ])
    );
    assert_eq!(
        replaced_view["view"]["directSafety"]["changedCount"],
        json!(2)
    );
    assert_eq!(
        replaced_view["view"]["directSafety"]["canRollback"],
        json!(true)
    );

    // 3) Cross-task forkFrom must NOT inherit upstream direct baseline or files.
    let before_child = project::snapshot_working_tree(&repo)?;
    assert_ne!(before_child, initial);
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_dir_reuse'",
            [],
        )?;
        let child_spec = TaskSpec {
            key: "child".into(),
            title: "下游热派生任务".into(),
            delivery: "不继承上游直改基线".into(),
            depends_on: vec!["replaced".into()],
            paths: vec!["child.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: Some("replaced".into()),
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_dir_reuse-child','s_dir_reuse',?1,'child',?2,2,'waiting')",
            params![source, serde_json::to_string(&child_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_dir_reuse")?;
    assert!(st.drain_timeout("s_dir_reuse", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_dir_reuse-child'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_dir_reuse' AND task='s_dir_reuse-child' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], before_child);
        assert_ne!(snap["beforeTree"], initial);
        Ok(())
    })?;
    let child_diff = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_dir_reuse",
            "action": "diff",
            "task": "s_dir_reuse-child",
        }),
    )?;
    let child_patch = field(&child_diff, "diff")?;
    assert!(child_patch.contains("child.txt"), "{child_patch}");
    assert!(
        !child_patch.contains("own_a.txt")
            && !child_patch.contains("own_b.txt")
            && !child_patch.contains("peer.txt"),
        "{child_patch}"
    );
    Ok(())
}

#[test]
fn direct_new_task_session_rollback_and_missing_tree_capture_fresh_baseline() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let initial = project::snapshot_working_tree(&repo)?;
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    let fresh_rounds = Arc::new(AtomicUsize::new(0));
    let rb_rounds = Arc::new(AtomicUsize::new(0));
    {
        let state_slot = Arc::clone(&state_slot);
        let fresh_rounds = Arc::clone(&fresh_rounds);
        let rb_rounds = Arc::clone(&rb_rounds);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "fresh_k" => {
                        let round = fresh_rounds.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(matches!(session, process::AgentSession::New));
                            fs::write(inv.dir.join("prior_fresh.txt"), "prior\n")?;
                            emit(json!({"kind": "thread", "thread": "th-dir-fresh-0"}));
                            emit(json!({"kind": "turn_received"}));
                            Ok("首轮完成".into())
                        } else {
                            ensure!(round == 1);
                            ensure!(matches!(session, process::AgentSession::New));
                            st_ref.read(|db| -> Result<()> {
                                let att: String = db.query_row(
                                    "SELECT current_attempt FROM tasks WHERE id='s_fresh-fresh_k'",
                                    [],
                                    |r| r.get(0),
                                )?;
                                ensure!(
                                    !has_attempt_files_event(
                                        db,
                                        "s_fresh",
                                        "s_fresh-fresh_k",
                                        &att,
                                    )?,
                                    "new-task-session must not carry forward old files"
                                );
                                Ok(())
                            })?;
                            fs::write(inv.dir.join("after_fresh.txt"), "after\n")?;
                            emit(json!({"kind": "thread", "thread": "th-dir-fresh-1"}));
                            emit(json!({"kind": "turn_received"}));
                            Ok("新会话完成".into())
                        }
                    }
                    "rb_k" => {
                        let round = rb_rounds.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(matches!(session, process::AgentSession::New));
                            fs::write(inv.dir.join("rb_file.txt"), "rollback-me\n")?;
                            emit(json!({"kind": "thread", "thread": "th-dir-rb"}));
                            emit(json!({"kind": "turn_received"}));
                            Ok("写入待回滚文件".into())
                        } else {
                            ensure!(round == 1);
                            ensure!(matches!(
                                session,
                                process::AgentSession::Resume {
                                    thread: "th-dir-rb",
                                    ..
                                }
                            ));
                            st_ref.read(|db| -> Result<()> {
                                let att: String = db.query_row(
                                    "SELECT current_attempt FROM tasks WHERE id='s_rb_res-rb_k'",
                                    [],
                                    |r| r.get(0),
                                )?;
                                ensure!(
                                    !has_attempt_files_event(
                                        db,
                                        "s_rb_res",
                                        "s_rb_res-rb_k",
                                        &att,
                                    )?,
                                    "rolled-back direct task must not carry forward old files"
                                );
                                Ok(())
                            })?;
                            emit(json!({"kind": "turn_received"}));
                            Ok("回滚后唤醒确认无新增改动".into())
                        }
                    }
                    "missing_k" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-dir-missing",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_missing-missing_k'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_missing' AND task='s_missing-missing_k' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(ev["replace"] == true && ev["files"] == json!([]), "{ev}");
                            Ok(())
                        })?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("树对象缺失降级完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));

    refresh_meta(&st, &root)?;

    // A) new-task-session (fresh_session=1) captures a new beforeTree and does not carry forward old files.
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_fresh",
            &[("fresh_k", TaskWorkspace::Direct, &[], &[])],
        )
    })?;
    schedule(&st, &root, "s_fresh")?;
    assert!(st.drain_timeout("s_fresh", std::time::Duration::from_secs(20)));
    let tree_after_prior_fresh = project::snapshot_working_tree(&repo)?;
    assert_ne!(tree_after_prior_fresh, initial);
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET state='paused' WHERE id='s_fresh'", [])?;
        db.execute(
            "UPDATE tasks SET state='resume_failed', stage='会话恢复暂停' WHERE id='s_fresh-fresh_k'",
            [],
        )?;
        Ok(())
    })?;
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_fresh",
            "action": "new-task-session",
            "task": "s_fresh-fresh_k",
        }),
    )?;
    assert!(st.drain_timeout("s_fresh", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fresh-fresh_k'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_fresh' AND task='s_fresh-fresh_k' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], tree_after_prior_fresh);
        assert_ne!(snap["beforeTree"], initial);
        Ok(())
    })?;
    let fresh_diff = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_fresh",
            "action": "diff",
            "task": "s_fresh-fresh_k",
        }),
    )?;
    let fresh_patch = field(&fresh_diff, "diff")?;
    assert!(fresh_patch.contains("after_fresh.txt"), "{fresh_patch}");
    assert!(!fresh_patch.contains("prior_fresh.txt"), "{fresh_patch}");

    // B) Rolled-back direct task (direct_rollback) recaptures baseline on wake-task and skips carry-forward.
    let pre_rb_tree = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_rb_res",
            &[("rb_k", TaskWorkspace::Direct, &[], &[])],
        )
    })?;
    schedule(&st, &root, "s_rb_res")?;
    assert!(st.drain_timeout("s_rb_res", std::time::Duration::from_secs(20)));
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_rb_res",
            "action": "rollback-direct-task",
            "task": "s_rb_res-rb_k",
        }),
    )?;
    assert!(!repo.join("rb_file.txt").exists());
    // External edit after rollback must become part of the new baseline, not attributed to rb_k.
    fs::write(repo.join("external_after_rb.txt"), "user-edit\n")?;
    let post_rb_tree = project::snapshot_working_tree(&repo)?;
    assert_ne!(post_rb_tree, pre_rb_tree);
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_rb_res",
            "action": "wake-task",
            "task": "s_rb_res-rb_k",
        }),
    )?;
    assert!(st.drain_timeout("s_rb_res", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_rb_res-rb_k'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_rb_res' AND task='s_rb_res-rb_k' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], post_rb_tree);
        assert_eq!(snap["afterTree"], post_rb_tree);
        assert_ne!(snap["beforeTree"], pre_rb_tree);
        Ok(())
    })?;
    let rb_diff = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_rb_res",
            "action": "diff",
            "task": "s_rb_res-rb_k",
        }),
    )?;
    assert_eq!(rb_diff["diff"], json!(""));
    let snap_rb = snapshot(&st, &root)?;
    let rb_view = snap_rb["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_rb_res-rb_k")
        .context("missing s_rb_res-rb_k")?;
    assert_eq!(rb_view["view"]["changedFiles"], json!([]));
    assert_eq!(rb_view["view"]["directSafety"]["changedCount"], json!(0));

    // C) Missing inherited beforeTree git object safely degrades to fresh snapshot_working_tree.
    let expected_fallback_tree = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_missing",
            &[("missing_k", TaskWorkspace::Direct, &[], &[])],
        )?;
        db.execute(
            "UPDATE tasks SET current_attempt='att-missing', dir=?1 WHERE id='s_missing-missing_k'",
            [&root],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-missing','s_missing-missing_k','th-dir-missing','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_missing",
            Some("s_missing-missing_k"),
            Some("att-missing"),
            &json!({
                "kind": "direct_snapshot",
                "beforeTree": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
                "afterTree": Value::Null,
            }),
        )?;
        log(
            db,
            "s_missing",
            Some("s_missing-missing_k"),
            Some("att-missing"),
            &json!({
                "kind": "files",
                "files": [{"path": "stale.txt", "kind": "add"}],
                "replace": true,
            }),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_missing")?;
    assert!(st.drain_timeout("s_missing", std::time::Duration::from_secs(20)));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_missing-missing_k'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_missing' AND task='s_missing-missing_k' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], expected_fallback_tree);
        assert_eq!(snap["afterTree"], expected_fallback_tree);
        Ok(())
    })?;
    let snap_missing = snapshot(&st, &root)?;
    let missing_view = snap_missing["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_missing-missing_k")
        .context("missing s_missing-missing_k")?;
    assert_eq!(missing_view["view"]["changedFiles"], json!([]));
    Ok(())
}

#[test]
fn direct_resume_preserves_concurrent_path_isolation() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, base, mut st) = init_worker_test_repo()?;
    let initial = project::snapshot_working_tree(&repo)?;
    let gate = Arc::new(MockGate::new());
    let a_rounds = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        let a_rounds = Arc::clone(&a_rounds);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, cancel, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let key = field(&tail, "key")?.to_owned();
                match key.as_str() {
                    "a" => {
                        let round = a_rounds.fetch_add(1, Ordering::SeqCst);
                        if round == 0 {
                            ensure!(matches!(session, process::AgentSession::New));
                            fs::create_dir_all(inv.dir.join("dir_a"))?;
                            fs::write(inv.dir.join("dir_a/one.txt"), "a1\n")?;
                            emit(json!({"kind": "thread", "thread": "th-iso-a"}));
                            emit(json!({"kind": "turn_received"}));
                            Ok("a 首轮完成".into())
                        } else {
                            ensure!(round == 1);
                            ensure!(matches!(
                                session,
                                process::AgentSession::Resume {
                                    thread: "th-iso-a",
                                    ..
                                }
                            ));
                            started_tx.send("a".to_owned())?;
                            gate.wait("a", cancel)?;
                            fs::write(inv.dir.join("dir_a/two.txt"), "a2\n")?;
                            emit(json!({"kind": "turn_received"}));
                            Ok("a 恢复追加完成".into())
                        }
                    }
                    "b" => {
                        fs::create_dir_all(inv.dir.join("dir_b"))?;
                        fs::write(inv.dir.join("dir_b/peer.txt"), "b1\n")?;
                        emit(json!({"kind": "thread", "thread": "th-iso-b"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("b 完成".into())
                    }
                    "c" => {
                        started_tx.send("c".to_owned())?;
                        gate.wait("c", cancel)?;
                        fs::create_dir_all(inv.dir.join("dir_c"))?;
                        fs::write(inv.dir.join("dir_c/c.txt"), "c1\n")?;
                        emit(json!({"kind": "thread", "thread": "th-iso-c"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("c 完成".into())
                    }
                    "overlap" => {
                        fs::create_dir_all(inv.dir.join("dir_a"))?;
                        fs::write(inv.dir.join("dir_a/sub.txt"), "sub\n")?;
                        emit(json!({"kind": "thread", "thread": "th-iso-overlap"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("overlap 完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(15);

    // 1) Run task a solo first (records beforeTree=initial, paths=None).
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_iso_a",
            &[("a", TaskWorkspace::Direct, &[], &["dir_a/"])],
        )
    })?;
    schedule(&st, &root, "s_iso_a")?;
    assert!(st.drain_timeout("s_iso_a", timeout));

    // 2) Run disjoint task b after a completes (adds a direct_snapshot after a's snapshot).
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_iso_b",
            &[("b", TaskWorkspace::Direct, &[], &["dir_b/"])],
        )
    })?;
    schedule(&st, &root, "s_iso_b")?;
    assert!(st.drain_timeout("s_iso_b", timeout));

    // 3) Wake task a to resume, then concurrently schedule disjoint c and overlapping overlap.
    let _ = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_iso_a",
            "action": "wake-task",
            "task": "s_iso_a-a",
        }),
    )?;
    assert_eq!(started_rx.recv_timeout(timeout)?, "a");

    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_iso_c",
            &[
                ("c", TaskWorkspace::Direct, &[], &["dir_c/"]),
                ("overlap", TaskWorkspace::Direct, &[], &["dir_a/sub.txt"]),
            ],
        )
    })?;
    schedule(&st, &root, "s_iso_c")?;
    assert_eq!(started_rx.recv_timeout(timeout)?, "c");

    // Overlapping direct task must remain serialized behind resuming task a.
    st.read(|db| {
        let ov = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_iso_c-overlap'",
            [],
        )?;
        assert_eq!(ov["state"], "waiting", "{ov}");
        assert_eq!(ov["stage"], "等待主工作区释放", "{ov}");
        Ok(())
    })?;

    gate.release("a");
    gate.release("c");
    assert!(st.drain_timeout("s_iso_a", timeout));
    assert!(st.drain_timeout("s_iso_c", timeout));

    st.read(|db| -> Result<()> {
        let a = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_iso_a-a'",
            [],
        )?;
        assert_eq!(a["state"], "artifact_ready", "{a}");
        let a_att = field(&a, "current_attempt")?;
        let a_snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_iso_a' AND task='s_iso_a-a' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [a_att],
            |r| r.get(0),
        )?;
        assert_eq!(a_snap["beforeTree"], initial);
        assert_eq!(a_snap["paths"], json!(["dir_a"]));
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_iso_c-c'", [])?["state"],
            "artifact_ready"
        );
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_iso_c-overlap'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })?;

    let diff_a = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_iso_a",
            "action": "diff",
            "task": "s_iso_a-a",
        }),
    )?;
    let patch_a = field(&diff_a, "diff")?;
    assert!(
        patch_a.contains("dir_a/one.txt") && patch_a.contains("dir_a/two.txt"),
        "{patch_a}"
    );
    assert!(
        !patch_a.contains("dir_b/peer.txt")
            && !patch_a.contains("dir_c/c.txt")
            && !patch_a.contains("dir_a/sub.txt"),
        "{patch_a}"
    );

    let diff_c = request(
        &st,
        "/coordinator",
        &json!({
            "root": root,
            "requirement": "s_iso_c",
            "action": "diff",
            "task": "s_iso_c-c",
        }),
    )?;
    let patch_c = field(&diff_c, "diff")?;
    assert!(patch_c.contains("dir_c/c.txt"), "{patch_c}");
    assert!(
        !patch_c.contains("dir_a/") && !patch_c.contains("dir_b/"),
        "{patch_c}"
    );

    let snap = snapshot(&st, &root)?;
    let find_task = |tid: &str| -> Result<Value> {
        snap["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == tid)
            .cloned()
            .with_context(|| format!("missing {tid}"))
    };
    let a_view = find_task("s_iso_a-a")?;
    assert_eq!(
        a_view["view"]["changedFiles"],
        json!([
            {"path": "dir_a/one.txt", "repoPath": "dir_a/one.txt", "kind": "add"},
            {"path": "dir_a/two.txt", "repoPath": "dir_a/two.txt", "kind": "add"},
        ])
    );
    assert_eq!(
        a_view["view"]["directSafety"]["paths"],
        json!(["dir_a/one.txt", "dir_a/two.txt"])
    );
    let c_view = find_task("s_iso_c-c")?;
    assert_eq!(
        c_view["view"]["changedFiles"],
        json!([{"path": "dir_c/c.txt", "repoPath": "dir_c/c.txt", "kind": "add"}])
    );
    let ov_view = find_task("s_iso_c-overlap")?;
    assert_eq!(
        ov_view["view"]["changedFiles"],
        json!([{"path": "dir_a/sub.txt", "repoPath": "dir_a/sub.txt", "kind": "add"}])
    );
    Ok(())
}

#[test]
fn direct_fork_retry_prefers_current_attempt_snapshot_over_parent_fork_fallback() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let fk1_rounds = Arc::new(AtomicUsize::new(0));
    let fk2_rounds = Arc::new(AtomicUsize::new(0));
    let fk3_rounds = Arc::new(AtomicUsize::new(0));
    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let fk1_rounds = Arc::clone(&fk1_rounds);
        let fk2_rounds = Arc::clone(&fk2_rounds);
        let fk3_rounds = Arc::clone(&fk3_rounds);
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "forked1" => {
                        let round = fk1_rounds.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-parent-1",
                                ..
                            }
                        ));
                        if round == 0 {
                            // Fail before writing thread/task_runs while keeping an unlisted edit.
                            fs::write(inv.dir.join("unlisted_extra.txt"), "extra\n")?;
                            bail!("failed before writing thread");
                        }
                        ensure!(round == 1);
                        fs::write(inv.dir.join("declared.txt"), "decl\n")?;
                        emit(json!({"kind": "thread", "thread": "th-forked-1"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("fork1 重试完成".into())
                    }
                    "forked2" => {
                        let round = fk2_rounds.fetch_add(1, Ordering::SeqCst);
                        match round {
                            0 => {
                                ensure!(matches!(
                                    session,
                                    process::AgentSession::Fork {
                                        thread: "th-parent-2",
                                        ..
                                    }
                                ));
                                emit(json!({"kind": "thread", "thread": "th-fk2-overflow"}));
                                fs::write(inv.dir.join("extra_rollover.txt"), "roll\n")?;
                                bail!("ContextWindowExceeded");
                            }
                            1 => {
                                // Compact rollover cleared task_runs; fail before opening a new thread.
                                ensure!(matches!(session, process::AgentSession::New));
                                bail!("compact turn failed before new thread");
                            }
                            2 => {
                                ensure!(matches!(
                                    session,
                                    process::AgentSession::Fork {
                                        thread: "th-parent-2",
                                        ..
                                    }
                                ));
                                emit(json!({"kind": "thread", "thread": "th-fk2-retry"}));
                                emit(json!({"kind": "turn_received"}));
                                Ok("fork2 滚动失败后重试完成".into())
                            }
                            other => bail!("unexpected forked2 round {other}"),
                        }
                    }
                    "forked3" => {
                        let round = fk3_rounds.fetch_add(1, Ordering::SeqCst);
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-parent-3",
                                ..
                            }
                        ));
                        if round == 0 {
                            fs::write(inv.dir.join("after_rb_fork.txt"), "fresh-edit\n")?;
                            bail!("failed before thread after fresh baseline");
                        }
                        ensure!(round == 1);
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_fk3-forked3'",
                                [],
                                |r| r.get(0),
                            )?;
                            let ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_fk3' AND task='s_fk3-forked3' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [att],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                ev["files"]
                                    == json!([{"path": "after_rb_fork.txt", "kind": "add"}]),
                                "unexpected forked3 startup files: {ev}"
                            );
                            Ok(())
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-fk3-retry"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("fork3 重试完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    let timeout = std::time::Duration::from_secs(20);

    // Subcase 1: Fork attempt wrote direct_snapshot and failed before task_runs -> retry prefers current_attempt.
    fs::write(repo.join("parent_out.txt"), "from-parent\n")?;
    let parent1_after = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s_fk1", &[])?;
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fk1' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = TaskSpec {
            key: "old1".into(),
            title: "父直改1".into(),
            delivery: "父直改1".into(),
            depends_on: Vec::new(),
            paths: vec!["old_only.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        let fork_spec = TaskSpec {
            key: "forked1".into(),
            title: "派生直改1".into(),
            delivery: "派生直改1".into(),
            depends_on: Vec::new(),
            paths: vec!["declared.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some("att-parent-1".into()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_fk1-old1','s_fk1',?1,'old1',?2,0,'artifact_ready',1,'att-parent-1',?3)",
            params![src, serde_json::to_string(&old_spec)?, root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_fk1-forked1','s_fk1',?1,'forked1',?2,1,'waiting',1)",
            params![src, serde_json::to_string(&fork_spec)?],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-parent-1','s_fk1-old1','th-parent-1','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_fk1",
            Some("s_fk1-old1"),
            Some("att-parent-1"),
            &json!({"kind": "turn_status", "thread": "th-parent-1", "turnId": "turn-parent-1", "status": "completed"}),
        )?;
        log(
            db,
            "s_fk1",
            Some("s_fk1-old1"),
            Some("att-parent-1"),
            &json!({"kind": "direct_snapshot", "beforeTree": initial, "afterTree": parent1_after}),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_fk1")?;
    assert!(st.drain_timeout("s_fk1", timeout));
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk1-forked1'",
            [],
        )?;
        assert_eq!(row["state"], "resume_failed", "{row}");
        let att = field(&row, "current_attempt")?;
        let runs: i64 = db.query_row(
            "SELECT count(*) FROM task_runs WHERE attempt=?",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(runs, 0, "round 0 must have no task_runs row");
        Ok(())
    })?;
    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk1", "action": "retry", "task": "s_fk1-forked1"}),
    )?;
    assert!(st.drain_timeout("s_fk1", timeout));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk1-forked1'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_fk1' AND task='s_fk1-forked1' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(
            snap.get("paths").is_none(),
            "current_attempt snapshot must not self-trigger concurrent clipping: {snap}"
        );
        Ok(())
    })?;
    let diff1 = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk1", "action": "diff", "task": "s_fk1-forked1"}),
    )?;
    let patch1 = field(&diff1, "diff")?;
    assert!(
        patch1.contains("parent_out.txt")
            && patch1.contains("unlisted_extra.txt")
            && patch1.contains("declared.txt"),
        "{patch1}"
    );
    let snap1 = snapshot(&st, &root)?;
    let fk1_view = snap1["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_fk1-forked1")
        .context("missing s_fk1-forked1")?;
    assert_eq!(
        fk1_view["view"]["changedFiles"],
        json!([
            {"path": "declared.txt", "repoPath": "declared.txt", "kind": "add"},
            {"path": "parent_out.txt", "repoPath": "parent_out.txt", "kind": "add"},
            {"path": "unlisted_extra.txt", "repoPath": "unlisted_extra.txt", "kind": "add"},
        ])
    );

    // Subcase 2: Fork attempt triggers compact rollover (clear_attempt_task_run) then fails -> retry uses current_attempt.
    let base2_tree = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s_fk2", &[])?;
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fk2' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = TaskSpec {
            key: "old2".into(),
            title: "父直改2".into(),
            delivery: "父直改2".into(),
            depends_on: Vec::new(),
            paths: vec!["declared2.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        let fork_spec = TaskSpec {
            key: "forked2".into(),
            title: "派生直改2".into(),
            delivery: "派生直改2".into(),
            depends_on: Vec::new(),
            paths: vec!["declared2.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some("att-parent-2".into()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_fk2-old2','s_fk2',?1,'old2',?2,0,'artifact_ready',1,'att-parent-2',?3)",
            params![src, serde_json::to_string(&old_spec)?, root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_fk2-forked2','s_fk2',?1,'forked2',?2,1,'waiting',1)",
            params![src, serde_json::to_string(&fork_spec)?],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-parent-2','s_fk2-old2','th-parent-2','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_fk2",
            Some("s_fk2-old2"),
            Some("att-parent-2"),
            &json!({"kind": "turn_status", "thread": "th-parent-2", "turnId": "turn-parent-2", "status": "completed"}),
        )?;
        log(
            db,
            "s_fk2",
            Some("s_fk2-old2"),
            Some("att-parent-2"),
            &json!({"kind": "direct_snapshot", "beforeTree": base2_tree, "afterTree": base2_tree}),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_fk2")?;
    assert!(st.drain_timeout("s_fk2", timeout));
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk2-forked2'",
            [],
        )?;
        assert_eq!(row["state"], "failed", "{row}");
        let att = field(&row, "current_attempt")?;
        let runs: i64 = db.query_row(
            "SELECT count(*) FROM task_runs WHERE attempt=?",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(runs, 0, "rollover must have cleared task_runs");
        Ok(())
    })?;
    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk2", "action": "retry", "task": "s_fk2-forked2"}),
    )?;
    assert!(st.drain_timeout("s_fk2", timeout));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk2-forked2'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_fk2' AND task='s_fk2-forked2' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], base2_tree);
        assert!(
            snap.get("paths").is_none(),
            "rollover retry must not self-trigger concurrent clipping: {snap}"
        );
        Ok(())
    })?;
    let diff2 = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk2", "action": "diff", "task": "s_fk2-forked2"}),
    )?;
    assert!(field(&diff2, "diff")?.contains("extra_rollover.txt"));

    // Subcase 3: Parent attempt had direct_rollback; Fork current_attempt captured fresh baseline,
    // edited after_rb_fork.txt, and failed before task_runs -> retry keeps current_attempt baseline.
    let fresh3_tree = project::snapshot_working_tree(&repo)?;
    st.write(&root, |db| {
        seed_workspace_session(db, &root, &base, "s_fk3", &[])?;
        let src: i64 = db.query_row(
            "SELECT id FROM messages WHERE requirement='s_fk3' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        let old_spec = TaskSpec {
            key: "old3".into(),
            title: "父直改3".into(),
            delivery: "父直改3".into(),
            depends_on: Vec::new(),
            paths: vec!["after_rb_fork.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        let fork_spec = TaskSpec {
            key: "forked3".into(),
            title: "派生直改3".into(),
            delivery: "派生直改3".into(),
            depends_on: Vec::new(),
            paths: vec!["after_rb_fork.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some("att-parent-3".into()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled,current_attempt,dir)
             VALUES('s_fk3-old3','s_fk3',?1,'old3',?2,0,'artifact_ready',1,'att-parent-3',?3)",
            params![src, serde_json::to_string(&old_spec)?, root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('s_fk3-forked3','s_fk3',?1,'forked3',?2,1,'waiting',1)",
            params![src, serde_json::to_string(&fork_spec)?],
        )?;
        db.execute(
            "INSERT INTO task_runs(attempt,task,thread,untracked,inputs,provider)
             VALUES('att-parent-3','s_fk3-old3','th-parent-3','','[]','codex')",
            [],
        )?;
        log(
            db,
            "s_fk3",
            Some("s_fk3-old3"),
            Some("att-parent-3"),
            &json!({"kind": "turn_status", "thread": "th-parent-3", "turnId": "turn-parent-3", "status": "completed"}),
        )?;
        log(
            db,
            "s_fk3",
            Some("s_fk3-old3"),
            Some("att-parent-3"),
            &json!({"kind": "direct_snapshot", "beforeTree": initial, "afterTree": fresh3_tree}),
        )?;
        log(
            db,
            "s_fk3",
            Some("s_fk3-old3"),
            Some("att-parent-3"),
            &json!({"kind": "direct_rollback", "beforeTree": initial, "afterTree": fresh3_tree, "force": false, "paths": []}),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_fk3")?;
    assert!(st.drain_timeout("s_fk3", timeout));
    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk3", "action": "retry", "task": "s_fk3-forked3"}),
    )?;
    assert!(st.drain_timeout("s_fk3", timeout));
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_fk3-forked3'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_fk3' AND task='s_fk3-forked3' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], fresh3_tree);
        assert_ne!(snap["afterTree"], fresh3_tree);
        Ok(())
    })?;
    let diff3 = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_fk3", "action": "diff", "task": "s_fk3-forked3"}),
    )?;
    assert!(field(&diff3, "diff")?.contains("after_rb_fork.txt"));
    let snap3 = snapshot(&st, &root)?;
    let fk3_view = snap3["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_fk3-forked3")
        .context("missing s_fk3-forked3")?;
    assert_eq!(
        fk3_view["view"]["changedFiles"],
        json!([{"path": "after_rb_fork.txt", "repoPath": "after_rb_fork.txt", "kind": "add"}])
    );
    assert_eq!(fk3_view["view"]["directSafety"]["canRollback"], json!(true));
    assert_eq!(fk1_rounds.load(Ordering::SeqCst), 2);
    assert_eq!(fk2_rounds.load(Ordering::SeqCst), 3);
    assert_eq!(fk3_rounds.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn direct_reuse_attempt_from_solo_task_preserves_both_scopes_under_concurrent_clipping_and_ops()
-> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let gate = Arc::new(MockGate::new());
    let (signal_tx, signal_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, cancel, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                match field(&tail, "key")? {
                    "old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                        fs::write(inv.dir.join("old_unlisted.txt"), "old-unlisted\n")?;
                        emit(json!({"kind": "thread", "thread": "th-clip-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-clip-old",
                            "turnId": "turn-clip-old",
                            "status": "completed"
                        }));
                        Ok("单跑原任务完成".into())
                    }
                    "replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-clip-old",
                                ..
                            }
                        ));
                        signal_tx.send("replaced_started".to_owned())?;
                        gate.wait("replaced_write", cancel)?;
                        fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                        signal_tx.send("replaced_written".to_owned())?;
                        gate.wait("replaced_finish", cancel)?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("替换任务新增 new_b.txt".into())
                    }
                    "peer" => {
                        fs::write(inv.dir.join("peer.txt"), "peer-only\n")?;
                        signal_tx.send("peer_written".to_owned())?;
                        gate.wait("peer_finish", cancel)?;
                        emit(json!({"kind": "thread", "thread": "th-clip-peer"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("并发任务完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(20);

    // 1) Solo direct task completes without narrowed paths.
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_clip",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_clip-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_clip")?;
    assert!(st.drain_timeout("s_clip", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_clip-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_clip' AND task='s_clip-old' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(snap.get("paths").is_none());
        Ok(att)
    })?;

    // 2) Replace with bounded narrow paths (only new_b.txt) and start alone so opening snapshot records clipPaths.
    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_clip-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_clip'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "替换直改任务".into(),
            delivery: "继承原单跑基线并新增文件".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_clip-replaced','s_clip',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_clip")?;
    assert_eq!(signal_rx.recv_timeout(timeout)?, "replaced_started");

    st.read(|db| -> Result<()> {
        let att: String = db.query_row(
            "SELECT current_attempt FROM tasks WHERE id='s_clip-replaced'",
            [],
            |r| r.get(0),
        )?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_clip' AND task='s_clip-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(snap.get("paths").is_none(), "{snap}");
        let clip_paths: Vec<&str> = snap["clipPaths"]
            .as_array()
            .context("missing clipPaths")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(clip_paths.contains(&"old_a.txt"), "{clip_paths:?}");
        assert!(clip_paths.contains(&"old_unlisted.txt"), "{clip_paths:?}");
        assert!(clip_paths.contains(&"new_b.txt"), "{clip_paths:?}");
        Ok(())
    })?;

    // Rival targeting source task's path must be serialized by running clipPaths scope.
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_rival",
            &[("rival", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )
    })?;
    schedule(&st, &root, "s_rival")?;
    st.read(|db| {
        let rival = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_rival-rival'",
            [],
        )?;
        assert_eq!(rival["state"], "waiting", "{rival}");
        assert_eq!(rival["stage"], "等待主工作区释放", "{rival}");
        Ok(())
    })?;
    st.write(&root, |db| {
        db.execute("UPDATE tasks SET enabled=0 WHERE id='s_rival-rival'", [])?;
        db.execute("UPDATE sessions SET state='stopped' WHERE id='s_rival'", [])?;
        Ok(())
    })?;

    // Disjoint peer starts concurrently while replaced is running.
    st.write(&root, |db| {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_peer",
            &[("peer", TaskWorkspace::Direct, &[], &["peer.txt"])],
        )
    })?;
    schedule(&st, &root, "s_peer")?;
    assert_eq!(signal_rx.recv_timeout(timeout)?, "peer_written");

    gate.release("replaced_write");
    assert_eq!(signal_rx.recv_timeout(timeout)?, "replaced_written");

    // Live /diff must use clipPaths: includes source edits + new edit, excludes peer.txt.
    let live_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "diff", "task": "s_clip-replaced"}),
    )?;
    let live_patch = field(&live_diff, "diff")?;
    assert!(
        live_patch.contains("old_a.txt")
            && live_patch.contains("old_unlisted.txt")
            && live_patch.contains("new_b.txt"),
        "{live_patch}"
    );
    assert!(!live_patch.contains("peer.txt"), "{live_patch}");
    let live_index = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "diff", "task": "s_clip-replaced", "indexOnly": true}),
    )?;
    let mut live_paths: Vec<&str> = live_index["files"]
        .as_array()
        .context("files array")?
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    live_paths.sort();
    assert_eq!(live_paths, vec!["new_b.txt", "old_a.txt", "old_unlisted.txt"]);

    gate.release("replaced_finish");
    gate.release("peer_finish");
    assert!(st.drain_timeout("s_clip", timeout));
    assert!(st.drain_timeout("s_peer", timeout));

    // Completed snapshot, /diff, changedFiles, promote-direct, and rollback-direct-task all preserve both scopes.
    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_clip-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_clip' AND task='s_clip-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert!(snap.get("clipPaths").is_none(), "{snap}");
        assert!(snap.get("turnBeforeTree").is_none(), "{snap}");
        let mut paths: Vec<&str> = snap["paths"]
            .as_array()
            .context("final paths")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["new_b.txt", "old_a.txt", "old_unlisted.txt"]);
        Ok(())
    })?;

    let done_diff = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "diff", "task": "s_clip-replaced"}),
    )?;
    let done_patch = field(&done_diff, "diff")?;
    assert!(
        done_patch.contains("old_a.txt")
            && done_patch.contains("old_unlisted.txt")
            && done_patch.contains("new_b.txt"),
        "{done_patch}"
    );
    assert!(!done_patch.contains("peer.txt"), "{done_patch}");

    let snap_done = snapshot(&st, &root)?;
    let replaced_view = snap_done["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_clip-replaced")
        .context("missing s_clip-replaced")?;
    assert_eq!(
        replaced_view["view"]["changedFiles"],
        json!([
            {"path": "new_b.txt", "repoPath": "new_b.txt", "kind": "add"},
            {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
            {"path": "old_unlisted.txt", "repoPath": "old_unlisted.txt", "kind": "add"},
        ])
    );

    let promoted = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "promote-direct", "task": "s_clip-replaced"}),
    )?;
    let cand_sha = field(&promoted, "candidate")?.to_owned();
    assert!(st.drain_timeout("s_clip", timeout));
    let mut cand_files: Vec<String> = git(&repo, &["diff", "--name-only", &base, &cand_sha])?
        .lines()
        .map(str::to_owned)
        .collect();
    cand_files.sort();
    assert_eq!(cand_files, vec!["new_b.txt", "old_a.txt", "old_unlisted.txt"]);

    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_clip", "action": "rollback-direct-task", "task": "s_clip-replaced"}),
    )?;
    assert!(!repo.join("old_a.txt").exists());
    assert!(!repo.join("old_unlisted.txt").exists());
    assert!(!repo.join("new_b.txt").exists());
    assert!(repo.join("peer.txt").is_file());
    Ok(())
}

#[test]
fn direct_reuse_attempt_whole_repo_replacement_over_narrow_baseline_keeps_new_and_old_changes()
-> Result<()> {
    let cases: [(&str, Vec<String>); 2] = [
        ("empty", Vec::new()),
        ("dot", vec![".".to_owned()]),
    ];

    for (label, whole_paths) in cases {
        let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
        fs::write(repo.join("base.txt"), "base\n")?;
        git(&repo, &["add", "base.txt"])?;
        git(&repo, &["commit", "-m", "seed base"])?;
        let base = git(&repo, &["rev-parse", "HEAD"])?;
        let initial = project::snapshot_working_tree(&repo)?;

        let gate = Arc::new(MockGate::new());
        let (written_tx, written_rx) = std::sync::mpsc::channel();
        let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
        {
            let gate = Arc::clone(&gate);
            let state_slot = Arc::clone(&state_slot);
            Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
                move |_, inv, session, _, _, cancel, emit| {
                    let tail: Value = serde_json::from_str(
                        inv.prompt.lines().last().context("missing tail json")?,
                    )?;
                    let st_ref = state_slot
                        .get()
                        .and_then(std::sync::Weak::upgrade)
                        .context("missing test state")?;
                    match field(&tail, "key")? {
                        "old" => {
                            ensure!(matches!(session, process::AgentSession::New));
                            fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                            fs::write(inv.dir.join("peer.txt"), "historical-peer\n")?;
                            st_ref.write_silent(|db| {
                                log(
                                    db,
                                    "s_whole",
                                    Some("peer"),
                                    Some("peer-run"),
                                    &json!({"kind": "direct_snapshot"}),
                                )
                            })?;
                            emit(json!({"kind": "thread", "thread": "th-whole-old"}));
                            emit(json!({"kind": "turn_received"}));
                            emit(json!({
                                "kind": "turn_status",
                                "thread": "th-whole-old",
                                "turnId": "turn-whole-old",
                                "status": "completed"
                            }));
                            Ok("窄范围原任务完成".into())
                        }
                        "replaced" => {
                            ensure!(matches!(
                                session,
                                process::AgentSession::Resume {
                                    thread: "th-whole-old",
                                    ..
                                }
                            ));
                            fs::write(inv.dir.join("outside_new.txt"), "outside-edit\n")?;
                            written_tx.send(())?;
                            gate.wait("finish", cancel)?;
                            emit(json!({"kind": "turn_received"}));
                            Ok("整仓替换任务完成".into())
                        }
                        other => bail!("unexpected key {other}"),
                    }
                },
            ));
        }
        let _ = state_slot.set(Arc::downgrade(&st));
        refresh_meta(&st, &root)?;

        let timeout = std::time::Duration::from_secs(20);
        let source = st.write(&root, |db| -> Result<i64> {
            seed_workspace_session(
                db,
                &root,
                &base,
                "s_whole",
                &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
            )?;
            Ok(db.query_row(
                "SELECT source FROM tasks WHERE id='s_whole-old'",
                [],
                |r| r.get(0),
            )?)
        })?;
        schedule(&st, &root, "s_whole")?;
        assert!(st.drain_timeout("s_whole", timeout), "{label}");
        let old_att: String = st.read(|db| {
            let task = one(
                db,
                "SELECT state, current_attempt FROM tasks WHERE id='s_whole-old'",
                [],
            )?;
            assert_eq!(task["state"], "artifact_ready", "{label}: {task}");
            let att = field(&task, "current_attempt")?.to_owned();
            let snap: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement='s_whole' AND task='s_whole-old' AND attempt=?
                   AND json_extract(event,'$.kind')='direct_snapshot'
                 ORDER BY id DESC LIMIT 1",
                [&att],
                |r| r.get(0),
            )?;
            assert_eq!(snap["paths"], json!(["old_a.txt"]), "{label}");
            Ok(att)
        })?;

        st.write(&root, |db| {
            db.execute(
                "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_whole-old'",
                [],
            )?;
            db.execute(
                "UPDATE sessions SET state='running', error=NULL WHERE id='s_whole'",
                [],
            )?;
            let replaced_spec = TaskSpec {
                key: "replaced".into(),
                title: "整仓替换直改".into(),
                delivery: "整仓范围替换窄基线".into(),
                depends_on: Vec::new(),
                paths: whole_paths,
                reuse_paths: Vec::new(),
                reuse_attempt: Some(old_att.clone()),
                fork_from: None,
                skills: Vec::new(),
                workspace: TaskWorkspace::Direct,
            };
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES('s_whole-replaced','s_whole',?1,'replaced',?2,1,'waiting')",
                params![source, serde_json::to_string(&replaced_spec)?],
            )?;
            Ok(())
        })?;

        schedule(&st, &root, "s_whole")?;
        written_rx.recv_timeout(timeout)?;

        // Opening snapshot records both inherited narrow paths and turnBeforeTree.
        st.read(|db| -> Result<()> {
            let att: String = db.query_row(
                "SELECT current_attempt FROM tasks WHERE id='s_whole-replaced'",
                [],
                |r| r.get(0),
            )?;
            let snap: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement='s_whole' AND task='s_whole-replaced' AND attempt=?
                   AND json_extract(event,'$.kind')='direct_snapshot'
                 ORDER BY id DESC LIMIT 1",
                [att],
                |r| r.get(0),
            )?;
            assert_eq!(snap["beforeTree"], initial, "{label}");
            assert_eq!(snap["paths"], json!(["old_a.txt"]), "{label}");
            assert!(
                snap["turnBeforeTree"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty()),
                "{label}: {snap}"
            );
            Ok(())
        })?;

        // Live /diff (full, indexOnly, single-file) includes old_a.txt and outside_new.txt, excludes peer.txt.
        let live_diff = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "diff", "task": "s_whole-replaced"}),
        )?;
        let live_patch = field(&live_diff, "diff")?;
        assert!(
            live_patch.contains("old_a.txt") && live_patch.contains("outside_new.txt"),
            "{label}: {live_patch}"
        );
        assert!(!live_patch.contains("peer.txt"), "{label}: {live_patch}");
        let live_index = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "diff", "task": "s_whole-replaced", "indexOnly": true}),
        )?;
        let mut live_paths: Vec<&str> = live_index["files"]
            .as_array()
            .context("files array")?
            .iter()
            .filter_map(|f| f["path"].as_str())
            .collect();
        live_paths.sort();
        assert_eq!(live_paths, vec!["old_a.txt", "outside_new.txt"], "{label}");
        let live_peer = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "diff", "task": "s_whole-replaced", "file": "peer.txt"}),
        )?;
        assert_eq!(live_peer["diff"], json!(""), "{label}");

        gate.release("finish");
        assert!(st.drain_timeout("s_whole", timeout), "{label}");

        // Final direct_snapshot persists unioned paths and omits turnBeforeTree.
        st.read(|db| -> Result<()> {
            let task = one(
                db,
                "SELECT state, current_attempt FROM tasks WHERE id='s_whole-replaced'",
                [],
            )?;
            assert_eq!(task["state"], "artifact_ready", "{label}: {task}");
            let att = field(&task, "current_attempt")?;
            let snap: Value = db.query_row(
                "SELECT event FROM timeline
                 WHERE requirement='s_whole' AND task='s_whole-replaced' AND attempt=?
                   AND json_extract(event,'$.kind')='direct_snapshot'
                 ORDER BY id DESC LIMIT 1",
                [att],
                |r| r.get(0),
            )?;
            assert_eq!(snap["beforeTree"], initial, "{label}");
            assert!(snap.get("turnBeforeTree").is_none(), "{label}: {snap}");
            assert_eq!(
                snap["paths"],
                json!(["old_a.txt", "outside_new.txt"]),
                "{label}"
            );
            Ok(())
        })?;

        let done_diff = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "diff", "task": "s_whole-replaced"}),
        )?;
        let done_patch = field(&done_diff, "diff")?;
        assert!(
            done_patch.contains("old_a.txt") && done_patch.contains("outside_new.txt"),
            "{label}: {done_patch}"
        );
        assert!(!done_patch.contains("peer.txt"), "{label}: {done_patch}");

        let snap_done = snapshot(&st, &root)?;
        let view = snap_done["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == "s_whole-replaced")
            .context("missing s_whole-replaced")?;
        assert_eq!(
            view["view"]["changedFiles"],
            json!([
                {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
                {"path": "outside_new.txt", "repoPath": "outside_new.txt", "kind": "add"},
            ]),
            "{label}"
        );
        assert_eq!(view["view"]["directSafety"]["changedCount"], json!(2), "{label}");

        let _ = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_whole", "action": "rollback-direct-task", "task": "s_whole-replaced"}),
        )?;
        assert!(!repo.join("old_a.txt").exists(), "{label}");
        assert!(!repo.join("outside_new.txt").exists(), "{label}");
        assert!(repo.join("peer.txt").is_file(), "{label}");
    }
    Ok(())
}

#[test]
fn readonly_reuse_attempt_does_not_carry_forward_files_from_worktree_or_direct() -> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let state_slot = Arc::clone(&state_slot);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "wt_old" => {
                        fs::write(inv.dir.join("wt_file.txt"), "wt\n")?;
                        emit(json!({"kind": "thread", "thread": "th-ro-wt-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-ro-wt-old",
                            "turnId": "turn-ro-wt-old",
                            "status": "completed"
                        }));
                        Ok("完成工作树任务\n---COMMIT---\n新增工作树文件".into())
                    }
                    "dir_old" => {
                        fs::write(inv.dir.join("dir_file.txt"), "dir\n")?;
                        emit(json!({"kind": "thread", "thread": "th-ro-dir-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-ro-dir-old",
                            "turnId": "turn-ro-dir-old",
                            "status": "completed"
                        }));
                        Ok("完成直改任务".into())
                    }
                    "ro_from_wt" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-ro-wt-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_ro_reuse-ro_from_wt'",
                                [],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                !has_attempt_files_event(
                                    db,
                                    "s_ro_reuse",
                                    "s_ro_reuse-ro_from_wt",
                                    &att,
                                )?,
                                "readonly reuseAttempt from worktree must not carry forward files"
                            );
                            Ok(())
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-ro-from-wt"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("只读核验工作树完成".into())
                    }
                    "ro_from_dir" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Fork {
                                thread: "th-ro-dir-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_ro_reuse-ro_from_dir'",
                                [],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                !has_attempt_files_event(
                                    db,
                                    "s_ro_reuse",
                                    "s_ro_reuse-ro_from_dir",
                                    &att,
                                )?,
                                "readonly reuseAttempt from direct must not carry forward files"
                            );
                            Ok(())
                        })?;
                        emit(json!({"kind": "thread", "thread": "th-ro-from-dir"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("只读核验直改完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    let timeout = std::time::Duration::from_secs(20);
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_ro_reuse",
            &[
                ("wt_old", TaskWorkspace::Worktree, &[], &[]),
                ("dir_old", TaskWorkspace::Direct, &[], &[]),
            ],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_ro_reuse-wt_old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_ro_reuse")?;
    assert!(st.drain_timeout("s_ro_reuse", timeout));

    let (wt_att, dir_att): (String, String) = st.read(|db| {
        let wt = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_ro_reuse-wt_old'",
            [],
        )?;
        let dir = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_ro_reuse-dir_old'",
            [],
        )?;
        assert_eq!(wt["state"], "artifact_ready");
        assert_eq!(dir["state"], "artifact_ready");
        let wt_att = field(&wt, "current_attempt")?.to_owned();
        let dir_att = field(&dir, "current_attempt")?.to_owned();
        assert!(has_attempt_files_event(
            db,
            "s_ro_reuse",
            "s_ro_reuse-wt_old",
            &wt_att,
        )?);
        assert!(has_attempt_files_event(
            db,
            "s_ro_reuse",
            "s_ro_reuse-dir_old",
            &dir_att,
        )?);
        Ok((wt_att, dir_att))
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id IN ('s_ro_reuse-wt_old','s_ro_reuse-dir_old')",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', candidate=NULL, candidate_run=NULL, dir=NULL, error=NULL WHERE id='s_ro_reuse'",
            [],
        )?;
        for (ordinal, (key, prev_att)) in [
            ("ro_from_wt", wt_att),
            ("ro_from_dir", dir_att),
        ]
        .into_iter()
        .enumerate()
        {
            let spec = TaskSpec {
                key: key.into(),
                title: format!("只读替换-{key}"),
                delivery: "只读复核".into(),
                depends_on: Vec::new(),
                paths: Vec::new(),
                reuse_paths: Vec::new(),
                reuse_attempt: Some(prev_att),
                fork_from: None,
                skills: Vec::new(),
                workspace: TaskWorkspace::Readonly,
            };
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
                 VALUES(?1,'s_ro_reuse',?2,?3,?4,?5,'waiting')",
                params![
                    format!("s_ro_reuse-{key}"),
                    source,
                    key,
                    serde_json::to_string(&spec)?,
                    (ordinal + 2) as i64
                ],
            )?;
        }
        Ok(())
    })?;
    schedule(&st, &root, "s_ro_reuse")?;
    assert!(st.drain_timeout("s_ro_reuse", timeout));

    let snap = snapshot(&st, &root)?;
    for tid in ["s_ro_reuse-ro_from_wt", "s_ro_reuse-ro_from_dir"] {
        st.read(|db| -> Result<()> {
            let task = one(
                db,
                "SELECT state, current_attempt FROM tasks WHERE id=?",
                [tid],
            )?;
            assert_eq!(task["state"], "artifact_ready", "{tid}: {task}");
            let att = field(&task, "current_attempt")?;
            assert!(
                !has_attempt_files_event(db, "s_ro_reuse", tid, att)?,
                "{tid} must not have files events"
            );
            Ok(())
        })?;
        let view = snap["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == tid)
            .with_context(|| format!("missing {tid}"))?;
        assert_eq!(view["view"]["changedFiles"], json!([]), "{tid}");
        let diff = request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_ro_reuse", "action": "diff", "task": tid}),
        )?;
        assert_eq!(diff["diff"], json!(""), "{tid}");
        assert_eq!(diff["files"], json!([]), "{tid}");
    }
    Ok(())
}

#[test]
fn direct_reuse_attempt_is_blocked_when_competing_task_already_holds_source_path() -> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let gate = Arc::new(MockGate::new());
    let (signal_tx, signal_rx) = std::sync::mpsc::channel();
    {
        let gate = Arc::clone(&gate);
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, cancel, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                match field(&tail, "key")? {
                    "old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                        emit(json!({"kind": "thread", "thread": "th-rev-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-rev-old",
                            "turnId": "turn-rev-old",
                            "status": "completed"
                        }));
                        Ok("原直改完成".into())
                    }
                    "rival" => {
                        fs::write(inv.dir.join("rival_side.txt"), "rival\n")?;
                        signal_tx.send("rival_started".to_owned())?;
                        gate.wait("rival_finish", cancel)?;
                        emit(json!({"kind": "thread", "thread": "th-rev-rival"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("竞争直改完成".into())
                    }
                    "replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-rev-old",
                                ..
                            }
                        ));
                        signal_tx.send("replaced_started".to_owned())?;
                        fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("替换直改完成".into())
                    }
                    "same_old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("same_old.txt"), "same-old\n")?;
                        emit(json!({"kind": "thread", "thread": "th-same-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-same-old",
                            "turnId": "turn-same-old",
                            "status": "completed"
                        }));
                        Ok("同会话原直改完成".into())
                    }
                    "same_rival" => {
                        fs::write(inv.dir.join("same_rival.txt"), "same-rival\n")?;
                        signal_tx.send("same_rival_started".to_owned())?;
                        gate.wait("same_rival_finish", cancel)?;
                        emit(json!({"kind": "thread", "thread": "th-same-rival"}));
                        emit(json!({"kind": "turn_received"}));
                        Ok("同会话竞争直改完成".into())
                    }
                    "same_replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-same-old",
                                ..
                            }
                        ));
                        signal_tx.send("same_replaced_started".to_owned())?;
                        fs::write(inv.dir.join("same_new.txt"), "same-new\n")?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("同会话替换直改完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(20);

    // Part A: Cross-session reverse order - competing direct task holds old_a.txt before reuseAttempt schedules.
    let source_a = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_rev",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_rev-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_rev")?;
    assert!(st.drain_timeout("s_rev", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_rev-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_rev-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_rev'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "反向替换直改".into(),
            delivery: "继承原直改基线并新增 new_b.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_rev-replaced','s_rev',?1,'replaced',?2,1,'waiting')",
            params![source_a, serde_json::to_string(&replaced_spec)?],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_rev_rival",
            &[(
                "rival",
                TaskWorkspace::Direct,
                &[],
                &["old_a.txt", "rival_side.txt"],
            )],
        )?;
        Ok(())
    })?;

    // Start competing direct task holding old_a.txt FIRST.
    schedule(&st, &root, "s_rev_rival")?;
    assert_eq!(signal_rx.recv_timeout(timeout)?, "rival_started");

    // Scheduling reuseAttempt task (narrow def.paths=["new_b.txt"], inherited old_a.txt) must block.
    schedule(&st, &root, "s_rev")?;
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_rev-replaced'",
            [],
        )?;
        assert_eq!(row["state"], "waiting", "{row}");
        assert_eq!(row["stage"], "等待主工作区释放", "{row}");
        Ok(())
    })?;
    assert!(
        signal_rx.try_recv().is_err(),
        "replaced must not start while competing task holds old_a.txt"
    );

    // Release rival -> completes -> automatically wakes s_rev -> replaced runs cleanly with isolation.
    gate.release("rival_finish");
    assert_eq!(signal_rx.recv_timeout(timeout)?, "replaced_started");
    assert!(st.drain_timeout("s_rev_rival", timeout));
    assert!(st.drain_timeout("s_rev", timeout));

    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_rev-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_rev' AND task='s_rev-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        let mut paths: Vec<&str> = snap["paths"]
            .as_array()
            .context("final paths")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["new_b.txt", "old_a.txt"]);
        Ok(())
    })?;
    let diff_rev = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_rev", "action": "diff", "task": "s_rev-replaced"}),
    )?;
    let patch_rev = field(&diff_rev, "diff")?;
    assert!(
        patch_rev.contains("old_a.txt") && patch_rev.contains("new_b.txt"),
        "{patch_rev}"
    );
    assert!(!patch_rev.contains("rival_side.txt"), "{patch_rev}");
    let snap_rev = snapshot(&st, &root)?;
    let rev_view = snap_rev["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_rev-replaced")
        .context("missing s_rev-replaced")?;
    assert_eq!(
        rev_view["view"]["changedFiles"],
        json!([
            {"path": "new_b.txt", "repoPath": "new_b.txt", "kind": "add"},
            {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
        ])
    );

    // Part B: Same-session batch reverse order - competing task ordered ahead of reuseAttempt in one schedule().
    let before_same = project::snapshot_working_tree(&repo)?;
    let source_b = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_same",
            &[("same_old", TaskWorkspace::Direct, &[], &["same_old.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_same-same_old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_same")?;
    assert!(st.drain_timeout("s_same", timeout));
    let same_old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_same-same_old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_same-same_old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_same'",
            [],
        )?;
        let rival_spec = TaskSpec {
            key: "same_rival".into(),
            title: "同批竞争直改".into(),
            delivery: "先占用 same_old.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["same_old.txt".into(), "same_rival.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: None,
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        let replaced_spec = TaskSpec {
            key: "same_replaced".into(),
            title: "同批替换直改".into(),
            delivery: "继承 same_old.txt 并新增 same_new.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["same_new.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(same_old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_same-same_rival','s_same',?1,'same_rival',?2,1,'waiting')",
            params![source_b, serde_json::to_string(&rival_spec)?],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_same-same_replaced','s_same',?1,'same_replaced',?2,2,'waiting')",
            params![source_b, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;

    schedule(&st, &root, "s_same")?;
    assert_eq!(signal_rx.recv_timeout(timeout)?, "same_rival_started");
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_same-same_replaced'",
            [],
        )?;
        assert_eq!(row["state"], "waiting", "{row}");
        assert_eq!(row["stage"], "等待主工作区释放", "{row}");
        Ok(())
    })?;
    assert!(
        signal_rx.try_recv().is_err(),
        "same_replaced must stay blocked in the same schedule batch"
    );

    gate.release("same_rival_finish");
    assert_eq!(signal_rx.recv_timeout(timeout)?, "same_replaced_started");
    assert!(st.drain_timeout("s_same", timeout));

    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_same-same_replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?;
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_same' AND task='s_same-same_replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], before_same);
        let mut paths: Vec<&str> = snap["paths"]
            .as_array()
            .context("final paths")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        paths.sort();
        assert_eq!(paths, vec!["same_new.txt", "same_old.txt"]);
        Ok(())
    })?;
    let diff_same = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_same", "action": "diff", "task": "s_same-same_replaced"}),
    )?;
    let patch_same = field(&diff_same, "diff")?;
    assert!(
        patch_same.contains("same_old.txt") && patch_same.contains("same_new.txt"),
        "{patch_same}"
    );
    assert!(!patch_same.contains("same_rival.txt"), "{patch_same}");
    let snap_same = snapshot(&st, &root)?;
    let same_view = snap_same["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_same-same_replaced")
        .context("missing s_same-same_replaced")?;
    assert_eq!(
        same_view["view"]["changedFiles"],
        json!([
            {"path": "same_new.txt", "repoPath": "same_new.txt", "kind": "add"},
            {"path": "same_old.txt", "repoPath": "same_old.txt", "kind": "add"},
        ])
    );
    Ok(())
}

#[test]
fn direct_scopes_blocks_competing_session_during_startup_window_before_snapshot() -> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
        move |_, inv, session, _, _, _, emit| {
            let tail: Value =
                serde_json::from_str(inv.prompt.lines().last().context("missing tail json")?)?;
            match field(&tail, "key")? {
                "old" => {
                    ensure!(matches!(session, process::AgentSession::New));
                    fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                    emit(json!({"kind": "thread", "thread": "th-win-old"}));
                    emit(json!({"kind": "turn_received"}));
                    emit(json!({
                        "kind": "turn_status",
                        "thread": "th-win-old",
                        "turnId": "turn-win-old",
                        "status": "completed"
                    }));
                    Ok("原直改完成".into())
                }
                "replaced" => {
                    ensure!(matches!(
                        session,
                        process::AgentSession::Resume {
                            thread: "th-win-old",
                            ..
                        }
                    ));
                    ensure!(!inv.dir.join("rival_side.txt").exists());
                    fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                    emit(json!({"kind": "turn_received"}));
                    Ok("替换直改完成".into())
                }
                "rival" => {
                    ensure!(
                        inv.dir.join("old_a.txt").is_file() && inv.dir.join("new_b.txt").is_file(),
                        "rival must only start after replaced completes"
                    );
                    fs::write(inv.dir.join("rival_side.txt"), "rival\n")?;
                    emit(json!({"kind": "thread", "thread": "th-win-rival"}));
                    emit(json!({"kind": "turn_received"}));
                    Ok("竞争直改完成".into())
                }
                other => bail!("unexpected key {other}"),
            }
        },
    ));

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(20);

    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_win_a",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_win_a-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_win_a")?;
    assert!(st.drain_timeout("s_win_a", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_win_a-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_win_a-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_win_a'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "启动窗口替换直改".into(),
            delivery: "继承 old_a.txt 并新增 new_b.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_win_a-replaced','s_win_a',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_win_b",
            &[(
                "rival",
                TaskWorkspace::Direct,
                &[],
                &["old_a.txt", "rival_side.txt"],
            )],
        )?;
        Ok(())
    })?;

    // Hold the direct-snapshot gate so session A stays in state='running' before writing direct_snapshot.
    let snapshot_gate = st.gate("direct-snapshot", &root);
    let snapshot_guard = snapshot_gate
        .lock()
        .expect("direct snapshot lock poisoned");

    schedule(&st, &root, "s_win_a")?;
    st.read(|db| -> Result<()> {
        let row = one(
            db,
            "SELECT state, stage, current_attempt FROM tasks WHERE id='s_win_a-replaced'",
            [],
        )?;
        assert_eq!(row["state"], "running", "{row}");
        assert_eq!(row["stage"], "捕获主工作区快照", "{row}");
        let att = field(&row, "current_attempt")?;
        assert!(
            !has_attempt_direct_snapshot(db, "s_win_a", "s_win_a-replaced", att)?,
            "new attempt must not have direct_snapshot yet while lock is held"
        );
        Ok(())
    })?;

    // Schedule session B while session A still lacks direct_snapshot: must be blocked on inherited old_a.txt.
    schedule(&st, &root, "s_win_b")?;
    st.read(|db| {
        let row = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_win_b-rival'",
            [],
        )?;
        assert_eq!(row["state"], "waiting", "{row}");
        assert_eq!(row["stage"], "等待主工作区释放", "{row}");
        Ok(())
    })?;

    drop(snapshot_guard);
    assert!(st.drain_timeout("s_win_a", timeout));
    assert!(st.drain_timeout("s_win_b", timeout));

    st.read(|db| -> Result<()> {
        let a = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_win_a-replaced'",
            [],
        )?;
        assert_eq!(a["state"], "artifact_ready", "{a}");
        let a_att = field(&a, "current_attempt")?;
        let a_snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_win_a' AND task='s_win_a-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [a_att],
            |r| r.get(0),
        )?;
        assert_eq!(a_snap["beforeTree"], initial);
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_win_b-rival'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })?;

    let diff_a = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_win_a", "action": "diff", "task": "s_win_a-replaced"}),
    )?;
    let patch_a = field(&diff_a, "diff")?;
    assert!(
        patch_a.contains("old_a.txt") && patch_a.contains("new_b.txt"),
        "{patch_a}"
    );
    assert!(!patch_a.contains("rival_side.txt"), "{patch_a}");

    let diff_b = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_win_b", "action": "diff", "task": "s_win_b-rival"}),
    )?;
    let patch_b = field(&diff_b, "diff")?;
    assert!(patch_b.contains("rival_side.txt"), "{patch_b}");
    assert!(
        !patch_b.contains("old_a.txt") && !patch_b.contains("new_b.txt"),
        "{patch_b}"
    );

    let snap = snapshot(&st, &root)?;
    let find_task = |tid: &str| -> Result<Value> {
        snap["tasks"]
            .as_array()
            .context("tasks array")?
            .iter()
            .find(|t| t["id"] == tid)
            .cloned()
            .with_context(|| format!("missing {tid}"))
    };
    assert_eq!(
        find_task("s_win_a-replaced")?["view"]["changedFiles"],
        json!([
            {"path": "new_b.txt", "repoPath": "new_b.txt", "kind": "add"},
            {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
        ])
    );
    assert_eq!(
        find_task("s_win_b-rival")?["view"]["changedFiles"],
        json!([{"path": "rival_side.txt", "repoPath": "rival_side.txt", "kind": "add"}])
    );
    Ok(())
}

#[test]
fn direct_reuse_attempt_interrupted_before_snapshot_retains_source_baseline_on_retry() -> Result<()>
{
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;
    let initial = project::snapshot_working_tree(&repo)?;

    let state_slot = Arc::new(std::sync::OnceLock::<std::sync::Weak<State>>::new());
    {
        let state_slot = Arc::clone(&state_slot);
        let initial_for_mock = initial.clone();
        Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
            move |_, inv, session, _, _, _, emit| {
                let tail: Value = serde_json::from_str(
                    inv.prompt.lines().last().context("missing tail json")?,
                )?;
                let st_ref = state_slot
                    .get()
                    .and_then(std::sync::Weak::upgrade)
                    .context("missing test state")?;
                match field(&tail, "key")? {
                    "old" => {
                        ensure!(matches!(session, process::AgentSession::New));
                        fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                        emit(json!({"kind": "thread", "thread": "th-int-old"}));
                        emit(json!({"kind": "turn_received"}));
                        emit(json!({
                            "kind": "turn_status",
                            "thread": "th-int-old",
                            "turnId": "turn-int-old",
                            "status": "completed"
                        }));
                        Ok("原任务完成".into())
                    }
                    "replaced" => {
                        ensure!(matches!(
                            session,
                            process::AgentSession::Resume {
                                thread: "th-int-old",
                                ..
                            }
                        ));
                        st_ref.read(|db| -> Result<()> {
                            let att: String = db.query_row(
                                "SELECT current_attempt FROM tasks WHERE id='s_int-replaced'",
                                [],
                                |r| r.get(0),
                            )?;
                            let snap: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_int' AND task='s_int-replaced' AND attempt=?
                                   AND json_extract(event,'$.kind')='direct_snapshot'
                                 ORDER BY id DESC LIMIT 1",
                                [&att],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                snap["beforeTree"] == initial_for_mock,
                                "lost source beforeTree: {snap}"
                            );
                            let clip_paths: Vec<&str> = snap["clipPaths"]
                                .as_array()
                                .context("missing clipPaths on retry")?
                                .iter()
                                .filter_map(Value::as_str)
                                .collect();
                            ensure!(
                                clip_paths.contains(&"old_a.txt")
                                    && clip_paths.contains(&"new_b.txt"),
                                "unexpected clipPaths: {clip_paths:?}"
                            );
                            let files_ev: Value = db.query_row(
                                "SELECT event FROM timeline
                                 WHERE requirement='s_int' AND task='s_int-replaced' AND attempt=?
                                   AND json_extract(event,'$.kind')='files'
                                 ORDER BY id DESC LIMIT 1",
                                [&att],
                                |r| r.get(0),
                            )?;
                            ensure!(
                                files_ev["replace"] == true
                                    && files_ev["files"]
                                        == json!([{"path": "old_a.txt", "kind": "add"}]),
                                "unexpected startup files: {files_ev}"
                            );
                            Ok(())
                        })?;
                        fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                        emit(json!({"kind": "turn_received"}));
                        Ok("中断后重试完成".into())
                    }
                    other => bail!("unexpected key {other}"),
                }
            },
        ));
    }
    let _ = state_slot.set(Arc::downgrade(&st));
    refresh_meta(&st, &root)?;

    let timeout = std::time::Duration::from_secs(20);
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_int",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_int-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_int")?;
    assert!(st.drain_timeout("s_int", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_int-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_int-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_int'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "中断恢复替换直改".into(),
            delivery: "首轮未落盘快照中断后重试仍保留源基线".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_int-replaced','s_int',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;

    // Interrupt first attempt while blocked on direct-snapshot lock (task_runs written, no direct_snapshot yet).
    let snapshot_gate = st.gate("direct-snapshot", &root);
    let snapshot_guard = snapshot_gate
        .lock()
        .expect("direct snapshot lock poisoned");
    schedule(&st, &root, "s_int")?;
    let att1 = st.read(|db| -> Result<String> {
        let row = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_int-replaced'",
            [],
        )?;
        assert_eq!(row["state"], "running", "{row}");
        let att = field(&row, "current_attempt")?.to_owned();
        let runs: i64 = db.query_row(
            "SELECT count(*) FROM task_runs WHERE attempt=? AND task='s_int-replaced'",
            [&att],
            |r| r.get(0),
        )?;
        assert_eq!(runs, 1, "in-place resume must have written task_runs for att1");
        assert!(!has_attempt_direct_snapshot(
            db,
            "s_int",
            "s_int-replaced",
            &att,
        )?);
        Ok(att)
    })?;

    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_int", "action": "stop-task", "task": "s_int-replaced"}),
    )?;
    drop(snapshot_guard);
    assert!(st.drain_timeout("s_int", timeout));

    st.read(|db| -> Result<()> {
        let row = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_int-replaced'",
            [],
        )?;
        assert_eq!(row["state"], "stopped", "{row}");
        assert_eq!(row["current_attempt"], att1);
        assert!(
            !has_attempt_direct_snapshot(db, "s_int", "s_int-replaced", &att1)?,
            "stopped attempt must still have no direct_snapshot"
        );
        Ok(())
    })?;

    // Retry must skip snapshotless att1 and fall back to reuse_attempt (old_att) baseline, scope, and files.
    let _ = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_int", "action": "retry", "task": "s_int-replaced"}),
    )?;
    assert!(st.drain_timeout("s_int", timeout));

    st.read(|db| -> Result<()> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_int-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att2 = field(&task, "current_attempt")?;
        assert_ne!(att2, att1);
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_int' AND task='s_int-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [att2],
            |r| r.get(0),
        )?;
        assert_eq!(snap["beforeTree"], initial);
        assert_ne!(snap["afterTree"], initial);
        Ok(())
    })?;
    let diff_int = request(
        &st,
        "/coordinator",
        &json!({"root": root, "requirement": "s_int", "action": "diff", "task": "s_int-replaced"}),
    )?;
    let patch_int = field(&diff_int, "diff")?;
    assert!(
        patch_int.contains("old_a.txt") && patch_int.contains("new_b.txt"),
        "{patch_int}"
    );
    let snap_int = snapshot(&st, &root)?;
    let int_view = snap_int["tasks"]
        .as_array()
        .context("tasks array")?
        .iter()
        .find(|t| t["id"] == "s_int-replaced")
        .context("missing s_int-replaced")?;
    assert_eq!(
        int_view["view"]["changedFiles"],
        json!([
            {"path": "new_b.txt", "repoPath": "new_b.txt", "kind": "add"},
            {"path": "old_a.txt", "repoPath": "old_a.txt", "kind": "add"},
        ])
    );
    assert_eq!(int_view["view"]["directSafety"]["changedCount"], json!(2));
    assert_eq!(int_view["view"]["directSafety"]["canRollback"], json!(true));
    Ok(())
}

#[test]
fn direct_scopes_retrying_reserves_inherited_paths_after_solo_reuse_attempt_completion()
-> Result<()> {
    let (_tmp, repo, root, _init_base, mut st) = init_worker_test_repo()?;
    fs::write(repo.join("base.txt"), "base\n")?;
    git(&repo, &["add", "base.txt"])?;
    git(&repo, &["commit", "-m", "seed base"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    Arc::get_mut(&mut st).unwrap().agent.mock_session = Some(Box::new(
        move |_, inv, session, _, _, _, emit| {
            let tail: Value =
                serde_json::from_str(inv.prompt.lines().last().context("missing tail json")?)?;
            match field(&tail, "key")? {
                "old" => {
                    ensure!(matches!(session, process::AgentSession::New));
                    fs::write(inv.dir.join("old_a.txt"), "old-a\n")?;
                    emit(json!({"kind": "thread", "thread": "th-ret-old"}));
                    emit(json!({"kind": "turn_received"}));
                    emit(json!({
                        "kind": "turn_status",
                        "thread": "th-ret-old",
                        "turnId": "turn-ret-old",
                        "status": "completed"
                    }));
                    Ok("原直改完成".into())
                }
                "replaced" => {
                    ensure!(matches!(
                        session,
                        process::AgentSession::Resume {
                            thread: "th-ret-old",
                            ..
                        }
                    ));
                    fs::write(inv.dir.join("new_b.txt"), "new-b\n")?;
                    emit(json!({"kind": "turn_received"}));
                    Ok("替换直改单跑完成".into())
                }
                "disjoint" => {
                    fs::write(inv.dir.join("other.txt"), "other\n")?;
                    emit(json!({"kind": "thread", "thread": "th-ret-disjoint"}));
                    emit(json!({"kind": "turn_received"}));
                    Ok("无关路径完成".into())
                }
                "rival" => {
                    fs::write(inv.dir.join("old_a.txt"), "rival-edit\n")?;
                    emit(json!({"kind": "thread", "thread": "th-ret-rival"}));
                    emit(json!({"kind": "turn_received"}));
                    Ok("竞争任务完成".into())
                }
                other => bail!("unexpected key {other}"),
            }
        },
    ));

    refresh_meta(&st, &root)?;
    let timeout = std::time::Duration::from_secs(20);

    // 1) Run source direct task solo.
    let source = st.write(&root, |db| -> Result<i64> {
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_ret",
            &[("old", TaskWorkspace::Direct, &[], &["old_a.txt"])],
        )?;
        Ok(db.query_row(
            "SELECT source FROM tasks WHERE id='s_ret-old'",
            [],
            |r| r.get(0),
        )?)
    })?;
    schedule(&st, &root, "s_ret")?;
    assert!(st.drain_timeout("s_ret", timeout));
    let old_att: String = st.read(|db| {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_ret-old'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(field(&task, "current_attempt")?.to_owned())
    })?;

    // 2) Run narrow reuseAttempt replacement task solo so its completed snapshot omits paths & clipPaths.
    st.write(&root, |db| {
        db.execute(
            "UPDATE tasks SET enabled=0, state='superseded' WHERE id='s_ret-old'",
            [],
        )?;
        db.execute(
            "UPDATE sessions SET state='running', error=NULL WHERE id='s_ret'",
            [],
        )?;
        let replaced_spec = TaskSpec {
            key: "replaced".into(),
            title: "续跑预留替换直改".into(),
            delivery: "继承 old_a.txt 并新增 new_b.txt".into(),
            depends_on: Vec::new(),
            paths: vec!["new_b.txt".into()],
            reuse_paths: Vec::new(),
            reuse_attempt: Some(old_att.clone()),
            fork_from: None,
            skills: Vec::new(),
            workspace: TaskWorkspace::Direct,
        };
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('s_ret-replaced','s_ret',?1,'replaced',?2,1,'waiting')",
            params![source, serde_json::to_string(&replaced_spec)?],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_ret")?;
    assert!(st.drain_timeout("s_ret", timeout));

    let (replaced_att, before_tree, after_tree) = st.read(|db| -> Result<(String, String, String)> {
        let task = one(
            db,
            "SELECT state, current_attempt FROM tasks WHERE id='s_ret-replaced'",
            [],
        )?;
        assert_eq!(task["state"], "artifact_ready", "{task}");
        let att = field(&task, "current_attempt")?.to_owned();
        let snap: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement='s_ret' AND task='s_ret-replaced' AND attempt=?
               AND json_extract(event,'$.kind')='direct_snapshot'
             ORDER BY id DESC LIMIT 1",
            [&att],
            |r| r.get(0),
        )?;
        assert!(snap.get("paths").is_none(), "solo completion omits paths: {snap}");
        assert!(
            snap.get("clipPaths").is_none(),
            "solo completion omits clipPaths: {snap}"
        );
        Ok((
            att,
            field(&snap, "beforeTree")?.to_owned(),
            field(&snap, "afterTree")?.to_owned(),
        ))
    })?;

    // 3) Place replaced in waiting board-retry state; competing session targeting old_a.txt must be blocked.
    st.write(&root, |db| {
        db.execute("UPDATE sessions SET state='running' WHERE id='s_ret'", [])?;
        db.execute(
            "UPDATE tasks SET state='waiting', stage='等待公告板新帖续跑' WHERE id='s_ret-replaced'",
            [],
        )?;
        seed_workspace_session(
            db,
            &root,
            &base,
            "s_ret_rival",
            &[
                ("rival", TaskWorkspace::Direct, &[], &["old_a.txt"]),
                ("disjoint", TaskWorkspace::Direct, &[], &["other.txt"]),
            ],
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_ret_rival")?;
    assert!(st.drain_timeout("s_ret_rival", timeout));
    st.read(|db| {
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_ret_rival-disjoint'", [])?["state"],
            "artifact_ready"
        );
        let rival = one(
            db,
            "SELECT state, stage FROM tasks WHERE id='s_ret_rival-rival'",
            [],
        )?;
        assert_eq!(rival["state"], "waiting", "{rival}");
        assert_eq!(rival["stage"], "等待主工作区释放", "{rival}");
        Ok(())
    })?;

    // 4) Once replaced's current_attempt has direct_rollback, inherited old_a.txt is no longer reserved.
    st.write(&root, |db| {
        log(
            db,
            "s_ret",
            Some("s_ret-replaced"),
            Some(&replaced_att),
            &json!({
                "kind": "direct_rollback",
                "beforeTree": before_tree,
                "afterTree": after_tree,
                "force": false,
                "paths": ["new_b.txt", "old_a.txt"],
            }),
        )?;
        Ok(())
    })?;
    schedule(&st, &root, "s_ret_rival")?;
    assert!(st.drain_timeout("s_ret_rival", timeout));
    st.read(|db| {
        assert_eq!(
            one(db, "SELECT state FROM tasks WHERE id='s_ret_rival-rival'", [])?["state"],
            "artifact_ready"
        );
        Ok(())
    })
}
