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

#[tokio::test]
async fn handoff_transfers_capsule_and_observations_remaps_watermarks_and_prioritizes_capsule_hydration()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let root_a = init_git_repo(&repo_a, "git diff --quiet HEAD")?;
    let base = git(Path::new(&root_a), &["rev-parse", "HEAD"])?;
    fs::write(Path::new(&root_a).join("lib.txt"), "capsule-handoff\n")?;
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

    let rid = "sess-capsule-hydration";
    let limits = repo::board::BoardCircuitLimits::default();

    // Seed target DB noise so imported message/post/timeline IDs are guaranteed to shift.
    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_b])?;
        db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&root_b])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base)
             VALUES('noise-b',?,'占位','running',1,'main',?)",
            rusqlite::params![&root_b, &base],
        )?;
        db.execute(
            "INSERT INTO messages(id,requirement,role,content) VALUES(500,'noise-b','user','noise')",
            [],
        )?;
        db.execute(
            "INSERT INTO board_posts(id,requirement,rev,author_kind,author_key,kind,body,mentions,pinned,created_at)
             VALUES(600,'noise-b',1,'coordinator','coordinator','notice','noise','[]',0,100)",
            [],
        )?;
        db.execute(
            "INSERT INTO timeline(id,requirement,at,event) VALUES(700,'noise-b',100,'{\"kind\":\"stage\",\"text\":\"noise\"}')",
            [],
        )?;
        Ok(())
    })?;

    let verbose_pre_watermark_contract = format!("旧契约冗长正文：{}", "甲乙丙丁戊己庚辛壬癸".repeat(160));
    let (old_m1, old_p1, old_p2, old_tl) = st_a.write(&root_a, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_a])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES(?1,?2,'结构化胶囊跨机接力','running',2,'main',?3,?4)",
            rusqlite::params![rid, &root_a, &base, &cand],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','胶囊前历史消息，不应在 worker 胶囊水合中重复')",
            [rid],
        )?;
        let m1 = db.last_insert_rowid();
        let def = json!({
            "key": "core",
            "title": "核心底座",
            "delivery": "deliver core",
            "dependsOn": [],
            "paths": [],
            "reusePaths": [],
            "reuseAttempt": null,
            "workspace": "worktree"
        })
        .to_string();
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state,enabled,current_attempt)
             VALUES('t-core',?1,'core',?2,0,'artifact_ready',1,'att-1')",
            rusqlite::params![rid, def],
        )?;
        repo::log(
            db,
            rid,
            Some("t-core"),
            Some("att-1"),
            &json!({"kind":"summary","text":"旧任务原始长摘要，已收入胶囊"}),
        )?;
        let tl1 = db.last_insert_rowid();

        let p1 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: Some(1),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Contract,
                body: verbose_pre_watermark_contract.clone(),
                mentions: vec!["core".into()],
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &limits,
        )?;

        let capsule = repo::capsule::SessionCapsule {
            goal: "结构化胶囊跨机接力".into(),
            decisions: vec!["跨机迁移优先注入结构化胶囊".into()],
            constraints: vec![format!("[board#{} coordinator] 核心契约已摘要收敛", p1.id)],
            progress: vec!["core 任务已完成底座交付".into()],
            pitfalls: vec!["避免重复硬截断旧公告板长帖".into()],
            open_items: vec!["目标机继续完成剩余联调".into()],
            watermarks: repo::capsule::CapsuleWatermarks {
                message_id: m1,
                post_id: p1.id,
                timeline_id: tl1,
            },
        };
        let saved = repo::capsule::save_capsule(
            db,
            rid,
            repo::capsule::CapsuleSource::PrefixedHandoff,
            &capsule,
        )?;
        repo::capsule::supersede_active_observations(db, rid, None, saved.version)?;

        // Post-watermark message + board decision + verification observation.
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','胶囊后的增量用户指令')",
            [rid],
        )?;
        let p2 = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: Some(2),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Decision,
                body: "胶囊后新裁决：保留 context_search 回查".into(),
                mentions: vec![],
                reply_to: Some(p1.id),
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Pitfall,
                priority: repo::capsule::ObservationPriority::High,
                source_type: repo::capsule::ObservationSourceType::Verification,
                source_ref: Some("verify:build:r1:rev2:failed:abcd12345678".into()),
                content: "验证失败 [模块检查] (rev 2) | 失败用例: tests::edge_case".into(),
            },
        )?;
        Ok((m1, p1.id, p2.id, tl1))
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

    let (new_m1, new_p1, new_p2, new_tl) = st_b.read(|db| {
        let msgs: Vec<i64> = db
            .prepare("SELECT id FROM messages WHERE requirement=?1 ORDER BY id ASC")?
            .query_map([rid], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(msgs.len(), 2);
        assert!(msgs[0] > 500 && msgs[0] != old_m1);

        let posts = repo::board::list_all_posts(db, rid)?;
        assert_eq!(posts.len(), 2);
        assert!(posts[0].id > 600 && posts[0].id != old_p1 && posts[1].id != old_p2);

        let tls: Vec<i64> = db
            .prepare("SELECT id FROM timeline WHERE requirement=?1 AND json_extract(event,'$.kind')='summary' ORDER BY id ASC")?
            .query_map([rid], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(tls.len(), 1);
        assert!(tls[0] > 700 && tls[0] != old_tl);

        let cap = repo::capsule::load_capsule(db, rid)?.context("missing imported capsule")?;
        assert_eq!(cap.watermarks.message_id, msgs[0]);
        assert_eq!(cap.watermarks.post_id, posts[0].id);
        assert_eq!(cap.watermarks.timeline_id, tls[0]);

        let active_obs = repo::capsule::load_active_observations(db, rid)?;
        assert_eq!(active_obs.len(), 2);
        assert!(active_obs.iter().any(|o| {
            o.source_ref.as_deref() == Some(format!("post:{}", posts[1].id).as_str())
                && o.content.contains(&format!("[board#{} coordinator]", posts[1].id))
        }));
        assert!(active_obs.iter().any(|o| {
            o.source_ref.as_deref() == Some("verify:build:r1:rev2:failed:abcd12345678")
        }));
        Ok((msgs[0], posts[0].id, posts[1].id, tls[0]))
    })?;

    // Coordinator hydration prioritizes structured sessionCapsule and avoids redundant pre-watermark dumps.
    let coord_hydration =
        crate::handoff::coordinator_hydration_prompt_section(&st_b, rid, &root_b)?;
    assert!(coord_hydration.contains(&format!(
        "会话交接胶囊（水印: msg#{new_m1} / post#{new_p1} / tl#{new_tl}）："
    )));
    assert!(coord_hydration.contains("跨机迁移优先注入结构化胶囊"));
    assert!(coord_hydration.contains(&format!("[board#{new_p1} coordinator] 核心契约已摘要收敛")));
    assert!(coord_hydration.contains("胶囊后活跃观察："));
    assert!(coord_hydration.contains(&format!(
        "[board#{new_p2} coordinator] 胶囊后新裁决：保留 context_search 回查"
    )));
    assert!(coord_hydration.contains("tests::edge_case"));
    assert!(coord_hydration.contains("context_search / context_read"));
    assert!(
        !coord_hydration.contains("旧契约冗长正文"),
        "pre-watermark long contract must not be redundantly dumped when capsule is present"
    );
    assert!(!coord_hydration.contains("旧任务原始长摘要，已收入胶囊"));
    assert!(!coord_hydration.contains("活跃公告板契约："));

    // Worker hydration renders compact structured capsule, post-capsule active observations,
    // and only post-watermark messages within HANDOFF_MAX_CHARS (4000).
    let worker_hydration = crate::handoff::hydration_prompt_section(&st_b, rid, &root_b)?;
    assert!(
        worker_hydration.chars().count() <= 4_000,
        "worker hydration must stay within HANDOFF_MAX_CHARS (4000), got {}",
        worker_hydration.chars().count()
    );
    assert!(worker_hydration.contains(&format!(
        "会话交接胶囊（水印: msg#{new_m1} / post#{new_p1} / tl#{new_tl}）："
    )));
    assert!(worker_hydration.contains("胶囊后活跃观察："));
    assert!(worker_hydration.contains(&format!(
        "[board#{new_p2} coordinator] 胶囊后新裁决：保留 context_search 回查"
    )));
    assert!(worker_hydration.contains("tests::edge_case"));
    assert!(worker_hydration.contains("胶囊后新增对话："));
    assert!(worker_hydration.contains("胶囊后的增量用户指令"));
    assert!(worker_hydration.contains("context_search / context_read"));
    assert!(!worker_hydration.contains("胶囊前历史消息，不应在 worker 胶囊水合中重复"));
    assert!(!worker_hydration.contains("旧契约冗长正文"));

    Ok(())
}

#[tokio::test]
async fn worker_cross_pc_capsule_hydration_fits_worker_prompt_without_mid_truncation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let root_a = init_git_repo(&repo_a, "git diff --quiet HEAD")?;
    let base = git(Path::new(&root_a), &["rev-parse", "HEAD"])?;
    for idx in 0..20 {
        fs::write(
            Path::new(&root_a).join(format!("handoff_module_file_{idx:02}.rs")),
            format!("pub const N_{idx}: usize = {idx};\n"),
        )?;
    }
    git(Path::new(&root_a), &["add", "."])?;
    git(Path::new(&root_a), &["commit", "-m", "large candidate"])?;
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

    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_b])?;
        db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&root_b])?;
        Ok(())
    })?;

    let rid = "sess-worker-prompt-budget";
    let limits = repo::board::BoardCircuitLimits::default();
    st_a.write(&root_a, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_a])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES(?1,?2,'跨机 Worker 提示词 4000 字预算校验','running',2,'main',?3,?4)",
            rusqlite::params![rid, &root_a, &base, &cand],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','胶囊前旧对话')",
            [rid],
        )?;
        let m1 = db.last_insert_rowid();
        let capsule = repo::capsule::SessionCapsule {
            goal: "跨机 Worker 提示词 4000 字预算校验".into(),
            decisions: (0..10)
                .map(|i| format!("决策 #{i}：{}", "架构说明".repeat(30)))
                .collect(),
            constraints: std::iter::once("INVARIANT_CONSTRAINT_INTACT".to_owned())
                .chain((1..10).map(|i| format!("约束 #{i}：{}", "接口契约".repeat(30))))
                .collect(),
            progress: (0..10)
                .map(|i| format!("进展 #{i}：{}", "模块实现".repeat(30)))
                .collect(),
            pitfalls: std::iter::once("INVARIANT_PITFALL_INTACT".to_owned())
                .chain((1..8).map(|i| format!("踩坑 #{i}：{}", "问题记录".repeat(30))))
                .collect(),
            open_items: std::iter::once("INVARIANT_OPEN_ITEM_INTACT".to_owned())
                .chain((1..8).map(|i| format!("待办 #{i}：{}", "后续工作".repeat(30))))
                .collect(),
            watermarks: repo::capsule::CapsuleWatermarks {
                message_id: m1,
                post_id: 0,
                timeline_id: 0,
            },
        };
        repo::capsule::save_capsule(
            db,
            rid,
            repo::capsule::CapsuleSource::PrefixedHandoff,
            &capsule,
        )?;
        let old_post = repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: Some(2),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Contract,
                body: "STALE_POST_SHOULD_DISAPPEAR".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &limits,
        )?;
        repo::board::create_post(
            db,
            &repo::board::BoardPostInput {
                requirement: rid.into(),
                rev: Some(2),
                author_kind: repo::board::BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: repo::board::BoardPostKind::Contract,
                body: "FRESH_POST_OBSERVATION_KEPT".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: Some(old_post.id),
                pinned: true,
            },
            &limits,
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Pitfall,
                priority: repo::capsule::ObservationPriority::High,
                source_type: repo::capsule::ObservationSourceType::Verification,
                source_ref: Some("verify:full:rev2:failed:11223344".into()),
                content: "INCREMENTAL_VERIFY_FAILURE_KEPT".into(),
            },
        )?;
        repo::capsule::record_observation(
            db,
            rid,
            &repo::capsule::RecordObservationInput {
                kind: repo::capsule::ObservationKind::Progress,
                priority: repo::capsule::ObservationPriority::Normal,
                source_type: repo::capsule::ObservationSourceType::Task,
                source_ref: Some("task:t-peer:att-1:summary".into()),
                content: "INCREMENTAL_PEER_PROGRESS_KEPT".into(),
            },
        )?;
        for i in 0..3 {
            db.execute(
                "INSERT INTO messages(requirement,role,content) VALUES(?1,'user',?2)",
                rusqlite::params![rid, format!("较早增量消息 #{i}：{}", "补充细节".repeat(80))],
            )?;
        }
        db.execute(
            "INSERT INTO messages(requirement,role,content) VALUES(?1,'user','FINAL_CRITICAL_TAIL_USER_MSG')",
            [rid],
        )?;
        Ok(())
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

    let worker_hydration = crate::handoff::hydration_prompt_section(&st_b, rid, &root_b)?;
    assert!(
        worker_hydration.chars().count() <= 4_000,
        "worker hydration must fit HANDOFF_MAX_CHARS (4000), got {}",
        worker_hydration.chars().count()
    );

    let source_msg = json!({"id": 99, "content": "继续实现剩余子任务", "attachments": []});
    let (_, prompt) = crate::prompts::worker_invocation_prompt(
        "codex",
        &crate::prompts::WorkerPrompt {
            mode: crate::prompts::WorkerSessionMode::Fresh,
            budget_mode: crate::prompts::WorkerBudgetMode::Normal,
            workspace: repo::TaskWorkspace::Worktree,
            nsh_restrictions: false,
            skills: &[],
            handoff_section: &worker_hydration,
            rollover_section: "",
            cross_task_fork_section: "",
            pinned_memories: None,
            board_context: None,
            active_canvases: &[],
            source_message: &source_msg,
            task_spec_json: "{\"key\":\"worker-1\"}",
        },
    );
    assert!(
        !prompt.contains("...[已截断]..."),
        "worker_sections must not head-tail truncate the capsule handoff section"
    );
    assert!(prompt.contains("INVARIANT_CONSTRAINT_INTACT"));
    assert!(prompt.contains("INVARIANT_PITFALL_INTACT"));
    assert!(prompt.contains("INVARIANT_OPEN_ITEM_INTACT"));
    assert!(prompt.contains("胶囊后活跃观察："));
    assert!(prompt.contains("INCREMENTAL_VERIFY_FAILURE_KEPT"));
    assert!(prompt.contains("INCREMENTAL_PEER_PROGRESS_KEPT"));
    assert!(prompt.contains("FRESH_POST_OBSERVATION_KEPT"));
    assert!(!prompt.contains("STALE_POST_SHOULD_DISAPPEAR"));
    assert!(prompt.contains("FINAL_CRITICAL_TAIL_USER_MSG"));
    assert!(prompt.contains("context_search / context_read"));
    Ok(())
}

