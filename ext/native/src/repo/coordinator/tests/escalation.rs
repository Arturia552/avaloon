use super::*;

#[test]
fn enqueue_board_escalation_enforces_cooldown_cap_dedup_queueing_and_ephemeral_thread() -> Result<()>
{
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen_ctxs = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let calls = Arc::clone(&calls);
        let seen_ctxs = Arc::clone(&seen_ctxs);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock = Some(Box::new(move |_, invocation, _| {
            let ctx: Value =
                serde_json::from_str(invocation.prompt.lines().last().context("context")?)?;
            seen_ctxs.lock().unwrap().push(ctx.clone());
            let idx = calls.fetch_add(1, Ordering::SeqCst) + 1;
            let trigger_post_id = ctx["escalation"]["postId"].as_i64();
            Ok(json!({
                "intent": "reply",
                "title": "升级裁决",
                "message": format!("第 {idx} 次裁决已发布"),
                "question": null,
                "targetTaskId": null,
                "fullTest": false,
                "reviewTests": false,
                "cancelTasks": [],
                "tasks": [],
                "boardPosts": [{
                    "kind": "decision",
                    "body": format!("裁决 #{idx}"),
                    "mentions": ["worker-a"],
                    "replyTo": trigger_post_id,
                    "supersedes": null,
                    "pinned": false
                }]
            })
            .to_string())
        }));
    }

    let captured_events = Arc::new(Mutex::new(Vec::new()));
    st.set_board_event_hook(Arc::new(CaptureBoardHook {
        events: Arc::clone(&captured_events),
    }));

    let (p1_id, p2_id, p3_id, p4_id, p5_id, saved_thread) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('s_esc',?,'测试升级','running',1,'main','')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state)
             VALUES('t_a','s_esc','worker-a',?1,0,'running')",
            [json!({
                "key": "worker-a",
                "title": "任务A",
                "delivery": "交付A",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            })
            .to_string()],
        )?;
        let thread = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('s_esc','codex',NULL,?1,?2,0,'{}',1)",
            params![thread, PROTOCOL_VERSION],
        )?;
        let limits = board::BoardCircuitLimits::default();
        let mut ids = Vec::new();
        for i in 1..=5 {
            let post = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_esc".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Worker,
                    author_task_id: Some("t_a".into()),
                    author_key: "worker-a".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Question,
                    body: format!("需要裁决 #{i}"),
                    mentions: vec!["coordinator".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            ids.push(post.id);
        }
        Ok((ids[0], ids[1], ids[2], ids[3], ids[4], thread))
    })?;

    // Invalid inputs fail with Err.
    assert!(enqueue_board_escalation(&st, &root, "s_esc", "   ", None).is_err());
    assert!(enqueue_board_escalation(&st, &root, "s_esc", "mention", Some(999_999)).is_err());

    // 1st escalation starts immediately, emits BoardEvent::PostCreated, and preserves coordinator_threads.
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p1_id),
    )?);
    st.drain("s_esc");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        seen_ctxs.lock().unwrap()[0]["escalation"]["trigger"],
        "mention"
    );
    assert_eq!(seen_ctxs.lock().unwrap()[0]["escalation"]["postId"], p1_id);
    assert_eq!(
        captured_events.lock().unwrap().len(),
        1,
        "expected BoardEvent::PostCreated from coordinator escalation"
    );
    st.read(|db| {
        let preserved = storage::load(db, "s_esc")?.context("coordinator thread lost")?;
        assert_eq!(preserved.thread, saved_thread);
        assert!(preserved.valid);
        Ok(())
    })?;

    // Duplicate post_id in same rev is suppressed; immediate second escalation is suppressed by cooldown.
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p1_id),
    )?);
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p2_id),
    )?);

    // Backdate timeline timestamps to expire cooldown, then run 2nd and 3rd escalations up to cap.
    let expire_cooldown = || -> Result<()> {
        st.write_silent(|db| {
            db.execute(
                "UPDATE timeline SET at = at - ?1
                 WHERE requirement = 's_esc' AND json_extract(event,'$.kind') = 'board_escalation'",
                [BOARD_ESCALATION_COOLDOWN_MS + 1_000],
            )?;
            Ok(())
        })
    };
    expire_cooldown()?;
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "watchdog_l2",
        Some(p2_id),
    )?);
    st.drain("s_esc");
    expire_cooldown()?;
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p3_id),
    )?);
    st.drain("s_esc");
    assert_eq!(calls.load(Ordering::SeqCst), BOARD_ESCALATION_MAX_PER_REV);

    // 4th escalation in same rev hits per-rev cap even after cooldown expires.
    expire_cooldown()?;
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p4_id),
    )?);

    // Bumping rev resets cap & cooldown; busy session queues one escalation and drains via next_pending_analysis.
    st.write_silent(|db| {
        db.execute(
            "UPDATE sessions SET rev=2, analyzing=1, analysis='busy-tok' WHERE id='s_esc'",
            [],
        )?;
        Ok(())
    })?;
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "mention",
        Some(p4_id),
    )?);
    // Second queued escalation in same busy window is deduplicated/suppressed.
    assert!(!enqueue_board_escalation(
        &st,
        &root,
        "s_esc",
        "watchdog_l2",
        Some(p5_id),
    )?);
    assert_eq!(calls.load(Ordering::SeqCst), BOARD_ESCALATION_MAX_PER_REV);

    // Releasing analyzing and invoking next_pending_analysis executes the queued escalation.
    st.write_silent(|db| {
        db.execute(
            "UPDATE sessions SET analyzing=0, analysis=NULL WHERE id='s_esc'",
            [],
        )?;
        Ok(())
    })?;
    next_pending_analysis(&st, "s_esc", &root)?;
    st.drain("s_esc");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        BOARD_ESCALATION_MAX_PER_REV + 1
    );
    Ok(())
}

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
    assert!(enqueue_board_escalation(
        &st,
        &root,
        "s_act",
        "watchdog_l2",
        None
    )?);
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
    assert!(enqueue_board_escalation(
        &st, &root, "s_act", "mention", None
    )?);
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

