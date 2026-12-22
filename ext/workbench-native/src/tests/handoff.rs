use super::*;

type HandoffPeerCall = (
    String,
    Value,
    Option<Vec<u8>>,
    tokio::sync::oneshot::Sender<Result<Value>>,
);

struct ControlledHandoffTransport {
    calls: tokio::sync::mpsc::UnboundedSender<HandoffPeerCall>,
}

impl crate::PeerTransport for ControlledHandoffTransport {
    fn peer_rpc(&self, _: &State, _: &str, _: &str, _: Value) -> Result<Value> {
        panic!("expected async peer_rpc_async for handoff transfer")
    }

    fn peer_rpc_async<'a>(
        &'a self,
        _: &'a State,
        _: &'a str,
        route: &'a str,
        body: Value,
    ) -> futures_util::future::BoxFuture<'a, Result<Value>> {
        let route = route.to_owned();
        Box::pin(async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.calls.send((route, body, None, tx)).unwrap();
            rx.await?
        })
    }

    fn peer_upload(&self, _: &State, _: &str, _: &str, _: Value, _: Vec<u8>) -> Result<Value> {
        panic!("expected async peer_upload_async for handoff transfer")
    }

    fn peer_upload_async<'a>(
        &'a self,
        _: &'a State,
        _: &'a str,
        route: &'a str,
        meta: Value,
        bytes: Vec<u8>,
    ) -> futures_util::future::BoxFuture<'a, Result<Value>> {
        let route = route.to_owned();
        Box::pin(async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.calls.send((route, meta, Some(bytes), tx)).unwrap();
            rx.await?
        })
    }
}

fn setup_handoff_transfer_fixture(
    dir: &Path,
    session_id: &str,
) -> Result<(Arc<State>, String, String, String)> {
    let repo_dir = dir.join("repo");
    let root = init_git_repo(&repo_dir, "git diff --quiet HEAD")?;
    let base = git(Path::new(&root), &["rev-parse", "HEAD"])?;
    fs::write(
        Path::new(&root).join("lib.txt"),
        "line1-candidate\nline2\nline3\nline4\nline5\n",
    )?;
    git(Path::new(&root), &["commit", "-am", "candidate"])?;
    let cand = git(Path::new(&root), &["rev-parse", "HEAD"])?;

    let st = State::open(&dir.join("state"))?;
    st.write(&root, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,branch,base,candidate)
             VALUES(?,?,?,'artifact_ready','main',?,?)",
            rusqlite::params![session_id, &root, "异步迁移无锁测试", &base, &cand],
        )?;
        Ok(())
    })?;
    Ok((st, root, base, cand))
}

