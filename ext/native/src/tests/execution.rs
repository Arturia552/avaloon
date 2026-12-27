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

mod board_lifecycle_tests {
    use super::*;
    use crate::{
        board_mcp::BoardMcpEndpoint,
        process::{AgentSession, TaskControl},
        repo::{
            board::{self, BoardPostKind},
            watchdog::WatchdogConfig,
        },
        state::one,
    };
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpStream},
        sync::atomic::AtomicUsize,
    };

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
}