#[test]
fn handoff_legacy_package_without_capsule_falls_back_to_board_hydration() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let root_a = init_git_repo(&repo_a, "git diff --quiet HEAD")?;
    let base = git(Path::new(&root_a), &["rev-parse", "HEAD"])?;
    fs::create_dir_all(&repo_b)?;
    git(&repo_b, &["init", "-b", "main"])?;
    git(&repo_b, &["config", "core.autocrlf", "false"])?;
    let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;

    let st_b = State::open(&tmp.path().join("state-b"))?;
    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_b])?;
        db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&root_b])?;
        Ok(())
    })?;

    let bundle = crate::handoff::create_incremental_bundle(
        Path::new(&root_a),
        std::slice::from_ref(&base),
        &[],
    )?;
    let rid = "sess-legacy-pkg";
    // Package omits sessionCapsule and sessionObservations (older sender schema).
    let legacy_meta = json!({
        "sourcePcId": "pc-legacy",
        "targetRoot": root_b,
        "package": {
            "session": {
                "id": rid,
                "root": root_a,
                "goal": "旧版本迁移包兼容验证",
                "state": "stopped",
                "rev": 1,
                "branch": "main",
                "base": base,
            },
            "messages": [
                {"id": 1, "role": "user", "content": "旧包对话内容", "attachments": "[]"}
            ],
            "messageFiles": [],
            "tasks": [],
            "timeline": [
                {"task": null, "attempt": null, "at": 100, "event": "{\"kind\":\"stage\",\"text\":\"legacy\"}"}
            ],
            "candidateReviews": [],
            "boardPosts": [
                {
                    "id": 9,
                    "requirement": rid,
                    "rev": 1,
                    "authorKind": "coordinator",
                    "authorTaskId": null,
                    "authorKey": "coordinator",
                    "authorAttempt": null,
                    "kind": "contract",
                    "body": "旧包活跃契约内容",
                    "mentions": [],
                    "replyTo": null,
                    "supersedes": null,
                    "pinned": true,
                    "createdAt": 100,
                    "attachments": []
                }
            ]
        }
    });

    let receipt = crate::handoff::handle_binary_upload(
        &st_b,
        "/handoff/receive-session",
        &legacy_meta,
        bundle,
    )?;
    assert_eq!(receipt["ok"], json!(true));

    st_b.read(|db| {
        assert!(repo::capsule::load_capsule(db, rid)?.is_none());
        assert!(repo::capsule::load_active_observations(db, rid)?.is_empty());
        Ok(())
    })?;

    let coord_hydration =
        crate::handoff::coordinator_hydration_prompt_section(&st_b, rid, &root_b)?;
    assert!(coord_hydration.contains("活跃公告板契约："));
    assert!(coord_hydration.contains("旧包活跃契约内容"));
    assert!(!coord_hydration.contains("会话交接胶囊"));
    Ok(())
}