#[tokio::test]
async fn transfer_session_async_rolls_back_state_on_remote_failure() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let rid = "sess-async-rollback";
    let (st, root, base, cand) = setup_handoff_transfer_fixture(tmp.path(), rid)?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    st.set_peer_transport(Arc::new(ControlledHandoffTransport { calls: tx }));

    let req = json!({
        "root": root,
        "requirement": rid,
        "targetPcId": "pc-remote",
    });
    let st_transfer = st.clone();
    let req_transfer = req.clone();
    let transfer = tokio::spawn(async move {
        crate::handoff::transfer_session_async(&st_transfer, &req_transfer).await
    });

    let (route, _, _, negotiate_reply) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await?
        .context("missing negotiate RPC")?;
    assert_eq!(route, "/handoff/negotiate");
    negotiate_reply
        .send(Ok(json!({
            "targetRoot": "/remote/repo",
            "haves": [base],
            "missing": [cand],
        })))
        .unwrap();

    let (route, _, _, upload_reply) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await?
        .context("missing receive-session upload")?;
    assert_eq!(route, "/handoff/receive-session");
    assert!(st.gate("session", rid).try_lock().is_ok());
    upload_reply
        .send(Err(anyhow::anyhow!("模拟远端连接超时")))
        .unwrap();

    let err = tokio::time::timeout(Duration::from_secs(2), transfer)
        .await??
        .unwrap_err();
    assert!(err.to_string().contains("模拟远端连接超时"), "got {err:#}");

    let (restored_state, to_pc): (String, Option<String>) = st.read(|db| {
        Ok(db.query_row(
            "SELECT state, handoff_to_pc FROM sessions WHERE id=?",
            [rid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    })?;
    assert_eq!(restored_state, "artifact_ready");
    assert!(to_pc.is_none());
    assert!(st.gate("session", rid).try_lock().is_ok());
    Ok(())
}

#[tokio::test]
async fn finalize_transfer_session_errors_when_state_is_no_longer_handing_off() -> Result<()> {
    // 1. State externally mutated away from handing_off before finalize: must return Err without cleanup or notify.
    let tmp = tempfile::tempdir()?;
    let rid = "sess-finalize-diverged";
    let (st, root, base, cand) = setup_handoff_transfer_fixture(tmp.path(), rid)?;
    let wt_dir = tmp.path().join("kept-wt");
    let wt_str = wt_dir.to_str().context("invalid worktree path")?;
    git(Path::new(&root), &["worktree", "add", "--detach", wt_str, &cand])?;
    st.write(&root, |db| {
        db.execute(
            "INSERT INTO worktrees(id,requirement,dir,base,artifact) VALUES('wt-keep',?,?,?,?)",
            rusqlite::params![rid, wt_str, &base, &cand],
        )?;
        db.execute(
            "INSERT INTO coordinator_threads VALUES(?,'codex',NULL,'keep-thread',1,1,'{}',1)",
            [rid],
        )?;
        Ok(())
    })?;

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    st.set_peer_transport(Arc::new(ControlledHandoffTransport { calls: tx }));
    let req = json!({
        "root": root,
        "requirement": rid,
        "targetPcId": "pc-remote",
    });
    let st_transfer = st.clone();
    let req_transfer = req.clone();
    let transfer = tokio::spawn(async move {
        crate::handoff::transfer_session_async(&st_transfer, &req_transfer).await
    });

    let (route, _, _, negotiate_reply) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await?
        .context("missing negotiate RPC")?;
    assert_eq!(route, "/handoff/negotiate");
    negotiate_reply
        .send(Ok(json!({
            "targetRoot": "/remote/repo",
            "haves": [base],
            "missing": [cand],
        })))
        .unwrap();

    let (route, _, _, upload_reply) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await?
        .context("missing receive-session upload")?;
    assert_eq!(route, "/handoff/receive-session");

    let mut events = st.events.subscribe();
    st.write_silent(|db| {
        db.execute("UPDATE sessions SET state='stopped' WHERE id=?", [rid])?;
        Ok(())
    })?;
    while events.try_recv().is_ok() {}

    upload_reply
        .send(Ok(json!({"ok": true, "targetRoot": "/remote/repo"})))
        .unwrap();

    let err = tokio::time::timeout(Duration::from_secs(2), transfer)
        .await??
        .unwrap_err();
    assert!(
        err.to_string().contains("终态提交失败"),
        "expected finalize mismatch error, got {err:#}"
    );
    while let Ok(topic) = events.try_recv() {
        assert_ne!(topic, "attention", "failed finalize must not emit attention");
    }

    st.read(|db| {
        let (state, to_pc): (String, Option<String>) = db.query_row(
            "SELECT state, handoff_to_pc FROM sessions WHERE id=?",
            [rid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(state, "stopped");
        assert!(to_pc.is_none());
        let wt_count: i64 = db.query_row(
            "SELECT count(*) FROM worktrees WHERE id='wt-keep'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(wt_count, 1);
        assert!(repo::coordinator::storage::load(db, rid)?.is_some());
        Ok(())
    })?;
    assert!(wt_dir.exists(), "worktree should not be removed when finalize fails");
    let _ = git(Path::new(&root), &["worktree", "remove", "--force", wt_str]);

    // 2. Session row deleted before finalize (changed == 0): must also return Err without attention.
    let tmp_del = tempfile::tempdir()?;
    let rid_del = "sess-finalize-deleted";
    let (st_del, root_del, base_del, cand_del) =
        setup_handoff_transfer_fixture(tmp_del.path(), rid_del)?;
    let (tx_del, mut rx_del) = tokio::sync::mpsc::unbounded_channel();
    st_del.set_peer_transport(Arc::new(ControlledHandoffTransport { calls: tx_del }));
    let req_del = json!({
        "root": root_del,
        "requirement": rid_del,
        "targetPcId": "pc-remote",
    });
    let st_del_transfer = st_del.clone();
    let transfer_del = tokio::spawn(async move {
        crate::handoff::transfer_session_async(&st_del_transfer, &req_del).await
    });

    let (_, _, _, negotiate_reply) = tokio::time::timeout(Duration::from_secs(2), rx_del.recv())
        .await?
        .context("missing negotiate RPC")?;
    negotiate_reply
        .send(Ok(json!({
            "targetRoot": "/remote/repo",
            "haves": [base_del],
            "missing": [cand_del],
        })))
        .unwrap();
    let (_, _, _, upload_reply) = tokio::time::timeout(Duration::from_secs(2), rx_del.recv())
        .await?
        .context("missing receive-session upload")?;

    let mut del_events = st_del.events.subscribe();
    st_del.write_silent(|db| {
        db.execute("DELETE FROM sessions WHERE id=?", [rid_del])?;
        Ok(())
    })?;
    while del_events.try_recv().is_ok() {}

    upload_reply
        .send(Ok(json!({"ok": true, "targetRoot": "/remote/repo"})))
        .unwrap();

    let err = tokio::time::timeout(Duration::from_secs(2), transfer_del)
        .await??
        .unwrap_err();
    assert!(
        err.to_string().contains("终态提交失败") && err.to_string().contains("已删除"),
        "expected deleted finalize error, got {err:#}"
    );
    while let Ok(topic) = del_events.try_recv() {
        assert_ne!(topic, "attention", "failed finalize must not emit attention");
    }
    Ok(())
}

struct InProcessHandoffTransport {
    target: Arc<State>,
}

impl crate::PeerTransport for InProcessHandoffTransport {
    fn peer_rpc(&self, _: &State, _: &str, route: &str, body: Value) -> Result<Value> {
        crate::handoff::handle_route(&self.target, route, &body, None)
    }

    fn peer_upload(
        &self,
        _: &State,
        _: &str,
        route: &str,
        meta: Value,
        bytes: Vec<u8>,
    ) -> Result<Value> {
        crate::handoff::handle_binary_upload(&self.target, route, &meta, bytes)
    }
}

#[tokio::test]
async fn handoff_transfers_board_posts_remaps_ids_resets_cursors_normalizes_sleeping_and_hydrates()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let root_a = init_git_repo(&repo_a, "git diff --quiet HEAD")?;
    let base = git(Path::new(&root_a), &["rev-parse", "HEAD"])?;
    fs::write(Path::new(&root_a).join("lib.txt"), "handoff-board-change\n")?;
    git(Path::new(&root_a), &["commit", "-am", "candidate"])?;
    let cand = git(Path::new(&root_a), &["rev-parse", "HEAD"])?;

    fs::create_dir_all(&repo_b)?;
    git(&repo_b, &["init", "-b", "main"])?;
    git(&repo_b, &["config", "core.autocrlf", "false"])?;
    let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;

    let st_a = State::open(&tmp.path().join("state-a"))?;
    let st_b = State::open(&tmp.path().join("state-b"))?;
    let (pc_b_id, _, _) = st_b.ensure_local_identity()?;
    st_a.set_peer_transport(Arc::new(InProcessHandoffTransport {
        target: st_b.clone(),
    }));

    let rid = "sess-board-handoff";
    let limits = repo::board::BoardCircuitLimits::default();

    // Seed unrelated board posts and stale session rows on target PC so imported post IDs are shifted.
    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_b])?;
        db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&root_b])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('other-b',?,'占位会话','running',1,'main',?)",
            rusqlite::params![&root_b, &base],
        )?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES(?1,?2,'旧遗留会话','handed_off',1,'main',?3)",
            rusqlite::params![rid, &root_b, &base],
        )?;
        for idx in 1..=5 {
            db.execute(
                "INSERT INTO board_posts(id,requirement,rev,author_kind,author_key,kind,body,mentions,pinned,created_at)
                 VALUES(?1,'other-b',1,'coordinator','coordinator','notice',?2,'[]',0,100)",
                rusqlite::params![100 + idx, format!("target-noise-{idx}")],
            )?;
        }
        db.execute(
            "INSERT INTO board_cursors(requirement,task_id,last_read_post_id,sleep_after_post_id,sleep_reason,sleep_wait_for,wake_count,updated_at)
             VALUES(?1,'t-ui',50,50,'stale sleep','[\"api\"]',4,100)",
            [rid],
        )?;
        Ok(())
    })?;

    let (old_p1, old_p2, old_p3, old_p4, old_p5, old_p6, old_p7) = st_a.write(&root_a, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_a])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES(?1,?2,'跨机公告板交接','running',3,'main',?3,?4)",
            rusqlite::params![rid, &root_a, &base, &cand],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','请先对齐接口再实现前端')",
            [rid],
        )?;
        let insert_task = |tid: &str, key: &str, state: &str, enabled: i64, ord: i64| -> Result<()> {
            let def = json!({
                "key": key,
                "title": key,
                "delivery": format!("deliver {key}"),
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "worktree"
            })
            .to_string();
            db.execute(
                "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled,current_attempt)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,'att-old')",
                rusqlite::params![tid, rid, key, def, ord, state, enabled],
            )?;
            Ok(())
        };
        insert_task("t-api", "api", "artifact_ready", 1, 0)?;
        insert_task("t-ui", "ui", "sleeping", 1, 1)?;
        insert_task("t-old", "legacy", "stopped", 0, 2)?;

        let p1 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: None,
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Contract,
                body: "契约 v1（已过时）".into(),
                mentions: vec!["api".into(), "ui".into()],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &limits,
        )?;
        let p2 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: None,
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Contract,
                body: "契约 v2：统一返回 camelCase 字段".into(),
                mentions: vec!["api".into(), "ui".into()],
                reply_to: None,
                supersedes: Some(p1.id),
                pinned: true,
            },
            &limits,
        )?;
        let p3 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: None,
                author_kind: repo::board::BoardAuthorKind::Worker,
                author_task_id: Some("t-ui".into()),
                author_key: "ui".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Question,
                body: "确认 sleep 字段是否允许 null".into(),
                mentions: vec!["api".into()],
                reply_to: Some(p2.id),
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        let p4 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: None,
                author_kind: repo::board::BoardAuthorKind::Worker,
                author_task_id: Some("t-api".into()),
                author_key: "api".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Handoff,
                body: "交接 v1（草稿）".into(),
                mentions: vec!["ui".into()],
                reply_to: Some(p3.id),
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        let p5 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: None,
                author_kind: repo::board::BoardAuthorKind::Worker,
                author_task_id: Some("t-api".into()),
                author_key: "api".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Handoff,
                body: "交接 v2：API 已就绪，sleep 为可空对象".into(),
                mentions: vec!["ui".into()],
                reply_to: Some(p3.id),
                supersedes: Some(p4.id),
                pinned: false,
            },
            &limits,
        )?;
        let p6 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: None,
                author_kind: repo::board::BoardAuthorKind::Worker,
                author_task_id: Some("t-old".into()),
                author_key: "legacy".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Handoff,
                body: "已禁用任务的交接帖".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        let p7 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: None,
                author_kind: repo::board::BoardAuthorKind::Worker,
                author_task_id: Some("t-ui".into()),
                author_key: "ui".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Status,
                body: "准备休眠等待后端".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;

        repo::board::read_posts(
            db,
            rid,
            &repo::board::BoardReadQuery {
                cursor_task_id: Some("t-ui".into()),
                advance_cursor: true,
                ..Default::default()
            },
        )?;
        let sleep = repo::board::record_sleep_intent(
            db,
            &repo::board::BoardSleepInput {
                requirement: rid.into(),
                task_id: "t-ui".into(),
                after_post_id: Some(p7.id),
                reason: "等待 api".into(),
                wait_for: vec!["api".into()],
            },
        )?;
        assert!(matches!(sleep, repo::board::BoardSleepOutcome::Sleeping { .. }));
        Ok((p1.id, p2.id, p3.id, p4.id, p5.id, p6.id, p7.id))
    })?;

    let receipt = crate::handoff::transfer_session_async(
        &st_a,
        &json!({
            "root": root_a,
            "requirement": rid,
            "targetPcId": pc_b_id,
            "targetRoot": root_b,
        }),
    )
    .await?;
    assert_eq!(receipt["ok"], json!(true));
    assert_eq!(receipt["state"], "handed_off");

    // Source PC board_cursors are cleared upon handoff finalization.
    st_a.read(|db| {
        assert!(repo::board::list_cursors(db, rid)?.is_empty());
        Ok(())
    })?;

    // Verify imported board_posts, ID remapping, reset board_cursors, and sleeping normalization on target PC.
    let (new_p2_id, new_p5_id) = st_b.read(|db| {
        assert!(repo::board::list_cursors(db, rid)?.is_empty());

        let ui_state: String = db.query_row(
            "SELECT state FROM tasks WHERE id='t-ui' AND requirement=?1",
            [rid],
            |r| r.get(0),
        )?;
        let api_state: String = db.query_row(
            "SELECT state FROM tasks WHERE id='t-api' AND requirement=?1",
            [rid],
            |r| r.get(0),
        )?;
        assert_eq!(ui_state, "stopped");
        assert_eq!(api_state, "artifact_ready");

        let posts = repo::board::list_all_posts(db, rid)?;
        assert_eq!(posts.len(), 7);
        assert!(posts[0].id > 105, "expected shifted target IDs, got {}", posts[0].id);
        assert_ne!(posts[0].id, old_p1);
        assert_ne!(posts[1].id, old_p2);
        assert_ne!(posts[2].id, old_p3);
        assert_ne!(posts[3].id, old_p4);
        assert_ne!(posts[4].id, old_p5);
        assert_ne!(posts[5].id, old_p6);
        assert_ne!(posts[6].id, old_p7);

        // Verify remapped reply_to and supersedes chains.
        assert_eq!(posts[0].reply_to, None);
        assert_eq!(posts[0].supersedes, None);
        assert_eq!(posts[1].supersedes, Some(posts[0].id));
        assert_eq!(posts[2].reply_to, Some(posts[1].id));
        assert_eq!(posts[2].author_task_id.as_deref(), Some("t-ui"));
        assert_eq!(posts[3].reply_to, Some(posts[2].id));
        assert_eq!(posts[4].reply_to, Some(posts[2].id));
        assert_eq!(posts[4].supersedes, Some(posts[3].id));
        assert_eq!(posts[4].mentions, vec!["ui"]);
        assert_eq!(posts[5].author_task_id.as_deref(), Some("t-old"));
        assert_eq!(posts[6].kind, repo::board::BoardPostKind::Status);

        Ok((posts[1].id, posts[4].id))
    })?;

    // Target snapshot reports normalized TaskView.sleep == null and remapped boardPosts.
    let target_snap = repo::snapshot_response(&st_b, &root_b, &json!({}), false)?;
    let ui_task = target_snap["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "t-ui")
        .context("missing imported t-ui task")?;
    assert_eq!(ui_task["state"], "stopped");
    assert!(ui_task["view"]["sleep"].is_null());

    // Hydration prompts directly include active contracts and active enabled-task handoffs with remapped IDs.
    let worker_hydration = crate::handoff::hydration_prompt_section(&st_b, rid, &root_b)?;
    assert!(worker_hydration.contains("活跃公告板契约："));
    assert!(worker_hydration.contains(&format!("[#{new_p2_id} coordinator]: 契约 v2：统一返回 camelCase 字段")));
    assert!(worker_hydration.contains("活跃公告板交接帖："));
    assert!(worker_hydration.contains(&format!("[#{new_p5_id} api]: 交接 v2：API 已就绪，sleep 为可空对象")));
    assert!(!worker_hydration.contains("契约 v1（已过时）"));
    assert!(!worker_hydration.contains("交接 v1（草稿）"));
    assert!(!worker_hydration.contains("已禁用任务的交接帖"));
    assert!(!worker_hydration.contains("准备休眠等待后端"));
    assert!(worker_hydration.contains("请先对齐接口再实现前端"));

    let coord_hydration =
        crate::handoff::coordinator_hydration_prompt_section(&st_b, rid, &root_b)?;
    assert!(coord_hydration.contains("活跃公告板契约："));
    assert!(coord_hydration.contains(&format!("[#{new_p2_id} coordinator]: 契约 v2：统一返回 camelCase 字段")));
    assert!(coord_hydration.contains("活跃公告板交接帖："));
    assert!(coord_hydration.contains(&format!("[#{new_p5_id} api]: 交接 v2：API 已就绪，sleep 为可空对象")));
    assert!(!coord_hydration.contains("契约 v1（已过时）"));
    assert!(!coord_hydration.contains("交接 v1（草稿）"));
    assert!(!coord_hydration.contains("已禁用任务的交接帖"));
    assert!(!coord_hydration.contains("请先对齐接口再实现前端"));

    Ok(())
}
