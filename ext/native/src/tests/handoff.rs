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

    let (route, bundle_meta, bundle_bytes, bundle_reply) =
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await?
            .context("missing receive-bundle upload")?;
    assert_eq!(route, "/handoff/receive-bundle");
    assert_eq!(bundle_meta["targetRoot"], "/remote/repo");
    assert!(bundle_bytes.as_ref().is_some_and(|b| !b.is_empty()));
    bundle_reply
        .send(Ok(json!({
            "ok": true,
            "targetRoot": "/remote/repo",
            "bundleApplied": true,
        })))
        .unwrap();

    let (route, session_meta, session_bytes, upload_reply) =
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await?
            .context("missing receive-session upload")?;
    assert_eq!(route, "/handoff/receive-session");
    assert_eq!(session_meta["payloadFormat"], "package_deflate_v2");
    assert_eq!(session_meta["bundlePreloaded"], true);
    assert!(session_bytes.as_ref().is_some_and(|b| !b.is_empty()));
    assert!(st.gate("session", rid).try_lock().is_ok());
    upload_reply
        .send(Err(anyhow::anyhow!("模拟远端连接超时")))
        .unwrap();

    let (route, status_body, _, status_reply) =
        tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await?
            .context("missing handoff status check")?;
    assert_eq!(route, "/handoff/status");
    assert_eq!(status_body["requirement"], rid);
    assert!(status_body["transferId"].as_str().is_some_and(|s| !s.is_empty()));
    status_reply.send(Ok(json!({ "committed": false }))).unwrap();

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
            verified_facts: vec![],
            acceptance_criteria: vec![],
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
