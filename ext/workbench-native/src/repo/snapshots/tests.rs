use super::*;

#[test]
fn snapshot_cursors_respect_root_visibility_and_gaps() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.write_silent(|db| {
        db.execute_batch(
            r#"INSERT INTO projects VALUES('root'),('other');
                   INSERT INTO sessions(id,root,goal,branch,base) VALUES
                       ('s','root','','main','base'),('o','other','','main','base');
                   INSERT INTO messages(id,requirement,role,content) VALUES
                       (3,'s','user','a'),(6,'o','user','b');
                   INSERT INTO timeline(id,requirement,at,event) VALUES
                       (3,'s',0,'{"kind":"stage"}'),(4,'s',0,'{"kind":"usage"}'),
                       (5,'s',0,'{"kind":"acp"}'),(6,'o',0,'{"kind":"stage"}');
                   INSERT INTO board_posts(id,requirement,rev,author_kind,author_key,kind,body,mentions,pinned,created_at) VALUES
                       (4,'s',1,'coordinator','coordinator','contract','v1','[]',1,100),
                       (8,'o',1,'coordinator','coordinator','contract','other','[]',0,200);"#,
        )?;
        assert!(snapshot_cursors_valid(db, "root", true, 2, 2, 0)?);
        assert!(snapshot_cursors_valid(db, "root", true, 3, 3, 4)?);
        assert!(snapshot_cursors_valid(db, "root", true, 3, 3, 2)?);
        assert!(!snapshot_cursors_valid(db, "root", true, 4, 3, 4)?);
        assert!(snapshot_cursors_valid(db, "root", false, 4, 3, 4)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 5, 0, 0)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 0, 4, 0)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 0, 0, 5)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 0, 0, 8)?);
        assert!(!snapshot_cursors_valid(db, "root", false, -1, 0, 0)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 0, -1, 0)?);
        assert!(!snapshot_cursors_valid(db, "root", false, 0, 0, -1)?);
        Ok(())
    })
}

fn seed_task(
    db: &Connection,
    requirement: &str,
    task_id: &str,
    key: &str,
    state: &str,
    enabled: i64,
    ordinal: i64,
) -> Result<()> {
    let def = json!({
        "key": key,
        "title": key,
        "delivery": key,
        "dependsOn": [],
        "paths": [],
        "reusePaths": [],
        "reuseAttempt": null,
        "workspace": "worktree"
    })
    .to_string();
    db.execute(
        "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![task_id, requirement, key, def, ordinal, state, enabled],
    )?;
    Ok(())
}

