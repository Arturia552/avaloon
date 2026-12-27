use super::*;

#[test]
fn candidate_on_dirty_tree_preserves_local_work() -> Result<()> {
    let mut h = Repository::new()?;
    h.release.store(true, Ordering::Release);
    let root = Path::new(&h.root).to_owned();
    fs::write(root.join("base"), "local edit")?;
    h.discuss(decision("execute", json!([spec("new")])))?;
    let ready = h.wait_state("artifact_ready")?;
    assert!(h.action("merge", None).is_err());
    assert!(h.action("apply", None).is_err());
    let snap = h.wait_state("artifact_ready")?;
    let req = &snap["requirements"][0];
    assert_eq!(req["candidate"], ready["requirements"][0]["candidate"]);
    assert!(Path::new(field(req, "dir")?).join("new").is_file());
    assert_eq!(fs::read_to_string(root.join("base"))?, "local edit");
    assert!(!root.join("new").exists());
    assert_eq!(git(&root, &["rev-list", "--count", "HEAD"])?, "1");
    Ok(())
}

#[test]
fn apply_patch_preserves_the_index_and_rejects_conflicts_before_writing() -> Result<()> {
    let h = Repository::new()?;
    let root = Path::new(&h.root);
    let original = "one\n2\n3\n4\n5\n6\n7\n8\n9\nten\n";
    let path = root.join("data");
    fs::write(&path, original)?;
    git(root, &["add", "data"])?;
    git(root, &["commit", "-m", "seed"])?;
    let base = git(root, &["rev-parse", "HEAD"])?;
    git(root, &["switch", "-c", "candidate"])?;
    fs::write(&path, original.replace("one", "candidate"))?;
    git(root, &["commit", "-am", "edit"])?;
    let sha = git(root, &["rev-parse", "HEAD"])?;
    git(root, &["switch", "main"])?;
    fs::write(&path, original.replace("ten", "staged"))?;
    git(root, &["add", "data"])?;
    let index = git(root, &["write-tree"])?;
    let dirty = original.replace("ten", "unstaged");
    fs::write(&path, &dirty)?;
    let (patch, files) = crate::project::export_binary_patch(root, &base, &sha)?;
    crate::project::apply_patch(root, &patch, Some(&files))?;
    assert_eq!(git(root, &["write-tree"])?, index);
    assert_eq!(
        fs::read_to_string(&path)?.replace("\r\n", "\n"),
        dirty.replace("one", "candidate")
    );
    let conflict = dirty.replace("one", "conflicting");
    fs::write(&path, &conflict)?;
    assert!(crate::project::apply_patch(root, &patch, Some(&files)).is_err());
    assert_eq!(fs::read_to_string(&path)?, conflict);
    assert_eq!(git(root, &["write-tree"])?, index);
    Ok(())
}

mod board_lifecycle_tests {
    use super::*;
    use crate::{
        board_mcp::BoardMcpEndpoint,
        process::{AgentSession, TaskControl, TaskControlEvent, TaskInstruction},
        repo::{
            board::{self, BoardAuthorKind, BoardCircuitLimits, BoardPostInput, BoardPostKind},
            watchdog::{Clock, WatchdogConfig},
        },
        state::{one, rows},
    };
    use std::{
        collections::HashMap,
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        sync::atomic::{AtomicI64, AtomicUsize},
    };

    struct ManualClock(AtomicI64);

    impl ManualClock {
        fn new(initial_ms: i64) -> Self {
            Self(AtomicI64::new(initial_ms))
        }
    }

