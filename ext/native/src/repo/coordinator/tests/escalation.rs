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