#[test]
fn native_direct_acp_auto_title_applies_upgrades_protects_rename_and_skips_coordinator_mode()
-> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    assert!(crate::repo::skip_agent_event(&json!({
        "kind": "session_title",
        "title": "自动标题"
    })));
    assert!(
        crate::repo::sanitize_agent_event(&json!({
            "kind": "session_title",
            "title": "自动标题"
        }))
        .is_none()
    );

    struct TurnScript {
        thread: String,
        titles: Vec<String>,
        reply: String,
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let scripts = Arc::new(Mutex::new(VecDeque::<TurnScript>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let scripts = Arc::clone(&scripts);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, inv, _| {
            let payload: Value = serde_json::from_str(inv.prompt)?;
            let current = payload["currentMessage"]["content"].as_str().unwrap_or("");
            let route = if current.contains("规划这个模块的重构")
                || current.contains("补充一下约束")
            {
                "orchestrate"
            } else {
                "native"
            };
            Ok(json!({ "route": route }).to_string())
        }));
        agent.mock_session = Some(Box::new(move |_, _, _, _, _, _, emit| {
            let turn = scripts
                .lock()
                .unwrap()
                .pop_front()
                .context("missing scripted turn")?;
            emit(json!({"kind": "thread", "thread": turn.thread}));
            for title in turn.titles {
                emit(json!({"kind": "session_title", "title": title}));
            }
            Ok(turn.reply)
        }));
    }

    let agy_config = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        for (id, goal) in [
            ("native_direct", ""),
            ("native_upgrade", "新仓库会话"),
            ("native_rename", ""),
            ("native_legacy", "已有历史标题"),
            ("coord_mode", ""),
        ] {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
                 VALUES(?1,?2,?3,'main','',?4,?4)",
                params![id, &root, goal, &agy_config],
            )?;
        }
        Ok(())
    })?;

    let read_state =
        |st: &Arc<State>, sid: &str, thread: &str| -> Result<(String, Option<Value>, i64)> {
            st.read(|db| {
                let sess = crate::repo::session(db, sid)?;
                assert!(
                    sess["error"].is_null(),
                    "{sid} failed unexpectedly: {}",
                    sess["error"]
                );
                let goal = sess["goal"].as_str().unwrap_or("").to_owned();
                let usage = storage::load_usage(db, sid, "antigravity", thread)?;
                let leaked_titles: i64 = db.query_row(
                    "SELECT count(*) FROM timeline
                 WHERE requirement=? AND json_extract(event,'$.kind')='session_title'",
                    [sid],
                    |row| row.get(0),
                )?;
                Ok((goal, usage, leaked_titles))
            })
        };

    // 1. First native direct turn applies ACP title directly (latest non-empty wins) and never logs to timeline.
    let t1 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t1.clone(),
        titles: vec![
            "初版标题".into(),
            "修复登录接口鉴权漏洞".into(),
            "   ".into(),
        ],
        reply: "已分析登录接口问题".into(),
    });
    run_scripted_turn(
        &st,
        &root,
        "native_direct",
        "tok-direct-1",
        "帮我看看登录接口",
    )?;
    let (goal, usage, leaked) = read_state(&st, "native_direct", &t1)?;
    assert_eq!(goal, "修复登录接口鉴权漏洞");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("修复登录接口鉴权漏洞")
    );
    assert_eq!(leaked, 0);

    // 2. Greeting fallback on turn 1 -> silent turn 2 keeps autoTitle -> turn 3 upgrades to ACP title -> turn 4 refreshes again.
    let t2 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t2.clone(),
        titles: vec![],
        reply: "你好，有什么可以帮你？".into(),
    });
    run_scripted_turn(&st, &root, "native_upgrade", "tok-up-1", "你好")?;
    let (goal, usage, leaked) = read_state(&st, "native_upgrade", &t2)?;
    assert_eq!(goal, "你好");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("你好")
    );
    assert_eq!(leaked, 0);

    scripts.lock().unwrap().push_back(TurnScript {
        thread: t2.clone(),
        titles: vec![],
        reply: "请发一下报错日志".into(),
    });
    run_scripted_turn(&st, &root, "native_upgrade", "tok-up-2", "帮我查个问题")?;
    let (goal, usage, _) = read_state(&st, "native_upgrade", &t2)?;
    assert_eq!(goal, "你好");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("你好")
    );

    scripts.lock().unwrap().push_back(TurnScript {
        thread: t2.clone(),
        titles: vec!["排查数据库连接池泄漏".into()],
        reply: "定位到未关闭连接".into(),
    });
    run_scripted_turn(
        &st,
        &root,
        "native_upgrade",
        "tok-up-3",
        "连接池一直涨不释放",
    )?;
    let (goal, usage, leaked) = read_state(&st, "native_upgrade", &t2)?;
    assert_eq!(goal, "排查数据库连接池泄漏");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("排查数据库连接池泄漏")
    );
    assert_eq!(leaked, 0);

    scripts.lock().unwrap().push_back(TurnScript {
        thread: t2.clone(),
        titles: vec!["修复连接池连接归还逻辑".into()],
        reply: "给出修复建议".into(),
    });
    run_scripted_turn(&st, &root, "native_upgrade", "tok-up-4", "怎么改最稳妥？")?;
    let (goal, usage, _) = read_state(&st, "native_upgrade", &t2)?;
    assert_eq!(goal, "修复连接池连接归还逻辑");
    assert_eq!(
        usage.as_ref().and_then(|u| u["autoTitle"].as_str()),
        Some("修复连接池连接归还逻辑")
    );

    // 3. Manual rename strictly blocks subsequent ACP auto-title overrides (even if renamed back later).
    let t3 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t3.clone(),
        titles: vec![],
        reply: "你好！".into(),
    });
    run_scripted_turn(&st, &root, "native_rename", "tok-ren-1", "你好")?;
    let (goal, _, _) = read_state(&st, "native_rename", &t3)?;
    assert_eq!(goal, "你好");

    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET goal='用户手动重命名标题' WHERE id='native_rename'",
            [],
        )?;
        Ok(())
    })?;
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t3.clone(),
        titles: vec!["ACP 尝试覆盖用户标题".into()],
        reply: "好的，继续".into(),
    });
    run_scripted_turn(&st, &root, "native_rename", "tok-ren-2", "分析一下缓存策略")?;
    let (goal, usage, leaked) = read_state(&st, "native_rename", &t3)?;
    assert_eq!(goal, "用户手动重命名标题");
    assert!(
        usage.as_ref().is_none_or(|u| u["autoTitle"].is_null()),
        "manual rename should clear autoTitle tracking: {usage:?}"
    );
    assert_eq!(leaked, 0);

    // Renaming back to the old fallback text still stays protected.
    st.write(&root, |db| {
        db.execute(
            "UPDATE sessions SET goal='你好' WHERE id='native_rename'",
            [],
        )?;
        Ok(())
    })?;
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t3.clone(),
        titles: vec!["再次尝试覆盖".into()],
        reply: "明白".into(),
    });
    run_scripted_turn(&st, &root, "native_rename", "tok-ren-3", "继续排查")?;
    let (goal, _, _) = read_state(&st, "native_rename", &t3)?;
    assert_eq!(goal, "你好");

    // 4. Existing non-default goal without autoTitle is never overwritten by ACP title.
    let t4 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t4.clone(),
        titles: vec!["不应覆盖历史标题".into()],
        reply: "已收到".into(),
    });
    run_scripted_turn(&st, &root, "native_legacy", "tok-leg-1", "继续")?;
    let (goal, usage, _) = read_state(&st, "native_legacy", &t4)?;
    assert_eq!(goal, "已有历史标题");
    assert!(usage.as_ref().is_none_or(|u| u["autoTitle"].is_null()));

    // 5. Coordinator orchestration mode completely ignores ACP session_title and only uses Decision.title.
    let t5 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(TurnScript {
        thread: t5.clone(),
        titles: vec!["ACP 自动标题不应影响编排模式".into()],
        reply: json!({
            "intent": "reply",
            "title": "编排决策标题",
            "message": "已了解需求",
            "question": null,
            "targetTaskId": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "tasks": [],
            "boardPosts": []
        })
        .to_string(),
    });
    run_scripted_turn(
        &st,
        &root,
        "coord_mode",
        "tok-coord-1",
        "规划这个模块的重构",
    )?;
    let (goal, usage, leaked) = read_state(&st, "coord_mode", &t5)?;
    assert_eq!(goal, "编排决策标题");
    assert!(
        usage.as_ref().is_none_or(|u| u["autoTitle"].is_null()),
        "coordinator mode must not record autoTitle: {usage:?}"
    );
    assert_eq!(leaked, 0);

    scripts.lock().unwrap().push_back(TurnScript {
        thread: t5.clone(),
        titles: vec!["二次 ACP 标题也不应影响编排模式".into()],
        reply: json!({
            "intent": "reply",
            "title": "二次决策标题",
            "message": "收到补充",
            "question": null,
            "targetTaskId": null,
            "fullTest": false,
            "reviewTests": false,
            "cancelTasks": [],
            "tasks": [],
            "boardPosts": []
        })
        .to_string(),
    });
    run_scripted_turn(&st, &root, "coord_mode", "tok-coord-2", "补充一下约束")?;
    let (goal, usage, leaked) = read_state(&st, "coord_mode", &t5)?;
    assert_eq!(goal, "编排决策标题");
    assert!(usage.as_ref().is_none_or(|u| u["autoTitle"].is_null()));
    assert_eq!(leaked, 0);
    Ok(())
}