#[test]
fn snapshot_delivers_incremental_board_posts_and_task_sleep_mentions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.repos
        .lock()
        .expect("repos lock poisoned")
        .insert("root".into(), json!({"root": "root", "branch": "main"}));
    st.repos
        .lock()
        .expect("repos lock poisoned")
        .insert("other".into(), json!({"root": "other", "branch": "main"}));

    let limits = board::BoardCircuitLimits::default();
    let (p1_id, p2_id, p3_id, p4_id, p5_id) = st.write("root", |db| {
        db.execute_batch(
            "INSERT INTO projects VALUES('root'),('other');
             INSERT INTO sessions(id,root,goal,state,rev,branch,base) VALUES
                 ('s1','root','主会话','running',2,'main','base'),
                 ('s_other','other','外部仓库','running',1,'main','base');",
        )?;
        seed_task(db, "s1", "t-api", "api", "running", 1, 0)?;
        seed_task(db, "s1", "t-ui", "ui", "sleeping", 1, 1)?;
        seed_task(db, "s1", "t-ui-old", "ui", "sleeping", 0, 2)?;

        let p1 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: board::BoardPostKind::Contract,
                body: "初版接口契约".into(),
                mentions: vec!["ui".into()],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &limits,
        )?;
        // Advance ui read cursor past p1, then record sleep intent at watermark p1.
        board::read_posts(
            db,
            "s1",
            &board::BoardReadQuery {
                cursor_task_id: Some("t-ui".into()),
                advance_cursor: true,
                ..Default::default()
            },
        )?;
        let sleep_outcome = board::record_sleep_intent(
            db,
            &board::BoardSleepInput {
                requirement: "s1".into(),
                task_id: "t-ui".into(),
                after_post_id: Some(p1.id),
                reason: "等待 api 定稿".into(),
                wait_for: vec!["@api".into()],
            },
        )?;
        assert!(matches!(sleep_outcome, board::BoardSleepOutcome::Sleeping { .. }));

        // p2 authored by ui itself (should not count as unread mention for ui).
        let p2 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t-ui".into()),
                author_key: "ui".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Question,
                body: "请问返回字段名".into(),
                mentions: vec!["api".into()],
                reply_to: Some(p1.id),
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        // p3 replies to ui's p2 without explicit @ui -> counts as unread mention for ui, until superseded by p4.
        let p3 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t-api".into()),
                author_key: "api".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Answer,
                body: "旧回复".into(),
                mentions: vec![],
                reply_to: Some(p2.id),
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        // p4 supersedes p3 and replies to ui's p2 -> counts as 1 unread mention for ui (p3 excluded).
        let p4 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Worker,
                author_task_id: Some("t-api".into()),
                author_key: "api".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Answer,
                body: "最终回复".into(),
                mentions: vec![],
                reply_to: Some(p2.id),
                supersedes: Some(p3.id),
                pinned: false,
            },
            &limits,
        )?;
        // p5 explicitly mentions ui -> counts as 2nd unread mention for ui.
        let p5 = board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Notice,
                body: "请 @ui 核对".into(),
                mentions: vec!["ui".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        // Post in another repo root must never leak into "root" snapshot.
        board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s_other".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Notice,
                body: "other root".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        Ok((p1.id, p2.id, p3.id, p4.id, p5.id))
    })?;

    let full = snapshot_response(&st, "root", &json!({}), false)?;
    let posts = full["boardPosts"].as_array().context("missing boardPosts")?;
    let ids: Vec<i64> = posts.iter().map(|p| p["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, vec![p1_id, p2_id, p3_id, p4_id, p5_id]);

    // Verify exact camelCase schema on boardPosts entries.
    assert_eq!(posts[0]["requirement"], "s1");
    assert_eq!(posts[0]["rev"], 2);
    assert_eq!(posts[0]["authorKind"], "coordinator");
    assert!(posts[0]["authorTaskId"].is_null());
    assert_eq!(posts[0]["authorKey"], "coordinator");
    assert_eq!(posts[0]["kind"], "contract");
    assert_eq!(posts[0]["body"], "初版接口契约");
    assert_eq!(posts[0]["mentions"], json!(["ui"]));
    assert!(posts[0]["replyTo"].is_null());
    assert!(posts[0]["supersedes"].is_null());
    assert_eq!(posts[0]["pinned"], json!(true));
    assert!(posts[0]["createdAt"].is_i64());

    assert_eq!(posts[3]["authorKind"], "worker");
    assert_eq!(posts[3]["authorTaskId"], "t-api");
    assert_eq!(posts[3]["replyTo"], p2_id);
    assert_eq!(posts[3]["supersedes"], p3_id);
    assert_eq!(posts[3]["pinned"], json!(false));

    // Verify TaskView.sleep and TaskView.unreadMentions.
    let tasks = full["tasks"].as_array().context("missing tasks")?;
    let find_task = |tid: &str| {
        tasks
            .iter()
            .find(|t| t["id"].as_str() == Some(tid))
            .expect("task exists")
    };
    let ui_view = &find_task("t-ui")["view"];
    assert_eq!(
        ui_view["sleep"],
        json!({
            "reason": "等待 api 定稿",
            "waitFor": ["api"],
            "sincePostId": p1_id
        })
    );
    assert_eq!(ui_view["unreadMentions"], 2);

    let api_view = &find_task("t-api")["view"];
    assert!(api_view["sleep"].is_null());
    assert_eq!(api_view["unreadMentions"], 1);

    let disabled_ui_view = &find_task("t-ui-old")["view"];
    assert!(disabled_ui_view["sleep"].is_null());
    assert_eq!(disabled_ui_view["unreadMentions"], 0);

    // Matching seq/stateHash/cursors returns unchanged.
    let seq1 = full["seq"].as_i64().unwrap();
    let hash1 = full["stateHash"].as_str().unwrap().to_owned();
    let unchanged = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq1,
            "stateHash": hash1,
            "afterTimeline": 0,
            "afterMessage": 0,
            "afterBoardPost": p5_id,
            "compact": true,
            "includeTimeline": false
        }),
        true,
    )?;
    assert_eq!(unchanged["unchanged"], json!(true));

    // New post with no mentions keeps stateHash identical and streams only the new board post in delta.
    let p6_id = st.write("root", |db| {
        Ok(board::create_post(
            db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: board::BoardAuthorKind::System,
                author_task_id: None,
                author_key: "system".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Status,
                body: "心跳正常".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?
        .id)
    })?;

    let delta = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq1,
            "stateHash": hash1,
            "afterTimeline": 0,
            "afterMessage": 0,
            "afterBoardPost": p5_id,
            "compact": true,
            "includeTimeline": false
        }),
        true,
    )?;
    assert_eq!(delta["delta"], json!(true));
    assert!(delta.get("tasks").is_none());
    let delta_posts = delta["boardPosts"].as_array().context("delta boardPosts")?;
    assert_eq!(delta_posts.len(), 1);
    assert_eq!(delta_posts[0]["id"], p6_id);

    // Out-of-bounds afterBoardPost falls back to a full snapshot.
    let fallback = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": delta["seq"],
            "stateHash": delta["stateHash"],
            "afterTimeline": 0,
            "afterMessage": 0,
            "afterBoardPost": p6_id + 100
        }),
        false,
    )?;
    assert!(fallback.get("delta").is_none());
    assert!(fallback.get("unchanged").is_none());
    assert_eq!(fallback["boardPosts"].as_array().unwrap().len(), 6);

    // Advancing read cursor and clearing sleep state refreshes TaskView even without new timeline rows.
    let seq2 = delta["seq"].as_i64().unwrap();
    let hash2 = delta["stateHash"].as_str().unwrap().to_owned();
    st.write("root", |db| {
        board::read_posts(
            db,
            "s1",
            &board::BoardReadQuery {
                cursor_task_id: Some("t-ui".into()),
                advance_cursor: true,
                ..Default::default()
            },
        )?;
        board::clear_sleep_state(db, "s1", "t-ui")?;
        db.execute("UPDATE tasks SET state='running' WHERE id='t-ui'", [])?;
        Ok(())
    })?;
    let after_wake = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq2,
            "stateHash": hash2,
            "afterTimeline": 0,
            "afterMessage": 0,
            "afterBoardPost": p6_id,
            "includeTimeline": false
        }),
        false,
    )?;
    assert_eq!(after_wake["delta"], json!(true));
    assert_ne!(after_wake["stateHash"], hash2);
    let updated_ui = after_wake["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "t-ui")
        .unwrap();
    assert!(updated_ui["view"]["sleep"].is_null());
    assert_eq!(updated_ui["view"]["unreadMentions"], 0);
    Ok(())
}

