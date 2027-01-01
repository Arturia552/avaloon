use super::*;

#[test]
fn board_escalation_supports_intervene_task_change_clarify_and_forbids_merge() -> Result<()> {
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let scripted = Arc::new(Mutex::new(std::collections::VecDeque::<Value>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let scripted = Arc::clone(&scripted);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, invocation, _| {
            if invocation.schema.is_some() {
                let answer = scripted
                    .lock()
                    .unwrap()
                    .pop_front()
                    .context("missing scripted escalation answer")?;
                return Ok(answer.to_string());
            }
            let source_line = invocation
                .prompt
                .lines()
                .rev()
                .nth(1)
                .and_then(|line| line.strip_prefix("派工来源 "));
            if let Some(source_line) = source_line
                && let Ok(source) = serde_json::from_str::<Value>(source_line)
                && let Some(ids) = source["correctionIds"].as_array()
                && !ids.is_empty()
            {
                let reports: Vec<_> = ids
                    .iter()
                    .map(|id| json!({"id": id, "status": "applied", "summary": "已按升级指令处理"}))
                    .collect();
                return Ok(format!(
                    "worker 已收到升级指令并完成\n---CORRECTIONS---\n{}",
                    Value::Array(reports)
                ));
            }
            Ok("worker 已收到升级指令并完成".into())
        }));
    }

    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES('s_act',?,'升级动作测试','running',1,'main','','cand-sha')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('s_act','user','初始需求')",
            [],
        )?;
        let src = db.last_insert_rowid();
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state)
             VALUES('t_sleep','s_act',?1,'sleeper',?2,0,'sleeping')",
            params![
                src,
                json!({
                    "key": "sleeper",
                    "title": "休眠任务",
                    "delivery": "等待裁决",
                    "dependsOn": [],
                    "paths": [],
                    "reusePaths": [],
                    "reuseAttempt": null,
                    "workspace": "readonly"
                })
                .to_string()
            ],
        )?;
        board::record_sleep_intent(
            db,
            &board::BoardSleepInput {
                requirement: "s_act".into(),
                task_id: "t_sleep".into(),
                after_post_id: Some(0),
                reason: "等待协调员决定".into(),
                wait_for: vec!["coordinator".into()],
            },
        )?;
        Ok(())
    })?;

    let expire_cooldown = |st: &Arc<State>| -> Result<()> {
        st.write_silent(|db| {
            db.execute(
                "UPDATE timeline SET at = at - ?1
                 WHERE requirement = 's_act' AND json_extract(event,'$.kind') = 'board_escalation'",
                [BOARD_ESCALATION_COOLDOWN_MS + 1_000],
            )?;
            Ok(())
        })
    };

    // 1. Intervene wakes sleeping task, clears sleep cursor, leaves user message intact, and publishes board decision.
    scripted.lock().unwrap().push_back(json!({
        "intent": "intervene",
        "targetTaskId": "t_sleep",
        "title": "唤醒任务",
        "message": "按新协议继续执行",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "cancelTasks": [],
        "tasks": [],
        "boardPosts": [{
            "kind": "contract",
            "body": "升级后契约",
            "mentions": ["sleeper"],
            "replyTo": null,
            "supersedes": null,
            "pinned": true
        }]
    }));
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_act",
        "watchdog_l2",
        None
    )?);
    st.drain("s_act");
    st.read(|db| {
        let cursor = board::cursor(db, "s_act", "t_sleep")?;
        assert!(cursor.is_none_or(|c| !c.is_sleeping()));
        let user_msg = one(
            db,
            "SELECT target_task_id, delivery_status FROM messages WHERE requirement='s_act' AND role='user' LIMIT 1",
            [],
        )?;
        assert!(user_msg["target_task_id"].is_null());
        assert!(user_msg["delivery_status"].is_null());
        assert_eq!(board::active_contracts(db, "s_act")?.len(), 1);
        let task = one(db, "SELECT state FROM tasks WHERE id='t_sleep'", [])?;
        assert_eq!(task["state"], "artifact_ready");
        Ok(())
    })?;

    let request_ruling = |body: &str| -> Result<bool> {
        let post_id = st.write(&root, |db| {
            create_coordinator_mention_post(db, "s_act", body)
        })?;
        enqueue_board_escalation(&st, &root, "s_act", "mention", Some(post_id))
    };

    // 2. Execute adds a new task and cancels an old one with valid FK source.
    expire_cooldown(&st)?;
    scripted.lock().unwrap().push_back(json!({
        "intent": "execute",
        "targetTaskId": null,
        "title": "增撤任务",
        "message": "替换为新任务",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "cancelTasks": ["t_sleep"],
        "tasks": [{
            "key": "replacement",
            "title": "替代任务",
            "delivery": "完成剩余核查",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        }],
        "boardPosts": []
    }));
    assert!(request_ruling("是否需要替换任务？")?);
    st.drain("s_act");
    st.read(|db| {
        let old = one(db, "SELECT enabled,state FROM tasks WHERE id='t_sleep'", [])?;
        assert_eq!(old["enabled"], 0);
        assert_eq!(old["state"], "superseded");
        let added = one(
            db,
            "SELECT state,source FROM tasks WHERE requirement='s_act' AND plan_key='replacement'",
            [],
        )?;
        assert_eq!(added["state"], "artifact_ready");
        assert!(added["source"].as_i64().is_some_and(|id| id > 0));
        Ok(())
    })?;

    // 3. Clarify escalates to human user and sets session question.
    expire_cooldown(&st)?;
    scripted.lock().unwrap().push_back(json!({
        "intent": "clarify",
        "targetTaskId": null,
        "title": "请用户确认",
        "message": "需要确认兼容策略",
        "question": {
            "mode": "single",
            "prompt": "请选择协议版本",
            "options": ["仅支持 v6", "先暂停"],
            "recommendedIndex": 0,
            "recommendation": "与当前重构一致"
        },
        "fullTest": false,
        "reviewTests": false,
        "cancelTasks": [],
        "tasks": [],
        "boardPosts": [{
            "kind": "notice",
            "body": "已转问用户确认协议版本",
            "mentions": [],
            "replyTo": null,
            "supersedes": null,
            "pinned": false
        }]
    }));
    assert!(request_ruling("兼容策略如何选择？")?);
    st.drain("s_act");
    st.read(|db| {
        let sess = crate::repo::session(db, "s_act")?;
        assert_eq!(sess["question"]["prompt"], "请选择协议版本");
        Ok(())
    })?;

    // 4. Attempting merge in BoardEscalation is strictly rejected.
    expire_cooldown(&st)?;
    st.write_silent(|db| {
        db.execute(
            "UPDATE sessions SET state='artifact_ready', question=NULL WHERE id='s_act'",
            [],
        )?;
        Ok(())
    })?;
    scripted.lock().unwrap().push_back(json!({
        "intent": "merge",
        "targetTaskId": null,
        "title": "禁止自动合并",
        "message": "尝试自动合并",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "cancelTasks": [],
        "tasks": [],
        "boardPosts": []
    }));
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_act",
        "watchdog_l2",
        None
    )?);
    st.drain("s_act");
    st.read(|db| {
        let sess = crate::repo::session(db, "s_act")?;
        assert_eq!(sess["state"], "artifact_ready");
        assert!(
            sess["error"]
                .as_str()
                .is_some_and(|e| e.contains("公告板升级处理失败"))
        );
        Ok(())
    })?;
    Ok(())
}