#[test]
fn native_direct_compact_recovery_preserves_auto_title_after_fallback_delete() -> Result<()> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct RecoveryScript {
        expect_new: bool,
        thread: String,
        titles: Vec<String>,
        outcome: std::result::Result<String, String>,
    }

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let scripts = Arc::new(Mutex::new(VecDeque::<RecoveryScript>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let scripts = Arc::clone(&scripts);
        let agent = &mut Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent;
        agent.router_mock = Some(Box::new(|_, _, _| Ok(r#"{"route":"native"}"#.to_owned())));
        agent.mock_session = Some(Box::new(move |_, _, session, _, _, _, emit| {
            let turn = scripts
                .lock()
                .unwrap()
                .pop_front()
                .context("missing scripted recovery turn")?;
            if turn.expect_new {
                assert!(
                    matches!(session, AgentSession::New),
                    "expected fresh provider thread"
                );
            } else {
                assert!(
                    matches!(session, AgentSession::Resume { .. }),
                    "expected resumed provider thread"
                );
            }
            emit(json!({"kind": "thread", "thread": turn.thread}));
            for title in turn.titles {
                emit(json!({"kind": "session_title", "title": title}));
            }
            turn.outcome.map_err(|msg| anyhow::anyhow!(msg))
        }));
    }

    let agy_config = json!({"provider": "antigravity", "model": null, "effort": null}).to_string();
    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        for (id, goal) in [
            ("compact_invalid", "新仓库会话"),
            ("compact_switch", "你好"),
            ("compact_renamed", "用户手动标题"),
        ] {
            db.execute(
                "INSERT INTO sessions(id,root,goal,branch,base,lead_config,worker_config)
                 VALUES(?1,?2,?3,'main','',?4,?4)",
                params![id, &root, goal, &agy_config],
            )?;
        }
        // Seed provider-switched session: previous turn ran on codex and recorded fallback autoTitle.
        let old_codex_thread = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('compact_switch','user','你好')",
            [],
        )?;
        let switch_prev_msg = db.last_insert_rowid();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('compact_switch','codex',NULL,?1,?2,?3,'{}',1)",
            params![
                old_codex_thread,
                session::NATIVE_DIRECT_PROTOCOL_VERSION,
                switch_prev_msg
            ],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('compact_switch','codex',?1,?2)",
            params![old_codex_thread, json!({"autoTitle": "你好"}).to_string()],
        )?;

        // Seed manually renamed session with invalid previous thread & old autoTitle.
        let old_renamed_thread = uuid::Uuid::new_v4().to_string();
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES('compact_renamed','user','你好')",
            [],
        )?;
        let renamed_prev_msg = db.last_insert_rowid();
        db.execute(
            "INSERT INTO coordinator_threads(session_id,provider,model,thread,protocol_version,last_message_id,context_snapshot,valid)
             VALUES('compact_renamed','antigravity',NULL,?1,?2,?3,'{}',0)",
            params![
                old_renamed_thread,
                session::NATIVE_DIRECT_PROTOCOL_VERSION,
                renamed_prev_msg
            ],
        )?;
        db.execute(
            "INSERT INTO coordinator_usage(session_id,provider,thread,usage)
             VALUES('compact_renamed','antigravity',?1,?2)",
            params![old_renamed_thread, json!({"autoTitle": "你好"}).to_string()],
        )?;
        Ok(())
    })?;

    // 1. saved.valid = false -> prepare_native_direct(None) deletes old thread/usage -> ask writes protocol_version=0
    //    and fails with context_length_exceeded -> Recovery::Compact retry succeeds without ACP title yet preserves autoTitle,
    //    so a subsequent resumed turn with an ACP title upgrades the fallback title.
    let t_invalid_1 = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_invalid_1.clone(),
        titles: vec![],
        outcome: Ok("你好，请问有什么需要帮忙？".into()),
    });
    run_scripted_turn(&st, &root, "compact_invalid", "tok-ci-1", "你好")?;
    st.write(&root, |db| {
        db.execute(
            "UPDATE coordinator_threads SET valid=0 WHERE session_id='compact_invalid'",
            [],
        )?;
        Ok(())
    })?;

    let t_invalid_opened = uuid::Uuid::new_v4().to_string();
    let t_invalid_recovered = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_invalid_opened,
        titles: vec![],
        outcome: Err("context_length_exceeded".into()),
    });
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_invalid_recovered.clone(),
        titles: vec![],
        outcome: Ok("压缩后已回复".into()),
    });
    run_scripted_turn(
        &st,
        &root,
        "compact_invalid",
        "tok-ci-2",
        "先帮我看下这段很长的日志",
    )?;
    assert!(
        scripts.lock().unwrap().is_empty(),
        "expected both fallback and compact recovery attempts to run"
    );
    st.read(|db| {
        let sess = crate::repo::session(db, "compact_invalid")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["goal"], "你好");
        let saved = storage::load(db, "compact_invalid")?.context("missing saved state")?;
        assert_eq!(saved.thread, t_invalid_recovered);
        assert_eq!(
            saved.protocol_version,
            session::NATIVE_DIRECT_PROTOCOL_VERSION
        );
        let usage =
            storage::load_usage(db, "compact_invalid", "antigravity", &t_invalid_recovered)?
                .context("missing recovered usage")?;
        assert_eq!(usage["autoTitle"], "你好");
        Ok(())
    })?;

    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: false,
        thread: t_invalid_recovered.clone(),
        titles: vec!["定位日志异常根因".into()],
        outcome: Ok("已定位异常根因".into()),
    });
    run_scripted_turn(&st, &root, "compact_invalid", "tok-ci-3", "根因找到了吗")?;
    assert!(scripts.lock().unwrap().is_empty());
    st.read(|db| {
        let sess = crate::repo::session(db, "compact_invalid")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["goal"], "定位日志异常根因");
        let usage =
            storage::load_usage(db, "compact_invalid", "antigravity", &t_invalid_recovered)?
                .context("missing upgraded usage")?;
        assert_eq!(usage["autoTitle"], "定位日志异常根因");
        Ok(())
    })?;

    // 2. Provider switch (codex -> antigravity) -> prepare_native_direct(None) deletes old codex usage ->
    //    ask writes protocol_version=0 and triggers Recovery::Compact -> retry receives ACP title and upgrades fallback goal.
    let t_switch_opened = uuid::Uuid::new_v4().to_string();
    let t_switch_recovered = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_switch_opened,
        titles: vec![],
        outcome: Err("context_window_exceeded".into()),
    });
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_switch_recovered.clone(),
        titles: vec!["排查切换代理后的内存泄漏".into()],
        outcome: Ok("压缩恢复后完成分析".into()),
    });
    run_scripted_turn(
        &st,
        &root,
        "compact_switch",
        "tok-cs-1",
        "切换代理后继续排查内存泄漏",
    )?;
    assert!(
        scripts.lock().unwrap().is_empty(),
        "expected provider-switch fallback and compact recovery attempts to run"
    );
    st.read(|db| {
        let sess = crate::repo::session(db, "compact_switch")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["goal"], "排查切换代理后的内存泄漏");
        let usage = storage::load_usage(db, "compact_switch", "antigravity", &t_switch_recovered)?
            .context("missing switched usage")?;
        assert_eq!(usage["autoTitle"], "排查切换代理后的内存泄漏");
        Ok(())
    })?;

    // 3. Manual rename remains strictly protected even across fallback delete + Recovery::Compact.
    let t_ren_opened = uuid::Uuid::new_v4().to_string();
    let t_ren_recovered = uuid::Uuid::new_v4().to_string();
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_ren_opened,
        titles: vec![],
        outcome: Err("context_length_exceeded".into()),
    });
    scripts.lock().unwrap().push_back(RecoveryScript {
        expect_new: true,
        thread: t_ren_recovered.clone(),
        titles: vec!["压缩恢复后不应覆盖用户标题".into()],
        outcome: Ok("已收到".into()),
    });
    run_scripted_turn(&st, &root, "compact_renamed", "tok-cr-1", "继续")?;
    assert!(scripts.lock().unwrap().is_empty());
    st.read(|db| {
        let sess = crate::repo::session(db, "compact_renamed")?;
        assert!(sess["error"].is_null(), "{}", sess["error"]);
        assert_eq!(sess["goal"], "用户手动标题");
        let usage = storage::load_usage(db, "compact_renamed", "antigravity", &t_ren_recovered)?
            .context("missing renamed usage")?;
        assert!(usage["autoTitle"].is_null());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn coordinator_decision_materializes_fan_out_for_plan_and_execute_and_filters_skills() -> Result<()>
{
    use std::collections::VecDeque;
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let replies = Arc::new(Mutex::new(VecDeque::<Value>::new()));
    let mut st = State::open(&tmp.path().join("state"))?;
    {
        let replies = Arc::clone(&replies);
        Arc::get_mut(&mut st)
            .expect("fresh state is unique")
            .agent
            .mock_session = Some(Box::new(move |_, invocation, _, _, _, _, emit| {
            emit(json!({"kind": "thread", "thread": uuid::Uuid::new_v4().to_string()}));
            if invocation.schema.is_some() {
                Ok(replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .context("missing coordinator reply")?
                    .to_string())
            } else {
                Ok("只读分片调研完成".into())
            }
        }));
    }

    st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('fan_plan',?,'扇出计划测试','draft',1,'main',''),
                   ('fan_exec',?,'扇出执行测试','draft',1,'main','')",
            [&root],
        )?;
        Ok(())
    })?;

    // 1. Intent::Plan materializes fanOut into sessions.plan.tasks, filters skills, and records observation.
    replies.lock().unwrap().push_back(json!({
        "intent": "plan",
        "title": "只读分片计划",
        "message": "已生成只读分片计划待确认",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "tasks": [],
        "fanOut": [{
            "keyPrefix": "audit",
            "titlePrefix": "只读排查",
            "deliveryTemplate": "排查 {target}（{paths}）",
            "items": [
                {"key": "api", "target": "接口层", "paths": ["src/api.rs"], "note": null},
                {"key": "store", "target": "存储层", "paths": ["src/store.rs"], "note": "检查索引"}
            ],
            "workspace": "readonly",
            "dependsOn": [],
            "forkFrom": "coordinator",
            "sharedPaths": ["src/common.rs"],
            "skills": ["simplify", "disallowed-skill"]
        }],
        "boardPosts": []
    }));
    run_scripted_turn(
        &st,
        &root,
        "fan_plan",
        "tok-fan-plan",
        "使用 $simplify 先出一份分片排查计划",
    )?;
    st.read(|db| {
        let sess = crate::repo::session(db, "fan_plan")?;
        let plan_raw = crate::state::field(&sess, "plan")?;
        let plan_json: Value = serde_json::from_str(plan_raw)?;
        assert!(plan_json.get("fanOut").is_none());
        let tasks = plan_json["tasks"].as_array().context("plan tasks")?;
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0]["key"], "audit-api");
        assert_eq!(tasks[0]["forkFrom"], "coordinator");
        assert_eq!(tasks[0]["skills"], json!(["simplify"]));
        assert_eq!(tasks[0]["paths"], json!(["src/api.rs", "src/common.rs"]));
        assert_eq!(tasks[1]["key"], "audit-store");
        assert!(
            tasks[1]["delivery"]
                .as_str()
                .unwrap_or("")
                .contains("补充说明：检查索引")
        );
        let obs = capsule::load_active_observations(db, "fan_plan")?;
        assert_eq!(obs.len(), 1);
        assert!(obs[0].content.contains("audit-api"));
        assert!(obs[0].content.contains("audit-store"));
        Ok(())
    })?;

    // 2. Intent::Execute materializes fanOut into standard tasks rows and schedules them to completion.
    replies.lock().unwrap().push_back(json!({
        "intent": "execute",
        "title": "并行只读分片",
        "message": "已展开并启动只读分片",
        "question": null,
        "fullTest": false,
        "reviewTests": false,
        "tasks": [],
        "fanOut": [{
            "keyPrefix": "scan",
            "titlePrefix": "扫描",
            "deliveryTemplate": "只读扫描 {target}",
            "items": [
                {"key": null, "target": "前端目录", "paths": ["desktop"], "note": null},
                {"key": null, "target": "后端目录", "paths": ["ext"], "note": null}
            ],
            "workspace": "readonly",
            "dependsOn": [],
            "forkFrom": "coordinator",
            "sharedPaths": []
        }],
        "boardPosts": []
    }));
    run_scripted_turn(
        &st,
        &root,
        "fan_exec",
        "tok-fan-exec",
        "直接并行扫描前后端目录",
    )?;
    assert!(st.drain_timeout("fan_exec", std::time::Duration::from_secs(20)));
    st.read(|db| {
        let sess = crate::repo::session(db, "fan_exec")?;
        assert_eq!(sess["state"], "completed", "{}", sess["error"]);
        let keys: Vec<String> = crate::state::rows(
            db,
            "SELECT plan_key FROM tasks WHERE requirement='fan_exec' AND enabled=1 ORDER BY ordinal",
            [],
        )?
        .into_iter()
        .map(|row| crate::state::field(&row, "plan_key").map(str::to_owned))
        .collect::<Result<_>>()?;
        assert_eq!(keys, vec!["scan-1", "scan-2"]);
        Ok(())
    })
}