#[test]
fn fit_remote_snapshot_trims_board_posts_by_priority_and_preserves_latest_cursor() -> Result<()> {
    let requirements = vec![
        json!({"id": "s_done", "state": "merged"}),
        json!({"id": "s_active", "state": "running"}),
    ];
    let pad = "x".repeat(400);
    let post = |id: i64, req: &str, kind: &str, pinned: bool, supersedes: Option<i64>| {
        json!({
            "id": id,
            "requirement": req,
            "rev": 1,
            "authorKind": "coordinator",
            "authorTaskId": null,
            "authorKey": "coordinator",
            "kind": kind,
            "body": format!("post-{id}-{pad}"),
            "mentions": [],
            "replyTo": null,
            "supersedes": supersedes,
            "pinned": pinned,
            "createdAt": 1000 + id
        })
    };

    let mut response = json!({
        "seq": 1,
        "timeline": [],
        "boardPosts": [
            post(1, "s_active", "contract", true, None),
            post(2, "s_done", "contract", true, None),
            post(3, "s_active", "status", false, None),
            post(4, "s_active", "contract", true, Some(1)),
            post(5, "s_active", "status", false, None),
        ]
    });

    // Budget sized to keep roughly two posts (the active pinned contract #4 and protected last #5).
    let two_post_budget = json_byte_len(&json!({
        "seq": 1,
        "timeline": [],
        "boardPostsTruncated": true,
        "boardPosts": [
            post(4, "s_active", "contract", true, Some(1)),
            post(5, "s_active", "status", false, None),
        ]
    }))?;

    fit_remote_snapshot(&mut response, &requirements, two_post_budget)?;
    assert_eq!(response["boardPostsTruncated"], json!(true));
    assert!(json_byte_len(&response)? <= two_post_budget);
    let kept_ids: Vec<i64> = response["boardPosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_i64().unwrap())
        .collect();
    // Superseded #1, terminal #2, and non-pinned status #3 are evicted before active pinned contract #4;
    // latest #5 is always preserved so afterBoardPost never regresses.
    assert_eq!(kept_ids, vec![4, 5]);
    Ok(())
}

#[test]
fn snapshot_includes_board_post_attachments_and_repo_memory_counts_across_full_and_delta()
-> Result<()> {
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    {
        let mut repos = st.repos.lock().expect("repos lock");
        repos.insert("root".into(), json!({"root": "root", "branch": "main"}));
        repos.insert("other".into(), json!({"root": "other", "branch": "main"}));
    }

    let mut png = Cursor::new(Vec::new());
    RgbImage::from_pixel(3, 3, Rgb([1, 2, 3])).write_to(&mut png, ImageFormat::Png)?;
    let png_att = board::attachments::validate_attachment_bytes("ui.png", "", png.into_inner())?;
    let txt_att =
        board::attachments::validate_attachment_bytes("notes.txt", "", b"abc".to_vec())?;
    let limits = board::BoardCircuitLimits::default();

    let (p1_id, m_pending_id) = st.write("root", |db| {
        db.execute_batch(
            "INSERT INTO projects VALUES('root'),('other');
             INSERT INTO sessions(id,root,goal,state,rev,branch,base) VALUES
               ('s1','root','主会话','running',1,'main','base'),
               ('s2','other','他仓','running',1,'main','base');",
        )?;
        let p1 = board::create_post_with_attachments(
            db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Contract,
                body: "带截图的契约".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &[png_att.clone()],
            &limits,
        )?;
        // Root memories: 1 active, 2 proposed, 1 archived, 1 rejected -> active=1, pending=2.
        memory::create(
            db,
            "root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Architecture,
                title: "生效记忆".into(),
                body: "正文".into(),
                tags: Vec::new(),
                pinned: true,
                status: Some(memory::RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        let m_pending = memory::propose_memory(
            db,
            "root",
            &memory::ProposeRepoMemoryInput {
                kind: memory::RepoMemoryKind::Pitfall,
                title: "待审一".into(),
                body: "待审正文一".into(),
                tags: Vec::new(),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: board::BoardAuthorKind::Worker,
                author_key: "worker-a".into(),
            },
        )?;
        memory::propose_memory(
            db,
            "root",
            &memory::ProposeRepoMemoryInput {
                kind: memory::RepoMemoryKind::Convention,
                title: "待审二".into(),
                body: "待审正文二".into(),
                tags: Vec::new(),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: board::BoardAuthorKind::Coordinator,
                author_key: "coordinator".into(),
            },
        )?;
        memory::create(
            db,
            "root",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Workflow,
                title: "已归档".into(),
                body: "不计数".into(),
                tags: Vec::new(),
                pinned: false,
                status: Some(memory::RepoMemoryStatus::Archived),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "other",
            &memory::CreateRepoMemoryInput {
                kind: memory::RepoMemoryKind::Decision,
                title: "他仓记忆".into(),
                body: "不得泄漏到 root 计数".into(),
                tags: Vec::new(),
                pinned: false,
                status: Some(memory::RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: None,
                author_key: None,
            },
        )?;
        Ok((p1.id, m_pending.id))
    })?;

    // Full snapshot includes boardPosts[].attachments and top-level memory counts.
    let full = snapshot_response(&st, "root", &json!({}), false)?;
    assert_eq!(full["pendingMemoryCount"], 2);
    assert_eq!(full["activeMemoryCount"], 1);
    let posts = full["boardPosts"].as_array().context("boardPosts")?;
    assert_eq!(posts.len(), 1);
    let p1_atts = posts[0]["attachments"].as_array().context("attachments")?;
    assert_eq!(p1_atts.len(), 1);
    assert!(
        p1_atts[0]["path"]
            .as_str()
            .unwrap()
            .starts_with(board::BOARD_FILE_PREFIX)
    );
    assert_eq!(p1_atts[0]["name"], "ui.png");
    assert_eq!(p1_atts[0]["mime"], "image/png");
    assert_eq!(p1_atts[0]["bytes"], png_att.bytes);

    // Accepting a pending proposal + posting a new attachment updates counts, stateHash, and delta boardPosts[].attachments.
    let seq1 = full["seq"].as_i64().unwrap();
    let hash1 = full["stateHash"].as_str().unwrap().to_owned();
    let p2_id = st.write("root", |db| {
        memory::set_status(db, "root", &m_pending_id, memory::RepoMemoryStatus::Active)?;
        let p2 = board::create_post_with_attachments(
            db,
            &board::BoardPostInput {
                requirement: "s1".into(),
                rev: Some(1),
                author_kind: board::BoardAuthorKind::User,
                author_task_id: None,
                author_key: "user".into(),
                author_attempt: None,
                kind: board::BoardPostKind::Notice,
                body: "增量文本附件".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &[txt_att],
            &limits,
        )?;
        Ok(p2.id)
    })?;

    let delta = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq1,
            "stateHash": hash1,
            "afterTimeline": 0,
            "afterMessage": 0,
            "afterBoardPost": p1_id,
            "includeTimeline": false
        }),
        false,
    )?;
    assert_eq!(delta["delta"], json!(true));
    assert_ne!(delta["stateHash"], hash1);
    assert_eq!(delta["pendingMemoryCount"], 1);
    assert_eq!(delta["activeMemoryCount"], 2);
    let delta_posts = delta["boardPosts"].as_array().context("delta boardPosts")?;
    assert_eq!(delta_posts.len(), 1);
    assert_eq!(delta_posts[0]["id"], p2_id);
    assert_eq!(delta_posts[0]["attachments"][0]["name"], "notes.txt");
    assert_eq!(delta_posts[0]["attachments"][0]["mime"], "text/plain");
    assert_eq!(delta_posts[0]["attachments"][0]["bytes"], 3);

    // Memory-only status change (no new posts) still invalidates stateHash and updates counts via delta.
    let seq2 = delta["seq"].as_i64().unwrap();
    let hash2 = delta["stateHash"].as_str().unwrap().to_owned();
    st.write("root", |db| {
        memory::set_status(db, "root", &m_pending_id, memory::RepoMemoryStatus::Archived)?;
        Ok(())
    })?;
    let delta_mem_only = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq2,
            "stateHash": hash2,
            "afterTimeline": 0,
            "afterMessage": 0,
            "afterBoardPost": p2_id,
            "includeTimeline": false
        }),
        false,
    )?;
    assert_eq!(delta_mem_only["delta"], json!(true));
    assert_ne!(delta_mem_only["stateHash"], hash2);
    assert_eq!(delta_mem_only["pendingMemoryCount"], 1);
    assert_eq!(delta_mem_only["activeMemoryCount"], 1);
    assert_eq!(delta_mem_only["boardPosts"], json!([]));
    Ok(())
}