#[tokio::test]
async fn handoff_transfers_native_session_interrupted_messages_and_queued_files_and_clears_source_queue()
-> Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let root_a = init_git_repo(&repo_a, "git diff --quiet HEAD")?;
    let base = git(Path::new(&root_a), &["rev-parse", "HEAD"])?;

    fs::create_dir_all(&repo_b)?;
    git(&repo_b, &["init", "-b", "main"])?;
    git(&repo_b, &["config", "core.autocrlf", "false"])?;
    let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;

    let st_a = State::open(&tmp.path().join("state-a"))?;
    let st_b = State::open(&tmp.path().join("state-b"))?;
    let (pc_a_id, _, _) = st_a.ensure_local_identity()?;
    let (pc_b_id, _, _) = st_b.ensure_local_identity()?;
    st_a.set_peer_transport(Arc::new(InProcessHandoffTransport {
        target: st_b.clone(),
    }));

    let mut png_buf = Cursor::new(Vec::new());
    RgbImage::from_pixel(2, 2, Rgb([42, 84, 126])).write_to(&mut png_buf, ImageFormat::Png)?;
    let png = png_buf.into_inner();
    let png_b64 = STANDARD.encode(&png);
    let png_bytes = i64::try_from(png.len())?;

    let local_note_path = tmp.path().join("local_handoff_note.txt");
    let local_note_text = "local queued note line 1\nline 2";
    fs::write(&local_note_path, local_note_text)?;

    let rid = "sess-native-handoff";
    let orig_rf_id = "orig-native-msg-file";

    // Seed target PC with noise queue rows and a stale queue item for rid to verify cleanup + ID remapping.
    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_b])?;
        db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&root_b])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only) VALUES
               ('noise-native',?1,'占位原生','draft',0,'main',?2,1),
               (?3,?1,'旧原生会话','handed_off',0,'main',?2,1)",
            rusqlite::params![&root_b, &base, rid],
        )?;
        for idx in 1..=3 {
            db.execute(
                "INSERT INTO native_queued_messages(requirement,content,attachments,created_at)
                 VALUES('noise-native',?1,'[]',100)",
                [format!("target-noise-{idx}")],
            )?;
        }
        db.execute(
            "INSERT INTO native_queued_messages(requirement,content,attachments,created_at)
             VALUES(?1,'stale-target-queued','[]',100)",
            [rid],
        )?;
        let stale_qid = db.last_insert_rowid();
        db.execute(
            "INSERT INTO native_queued_files(id,queue_id,requirement,name,mime,content)
             VALUES('stale-qf',?1,?2,'stale.txt','text/plain','stale')",
            rusqlite::params![stale_qid, rid],
        )?;
        Ok(())
    })?;

    // Seed source PC native direct session with normal, partial-body interrupted, steps-only empty-body interrupted
    // messages and two queued items (covering stored file, desktop local path, and reused message_files).
    let (partial_steps, empty_steps) = (
        json!([{"kind":"command","label":"rg handoff","command":"rg handoff","running":false}]),
        json!([{"kind":"tool","label":"read_file src/handoff.rs","running":false}]),
    );
    let q1_stored_fid: String = st_a.write(&root_a, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_a])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only)
             VALUES(?1,?2,'原生跨机迁移测试','draft',0,'main',?3,1)",
            rusqlite::params![rid, &root_a, &base],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,attachments,created_at,interrupted)
             VALUES(?1,'user','首轮问题',?2,1000,0)",
            rusqlite::params![
                rid,
                json!([{
                    "path": format!("{}{orig_rf_id}", crate::uploads::REPO_FILE_PREFIX),
                    "name": "orig.txt",
                    "mime": "text/plain",
                    "bytes": 11,
                }])
                .to_string(),
            ],
        )?;
        let first_msg_id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO message_files(id,message,name,mime,content)
             VALUES(?1,?2,'orig.txt','text/plain','origin body')",
            rusqlite::params![orig_rf_id, first_msg_id],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,created_at,analysis_duration_ms,analysis_steps,interrupted)
             VALUES(?1,'lead','已输出一半的回复',1100,1234,?2,1)",
            rusqlite::params![rid, partial_steps.to_string()],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,created_at,analysis_duration_ms,analysis_steps,interrupted)
             VALUES(?1,'lead','',1200,567,?2,1)",
            rusqlite::params![rid, empty_steps.to_string()],
        )?;
        db.execute(
            "INSERT INTO messages(requirement,role,content,created_at,interrupted)
             VALUES(?1,'lead','后续完整回复',1300,0)",
            [rid],
        )?;

        let q1 = repo::native_queue::enqueue(
            db,
            &repo::native_queue::EnqueueInput {
                requirement: rid.into(),
                content: "排队一：含存储图片与本地文件".into(),
                attachments: vec![
                    repo::native_queue::QueuedAttachmentInput::Stored(
                        repo::native_queue::QueuedFileInput {
                            name: "shot.png".into(),
                            mime: "image/png".into(),
                            content: png_b64.clone(),
                            bytes: png_bytes,
                        },
                    ),
                    repo::native_queue::QueuedAttachmentInput::LocalPath {
                        path: local_note_path.to_string_lossy().into_owned(),
                        name: "local_handoff_note.txt".into(),
                        mime: None,
                        bytes: None,
                    },
                    repo::native_queue::QueuedAttachmentInput::ReusedRepoFile {
                        fid: orig_rf_id.into(),
                        name: "orig.txt".into(),
                        mime: "text/plain".into(),
                        bytes: 11,
                    },
                ],
                author_device: Some("dev-phone".into()),
                author_name: Some("Phone".into()),
                target_task_id: None,
            },
        )?;
        repo::native_queue::enqueue(
            db,
            &repo::native_queue::EnqueueInput {
                requirement: rid.into(),
                content: "排队二：纯文本消息".into(),
                attachments: vec![],
                author_device: None,
                author_name: None,
                target_task_id: None,
            },
        )?;
        let fid = q1.parsed_attachments[0]
            .path
            .strip_prefix(crate::uploads::REPO_FILE_PREFIX)
            .context("stored queued file id")?
            .to_owned();
        Ok(fid)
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

    // Delete source local file after transfer to prove target PC owns a portable copy.
    fs::remove_file(&local_note_path)?;

    // Source PC must finalize to handed_off and clear native_queued_messages + native_queued_files.
    st_a.read(|db| {
        let (state, to_pc): (String, Option<String>) = db.query_row(
            "SELECT state, handoff_to_pc FROM sessions WHERE id=?1",
            [rid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(state, "handed_off");
        assert_eq!(to_pc.as_deref(), Some(pc_b_id.as_str()));
        let src_q: i64 = db.query_row(
            "SELECT count(*) FROM native_queued_messages WHERE requirement=?1",
            [rid],
            |r| r.get(0),
        )?;
        let src_qf: i64 = db.query_row(
            "SELECT count(*) FROM native_queued_files WHERE requirement=?1",
            [rid],
            |r| r.get(0),
        )?;
        assert_eq!((src_q, src_qf), (0, 0));
        Ok(())
    })?;
    let _ = repo::refresh_meta(&st_a, &root_a)?;
    let src_snap = repo::snapshot_response(&st_a, &root_a, &json!({}), false)?;
    let src_req = src_snap["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == rid)
        .context("source requirement missing")?;
    assert_eq!(src_req["queuedMessages"], json!([]));

    // Target PC must preserve read_only, interrupted flags (partial + empty-body), and portable queued items.
    let imported_q1_id = st_b.read(|db| {
        let (read_only, from_pc): (i64, Option<String>) = db.query_row(
            "SELECT read_only, handoff_from_pc FROM sessions WHERE id=?1",
            [rid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(read_only, 1);
        assert_eq!(from_pc.as_deref(), Some(pc_a_id.as_str()));

        let msg_rows: Vec<(String, String, i64)> = db
            .prepare(
                "SELECT role, content, interrupted FROM messages WHERE requirement=?1 ORDER BY id ASC",
            )?
            .query_map([rid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(
            msg_rows,
            vec![
                ("user".into(), "首轮问题".into(), 0),
                ("lead".into(), "已输出一半的回复".into(), 1),
                ("lead".into(), "".into(), 1),
                ("lead".into(), "后续完整回复".into(), 0),
            ]
        );

        let queued = repo::native_queue::list_for_session(db, rid)?;
        assert_eq!(queued.len(), 2);
        assert!(queued[0].id > 4, "expected shifted target queue id");
        assert_eq!(queued[0].content, "排队一：含存储图片与本地文件");
        assert_eq!(queued[1].content, "排队二：纯文本消息");
        assert_eq!(queued[0].parsed_attachments.len(), 3);
        assert_eq!(
            queued[0].parsed_attachments[0].path,
            format!("{}{q1_stored_fid}", crate::uploads::REPO_FILE_PREFIX)
        );
        assert!(
            queued[0].parsed_attachments[1]
                .path
                .starts_with(crate::uploads::REPO_FILE_PREFIX),
            "local path attachment must be rewritten to portable repo-file:<fid>: {:?}",
            queued[0].parsed_attachments[1]
        );
        assert_eq!(queued[0].parsed_attachments[1].name, "local_handoff_note.txt");
        assert_eq!(
            queued[0].parsed_attachments[2].path,
            format!("{}{orig_rf_id}", crate::uploads::REPO_FILE_PREFIX)
        );

        let (dev, name): (Option<String>, Option<String>) = db.query_row(
            "SELECT author_device, author_name FROM native_queued_messages WHERE id=?1",
            [queued[0].id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(dev.as_deref(), Some("dev-phone"));
        assert_eq!(name.as_deref(), Some("Phone"));

        // Stale target native_queued_files was cleared and only the 2 portable files for q1 exist.
        let stale_exists: i64 = db.query_row(
            "SELECT count(*) FROM native_queued_files WHERE id='stale-qf'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(stale_exists, 0);
        let qf_rows: Vec<(String, String, String, String)> = db
            .prepare(
                "SELECT id, name, mime, content FROM native_queued_files WHERE queue_id=?1 ORDER BY rowid ASC",
            )?
            .query_map([queued[0].id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(qf_rows.len(), 2);
        assert_eq!(qf_rows[0], (q1_stored_fid.clone(), "shot.png".into(), "image/png".into(), png_b64.clone()));
        let packed_local_fid = queued[0].parsed_attachments[1]
            .path
            .strip_prefix(crate::uploads::REPO_FILE_PREFIX)
            .context("packed local fid")?;
        assert_eq!(
            qf_rows[1],
            (
                packed_local_fid.to_owned(),
                "local_handoff_note.txt".into(),
                "text/plain".into(),
                local_note_text.into(),
            )
        );
        Ok(queued[0].id)
    })?;

    // Target snapshot renders interrupted: true on both partial-body and steps-only empty-body replies
    // and exposes queuedMessages with parsedAttachments.
    let target_snap = repo::snapshot_response(&st_b, &root_b, &json!({}), false)?;
    let target_msgs: Vec<&Value> = target_snap["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["requirement"] == rid)
        .collect();
    assert_eq!(target_msgs.len(), 4);
    assert!(target_msgs[0].get("interrupted").is_none());
    assert_eq!(target_msgs[1]["interrupted"], json!(true));
    assert_eq!(target_msgs[1]["content"], "已输出一半的回复");
    assert!(!target_msgs[1]["analysisSteps"].as_array().unwrap().is_empty());
    assert_eq!(target_msgs[2]["interrupted"], json!(true));
    assert_eq!(target_msgs[2]["content"], "");
    assert!(!target_msgs[2]["analysisSteps"].as_array().unwrap().is_empty());
    assert!(!target_msgs[2]["analysisGroups"].as_array().unwrap().is_empty());
    assert!(target_msgs[3].get("interrupted").is_none());

    let target_req = target_snap["requirements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == rid)
        .context("target requirement missing")?;
    let snap_queued = target_req["queuedMessages"]
        .as_array()
        .context("target queuedMessages")?;
    assert_eq!(snap_queued.len(), 2);
    assert_eq!(snap_queued[0]["id"], imported_q1_id);
    assert_eq!(snap_queued[0]["parsedAttachments"].as_array().unwrap().len(), 3);

    // Popping q1 on target PC migrates stored image + packed local text and clones reused message_files.
    st_b.write(&root_b, |db| {
        let promoted = repo::native_queue::pop_head_to_message(
            db,
            rid,
            repo::native_queue::PromotedAnalysisState::Running,
        )?
        .context("pop q1")?;
        let atts = repo::viewmodel::parse_attachments(Some(&promoted.attachments));
        assert_eq!(atts.len(), 3);
        let fid0 = atts[0]["path"]
            .as_str()
            .and_then(|p| p.strip_prefix(crate::uploads::REPO_FILE_PREFIX))
            .context("fid0")?;
        let fid1 = atts[1]["path"]
            .as_str()
            .and_then(|p| p.strip_prefix(crate::uploads::REPO_FILE_PREFIX))
            .context("fid1")?;
        let fid2 = atts[2]["path"]
            .as_str()
            .and_then(|p| p.strip_prefix(crate::uploads::REPO_FILE_PREFIX))
            .context("fid2")?;
        assert_eq!(crate::uploads::load_reused_file(db, &root_b, rid, fid0)?.content, png_b64);
        assert_eq!(
            crate::uploads::load_reused_file(db, &root_b, rid, fid1)?.content,
            local_note_text
        );
        assert_eq!(
            crate::uploads::load_reused_file(db, &root_b, rid, fid2)?.content,
            "origin body"
        );
        assert_ne!(fid2, orig_rf_id);
        let rem = repo::native_queue::list_for_session(db, rid)?;
        assert_eq!(rem.len(), 1);
        assert_eq!(rem[0].content, "排队二：纯文本消息");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn handoff_legacy_package_defaults_interrupted_and_native_queue_and_accepts_bool_interrupted()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_a = tmp.path().join("repo-a");
    let repo_b = tmp.path().join("repo-b");
    let root_a = init_git_repo(&repo_a, "git diff --quiet HEAD")?;
    let base = git(Path::new(&root_a), &["rev-parse", "HEAD"])?;
    fs::create_dir_all(&repo_b)?;
    git(&repo_b, &["init", "-b", "main"])?;
    git(&repo_b, &["config", "core.autocrlf", "false"])?;
    let root_b = git(&repo_b, &["rev-parse", "--show-toplevel"])?;

    let st_b = State::open(&tmp.path().join("state-b"))?;
    let rid = "sess-legacy-native";
    st_b.write(&root_b, |db| {
        db.execute("INSERT INTO projects(root) VALUES(?)", [&root_b])?;
        db.execute("INSERT INTO listed_projects(root) VALUES(?)", [&root_b])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,read_only)
             VALUES(?1,?2,'旧目标会话','handed_off',0,'main',?3,1)",
            rusqlite::params![rid, &root_b, &base],
        )?;
        db.execute(
            "INSERT INTO native_queued_messages(requirement,content,attachments,created_at)
             VALUES(?1,'stale-before-legacy-import','[]',50)",
            [rid],
        )?;
        Ok(())
    })?;

    let bundle = crate::handoff::create_incremental_bundle(
        Path::new(&root_a),
        std::slice::from_ref(&base),
        &[],
    )?;
    // Legacy package omits nativeQueuedMessages, nativeQueuedFiles, and messages[0].interrupted,
    // while messages[1] and messages[2] use boolean interrupted values.
    let legacy_meta = json!({
        "sourcePcId": "pc-legacy",
        "targetRoot": root_b,
        "package": {
            "session": {
                "id": rid,
                "root": root_a,
                "goal": "旧包原生兼容测试",
                "state": "draft",
                "rev": 0,
                "branch": "main",
                "base": base,
                "read_only": 1,
            },
            "messages": [
                {"id": 1, "role": "user", "content": "无 interrupted 字段", "attachments": "[]"},
                {"id": 2, "role": "lead", "content": "布尔 true 中断", "attachments": "[]", "interrupted": true},
                {"id": 3, "role": "lead", "content": "布尔 false 正常", "attachments": "[]", "interrupted": false}
            ],
            "messageFiles": [],
            "tasks": [],
            "timeline": [],
            "candidateReviews": []
        }
    });

    let receipt = crate::handoff::handle_binary_upload(
        &st_b,
        "/handoff/receive-session",
        &legacy_meta,
        bundle,
    )?;
    assert_eq!(receipt["ok"], json!(true));

    st_b.read(|db| {
        let rows_out: Vec<(String, i64)> = db
            .prepare("SELECT content, interrupted FROM messages WHERE requirement=?1 ORDER BY id ASC")?
            .query_map([rid], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(
            rows_out,
            vec![
                ("无 interrupted 字段".into(), 0),
                ("布尔 true 中断".into(), 1),
                ("布尔 false 正常".into(), 0),
            ]
        );
        assert!(
            repo::native_queue::list_for_session(db, rid)?.is_empty(),
            "stale queue rows must be cleared when legacy package omits nativeQueuedMessages"
        );
        Ok(())
    })?;

    let snap = repo::snapshot_response(&st_b, &root_b, &json!({}), false)?;
    let msgs = snap["messages"].as_array().context("messages")?;
    assert_eq!(msgs.len(), 3);
    assert!(msgs[0].get("interrupted").is_none());
    assert_eq!(msgs[1]["interrupted"], json!(true));
    assert!(msgs[2].get("interrupted").is_none());
    assert_eq!(snap["requirements"][0]["queuedMessages"], json!([]));
    Ok(())
}