#[test]
fn board_escalation_isolates_history_skips_old_images_and_trims_tail_by_watermark_and_budget()
-> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};

    // 1x1 transparent PNG in base64.
    const PNG_1X1_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let st = State::open(&tmp.path().join("state"))?;
    let long_tail_user = labeled("ESC_TAIL_USER_HEAD:", 'u', ":ESC_TAIL_USER_END", 4_500);
    let missing_disk_img = tmp
        .path()
        .join("deleted_historical_image.png")
        .to_string_lossy()
        .into_owned();

    let (m1, m2, p_trig) = st.write(&root, |db| {
        db.execute("INSERT INTO projects VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,analyzing,analysis)
             VALUES('s_esc_iso',?,'升级历史隔离测试','running',1,'main','',1,'tok-esc')",
            [&root],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content)
             VALUES('s_esc_iso','user','早期会话级需求')",
            [],
        )?;
        let m1 = db.last_insert_rowid();

        let attachments = json!([
            {"path": "repo-file:oldimg1", "name": "old.png", "mime": "image/png", "bytes": 68},
            {"path": missing_disk_img, "name": "gone.png", "mime": "image/png", "bytes": 120}
        ]);
        db.execute(
            "INSERT INTO messages(requirement,role,content,attachments)
             VALUES('s_esc_iso','user',?1,?2)",
            params![&long_tail_user, attachments.to_string()],
        )?;
        let m2 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO message_files(id,message,name,mime,content)
             VALUES('oldimg1',?1,'old.png','image/png',?2)",
            params![m2, PNG_1X1_B64],
        )?;

        let active_def = json!({
            "key": "worker-live",
            "title": "活跃任务",
            "delivery": "执行中",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        let replaced_def = json!({
            "key": "worker-old",
            "title": "已替换旧任务",
            "delivery": "已废弃",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "readonly"
        });
        db.execute(
            "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
             VALUES('t_live','s_esc_iso',?1,'worker-live',?2,0,'running',1),
                   ('t_old','s_esc_iso',?1,'worker-old',?3,1,'superseded',0)",
            params![m1, active_def.to_string(), replaced_def.to_string()],
        )?;

        let post = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_esc_iso".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t_live".into()),
                author_key: "worker-live".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Question,
                body: "请协调员确认边界".into(),
                mentions: vec!["coordinator".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &board::BoardCircuitLimits::default(),
        )?;
        let _ = STANDARD.decode(PNG_1X1_B64)?;
        Ok((m1, m2, post.id))
    })?;

    let esc_kind = Arc::new(AnalysisKind::BoardEscalation {
        trigger: "mention".into(),
        post_id: Some(p_trig),
        event_id: 1,
    });

    // 1. When max(messages.id) == m2 has historical images and >4000 chars:
    //    - images list is empty (neither repo-file image nor deleted disk image is resent/copied);
    //    - id == source (m2) is NOT exempted from SQL/history truncation.
    let prepared_m2 = Analysis {
        st: Arc::clone(&st),
        session: "s_esc_iso".into(),
        root: root.clone(),
        token: "tok-esc".into(),
        source: m2,
        kind: Arc::clone(&esc_kind),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    assert!(
        prepared_m2.images.is_empty(),
        "escalation must never resend historical message images: {:?}",
        prepared_m2.images
    );
    let PreparedMode::Coordinator(coord_m2) = prepared_m2.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let raw_m2 = coord_m2.context["messages"]
        .as_array()
        .context("raw messages")?
        .iter()
        .find(|m| m["id"].as_i64() == Some(m2))
        .context("missing m2 in raw context")?;
    let raw_m2_text = raw_m2["content"].as_str().unwrap_or("");
    assert!(
        raw_m2_text.chars().count() <= crate::prompts::HISTORY_MESSAGE_MAX_CHARS,
        "id == source in BoardEscalation must not bypass history truncation"
    );
    assert!(!raw_m2_text.contains(":ESC_TAIL_USER_END"));

    let payload_m2: Value =
        serde_json::from_str(coord_m2.prompt.lines().last().context("missing payload")?)?;
    let projected_m2 = payload_m2["messages"]
        .as_array()
        .context("projected messages")?
        .iter()
        .find(|m| m["id"].as_i64() == Some(m2))
        .context("missing m2 in projected payload")?;
    assert!(
        !projected_m2["content"]
            .as_str()
            .unwrap_or("")
            .contains(":ESC_TAIL_USER_END")
    );

    // 2. When the latest message (m3 == source) targets a subtask (even a replaced/disabled task t_old):
    //    - subtask messages (target_task_id IS NOT NULL) are excluded from escalation history;
    //    - replaced task t_old (enabled = 0) is excluded from tasks.
    let m3 = st.write_silent(|db| {
        db.execute(
            "INSERT INTO messages(requirement,role,content,target_task_id)
             VALUES('s_esc_iso','user','SUBTASK_TARGETED_POLLUTION','t_old')",
            [],
        )?;
        Ok(db.last_insert_rowid())
    })?;
    let prepared_m3 = Analysis {
        st: Arc::clone(&st),
        session: "s_esc_iso".into(),
        root: root.clone(),
        token: "tok-esc".into(),
        source: m3,
        kind: Arc::clone(&esc_kind),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_m3) = prepared_m3.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_m3: Value =
        serde_json::from_str(coord_m3.prompt.lines().last().context("missing payload")?)?;
    assert!(payload_m3["targetTask"].is_null());
    let msg_ids: Vec<i64> = payload_m3["messages"]
        .as_array()
        .context("messages")?
        .iter()
        .filter_map(|m| m["id"].as_i64())
        .collect();
    assert_eq!(msg_ids, vec![m1, m2]);
    assert!(!coord_m3.prompt.contains("SUBTASK_TARGETED_POLLUTION"));
    let task_ids: Vec<&str> = payload_m3["tasks"]
        .as_array()
        .context("tasks")?
        .iter()
        .filter_map(|t| t["id"].as_str())
        .collect();
    assert_eq!(task_ids, vec!["t_live"]);

    // 3. Tight history budget in BoardEscalation also trims/drops the final historical message,
    //    and capsule watermarks.message_id >= m2 trims ALL historical messages including m2.
    let tight_model = crate::prompts::coordinator_model_context(
        &crate::prompts::CoordinatorPrompt {
            mode: crate::prompts::CoordinatorMode::BoardEscalation,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &coord_m3.context,
        },
        None,
        crate::prompts::context::ContextWindow {
            size: 1_200,
            used: 0,
        },
    );
    let tight_msgs = tight_model.payload["messages"]
        .as_array()
        .context("tight messages")?;
    let tight_chars: usize = tight_msgs
        .iter()
        .map(|m| m.to_string().chars().count())
        .sum();
    assert!(
        tight_chars <= 100,
        "escalation tail history must obey budget.history (got {tight_chars} chars: {tight_msgs:?})"
    );

    st.write_silent(|db| {
        capsule::save_capsule(
            db,
            "s_esc_iso",
            capsule::CapsuleSource::PrefixedHandoff,
            &capsule::SessionCapsule {
                goal: "已吸收全部历史消息".into(),
                decisions: vec!["沿用既有边界".into()],
                watermarks: capsule::CapsuleWatermarks {
                    message_id: m3,
                    post_id: 0,
                    timeline_id: 0,
                },
                ..capsule::SessionCapsule::default()
            },
        )?;
        Ok(())
    })?;
    let prepared_wm = Analysis {
        st: Arc::clone(&st),
        session: "s_esc_iso".into(),
        root,
        token: "tok-esc".into(),
        source: m3,
        kind: esc_kind,
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_wm) = prepared_wm.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_wm: Value =
        serde_json::from_str(coord_wm.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(payload_wm["messages"], json!([]));
    Ok(())
}

#[test]
fn board_context_deduplicates_inlined_board_observations_and_escalation_trigger_post() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_string_lossy().into_owned();
    let st = State::open(&tmp.path().join("state"))?;

    let (source, p_contract, p_slid_handoff, p_blocker, p_recent_handoff, task_obs_id) =
        st.write(&root, |db| {
            db.execute("INSERT INTO projects VALUES(?)", [&root])?;
            db.execute(
                "INSERT INTO sessions(id,root,goal,state,rev,branch,base,analyzing,analysis)
                 VALUES('s_bdedup',?,'公告板去重测试','running',1,'main','',1,'tok-bd')",
                [&root],
            )?;
            db.execute(
                "INSERT INTO messages(requirement,role,content)
                 VALUES('s_bdedup','user','检查板面与观察去重')",
                [],
            )?;
            let source = db.last_insert_rowid();
            let worker_def = json!({
                "key": "worker-a",
                "title": "子任务A",
                "delivery": "实现模块A",
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "readonly"
            });
            db.execute(
                "INSERT INTO tasks(id,requirement,source,plan_key,definition,ordinal,state,enabled)
                 VALUES('t_a','s_bdedup',?1,'worker-a',?2,0,'running',1)",
                params![source, worker_def.to_string()],
            )?;

            let limits = board::BoardCircuitLimits {
                max_posts_per_task: 128,
                max_posts_per_session: 256,
                ..board::BoardCircuitLimits::default()
            };
            let contract = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_bdedup".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Contract,
                    body: "ACTIVE_CONTRACT_BODY_ONCE".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &limits,
            )?;
            let slid_handoff = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_bdedup".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Worker,
                    author_task_id: Some("t_a".into()),
                    author_key: "worker-a".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Handoff,
                    body: "SLID_OUT_HANDOFF_KEEP_IN_OBS".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            let blocker = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_bdedup".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Worker,
                    author_task_id: Some("t_a".into()),
                    author_key: "worker-a".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Blocker,
                    body: "ACTIVE_BLOCKER_TRIGGER_BODY".into(),
                    mentions: vec!["coordinator".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            // Push 40 status posts so `slid_handoff` slides out of the 40-post `board.posts` window.
            for idx in 0..40 {
                board::create_post(
                    db,
                    &board::BoardPostInput {
                        requirement: "s_bdedup".into(),
                        rev: None,
                        author_kind: board::BoardAuthorKind::Worker,
                        author_task_id: Some("t_a".into()),
                        author_key: "worker-a".into(),
                        author_attempt: None,
                        kind: board::BoardPostKind::Status,
                        body: format!("状态进展 #{idx}"),
                        mentions: vec![],
                        reply_to: None,
                        supersedes: None,
                        pinned: false,
                    },
                    &limits,
                )?;
            }
            let recent_handoff = board::create_post(
                db,
                &board::BoardPostInput {
                    requirement: "s_bdedup".into(),
                    rev: None,
                    author_kind: board::BoardAuthorKind::Worker,
                    author_task_id: Some("t_a".into()),
                    author_key: "worker-a".into(),
                    author_attempt: None,
                    kind: board::BoardPostKind::Handoff,
                    body: "RECENT_WINDOW_HANDOFF_BODY".into(),
                    mentions: vec!["coordinator".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &limits,
            )?;
            let task_obs = capsule::record_observation(
                db,
                "s_bdedup",
                &capsule::RecordObservationInput {
                    kind: capsule::ObservationKind::Progress,
                    priority: capsule::ObservationPriority::Normal,
                    source_type: capsule::ObservationSourceType::Task,
                    source_ref: Some("task:t_a:att1:summary".into()),
                    content: "NON_BOARD_TASK_OBS_KEEP".into(),
                },
            )?;
            Ok((
                source,
                contract.id,
                slid_handoff.id,
                blocker.id,
                recent_handoff.id,
                task_obs.id,
            ))
        })?;

    // 1. Normal turn: observations drop activeContracts, blockers, and recent-40 board.posts entries,
    //    keeping ONLY the board_post observation that slid out of the 40-post window + non-board observations.
    let normal = Analysis {
        st: Arc::clone(&st),
        session: "s_bdedup".into(),
        root: root.clone(),
        token: "tok-bd".into(),
        source,
        kind: Arc::new(AnalysisKind::Normal),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_norm) = normal.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_norm: Value = serde_json::from_str(
        coord_norm
            .prompt
            .lines()
            .last()
            .context("missing payload")?,
    )?;
    assert_eq!(
        payload_norm["board"]["activeContracts"][0]["id"],
        p_contract
    );
    assert_eq!(payload_norm["board"]["blockers"][0]["id"], p_blocker);
    let recent_post_ids: Vec<i64> = payload_norm["board"]["posts"]
        .as_array()
        .context("board.posts")?
        .iter()
        .filter_map(|p| p["id"].as_i64())
        .collect();
    assert!(recent_post_ids.contains(&p_recent_handoff));
    assert!(!recent_post_ids.contains(&p_slid_handoff));

    let norm_obs = payload_norm["observations"]
        .as_array()
        .context("observations")?;
    let norm_refs: Vec<&str> = norm_obs
        .iter()
        .filter_map(|o| o["sourceRef"].as_str())
        .collect();
    let slid_ref = format!("post:{p_slid_handoff}");
    assert_eq!(
        norm_refs,
        vec![slid_ref.as_str(), "task:t_a:att1:summary"],
        "only slid-out board observation and non-board observation should remain: {norm_obs:?}"
    );
    assert!(
        norm_obs
            .iter()
            .any(|o| o["id"].as_i64() == Some(task_obs_id))
    );

    // Incremental follow-up turn with unchanged board must NOT re-inject inlined board observations.
    let mut next_ctx = coord_norm.context.clone();
    next_ctx["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": source + 1, "role": "user", "content": "继续"}));
    let delta = crate::prompts::coordinator_model_context(
        &crate::prompts::CoordinatorPrompt {
            mode: crate::prompts::CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills: &[],
            handoff_section: "",
            context: &next_ctx,
        },
        Some(coord_norm.snapshot),
        crate::prompts::context::ContextWindow {
            size: 64_000,
            used: 4_000,
        },
    );
    assert!(delta.payload.get("board").is_none());
    assert!(delta.payload.get("observations").is_none());

    // 2. BoardEscalation triggered by Blocker post: `escalation.post` carries full body once;
    //    `board.blockers` and `observations` both omit `p_blocker` (no double/triple injection).
    let esc_blocker = Analysis {
        st: Arc::clone(&st),
        session: "s_bdedup".into(),
        root: root.clone(),
        token: "tok-bd".into(),
        source,
        kind: Arc::new(AnalysisKind::BoardEscalation {
            trigger: "mention".into(),
            post_id: Some(p_blocker),
            event_id: 10,
        }),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_eb) = esc_blocker.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_eb: Value =
        serde_json::from_str(coord_eb.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(payload_eb["escalation"]["post"]["id"], p_blocker);
    assert_eq!(
        payload_eb["escalation"]["post"]["body"],
        "ACTIVE_BLOCKER_TRIGGER_BODY"
    );
    assert!(
        payload_eb["board"].get("blockers").is_none(),
        "trigger blocker post must be removed from board.blockers when escalation.post carries it"
    );
    assert_eq!(
        coord_eb
            .prompt
            .matches("ACTIVE_BLOCKER_TRIGGER_BODY")
            .count(),
        1,
        "trigger blocker body must appear exactly once across the entire prompt"
    );

    // 3. BoardEscalation triggered by Handoff post in `posts`: removed from `board.posts` & `observations`.
    let esc_handoff = Analysis {
        st: Arc::clone(&st),
        session: "s_bdedup".into(),
        root,
        token: "tok-bd".into(),
        source,
        kind: Arc::new(AnalysisKind::BoardEscalation {
            trigger: "mention".into(),
            post_id: Some(p_recent_handoff),
            event_id: 11,
        }),
        cancel: Cancellation::default(),
        provider_session: Session::default(),
        repair_conflicts: None,
    }
    .prepare(None)?;
    let PreparedMode::Coordinator(coord_eh) = esc_handoff.mode else {
        anyhow::bail!("expected coordinator mode");
    };
    let payload_eh: Value =
        serde_json::from_str(coord_eh.prompt.lines().last().context("missing payload")?)?;
    assert_eq!(payload_eh["escalation"]["post"]["id"], p_recent_handoff);
    assert!(
        !payload_eh["board"]["posts"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| p["id"].as_i64() == Some(p_recent_handoff))
    );
    assert_eq!(
        coord_eh
            .prompt
            .matches("RECENT_WINDOW_HANDOFF_BODY")
            .count(),
        1,
        "trigger handoff body must appear exactly once across the entire prompt"
    );
    Ok(())
}