#[test]
fn snapshot_exposes_direct_safety_view_and_updates_across_rollback_and_promote() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.repos
        .lock()
        .expect("repos lock")
        .insert("root".into(), json!({"root": "root", "branch": "main", "head": "base1", "changes": []}));

    let direct_def = json!({
        "key": "d1",
        "title": "直改任务",
        "delivery": "主工作区修改",
        "dependsOn": [],
        "paths": ["src/a.rs"],
        "reusePaths": [],
        "workspace": "direct"
    });
    let wt_def = json!({
        "key": "w1",
        "title": "隔离任务",
        "delivery": "worktree 修改",
        "dependsOn": [],
        "paths": [],
        "reusePaths": [],
        "workspace": "worktree"
    });

    st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,read_only)
             VALUES('s1','root','直改视图测试','main','base1','completed',0)",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,stage,current_attempt)
             VALUES('t-direct','s1','d1',?1,0,'artifact_ready','已完成','att-d1'),
                   ('t-wt','s1','w1',?2,1,'artifact_ready','已完成','att-w1')",
            params![direct_def.to_string(), wt_def.to_string()],
        )?;
        log(
            db,
            "s1",
            Some("t-direct"),
            Some("att-d1"),
            &json!({
                "kind": "direct_snapshot",
                "beforeTree": "tree-before",
                "afterTree": "tree-after",
                "paths": ["src/a.rs"]
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct"),
            Some("att-d1"),
            &json!({
                "kind": "files",
                "files": [{"path": "src/a.rs", "kind": "update"}]
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct"),
            Some("att-d1"),
            &json!({"kind": "summary", "text": "直改完成"}),
        )?;
        Ok(())
    })?;

    let snap1 = snapshot(&st, "root")?;
    let find_task = |snap: &Value, tid: &str| {
        snap["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == tid)
            .unwrap()
            .clone()
    };
    let wt_task = find_task(&snap1, "t-wt");
    assert!(wt_task["view"].get("directSafety").is_none());

    let direct1 = find_task(&snap1, "t-direct");
    assert_eq!(
        direct1["view"]["directSafety"],
        json!({
            "canRollback": true,
            "canPromote": true,
            "rolledBack": false,
            "promoted": false,
            "changedCount": 1,
            "paths": ["src/a.rs"]
        })
    );

    // Promote event marks promoted=true and canPromote=false while keeping canRollback=true on artifact_ready.
    let seq1 = snap1["seq"].as_i64().unwrap();
    let hash1 = snap1["stateHash"].as_str().unwrap().to_owned();
    st.write("root", |db| {
        db.execute(
            "UPDATE sessions SET state='artifact_ready', candidate='cand-1' WHERE id='s1'",
            [],
        )?;
        log(
            db,
            "s1",
            Some("t-direct"),
            Some("att-d1"),
            &json!({
                "kind": "direct_promoted",
                "candidate": "cand-1",
                "paths": ["src/a.rs"]
            }),
        )?;
        Ok(())
    })?;
    let delta_promoted = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq1,
            "stateHash": hash1,
            "afterTimeline": 0,
            "afterMessage": 0,
            "afterBoardPost": 0,
            "includeTimeline": false
        }),
        false,
    )?;
    assert_eq!(delta_promoted["delta"], json!(true));
    assert_ne!(delta_promoted["stateHash"], hash1);
    let direct2 = find_task(&delta_promoted, "t-direct");
    assert_eq!(
        direct2["view"]["directSafety"],
        json!({
            "canRollback": true,
            "canPromote": false,
            "rolledBack": false,
            "promoted": true,
            "changedCount": 1,
            "paths": ["src/a.rs"]
        })
    );

    // Rollback event disables both actions and sets rolledBack=true.
    st.write("root", |db| {
        log(
            db,
            "s1",
            Some("t-direct"),
            Some("att-d1"),
            &json!({
                "kind": "direct_rollback",
                "beforeTree": "tree-before",
                "afterTree": "tree-after",
                "force": false,
                "paths": ["src/a.rs"]
            }),
        )?;
        Ok(())
    })?;
    let snap3 = snapshot(&st, "root")?;
    let direct3 = find_task(&snap3, "t-direct");
    assert_eq!(
        direct3["view"]["directSafety"],
        json!({
            "canRollback": false,
            "canPromote": false,
            "rolledBack": true,
            "promoted": true,
            "changedCount": 1,
            "paths": ["src/a.rs"]
        })
    );
    Ok(())
}