    impl Clock for ManualClock {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn mcp_tool_call(
        endpoint: &BoardMcpEndpoint,
        tool: &str,
        arguments: Value,
    ) -> Result<(u16, Value)> {
        let parsed = url::Url::parse(endpoint.url())?;
        let addr = SocketAddr::new(
            parsed.host_str().context("mcp host")?.parse()?,
            parsed.port().context("mcp port")?,
        );
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
            }
        });
        let body = serde_json::to_string(&payload)?;
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            parsed.path(),
            endpoint.bearer_header_value(),
            body.len()
        );
        let mut stream = TcpStream::connect(addr)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        stream.write_all(req.as_bytes())?;
        stream.flush()?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw)?;
        let text = String::from_utf8(raw)?;
        let (head, resp_body) = text
            .split_once("\r\n\r\n")
            .context("invalid HTTP response from board MCP")?;
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .context("invalid HTTP status code")?;
        let json_body = if resp_body.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(resp_body)?
        };
        Ok((status, json_body))
    }

    fn setup_session_repo(
        mock: crate::process::MockSessionAgent,
    ) -> Result<(TempDir, String, Arc<State>)> {
        let tmp = tempfile::tempdir()?;
        let repo_dir = tmp.path().join("repo");
        let _ = init_git_repo(&repo_dir, "git diff --quiet HEAD")?;
        let mut st = State::open(&tmp.path().join("state"))?;
        {
            let runner = &mut Arc::get_mut(&mut st)
                .expect("fresh state is unique")
                .agent;
            runner.mock_session = Some(mock);
            runner.mock_models = Some(json!([{
                "model":"fixture-worker","displayName":"Worker","hidden":false,"isDefault":true,
                "defaultReasoningEffort":"low","inputModalities":["text","image"],
                "supportedReasoningEfforts":[{"reasoningEffort":"low","description":"Low"}]
            }]));
        }
        st.watchdog.set_config(WatchdogConfig {
            scan_interval: Duration::ZERO,
            ..WatchdogConfig::default()
        });
        let opened = repo::request(&st, "/open", &json!({"path": repo_dir}))?;
        let root = field(&opened["repo"], "root")?.to_owned();
        Ok((tmp, root, st))
    }

    fn seed_running_session(
        st: &Arc<State>,
        root: &str,
        sid: &str,
        tasks: &[(&str, &str, &[&str], &str)],
    ) -> Result<String> {
        let base = git(Path::new(root), &["rev-parse", "HEAD"])?;
        st.write(root, |db| {
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base, skip_module_verification, skip_full_verification)
                 VALUES(?1, ?2, 'board lifecycle', 'running', 1, 'main', ?3, 1, 1)",
                rusqlite::params![sid, root, base],
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content) VALUES(?1, 'user', '执行协作任务')",
                [sid],
            )?;
            let src = db.last_insert_rowid();
            for (ordinal, (key, ws, deps, state)) in tasks.iter().enumerate() {
                let def = json!({
                    "key": key,
                    "title": format!("任务 {key}"),
                    "delivery": format!("交付 {key}"),
                    "dependsOn": deps,
                    "paths": [],
                    "reusePaths": [],
                    "reuseAttempt": null,
                    "workspace": ws,
                })
                .to_string();
                db.execute(
                    "INSERT INTO tasks(id, requirement, source, plan_key, definition, ordinal, state, enabled)
                     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 1)",
                    rusqlite::params![
                        format!("{sid}-{key}"),
                        sid,
                        src,
                        key,
                        def,
                        ordinal as i64,
                        state,
                    ],
                )?;
            }
            Ok(())
        })?;
        Ok(base)
    }

    fn parse_task_spec(inv: &Invocation) -> Result<Value> {
        let last = inv.prompt.lines().last().context("missing task spec line")?;
        Ok(serde_json::from_str(last)?)
    }

    #[test]
    fn worker_mcp_token_sleep_slot_release_resume_and_auto_handoff() -> Result<()> {
        let a_runs = Arc::new(AtomicUsize::new(0));
        let a_first_dir = Arc::new(Mutex::new(Option::<std::path::PathBuf>::None));
        let a_first_ep = Arc::new(Mutex::new(Option::<BoardMcpEndpoint>::None));
        let a_resumed = Arc::new(AtomicBool::new(false));
        let a_saw_draft_on_resume = Arc::new(AtomicBool::new(false));

        let mock = {
            let a_runs = Arc::clone(&a_runs);
            let a_first_dir = Arc::clone(&a_first_dir);
            let a_first_ep = Arc::clone(&a_first_ep);
            let a_resumed = Arc::clone(&a_resumed);
            let a_saw_draft_on_resume = Arc::clone(&a_saw_draft_on_resume);
            Box::new(
                move |_: &RoleConfig,
                      inv: &Invocation,
                      session: AgentSession<'_>,
                      board_mcp: Option<&BoardMcpEndpoint>,
                      _control: Option<TaskControl>,
                      _cancel: &Cancellation,
                      emit: &mut dyn FnMut(Value)|
                      -> Result<String> {
                    let ep = board_mcp.context("worker must receive BoardMcpEndpoint")?;
                    let spec = parse_task_spec(inv)?;
                    let key = field(&spec, "key")?;
                    match key {
                        "worker-a" => {
                            let run = a_runs.fetch_add(1, Ordering::SeqCst);
                            if run == 0 {
                                emit(json!({"kind": "thread", "thread": "th-worker-a"}));
                                *a_first_dir.lock().unwrap() = Some(inv.dir.to_path_buf());
                                *a_first_ep.lock().unwrap() = Some(ep.clone());
                                fs::write(inv.dir.join("draft_a.txt"), "draft-before-sleep\n")?;
                                let (st_read, _) = mcp_tool_call(ep, "board_read", json!({}))?;
                                anyhow::ensure!(st_read == 200);
                                let (st_sleep, resp_sleep) = mcp_tool_call(
                                    ep,
                                    "board_sleep",
                                    json!({
                                        "reason": "等待 worker-b 产出的 schema",
                                        "waitFor": ["worker-b"],
                                    }),
                                )?;
                                anyhow::ensure!(st_sleep == 200);
                                anyhow::ensure!(
                                    resp_sleep["result"]["structuredContent"]["status"]
                                        == "sleeping"
                                );
                                Ok("等待 worker-b 完成中".into())
                            } else {
                                if let AgentSession::Resume { thread, .. } = session
                                    && thread == "th-worker-a"
                                {
                                    a_resumed.store(true, Ordering::SeqCst);
                                }
                                anyhow::ensure!(
                                    a_first_dir.lock().unwrap().as_deref() == Some(inv.dir),
                                    "resumed worker must keep original worktree"
                                );
                                if inv.dir.join("draft_a.txt").is_file() {
                                    a_saw_draft_on_resume.store(true, Ordering::SeqCst);
                                }
                                // Old token from attempt 1 must already be revoked.
                                let old_ep = a_first_ep.lock().unwrap().clone().unwrap();
                                let (old_status, _) =
                                    mcp_tool_call(&old_ep, "board_read", json!({}))?;
                                anyhow::ensure!(old_status == 401, "attempt 1 token must be revoked");

                                fs::write(inv.dir.join("impl_a.txt"), "impl-after-wake\n")?;
                                let (st_post, post_resp) = mcp_tool_call(
                                    ep,
                                    "board_post",
                                    json!({
                                        "kind": "handoff",
                                        "body": "worker-a 手动交接：已完成实现"
                                    }),
                                )?;
                                anyhow::ensure!(st_post == 200);
                                anyhow::ensure!(post_resp["result"]["isError"] == false);
                                Ok("完成 worker-a\n---COMMIT---\n补充 worker-a 实现文件".into())
                            }
                        }
                        "worker-b" => {
                            emit(json!({"kind": "thread", "thread": "th-worker-b"}));
                            fs::write(inv.dir.join("schema.txt"), "schema-v1\n")?;
                            // Do NOT manually post handoff: worker.rs must auto-write one on completion.
                            Ok("已生成 schema v1\n---COMMIT---\n新增 schema 定义文件".into())
                        }
                        other => bail!("unexpected task {other}"),
                    }
                },
            )
        };

        let (_tmp, root, st) = setup_session_repo(mock)?;
        // Concurrency 1 proves worker-a releases ActiveWorkerSlot on sleep so worker-b can run.
        st.set_max_global_workers(1);
        seed_running_session(
            &st,
            &root,
            "s_sleep",
            &[
                ("worker-a", "worktree", &[], "waiting"),
                ("worker-b", "worktree", &[], "waiting"),
            ],
        )?;

        repo::request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_sleep", "action": "resume"}),
        )?;
        assert!(st.drain_timeout("s_sleep", Duration::from_secs(30)));
        assert_eq!(a_runs.load(Ordering::SeqCst), 2);
        assert!(a_resumed.load(Ordering::SeqCst), "expected in-place Resume");
        assert!(
            a_saw_draft_on_resume.load(Ordering::SeqCst),
            "expected uncommitted worktree file preserved across sleep"
        );
        assert_eq!(st.active_worker_slots(), 0);

        st.read(|db| {
            let sess = one(db, "SELECT state, candidate, error FROM sessions WHERE id='s_sleep'", [])?;
            assert_eq!(sess["state"], "artifact_ready", "{}", sess["error"]);
            let cand = field(&sess, "candidate")?;
            for file in ["draft_a.txt", "impl_a.txt", "schema.txt"] {
                git(Path::new(&root), &["cat-file", "-e", &format!("{cand}:{file}")])?;
            }
            let posts = board::list_all_posts(db, "s_sleep")?;
            let handoffs_a: Vec<_> = posts
                .iter()
                .filter(|p| p.author_key == "worker-a" && p.kind == BoardPostKind::Handoff)
                .collect();
            let handoffs_b: Vec<_> = posts
                .iter()
                .filter(|p| p.author_key == "worker-b" && p.kind == BoardPostKind::Handoff)
                .collect();
            assert_eq!(handoffs_a.len(), 1, "manual handoff should not be duplicated");
            assert!(handoffs_a[0].body.contains("worker-a 手动交接"));
            assert_eq!(handoffs_b.len(), 1, "auto-handoff should be written for worker-b");
            assert!(handoffs_b[0].body.contains("已生成 schema v1"));
            Ok(())
        })
    }

    #[test]
    fn sleep_commit_rechecks_watermark_to_prevent_lost_wakeups() -> Result<()> {
        let runs = Arc::new(AtomicUsize::new(0));
        let saw_contract = Arc::new(AtomicBool::new(false));
        let state_slot: Arc<std::sync::OnceLock<std::sync::Weak<State>>> = Arc::default();

        let mock = {
            let runs = Arc::clone(&runs);
            let saw_contract = Arc::clone(&saw_contract);
            let state_slot = Arc::clone(&state_slot);
            Box::new(
                move |_: &RoleConfig,
                      inv: &Invocation,
                      session: AgentSession<'_>,
                      board_mcp: Option<&BoardMcpEndpoint>,
                      _control: Option<TaskControl>,
                      _cancel: &Cancellation,
                      emit: &mut dyn FnMut(Value)|
                      -> Result<String> {
                    let ep = board_mcp.context("missing board MCP")?;
                    let attempt_idx = runs.fetch_add(1, Ordering::SeqCst);
                    if attempt_idx == 0 {
                        emit(json!({"kind": "thread", "thread": "th-wm"}));
                        let (status, resp) = mcp_tool_call(
                            ep,
                            "board_sleep",
                            json!({
                                "afterPostId": 0,
                                "reason": "等待契约更新",
                                "waitFor": ["coordinator"],
                            }),
                        )?;
                        anyhow::ensure!(status == 200);
                        anyhow::ensure!(
                            resp["result"]["structuredContent"]["status"] == "sleeping"
                        );
                        // Inject a contract post directly into DB right before turn ends,
                        // simulating a post arriving in the race window before sleeping commits.
                        let st = state_slot.get().and_then(|w| w.upgrade()).unwrap();
                        st.write_silent(|db| {
                            board::create_post(
                                db,
                                &BoardPostInput {
                                    requirement: "s_wm".into(),
                                    rev: None,
                                    author_kind: BoardAuthorKind::Coordinator,
                                    author_task_id: None,
                                    author_key: String::new(),
                                    author_attempt: None,
                                    kind: BoardPostKind::Contract,
                                    body: "竞态窗口新增契约 v2".into(),
                                    mentions: vec![],
                                    reply_to: None,
                                    supersedes: None,
                                    pinned: true,
                                },
                                &BoardCircuitLimits::default(),
                            )?;
                            Ok(())
                        })?;
                        Ok("准备休眠".into())
                    } else {
                        anyhow::ensure!(matches!(session, AgentSession::Resume { .. }));
                        if inv.prompt.contains("竞态窗口新增契约 v2") {
                            saw_contract.store(true, Ordering::SeqCst);
                        }
                        Ok("已读取新契约并完成".into())
                    }
                },
            )
        };

        let (_tmp, root, st) = setup_session_repo(mock)?;
        let _ = state_slot.set(Arc::downgrade(&st));
        seed_running_session(&st, &root, "s_wm", &[("sleeper", "readonly", &[], "waiting")])?;

        repo::request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_wm", "action": "resume"}),
        )?;
        assert!(st.drain_timeout("s_wm", Duration::from_secs(30)));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert!(
            saw_contract.load(Ordering::SeqCst),
            "aborted sleep must resume and inject the missed contract post"
        );
        st.read(|db| {
            let sess = one(db, "SELECT state FROM sessions WHERE id='s_wm'", [])?;
            assert_eq!(sess["state"], "completed");
            let cur = board::cursor(db, "s_wm", "s_wm-sleeper")?;
            assert!(cur.is_none_or(|c| !c.is_sleeping()));
            Ok(())
        })
    }

    #[test]
    fn pre_candidate_artifact_ready_rework_and_downstream_invalidation() -> Result<()> {
        let counts: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
        let api_resumed = Arc::new(AtomicBool::new(false));
        let state_slot: Arc<std::sync::OnceLock<std::sync::Weak<State>>> = Arc::default();

        let mock = {
            let counts = Arc::clone(&counts);
            let api_resumed = Arc::clone(&api_resumed);
            let state_slot = Arc::clone(&state_slot);
            Box::new(
                move |_: &RoleConfig,
                      inv: &Invocation,
                      session: AgentSession<'_>,
                      board_mcp: Option<&BoardMcpEndpoint>,
                      _control: Option<TaskControl>,
                      cancel: &Cancellation,
                      emit: &mut dyn FnMut(Value)|
                      -> Result<String> {
                    let ep = board_mcp.context("missing board MCP")?;
                    let spec = parse_task_spec(inv)?;
                    let key = field(&spec, "key")?.to_owned();
                    let run_idx = {
                        let mut map = counts.lock().unwrap();
                        let entry = map.entry(key.clone()).or_insert(0);
                        let current = *entry;
                        *entry += 1;
                        current
                    };
                    match key.as_str() {
                        "api" => {
                            if run_idx == 0 {
                                emit(json!({"kind": "thread", "thread": "th-api"}));
                                fs::write(inv.dir.join("api.txt"), "v1\n")?;
                                Ok("api v1 完成\n---COMMIT---\n实现 api v1".into())
                            } else {
                                if matches!(session, AgentSession::Resume { thread: "th-api", .. })
                                {
                                    api_resumed.store(true, Ordering::SeqCst);
                                }
                                anyhow::ensure!(
                                    inv.prompt.contains("请将 api 升级到 v2"),
                                    "rework prompt must include triggering mention"
                                );
                                fs::write(inv.dir.join("api.txt"), "v2\n")?;
                                Ok("api v2 返工完成\n---COMMIT---\n升级 api 至 v2".into())
                            }
                        }
                        "client" => {
                            let api_val = fs::read_to_string(inv.dir.join("api.txt"))?;
                            fs::write(
                                inv.dir.join("client.txt"),
                                format!("client-uses-{}", api_val.trim()),
                            )?;
                            Ok(format!(
                                "client 适配 {}\n---COMMIT---\n适配 api {}",
                                api_val.trim(),
                                api_val.trim()
                            ))
                        }
                        "qa" => {
                            let deadline = Instant::now() + Duration::from_secs(15);
                            loop {
                                anyhow::ensure!(!cancel.is_cancelled(), "cancelled");
                                anyhow::ensure!(Instant::now() < deadline, "timeout waiting client");
                                if let Some(st) = state_slot.get().and_then(|w| w.upgrade()) {
                                    let ready = st.read(|db| {
                                        Ok(one(
                                            db,
                                            "SELECT state FROM tasks WHERE id='s_rework-client'",
                                            [],
                                        )?["state"]
                                            == "artifact_ready")
                                    })?;
                                    if ready {
                                        break;
                                    }
                                }
                                thread::sleep(Duration::from_millis(10));
                            }
                            let (status, resp) = mcp_tool_call(
                                ep,
                                "board_post",
                                json!({
                                    "kind": "request",
                                    "body": "请将 api 升级到 v2",
                                    "mentions": ["@api"]
                                }),
                            )?;
                            anyhow::ensure!(status == 200);
                            anyhow::ensure!(resp["result"]["isError"] == false);
                            Ok("qa 已发出返工请求".into())
                        }
                        other => bail!("unexpected task {other}"),
                    }
                },
            )
        };

        let (_tmp, root, st) = setup_session_repo(mock)?;
        let _ = state_slot.set(Arc::downgrade(&st));
        seed_running_session(
            &st,
            &root,
            "s_rework",
            &[
                ("api", "worktree", &[], "waiting"),
                ("client", "worktree", &["api"], "waiting"),
                ("qa", "readonly", &[], "waiting"),
            ],
        )?;

        repo::request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_rework", "action": "resume"}),
        )?;
        assert!(st.drain_timeout("s_rework", Duration::from_secs(30)));
        assert!(api_resumed.load(Ordering::SeqCst), "api must resume in-place for rework");
        {
            let map = counts.lock().unwrap();
            assert_eq!(map.get("api").copied(), Some(2));
            assert_eq!(map.get("client").copied(), Some(2));
            assert_eq!(map.get("qa").copied(), Some(1));
        }

        st.read(|db| {
            let sess = one(
                db,
                "SELECT state, candidate, error FROM sessions WHERE id='s_rework'",
                [],
            )?;
            assert_eq!(sess["state"], "artifact_ready", "{}", sess["error"]);
            let cand = field(&sess, "candidate")?;
            assert_eq!(
                git(Path::new(&root), &["show", &format!("{cand}:api.txt")])?,
                "v2"
            );
            assert_eq!(
                git(Path::new(&root), &["show", &format!("{cand}:client.txt")])?,
                "client-uses-v2"
            );
            let cur = board::cursor(db, "s_rework", "s_rework-api")?.context("api cursor")?;
            assert_eq!(cur.rework_wake_count, 1);
            Ok(())
        })
    }

    #[test]
    fn live_mentions_and_at_all_append_to_running_without_waking_sleepers() -> Result<()> {
        let runner_ready = Arc::new(AtomicBool::new(false));
        let received_appends: Arc<Mutex<Vec<String>>> = Arc::default();
        let sleeper_runs = Arc::new(AtomicUsize::new(0));

        let mock = {
            let runner_ready = Arc::clone(&runner_ready);
            let received_appends = Arc::clone(&received_appends);
            let sleeper_runs = Arc::clone(&sleeper_runs);
            Box::new(
                move |_: &RoleConfig,
                      inv: &Invocation,
                      _session: AgentSession<'_>,
                      board_mcp: Option<&BoardMcpEndpoint>,
                      mut control: Option<TaskControl>,
                      _cancel: &Cancellation,
                      _emit: &mut dyn FnMut(Value)|
                      -> Result<String> {
                    let ep = board_mcp.context("missing board MCP")?;
                    let spec = parse_task_spec(inv)?;
                    match field(&spec, "key")? {
                        "sleeper" => {
                            let idx = sleeper_runs.fetch_add(1, Ordering::SeqCst);
                            if idx == 0 {
                                let (status, resp) = mcp_tool_call(
                                    ep,
                                    "board_sleep",
                                    json!({
                                        "reason": "等待 runner 完成后继续",
                                        "waitFor": ["runner"],
                                    }),
                                )?;
                                anyhow::ensure!(status == 200);
                                anyhow::ensure!(
                                    resp["result"]["structuredContent"]["status"] == "sleeping"
                                );
                                Ok("休眠中".into())
                            } else {
                                Ok("被 runner 交接唤醒并完成".into())
                            }
                        }
                        "runner" => {
                            runner_ready.store(true, Ordering::Release);
                            let rt = tokio::runtime::Handle::current();
                            let ctrl = control.as_mut().context("missing TaskControl")?;
                            // Defer the first broadcast. Its retry needs no new notification.
                            for index in 0..3 {
                                let instr = rt
                                    .block_on(tokio::time::timeout(
                                        Duration::from_secs(10),
                                        ctrl.recv(),
                                    ))?
                                    .context("expected live TaskInstruction::AppendBoard")?;
                                match instr {
                                    TaskInstruction::AppendBoard { prompt } => {
                                        if index == 0 {
                                            anyhow::ensure!(prompt.contains("全员注意接口规范"));
                                            ctrl.report(TaskControlEvent::Deferred);
                                            continue;
                                        }
                                        received_appends.lock().unwrap().push(prompt);
                                        ctrl.report(TaskControlEvent::Appended);
                                    }
                                    other => {
                                        bail!("unexpected board instruction: {other:?}");
                                    }
                                }
                            }
                            Ok("已处理全部实时提及".into())
                        }
                        other => bail!("unexpected task {other}"),
                    }
                },
            )
        };

        let (_tmp, root, st) = setup_session_repo(mock)?;
        seed_running_session(
            &st,
            &root,
            "s_live",
            &[
                ("sleeper", "readonly", &[], "waiting"),
                ("runner", "readonly", &[], "waiting"),
                ("done_peer", "readonly", &[], "artifact_ready"),
            ],
        )?;

        repo::request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_live", "action": "resume"}),
        )?;

        until(|| {
            if !runner_ready.load(Ordering::Acquire) {
                return Ok(false);
            }
            st.read(|db| {
                let s = one(db, "SELECT state FROM tasks WHERE id='s_live-sleeper'", [])?;
                Ok(s["state"] == "sleeping")
            })
        })?;

        // 1. @all broadcasts live to running worker ONLY; must NOT wake sleeper or done_peer.
        let p_all = board::publish_post(
            &st,
            &root,
            &BoardPostInput {
                requirement: "s_live".into(),
                rev: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "全员注意接口规范".into(),
                mentions: vec!["@all".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &st.board_limits(),
        )?;
        assert_eq!(p_all.mentions, vec!["all"]);
        until(|| Ok(!received_appends.lock().unwrap().is_empty()))?;
        st.read(|db| {
            assert_eq!(
                one(db, "SELECT state FROM tasks WHERE id='s_live-sleeper'", [])?["state"],
                "sleeping",
                "@all must NOT wake sleeping tasks"
            );
            assert_eq!(
                one(db, "SELECT state FROM tasks WHERE id='s_live-done_peer'", [])?["state"],
                "artifact_ready",
                "@all must NOT rework artifact_ready tasks"
            );
            Ok(())
        })?;

        // 2. Direct @runner mention pushes a second live Append.
        let p_direct = board::publish_post(
            &st,
            &root,
            &BoardPostInput {
                requirement: "s_live".into(),
                rev: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Question,
                body: "请补充边界校验".into(),
                mentions: vec!["@runner".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &st.board_limits(),
        )?;
        let direct_id = p_direct.id;
        assert!(st.drain_timeout("s_live", Duration::from_secs(30)));

        let appends = received_appends.lock().unwrap();
        assert_eq!(appends.len(), 2);
        assert!(appends[0].contains("全员注意接口规范"));
        assert!(appends[1].contains("请补充边界校验"));
        assert_eq!(sleeper_runs.load(Ordering::SeqCst), 2);
        st.read(|db| {
            assert_eq!(
                one(db, "SELECT state FROM sessions WHERE id='s_live'", [])?["state"],
                "completed"
            );
            let cur = board::cursor(db, "s_live", "s_live-runner")?.context("runner cursor")?;
            assert_eq!(cur.last_read_post_id, 0);
            let ctx = board::worker_board_context(db, "s_live", "s_live-runner")?;
            assert!(ctx.unread_mentions.is_empty());
            let read = board::read_posts(
                db,
                "s_live",
                &board::BoardReadQuery {
                    cursor_task_id: Some("s_live-runner".into()),
                    ..Default::default()
                },
            )?;
            assert!(read.posts.iter().any(|p| p.id == direct_id));
            Ok(())
        })
    }

    #[test]
    fn router_respects_depends_on_coalesces_wakes_routes_lead_user_and_escalates_breakers()
    -> Result<()> {
        let escalation_triggers: Arc<Mutex<Vec<String>>> = Arc::default();
        let mock = {
            let escalation_triggers = Arc::clone(&escalation_triggers);
            Box::new(
                move |_: &RoleConfig,
                      inv: &Invocation,
                      _session: AgentSession<'_>,
                      _board_mcp: Option<&BoardMcpEndpoint>,
                      _control: Option<TaskControl>,
                      _cancel: &Cancellation,
                      _emit: &mut dyn FnMut(Value)|
                      -> Result<String> {
                    if inv.schema.is_some() {
                        let ctx: Value = serde_json::from_str(
                            inv.prompt.lines().last().context("coord context")?,
                        )?;
                        let trigger = ctx["escalation"]["trigger"]
                            .as_str()
                            .unwrap_or("")
                            .to_owned();
                        escalation_triggers.lock().unwrap().push(trigger);
                        return Ok(json!({
                            "intent": "reply",
                            "title": "裁决",
                            "message": "已记录升级",
                            "question": null,
                            "targetTaskId": null,
                            "fullTest": false,
                            "reviewTests": false,
                            "cancelTasks": [],
                            "tasks": [],
                            "boardPosts": []
                        })
                        .to_string());
                    }
                    Ok("worker done".into())
                },
            )
        };

        let (_tmp, root, st) = setup_session_repo(mock)?;
        st.set_board_limits(BoardCircuitLimits {
            max_posts_per_task: 1,
            max_posts_per_session: 50,
            max_wakes_per_task: 1,
            max_rework_wakes_per_task: 1,
            max_ping_pong_rounds: 1,
            ..Default::default()
        });
        seed_running_session(
            &st,
            &root,
            "s_route",
            &[
                ("up", "readonly", &[], "running"),
                ("down", "readonly", &["up"], "sleeping"),
                ("peer", "readonly", &[], "sleeping"),
                ("author", "readonly", &[], "running"),
            ],
        )?;
        // Hold global slot so woken peer stays in 'waiting' while we test coalescing.
        st.set_max_global_workers(1);
        let _held_slot = st
            .try_acquire_worker_slot_or_enqueue(&root, "other")
            .expect("hold sole global slot");
        st.write_silent(|db| {
            for tid in ["s_route-down", "s_route-peer"] {
                board::record_sleep_intent(
                    db,
                    &board::BoardSleepInput {
                        requirement: "s_route".into(),
                        task_id: tid.into(),
                        after_post_id: Some(0),
                        reason: "等待消息".into(),
                        wait_for: vec!["author".into()],
                    },
                )?;
            }
            Ok(())
        })?;

        let mut events = st.events.subscribe();

        // 1. Mentioning @down while its dependency 'up' is not artifact_ready must NOT wake down.
        //    Mentioning @user must fire 'attention'. Mentioning @lead must trigger controlled escalation.
        let p1 = board::publish_post(
            &st,
            &root,
            &BoardPostInput {
                requirement: "s_route".into(),
                rev: None,
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("s_route-author".into()),
                author_key: "author".into(),
                author_attempt: None,
                kind: BoardPostKind::Question,
                body: "通知下游、协调员与用户".into(),
                mentions: vec!["@down".into(), "@lead".into(), "@user".into()],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &st.board_limits(),
        )?;
        assert_eq!(p1.mentions, vec!["down", "lead", "user"]);
        assert!(st.drain_timeout("s_route", Duration::from_secs(15)));

        let mut saw_attention = false;
        while let Ok(topic) = events.try_recv() {
            if topic == "attention" {
                saw_attention = true;
            }
        }
        assert!(saw_attention, "@user must trigger attention notification");
        assert_eq!(
            *escalation_triggers.lock().unwrap(),
            vec!["mention".to_owned()]
        );
        st.read(|db| {
            assert_eq!(
                one(db, "SELECT state FROM tasks WHERE id='s_route-down'", [])?["state"],
                "sleeping",
                "router must respect dependsOn and not wake down before up is artifact_ready"
            );
            let cur = board::cursor(db, "s_route", "s_route-down")?.unwrap();
            assert_eq!(cur.wake_count, 0);
            Ok(())
        })?;

        // 2. Concurrent/duplicate mentions for @peer coalesce into a single wake_count increment.
        for body in ["第一次唤醒 peer", "第二次并发唤醒 peer"] {
            board::publish_post(
                &st,
                &root,
                &BoardPostInput {
                    requirement: "s_route".into(),
                    rev: None,
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Notice,
                    body: body.into(),
                    mentions: vec!["@peer".into()],
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &st.board_limits(),
            )?;
        }
        st.read(|db| {
            assert_eq!(
                one(db, "SELECT state FROM tasks WHERE id='s_route-peer'", [])?["state"],
                "waiting"
            );
            let cur = board::cursor(db, "s_route", "s_route-peer")?.unwrap();
            assert_eq!(cur.wake_count, 1, "concurrent wakes must coalesce");
            Ok(())
        })?;

        // 3. Hard circuit breaker (TaskPostLimit=1) auto-escalates after cooldown expires.
        st.write_silent(|db| {
            db.execute(
                "UPDATE timeline SET at = at - 60000
                 WHERE requirement = 's_route' AND json_extract(event, '$.kind') = 'board_escalation'",
                [],
            )?;
            Ok(())
        })?;
        let breaker_err = board::publish_post(
            &st,
            &root,
            &BoardPostInput {
                requirement: "s_route".into(),
                rev: None,
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("s_route-author".into()),
                author_key: "author".into(),
                author_attempt: None,
                kind: BoardPostKind::Status,
                body: "第二条发帖触发熔断".into(),
                mentions: vec![],
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &st.board_limits(),
        );
        assert!(breaker_err.is_err());
        assert!(st.drain_timeout("s_route", Duration::from_secs(15)));
        assert_eq!(
            *escalation_triggers.lock().unwrap(),
            vec!["mention".to_owned(), "circuit_breaker".to_owned()]
        );
        st.read(|db| {
            let breaker_events: i64 = db.query_row(
                "SELECT count(*) FROM timeline
                 WHERE requirement = 's_route' AND json_extract(event, '$.kind') = 'board_breaker'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(breaker_events, 1);
            Ok(())
        })
    }

    #[test]
    fn human_board_routes_reject_board_post_and_pin_while_preserving_wake_task() -> Result<()> {
        let saw_note = Arc::new(AtomicBool::new(false));
        let mock = {
            let saw_note = Arc::clone(&saw_note);
            Box::new(
                move |_: &RoleConfig,
                      inv: &Invocation,
                      _session: AgentSession<'_>,
                      _board_mcp: Option<&BoardMcpEndpoint>,
                      _control: Option<TaskControl>,
                      _cancel: &Cancellation,
                      _emit: &mut dyn FnMut(Value)|
                      -> Result<String> {
                    if inv.prompt.contains("人工已补充说明，直接继续") {
                        saw_note.store(true, Ordering::SeqCst);
                    }
                    Ok("人工唤醒后完成".into())
                },
            )
        };

        let (_tmp, root, st) = setup_session_repo(mock)?;
        seed_running_session(&st, &root, "s_ui", &[("worker-1", "readonly", &[], "sleeping")])?;
        let seeded_post = st.write_silent(|db| {
            board::record_sleep_intent(
                db,
                &board::BoardSleepInput {
                    requirement: "s_ui".into(),
                    task_id: "s_ui-worker-1".into(),
                    after_post_id: Some(0),
                    reason: "等待人工确认".into(),
                    wait_for: vec!["user".into()],
                },
            )?;
            let post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s_ui".into(),
                    rev: None,
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Decision,
                    body: "统一采用 v6 协议".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &st.board_limits(),
            )?;
            // Simulate a Watchdog L3 paused session.
            db.execute("UPDATE sessions SET state='paused', error='已暂停' WHERE id='s_ui'", [])?;
            Ok(post)
        })?;

        // 1. action='board-post' is rejected on the human coordinator route.
        let post_err = repo::request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_ui",
                "action": "board-post",
                "kind": "decision",
                "body": "用户直接发帖应被拒绝",
                "mentions": [],
                "pinned": false
            }),
        )
        .unwrap_err();
        assert_eq!(post_err.to_string(), "未知仓库操作 board-post");

        // 2. action='board-pin' is rejected on the human coordinator route.
        let pin_err = repo::request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_ui",
                "action": "board-pin",
                "postId": seeded_post.id,
                "pinned": true
            }),
        )
        .unwrap_err();
        assert_eq!(pin_err.to_string(), "未知仓库操作 board-pin");
        st.read(|db| {
            let posts = board::list_all_posts(db, "s_ui")?;
            assert_eq!(posts.len(), 1);
            assert!(!posts[0].pinned);
            Ok(())
        })?;

        // 3. action='wake-task' with optional note wakes sleeping task from paused session.
        let woken = repo::request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_ui",
                "action": "wake-task",
                "task": "s_ui-worker-1",
                "note": "人工已补充说明，直接继续"
            }),
        )?;
        assert_eq!(woken["task"], "s_ui-worker-1");
        assert_eq!(woken["post"]["authorKind"], "user");
        assert_eq!(woken["post"]["mentions"], json!(["worker-1"]));
        assert!(st.drain_timeout("s_ui", Duration::from_secs(15)));
        assert!(saw_note.load(Ordering::SeqCst));

        st.read(|db| {
            assert_eq!(
                one(db, "SELECT state FROM sessions WHERE id='s_ui'", [])?["state"],
                "completed"
            );
            assert_eq!(
                one(db, "SELECT state FROM tasks WHERE id='s_ui-worker-1'", [])?["state"],
                "artifact_ready"
            );
            Ok(())
        })
    }

    #[test]
    fn watchdog_zero_latency_cycle_escalates_l1_l2_l3_and_recovers_on_manual_wake() -> Result<()> {
        let clock = Arc::new(ManualClock::new(100_000));
        let lead_calls = Arc::new(AtomicUsize::new(0));
        let worker_runs: Arc<Mutex<HashMap<String, usize>>> = Arc::default();

        let mock = {
            let lead_calls = Arc::clone(&lead_calls);
            let worker_runs = Arc::clone(&worker_runs);
            Box::new(
                move |_: &RoleConfig,
                      inv: &Invocation,
                      _session: AgentSession<'_>,
                      board_mcp: Option<&BoardMcpEndpoint>,
                      _control: Option<TaskControl>,
                      _cancel: &Cancellation,
                      _emit: &mut dyn FnMut(Value)|
                      -> Result<String> {
                    if inv.schema.is_some() {
                        lead_calls.fetch_add(1, Ordering::SeqCst);
                        // L2 coordinator replies without breaking the deadlock, forcing L3 pause.
                        return Ok(json!({
                            "intent": "reply",
                            "title": "死锁裁决",
                            "message": "记录观察，暂不修改任务",
                            "question": null,
                            "targetTaskId": null,
                            "fullTest": false,
                            "reviewTests": false,
                            "cancelTasks": [],
                            "tasks": [],
                            "boardPosts": []
                        })
                        .to_string());
                    }
                    let ep = board_mcp.context("missing board MCP")?;
                    let spec = parse_task_spec(inv)?;
                    let key = field(&spec, "key")?.to_owned();
                    let run_idx = {
                        let mut map = worker_runs.lock().unwrap();
                        let entry = map.entry(key.clone()).or_insert(0);
                        let cur = *entry;
                        *entry += 1;
                        cur
                    };
                    // If human intervened after L3 pause (or alpha already finished), complete cleanly.
                    if inv.prompt.contains("打破死锁，直接完成")
                        || inv.prompt.contains("alpha 已打破死锁")
                    {
                        if key == "alpha" {
                            let (status, _) = mcp_tool_call(
                                ep,
                                "board_post",
                                json!({
                                    "kind": "handoff",
                                    "body": "alpha 已打破死锁",
                                    "mentions": ["@beta"]
                                }),
                            )?;
                            anyhow::ensure!(status == 200);
                        }
                        return Ok(format!("{key} 完成"));
                    }
                    // On first two turns (initial + L1 nudge), mutually sleep in a cycle alpha <-> beta.
                    anyhow::ensure!(run_idx < 2, "{key} ran unexpectedly without breaking cycle");
                    let (_, read_resp) = mcp_tool_call(ep, "board_read", json!({}))?;
                    let latest = read_resp["result"]["structuredContent"]["latestPostId"]
                        .as_i64()
                        .unwrap_or(0);
                    let peer = if key == "alpha" { "beta" } else { "alpha" };
                    let (status, sleep_resp) = mcp_tool_call(
                        ep,
                        "board_sleep",
                        json!({
                            "afterPostId": latest,
                            "reason": format!("等待 {peer}"),
                            "waitFor": [peer]
                        }),
                    )?;
                    anyhow::ensure!(status == 200);
                    anyhow::ensure!(
                        sleep_resp["result"]["structuredContent"]["status"] == "sleeping"
                    );
                    Ok(format!("{key} 进入休眠"))
                },
            )
        };

        let (_tmp, root, st) = setup_session_repo(mock)?;
        st.watchdog.set_clock(clock);
        st.watchdog.set_config(WatchdogConfig {
            scan_interval: Duration::ZERO,
            sleep_timeout_ms: 60_000,
            blocker_timeout_ms: 60_000,
            escalation_step_ms: 10_000,
            ..WatchdogConfig::default()
        });
        seed_running_session(
            &st,
            &root,
            "s_wd",
            &[
                ("alpha", "readonly", &[], "waiting"),
                ("beta", "readonly", &[], "waiting"),
            ],
        )?;

        let mut events = st.events.subscribe();
        repo::request(
            &st,
            "/coordinator",
            &json!({"root": root, "requirement": "s_wd", "action": "resume"}),
        )?;
        assert!(st.drain_timeout("s_wd", Duration::from_secs(30)));

        // Zero-latency progression: initial cycle -> L1 (nudge+wake) -> re-cycle -> L2 (@lead) -> L3 (paused+attention).
        assert_eq!(lead_calls.load(Ordering::SeqCst), 1);
        let mut saw_attention = false;
        while let Ok(topic) = events.try_recv() {
            if topic == "attention" {
                saw_attention = true;
            }
        }
        assert!(saw_attention, "Watchdog L3 must emit attention notification");

        st.read(|db| {
            let sess = one(db, "SELECT state, error FROM sessions WHERE id='s_wd'", [])?;
            assert_eq!(sess["state"], "paused");
            assert!(
                sess["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("Watchdog L3") && e.contains("互等环路"))
            );
            let levels: Vec<String> = db
                .prepare(
                    "SELECT json_extract(event, '$.level') FROM timeline
                     WHERE requirement = 's_wd' AND json_extract(event, '$.kind') = 'watchdog'
                     ORDER BY id ASC",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(levels, vec!["L1", "L2", "L3"]);
            let tasks = rows(
                db,
                "SELECT plan_key, state FROM tasks WHERE requirement='s_wd' ORDER BY plan_key",
                [],
            )?;
            assert_eq!(
                tasks,
                vec![
                    json!({"plan_key": "alpha", "state": "sleeping"}),
                    json!({"plan_key": "beta", "state": "sleeping"}),
                ]
            );
            Ok(())
        })?;

        // Human manually wakes alpha with a note -> breaks deadlock -> beta wakes -> session completes.
        repo::request(
            &st,
            "/coordinator",
            &json!({
                "root": root,
                "requirement": "s_wd",
                "action": "wake-task",
                "task": "alpha",
                "note": "打破死锁，直接完成"
            }),
        )?;
        assert!(st.drain_timeout("s_wd", Duration::from_secs(30)));
        st.read(|db| {
            assert_eq!(
                one(db, "SELECT state FROM sessions WHERE id='s_wd'", [])?["state"],
                "completed"
            );
            Ok(())
        })
    }
}