fn create_coordinator_mention_post(db: &Connection, session_id: &str, body: &str) -> Result<i64> {
    Ok(board::create_post(
        db,
        &board::BoardPostInput {
            requirement: session_id.to_owned(),
            rev: None,
            author_kind: board::BoardAuthorKind::User,
            author_task_id: None,
            author_key: String::new(),
            author_attempt: None,
            kind: board::BoardPostKind::Question,
            body: body.to_owned(),
            mentions: vec![board::COORDINATOR_KEY.to_owned()],
            reply_to: None,
            supersedes: None,
            pinned: false,
        },
        &board::BoardCircuitLimits::default(),
    )?
    .id)
}

#[test]
fn board_escalation_suppressed_while_session_question_pending() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let calls = Arc::clone(&calls);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, _, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("unexpected coordinator call while question is pending")
        }));
    }

    let question = json!({
        "mode": "single",
        "prompt": "请选择方案",
        "options": ["方案 A", "方案 B"],
        "recommendedIndex": 0,
        "recommendation": "更稳妥"
    });
    let post_id = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,question)
             VALUES('s_q_block',?,'待答问题拦截测试','running',1,'main','',?2)",
            params![&root, question.to_string()],
        )?;
        create_coordinator_mention_post(db, "s_q_block", "是否可以交接？")
    })?;

    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_q_block",
        "mention",
        Some(post_id)
    )?);
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_q_block",
        "watchdog_l2",
        None
    )?);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    st.read(|db| {
        let sess = crate::repo::session(db, "s_q_block")?;
        assert_eq!(sess["analyzing"], 0);
        assert_eq!(sess["question"]["prompt"], "请选择方案");
        let escalation_count: i64 = db.query_row(
            "SELECT count(*) FROM timeline
             WHERE requirement = 's_q_block' AND task IS NULL
               AND json_extract(event, '$.kind') = 'board_escalation'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(escalation_count, 0);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn queued_board_escalation_skipped_when_normal_turn_sets_question() -> Result<()> {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(10);

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let calls = Arc::clone(&calls);
        let release_rx = Arc::clone(&release_rx);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, _, _| {
            let idx = calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(idx, 0, "queued escalation must not start after clarify");
            ready_tx.send(()).expect("signal normal turn ready");
            release_rx
                .lock()
                .expect("release lock poisoned")
                .recv_timeout(WAIT)
                .expect("wait for release signal");
            Ok(json!({
                "intent": "clarify",
                "title": "请确认方案",
                "message": "请先选择目标方案",
                "question": {
                    "mode": "single",
                    "prompt": "请选择继续方式",
                    "options": ["按方案 A 继续", "先暂停"],
                    "recommendedIndex": 0,
                    "recommendation": "改动更小"
                },
                "fullTest": false,
                "reviewTests": false,
                "tasks": [],
                "fanOut": [],
                "boardPosts": []
            })
            .to_string())
        }));
    }

    let source = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,analyzing,analysis)
             VALUES('s_q_skip',?,'澄清后跳过升级测试','running',1,'main','',1,'tok-clarify')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,analysis_state)
             VALUES('s_q_skip','user','请给方案选项','running')",
            [],
        )?;
        Ok(db.last_insert_rowid())
    })?;

    let runtime = crate::process::runtime()?;
    analyze(
        &st,
        &runtime,
        "s_q_skip".into(),
        root.clone(),
        "tok-clarify".into(),
        source,
        AnalysisKind::Normal,
    );

    ready_rx
        .recv_timeout(WAIT)
        .expect("normal turn should reach mock provider");
    let post_id = st.write(&root, |db| {
        create_coordinator_mention_post(db, "s_q_skip", "并行产物冲突如何处理？")
    })?;
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_q_skip",
        "mention",
        Some(post_id)
    )?);
    st.read(|db| {
        let status: String = db.query_row(
            "SELECT json_extract(event, '$.status') FROM timeline
             WHERE requirement = 's_q_skip' AND task IS NULL
               AND json_extract(event, '$.kind') = 'board_escalation'
               AND json_extract(event, '$.postId') = ?1",
            [post_id],
            |row| row.get(0),
        )?;
        assert_eq!(status, "queued");
        Ok(())
    })?;

    release_tx.send(()).expect("release normal turn");
    st.drain("s_q_skip");

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    st.read(|db| {
        let sess = crate::repo::session(db, "s_q_skip")?;
        assert_eq!(sess["analyzing"], 0);
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["question"]["prompt"], "请选择继续方式");
        let status: String = db.query_row(
            "SELECT json_extract(event, '$.status') FROM timeline
             WHERE requirement = 's_q_skip' AND task IS NULL
               AND json_extract(event, '$.kind') = 'board_escalation'
               AND json_extract(event, '$.postId') = ?1",
            [post_id],
            |row| row.get(0),
        )?;
        assert_eq!(status, "skipped");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn read_but_unanswered_question_still_dequeues_before_newer_question() -> Result<()> {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(10);

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));

    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let calls = Arc::clone(&calls);
        let release_rx = Arc::clone(&release_rx);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, invocation, _| {
            let idx = calls.fetch_add(1, Ordering::SeqCst);
            match idx {
                0 => Ok(json!({
                    "intent": "reply",
                    "title": "正常轮次覆盖旧提及",
                    "message": "已读取最新公告板并回复",
                    "question": null,
                    "fullTest": false,
                    "reviewTests": false,
                    "tasks": [],
                    "fanOut": [],
                    "boardPosts": []
                })
                .to_string()),
                1 => {
                    assert!(invocation.prompt.contains("旧问题待裁决"));
                    Ok(json!({
                        "intent": "noop",
                        "title": "",
                        "message": "",
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
                2 => {
                    ready_tx.send(()).expect("signal second normal turn ready");
                    release_rx
                        .lock()
                        .expect("release lock poisoned")
                        .recv_timeout(WAIT)
                        .expect("wait for release signal");
                    Ok(json!({
                        "intent": "reply",
                        "title": "第二轮正常回复",
                        "message": "第二轮结束前产生的新帖未包含在快照中",
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "fanOut": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
                3 => {
                    assert!(
                        invocation.prompt.contains("新帖触发升级"),
                        "dequeued escalation should inspect the newer post"
                    );
                    Ok(json!({
                        "intent": "reply",
                        "title": "处理新提及升级",
                        "message": "已处理新公告板提及",
                        "question": null,
                        "fullTest": false,
                        "reviewTests": false,
                        "tasks": [],
                        "fanOut": [],
                        "boardPosts": []
                    })
                    .to_string())
                }
                other => anyhow::bail!("unexpected coordinator call #{other}"),
            }
        }));
    }

    let old_post_id = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,analyzing,analysis)
             VALUES('s_cov',?,'覆盖旧提及测试','running',1,'main','',1,'tok-prev')",
            [&root],
        )?;
        create_coordinator_mention_post(db, "s_cov", "旧问题待裁决")
    })?;
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_cov",
        "mention",
        Some(old_post_id)
    )?);
    // Simulate previous turn ending without draining the queued escalation.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET analyzing=0, analysis=NULL WHERE id='s_cov'",
            [],
        )?;
        Ok(())
    })?;

    run_scripted_turn(&st, &root, "s_cov", "tok-normal-1", "请继续说明")?;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    st.read(|db| {
        let sess = crate::repo::session(db, "s_cov")?;
        assert_eq!(sess["analyzing"], 0);
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        let old_event: Value = db.query_row(
            "SELECT event FROM timeline
             WHERE requirement = 's_cov' AND task IS NULL
               AND json_extract(event, '$.kind') = 'board_escalation'
               AND json_extract(event, '$.postId') = ?1",
            [old_post_id],
            |row| row.get(0),
        )?;
        assert_eq!(old_event["status"], "completed");
        assert_eq!(old_event["result"], "noop");
        Ok(())
    })?;

    let source2 = st.write(&root, |db| {
        db.execute(
            "UPDATE timeline SET at=at-?1 WHERE requirement='s_cov' AND event->>'$.kind'='board_escalation'",
            [BOARD_ESCALATION_COOLDOWN_MS + 1_000],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,analysis_state)
             VALUES('s_cov','user','第二轮提问','running')",
            [],
        )?;
        let src = db.last_insert_rowid();
        db.execute(
            "UPDATE sessions SET analyzing=1, analysis='tok-normal-2', error=NULL WHERE id='s_cov'",
            [],
        )?;
        Ok(src)
    })?;
    let runtime = crate::process::runtime()?;
    analyze(
        &st,
        &runtime,
        "s_cov".into(),
        root.clone(),
        "tok-normal-2".into(),
        source2,
        AnalysisKind::Normal,
    );

    ready_rx
        .recv_timeout(WAIT)
        .expect("second normal turn should reach mock provider");
    let new_post_id = st.write(&root, |db| {
        create_coordinator_mention_post(db, "s_cov", "新帖触发升级 @coordinator")
    })?;
    assert!(new_post_id > old_post_id);
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_cov",
        "mention",
        Some(new_post_id)
    )?);
    release_tx.send(()).expect("release second normal turn");
    st.drain("s_cov");

    assert_eq!(calls.load(Ordering::SeqCst), 4);
    st.read(|db| {
        let sess = crate::repo::session(db, "s_cov")?;
        assert_eq!(sess["analyzing"], 0);
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        let new_status: String = db.query_row(
            "SELECT json_extract(event, '$.status') FROM timeline
             WHERE requirement = 's_cov' AND task IS NULL
               AND json_extract(event, '$.kind') = 'board_escalation'
               AND json_extract(event, '$.postId') = ?1",
            [new_post_id],
            |row| row.get(0),
        )?;
        assert_eq!(new_status, "completed");
        Ok(())
    })?;
    Ok(())
}