#[test]
fn snapshot_serializes_native_queue_interrupted_flag_and_monotonic_delta_cursors() -> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    {
        let mut repos = st.repos.lock().expect("repos lock");
        repos.insert("root".into(), json!({"root": "root", "branch": "main"}));
        repos.insert("other".into(), json!({"root": "other", "branch": "main"}));
    }

    let mut png_buf = Cursor::new(Vec::new());
    RgbImage::from_pixel(2, 2, Rgb([5, 6, 7])).write_to(&mut png_buf, ImageFormat::Png)?;
    let png = png_buf.into_inner();
    let png_b64 = STANDARD.encode(&png);

    let (m1_id, q1_id, q2_id) = st.write("root", |db| {
        db.execute_batch(
            "INSERT INTO projects VALUES('root'),('other');
             INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only,analyzing,analysis) VALUES
               ('s-native','root','原生热接续测试','draft',0,'main','base',1,1,'att-1'),
               ('s-other','other','他仓原生','draft',0,'main','base',1,0,NULL);",
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,analysis_state,created_at)
             VALUES('s-native','user','第一轮提问','running',1000)",
            [],
        )?;
        let m1_id = db.last_insert_rowid();

        let q1 = native_queue::enqueue(
            db,
            &native_queue::EnqueueInput {
                requirement: "s-native".into(),
                content: "队列一".into(),
                attachments: vec![native_queue::QueuedAttachmentInput::Stored(
                    native_queue::QueuedFileInput {
                        name: "a.txt".into(),
                        mime: "text/plain".into(),
                        content: "hello".into(),
                        bytes: 5,
                    },
                )],
                author_device: None,
                author_name: None,
                target_task_id: None,
            },
        )?;
        let q2 = native_queue::enqueue(
            db,
            &native_queue::EnqueueInput {
                requirement: "s-native".into(),
                content: "队列二插队".into(),
                attachments: vec![native_queue::QueuedAttachmentInput::Stored(
                    native_queue::QueuedFileInput {
                        name: "pic.png".into(),
                        mime: "image/png".into(),
                        content: png_b64.clone(),
                        bytes: i64::try_from(png.len())?,
                    },
                )],
                author_device: None,
                author_name: None,
                target_task_id: None,
            },
        )?;
        // Other root queue must not leak into "root" snapshot.
        native_queue::enqueue(
            db,
            &native_queue::EnqueueInput {
                requirement: "s-other".into(),
                content: "他仓消息".into(),
                attachments: vec![],
                author_device: None,
                author_name: None,
                target_task_id: None,
            },
        )?;
        Ok((m1_id, q1.id, q2.id))
    })?;

    // Full snapshot: Requirement has queuedMessages (with parsedAttachments) and interrupting=false;
    // normal message omits interrupted.
    let full = snapshot_response(&st, "root", &json!({}), false)?;
    let req1 = &full["requirements"][0];
    assert_eq!(req1["id"], "s-native");
    assert_eq!(req1["interrupting"], json!(false));
    let queued = req1["queuedMessages"]
        .as_array()
        .context("queuedMessages array")?;
    assert_eq!(queued.len(), 2);
    assert_eq!(queued[0]["id"], q1_id);
    assert_eq!(queued[0]["content"], "队列一");
    assert_eq!(queued[0]["parsedAttachments"][0]["name"], "a.txt");
    assert_eq!(queued[0]["parsedAttachments"][0]["mime"], "text/plain");
    assert_eq!(queued[0]["parsedAttachments"][0]["bytes"], 5);
    assert!(queued[0]["createdAt"].is_i64());
    assert_eq!(queued[1]["id"], q2_id);
    assert_eq!(queued[1]["parsedAttachments"][0]["name"], "pic.png");

    let msgs1 = full["messages"].as_array().context("messages array")?;
    assert_eq!(msgs1.len(), 1);
    assert_eq!(msgs1[0]["id"], m1_id);
    assert!(
        msgs1[0].get("interrupted").is_none(),
        "normal message must omit interrupted field"
    );

    // Matching cursor returns unchanged=true.
    let seq1 = full["seq"].as_i64().context("seq1")?;
    let hash1 = full["stateHash"].as_str().context("hash1")?.to_owned();
    let unchanged = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq1,
            "stateHash": hash1,
            "afterTimeline": 0,
            "afterMessage": m1_id,
            "afterBoardPost": 0,
            "includeTimeline": false
        }),
        false,
    )?;
    assert_eq!(unchanged["unchanged"], json!(true));

    // Simulate hard interrupt of turn 1 (interrupted=1 partial assistant reply with unfinished steps)
    // followed by promoting q2 into messages.
    let (interrupted_id, promoted_q2_id) = st.write("root", |db| {
        log(
            db,
            "s-native",
            None,
            Some("att-1"),
            &json!({"kind": "command", "op": "c1", "command": "rg foo src", "exit": null}),
        )?;
        log(
            db,
            "s-native",
            None,
            Some("att-1"),
            &json!({"kind": "tool", "op": "t1", "text": "read_file src/lib.rs", "outcome": "cancelled", "exit": null}),
        )?;
        log(
            db,
            "s-native",
            None,
            Some("att-1"),
            &json!({"kind": "search", "op": "s1", "text": "search docs", "exit": null}),
        )?;
        log(
            db,
            "s-native",
            None,
            Some("att-1"),
            &json!({"kind": "subagent_call", "op": "a1", "text": "子代理 检查代码", "exit": null}),
        )?;
        let steps = viewmodel::completed_analysis_steps(db, "s-native", Some("att-1"))?
            .context("expected completed analysis steps")?;
        let parsed_steps: Vec<Value> = serde_json::from_str(&steps)?;
        assert_eq!(parsed_steps.len(), 4);
        assert!(
            parsed_steps.iter().all(|step| step["running"] == json!(false)),
            "completed_analysis_steps must settle unfinished steps to running=false: {parsed_steps:?}"
        );

        db.execute(
            "UPDATE messages SET analysis_state=NULL, delivery_seq=(SELECT n+1 FROM sequence) WHERE id=?1",
            [m1_id],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,created_at,analysis_steps,interrupted)
             VALUES('s-native','lead','中断前的部分回复',2000,?1,1)",
            [steps],
        )?;
        let interrupted_id = db.last_insert_rowid();

        let promoted = native_queue::promote_to_message(
            db,
            "s-native",
            q2_id,
            native_queue::PromotedAnalysisState::Running,
        )?
        .context("q2 promoted")?;
        Ok((interrupted_id, promoted.message_id))
    })?;
    assert!(m1_id < interrupted_id && interrupted_id < promoted_q2_id);

    // Delta snapshot from afterMessage = m1_id with messageUpdates=true stays valid, updates queuedMessages
    // via stateHash, updates m1, and streams both the interrupted assistant message and promoted user message in order.
    let delta = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq1,
            "stateHash": hash1,
            "afterTimeline": 0,
            "afterMessage": m1_id,
            "afterBoardPost": 0,
            "messageUpdates": true,
            "includeTimeline": false
        }),
        false,
    )?;
    assert_eq!(delta["delta"], json!(true));
    assert_ne!(delta["stateHash"], hash1);
    let delta_req = &delta["requirements"][0];
    let delta_queued = delta_req["queuedMessages"]
        .as_array()
        .context("delta queuedMessages")?;
    assert_eq!(delta_queued.len(), 1);
    assert_eq!(delta_queued[0]["id"], q1_id);

    let delta_msgs = delta["messages"].as_array().context("delta messages")?;
    assert_eq!(delta_msgs.len(), 3);
    assert_eq!(delta_msgs[0]["id"], m1_id);
    assert!(delta_msgs[0]["analysisState"].is_null());
    assert!(delta_msgs[0].get("interrupted").is_none());

    assert_eq!(delta_msgs[1]["id"], interrupted_id);
    assert_eq!(delta_msgs[1]["interrupted"], json!(true));
    let steps_arr = delta_msgs[1]["analysisSteps"]
        .as_array()
        .context("analysisSteps")?;
    assert!(steps_arr.iter().all(|s| s["running"] == json!(false)));
    let groups_arr = delta_msgs[1]["analysisGroups"]
        .as_array()
        .context("analysisGroups")?;
    assert!(!groups_arr.is_empty());
    assert!(groups_arr.iter().all(|g| {
        g["running"] == json!(false)
            && !g["summary"].as_str().unwrap_or_default().starts_with("正在")
    }));

    assert_eq!(delta_msgs[2]["id"], promoted_q2_id);
    assert_eq!(delta_msgs[2]["content"], "队列二插队");
    assert_eq!(delta_msgs[2]["analysisState"], "running");
    assert!(delta_msgs[2].get("interrupted").is_none());
    assert_eq!(delta_msgs[2]["parsedAttachments"][0]["name"], "pic.png");

    // Popping remaining q1 advances message cursor again and clears queuedMessages cleanly.
    let seq2 = delta["seq"].as_i64().context("seq2")?;
    let hash2 = delta["stateHash"].as_str().context("hash2")?.to_owned();
    let popped_q1_id = st.write("root", |db| {
        let popped = native_queue::pop_head_to_message(
            db,
            "s-native",
            native_queue::PromotedAnalysisState::Running,
        )?
        .context("q1 popped")?;
        Ok(popped.message_id)
    })?;
    assert!(popped_q1_id > promoted_q2_id);

    let delta2 = snapshot_response(
        &st,
        "root",
        &json!({
            "sinceSeq": seq2,
            "stateHash": hash2,
            "afterTimeline": 0,
            "afterMessage": promoted_q2_id,
            "afterBoardPost": 0,
            "includeTimeline": false
        }),
        false,
    )?;
    assert_eq!(delta2["delta"], json!(true));
    assert_ne!(delta2["stateHash"], hash2);
    assert_eq!(delta2["requirements"][0]["queuedMessages"], json!([]));
    let delta2_msgs = delta2["messages"].as_array().context("delta2 messages")?;
    assert_eq!(delta2_msgs.len(), 1);
    assert_eq!(delta2_msgs[0]["id"], popped_q1_id);
    assert_eq!(delta2_msgs[0]["content"], "队列一");
    assert_eq!(delta2_msgs[0]["parsedAttachments"][0]["name"], "a.txt");
    Ok(())
}

