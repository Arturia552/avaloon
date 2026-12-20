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