#[test]
fn snapshot_files_replace_rebuilds_and_clears_changed_files_while_keeping_legacy_append()
-> Result<()> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.repos.lock().expect("repos lock").insert(
        "root".into(),
        json!({"root": "root", "branch": "main", "head": "base1", "changes": []}),
    );

    let wt_def = json!({
        "key": "w1",
        "title": "隔离任务",
        "delivery": "worktree 修改",
        "dependsOn": [],
        "paths": [],
        "reusePaths": [],
        "workspace": "worktree"
    });

    st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,read_only)
             VALUES('s1','root','文件替换测试','main','base1','running',0)",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,stage,current_attempt)
             VALUES('t-wt','s1','w1',?1,0,'running','执行中','att-1')",
            params![wt_def.to_string()],
        )?;
        log(
            db,
            "s1",
            Some("t-wt"),
            Some("att-1"),
            &json!({
                "kind": "files",
                "files": [
                    {"path": "src/old.rs", "kind": "add"},
                    {"path": "src/keep.rs", "kind": "update"}
                ]
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-wt"),
            Some("att-1"),
            &json!({
                "kind": "files",
                "replace": false,
                "files": [
                    {"path": "src/keep.rs", "kind": "delete"},
                    {"path": "src/extra.rs", "kind": "add"}
                ]
            }),
        )?;
        Ok(())
    })?;

    let task_view = |snap: &Value| {
        snap["tasks"]
            .as_array()
            .expect("tasks array")
            .iter()
            .find(|t| t["id"] == "t-wt")
            .expect("t-wt present")["view"]
            .clone()
    };

    let view1 = task_view(&snapshot(&st, "root")?);
    assert_eq!(
        view1["changedFiles"],
        json!([
            {"path": "src/old.rs", "repoPath": "src/old.rs", "kind": "add"},
            {"path": "src/keep.rs", "repoPath": "src/keep.rs", "kind": "delete"},
            {"path": "src/extra.rs", "repoPath": "src/extra.rs", "kind": "add"}
        ])
    );
    assert_eq!(view1["liveChangeSeq"], 2);

    // Non-files events with replace=true must not clear accumulated changedFiles.
    st.write("root", |db| {
        log(
            db,
            "s1",
            Some("t-wt"),
            Some("att-1"),
            &json!({
                "kind": "file_change",
                "replace": true,
                "files": [{"path": "src/other.rs", "kind": "update"}]
            }),
        )?;
        Ok(())
    })?;
    let view2 = task_view(&snapshot(&st, "root")?);
    assert_eq!(
        view2["changedFiles"],
        json!([
            {"path": "src/old.rs", "repoPath": "src/old.rs", "kind": "add"},
            {"path": "src/keep.rs", "repoPath": "src/keep.rs", "kind": "delete"},
            {"path": "src/extra.rs", "repoPath": "src/extra.rs", "kind": "add"},
            {"path": "src/other.rs", "repoPath": "src/other.rs", "kind": "update"}
        ])
    );
    assert_eq!(view2["liveChangeSeq"], 2);

    // kind="files" with replace=true replaces the entire list and resets index state.
    st.write("root", |db| {
        log(
            db,
            "s1",
            Some("t-wt"),
            Some("att-1"),
            &json!({
                "kind": "files",
                "replace": true,
                "files": [{"path": "src/final.rs", "kind": "update"}]
            }),
        )?;
        Ok(())
    })?;
    let view3 = task_view(&snapshot(&st, "root")?);
    assert_eq!(
        view3["changedFiles"],
        json!([
            {"path": "src/final.rs", "repoPath": "src/final.rs", "kind": "update"}
        ])
    );
    assert_eq!(view3["liveChangeSeq"], 3);

    // Subsequent legacy incremental files update reuses rebuilt index without duplicating paths.
    st.write("root", |db| {
        log(
            db,
            "s1",
            Some("t-wt"),
            Some("att-1"),
            &json!({
                "kind": "files",
                "files": [
                    {"path": "src/final.rs", "kind": "delete"},
                    {"path": "src/next.rs", "kind": "add"}
                ]
            }),
        )?;
        Ok(())
    })?;
    let view4 = task_view(&snapshot(&st, "root")?);
    assert_eq!(
        view4["changedFiles"],
        json!([
            {"path": "src/final.rs", "repoPath": "src/final.rs", "kind": "delete"},
            {"path": "src/next.rs", "repoPath": "src/next.rs", "kind": "add"}
        ])
    );
    assert_eq!(view4["liveChangeSeq"], 4);

    // kind="files" with replace=true and empty files clears the list to zero.
    st.write("root", |db| {
        log(
            db,
            "s1",
            Some("t-wt"),
            Some("att-1"),
            &json!({
                "kind": "files",
                "replace": true,
                "files": []
            }),
        )?;
        Ok(())
    })?;
    let view5 = task_view(&snapshot(&st, "root")?);
    assert_eq!(view5["changedFiles"], json!([]));
    assert_eq!(view5["liveChangeSeq"], 5);
    Ok(())
}

#[test]
fn snapshot_files_replace_preserves_direct_safety_semantics() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.repos.lock().expect("repos lock").insert(
        "root".into(),
        json!({"root": "root", "branch": "main", "head": "base1", "changes": []}),
    );

    let make_direct_def = |key: &str, path: &str| {
        json!({
            "key": key,
            "title": key,
            "delivery": "主工作区修改",
            "dependsOn": [],
            "paths": [path],
            "reusePaths": [],
            "workspace": "direct"
        })
        .to_string()
    };

    st.write("root", |db| {
        db.execute("INSERT INTO projects VALUES('root')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,branch,base,state,read_only)
             VALUES('s1','root','直改替换视图测试','main','base1','completed',0)",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,stage,current_attempt)
             VALUES('t-direct-replaced','s1','d1',?1,0,'artifact_ready','已完成','att-1'),
                   ('t-direct-reverted','s1','d2',?2,1,'artifact_ready','已完成','att-2'),
                   ('t-direct-empty-after-snap','s1','d3',?3,2,'artifact_ready','已完成','att-3')",
            params![
                make_direct_def("d1", "src/a.rs"),
                make_direct_def("d2", "src/b.rs"),
                make_direct_def("d3", "src/c.rs"),
            ],
        )?;

        // 1) Stale mid-run file replaced by final post-snapshot files with replace=true.
        log(
            db,
            "s1",
            Some("t-direct-replaced"),
            Some("att-1"),
            &json!({
                "kind": "files",
                "files": [
                    {"path": "src/stale.rs", "kind": "add"},
                    {"path": "src/a.rs", "kind": "update"}
                ]
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct-replaced"),
            Some("att-1"),
            &json!({
                "kind": "direct_snapshot",
                "beforeTree": "tree-0",
                "afterTree": "tree-1",
                "paths": ["src/a.rs"]
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct-replaced"),
            Some("att-1"),
            &json!({
                "kind": "files",
                "replace": true,
                "files": [{"path": "src/a.rs", "kind": "update"}]
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct-replaced"),
            Some("att-1"),
            &json!({"kind": "summary", "text": "直改完成"}),
        )?;

        // 2) Direct task reverted all changes: beforeTree == afterTree and empty replace=true clears list.
        log(
            db,
            "s1",
            Some("t-direct-reverted"),
            Some("att-2"),
            &json!({
                "kind": "files",
                "files": [{"path": "src/b.rs", "kind": "update"}]
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct-reverted"),
            Some("att-2"),
            &json!({
                "kind": "direct_snapshot",
                "beforeTree": "tree-0",
                "afterTree": "tree-0"
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct-reverted"),
            Some("att-2"),
            &json!({
                "kind": "files",
                "replace": true,
                "files": []
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct-reverted"),
            Some("att-2"),
            &json!({"kind": "summary", "text": "无改动"}),
        )?;

        // 3) Empty replace=true after direct_snapshot must not pollute post_snapshot_files/directSafety.
        log(
            db,
            "s1",
            Some("t-direct-empty-after-snap"),
            Some("att-3"),
            &json!({
                "kind": "direct_snapshot",
                "beforeTree": "tree-0",
                "afterTree": "tree-2",
                "paths": ["src/c.rs"]
            }),
        )?;
        log(
            db,
            "s1",
            Some("t-direct-empty-after-snap"),
            Some("att-3"),
            &json!({
                "kind": "files",
                "replace": true,
                "files": []
            }),
        )?;
        Ok(())
    })?;

    let snap = snapshot(&st, "root")?;
    let find_task = |tid: &str| {
        snap["tasks"]
            .as_array()
            .expect("tasks array")
            .iter()
            .find(|t| t["id"] == tid)
            .expect("task present")
            .clone()
    };

    let replaced = find_task("t-direct-replaced");
    assert_eq!(
        replaced["view"]["changedFiles"],
        json!([{"path": "src/a.rs", "repoPath": "src/a.rs", "kind": "update"}])
    );
    assert_eq!(
        replaced["view"]["directSafety"],
        json!({
            "canRollback": true,
            "canPromote": true,
            "rolledBack": false,
            "promoted": false,
            "changedCount": 1,
            "paths": ["src/a.rs"]
        })
    );

    let reverted = find_task("t-direct-reverted");
    assert_eq!(reverted["view"]["changedFiles"], json!([]));
    assert_eq!(
        reverted["view"]["directSafety"],
        json!({
            "canRollback": false,
            "canPromote": false,
            "rolledBack": false,
            "promoted": false,
            "changedCount": 0
        })
    );

    let empty_after_snap = find_task("t-direct-empty-after-snap");
    assert_eq!(empty_after_snap["view"]["changedFiles"], json!([]));
    assert_eq!(
        empty_after_snap["view"]["directSafety"],
        json!({
            "canRollback": true,
            "canPromote": true,
            "rolledBack": false,
            "promoted": false,
            "changedCount": 1,
            "paths": ["src/c.rs"]
        })
    );
    Ok(())
}
