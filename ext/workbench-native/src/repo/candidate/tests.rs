use super::*;

#[test]
fn apply_test_review_line_anchor_deletion_mismatch_rejection_and_crlf_preservation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let repo_dir = tmp.path().join("repo");
    fs::create_dir(&repo_dir)?;
    git(&repo_dir, &["init", "-b", "main"])?;
    git(&repo_dir, &["config", "core.autocrlf", "false"])?;
    git(&repo_dir, &["config", "user.name", "Test"])?;
    git(&repo_dir, &["config", "user.email", "test@example.com"])?;

    let lf_content = concat!(
        "fn helper() {}\n",
        "#[test]\n",
        "fn obsolete_one() {\n",
        "    assert_eq!(\"中文旧用例\", \"中文旧用例\");\n",
        "}\n",
        "#[test]\n",
        "fn keep_middle() {\n",
        "    assert!(true);\n",
        "}\n",
        "#[test]\n",
        "fn obsolete_two() {}\n",
    );
    let crlf_content = concat!(
        "fn crlf_helper() {}\r\n",
        "#[test]\r\n",
        "fn crlf_obsolete() {\r\n",
        "    let msg = \"保留换行\";\r\n",
        "    assert!(!msg.is_empty());\r\n",
        "}\r\n",
        "#[test]\r\n",
        "fn crlf_keep() {\r\n",
        "    assert_eq!(1 + 1, 2);\r\n",
        "}\r\n",
    );
    fs::write(repo_dir.join("tests_lf.rs"), lf_content.as_bytes())?;
    fs::write(repo_dir.join("tests_crlf.rs"), crlf_content.as_bytes())?;
    git(&repo_dir, &["add", "."])?;
    git(&repo_dir, &["commit", "-m", "seed tests"])?;
    let head = git(&repo_dir, &["rev-parse", "HEAD"])?;
    let cancel = Cancellation::default();

    // Empty removal returns the original HEAD without committing.
    let unchanged = apply_test_review(
        &repo_dir,
        head.clone(),
        TestReview { remove: vec![] },
        &cancel,
    )?;
    assert_eq!(unchanged, head);

    // Reject anchor mismatch without touching files or HEAD.
    let mismatch = apply_test_review(
        &repo_dir,
        head.clone(),
        TestReview {
            remove: vec![TestCaseRange {
                path: "tests_lf.rs".into(),
                start_line: 2,
                end_line: 5,
                first_line: "#[test]".into(),
                last_line: "wrong_closing_line".into(),
            }],
        },
        &cancel,
    );
    assert!(mismatch.unwrap_err().to_string().contains("锚点不匹配"));
    assert_eq!(git(&repo_dir, &["rev-parse", "HEAD"])?, head);
    assert!(git(&repo_dir, &["status", "--porcelain", "-z"])?.is_empty());

    // Reject empty anchor.
    let empty_anchor = apply_test_review(
        &repo_dir,
        head.clone(),
        TestReview {
            remove: vec![TestCaseRange {
                path: "tests_lf.rs".into(),
                start_line: 2,
                end_line: 5,
                first_line: "   ".into(),
                last_line: "}".into(),
            }],
        },
        &cancel,
    );
    assert!(
        empty_anchor
            .unwrap_err()
            .to_string()
            .contains("锚点不能为空")
    );

    // Reject invalid line bounds (0-based, reversed, out-of-range).
    for (start_line, end_line) in [(0, 2), (5, 2), (2, 99)] {
        let bad_bounds = apply_test_review(
            &repo_dir,
            head.clone(),
            TestReview {
                remove: vec![TestCaseRange {
                    path: "tests_lf.rs".into(),
                    start_line,
                    end_line,
                    first_line: "#[test]".into(),
                    last_line: "}".into(),
                }],
            },
            &cancel,
        );
        assert!(bad_bounds.unwrap_err().to_string().contains("行号范围无效"));
    }

    // Reject overlapping closed intervals (boundary line 5 included in both).
    let overlap = apply_test_review(
        &repo_dir,
        head.clone(),
        TestReview {
            remove: vec![
                TestCaseRange {
                    path: "tests_lf.rs".into(),
                    start_line: 2,
                    end_line: 5,
                    first_line: "#[test]".into(),
                    last_line: "}".into(),
                },
                TestCaseRange {
                    path: "tests_lf.rs".into(),
                    start_line: 5,
                    end_line: 9,
                    first_line: "}".into(),
                    last_line: "}".into(),
                },
            ],
        },
        &cancel,
    );
    assert!(overlap.unwrap_err().to_string().contains("行号范围重叠"));

    // Valid multi-file removal with unsorted ranges, trimmed anchors, UTF-8 text, and CRLF preservation.
    let updated_head = apply_test_review(
        &repo_dir,
        head.clone(),
        TestReview {
            remove: vec![
                TestCaseRange {
                    path: "tests_lf.rs".into(),
                    start_line: 10,
                    end_line: 11,
                    first_line: "  #[test]  ".into(),
                    last_line: "fn obsolete_two() {}".into(),
                },
                TestCaseRange {
                    path: "tests_lf.rs".into(),
                    start_line: 2,
                    end_line: 5,
                    first_line: "#[test]".into(),
                    last_line: "  }  ".into(),
                },
                TestCaseRange {
                    path: "tests_crlf.rs".into(),
                    start_line: 2,
                    end_line: 6,
                    first_line: "#[test]".into(),
                    last_line: "}".into(),
                },
            ],
        },
        &cancel,
    )?;
    assert_ne!(updated_head, head);
    assert_eq!(
        git(&repo_dir, &["show", "-s", "--format=%B", &updated_head])?,
        commit::TEST_SELECTION
    );
    assert!(git(&repo_dir, &["status", "--porcelain", "-z"])?.is_empty());

    let new_lf = fs::read_to_string(repo_dir.join("tests_lf.rs"))?;
    assert_eq!(
        new_lf,
        concat!(
            "fn helper() {}\n",
            "#[test]\n",
            "fn keep_middle() {\n",
            "    assert!(true);\n",
            "}\n",
        )
    );
    let new_crlf = fs::read_to_string(repo_dir.join("tests_crlf.rs"))?;
    assert_eq!(
        new_crlf,
        concat!(
            "fn crlf_helper() {}\r\n",
            "#[test]\r\n",
            "fn crlf_keep() {\r\n",
            "    assert_eq!(1 + 1, 2);\r\n",
            "}\r\n",
        )
    );
    Ok(())
}

#[test]
fn merge_requires_a_direct_request_for_the_same_candidate() -> Result<()> {
    let ready = json!({
        "state":"artifact_ready", "candidate":"abc", "rev":3, "branch":"main", "base":"base"
    });
    for input in [
        "合并当前候选",
        "  请把当前候选合并到目标分支。 ",
        "确认合并现有候选到 main！",
        "将这个候选版本合并至主分支",
        "直接合并当前候选吧",
        "Please MERGE the current candidate into main.",
        "merge this candidate",
    ] {
        validate_merge_request(input, &ready, &ready).with_context(|| input)?;
    }
    for input in [
        "直接合并！",
        "不要合并当前候选",
        "合并当前候选，先等等",
        "可以合并当前候选吗",
        "合并当前候选？",
        "如果通过就合并当前候选",
        "合并当前候选前需要做什么",
        "讨论一下如何合并当前候选",
        "合并当前候选方案",
        "按照推荐来，直接合并",
        "合并当前候选到 dev",
        "\"合并当前候选\"",
        "> 合并当前候选",
        "`merge the current candidate`",
        "never merge the current candidate",
        "Merge this candidate?",
        "merge this candidate if all checks pass",
        "Let's discuss how to merge this candidate",
        "git merge main",
    ] {
        assert!(
            validate_merge_request(input, &ready, &ready).is_err(),
            "{input}"
        );
    }
    for (key, value) in [
        ("state", json!("building")),
        ("plan", json!("{}")),
        ("candidate", json!("new")),
        ("rev", json!(4)),
        ("base", json!("other")),
        ("branch", json!("dev")),
    ] {
        let mut current = ready.clone();
        current[key] = value;
        assert!(
            validate_merge_request("合并当前候选", &ready, &current).is_err(),
            "{key}"
        );
    }
    Ok(())
}

#[test]
fn dispatch_verification_repair_writes_board_repair_post_without_static_handoff() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    st.write_silent(|db| {
        db.execute("INSERT INTO projects VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES('s_rep','/repo','验证返修','building',1,'main','base-sha','cand-sha')",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state)
             VALUES('t_orig','s_rep','impl',?1,0,'artifact_ready')",
            [json!({
                "key": "impl",
                "title": "主实现",
                "delivery": "实现逻辑",
                "dependsOn": [],
                "paths": ["src/lib.rs"],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "worktree"
            })
            .to_string()],
        )?;
        let failure = json!({
            "rev": 1,
            "candidate": "cand-sha",
            "scope": "build:1",
            "command": "cargo test --lib",
            "complete": true,
            "full": false,
            "firstFailedCase": "repo::tests::check_board",
            "error": "assertion failed"
        });
        let repair_post = dispatch_verification_repair(
            db,
            "s_rep",
            &failure,
            "修复 check_board 断言失败".into(),
        )?;
        assert_eq!(repair_post.rev, 2);
        assert_eq!(repair_post.author_kind, board::BoardAuthorKind::System);
        assert_eq!(repair_post.kind, board::BoardPostKind::Request);
        assert!(repair_post.body.contains("修复 check_board 断言失败"));
        assert!(repair_post.body.contains("cargo test --lib"));
        assert!(repair_post.body.contains("repo::tests::check_board"));
        assert_eq!(repair_post.mentions.len(), 1);

        let repair_key = &repair_post.mentions[0];
        let repair_task = one(
            db,
            "SELECT id, definition FROM tasks WHERE requirement='s_rep' AND plan_key=?1 AND enabled=1",
            [repair_key],
        )?;
        let raw_def = field(&repair_task, "definition")?;
        let def_val: Value = serde_json::from_str(raw_def)?;
        assert!(def_val.get("handoff").is_none(), "repair task must not contain handoff");
        let parsed: TaskSpec = serde_json::from_str(raw_def)?;
        assert_eq!(parsed.depends_on, vec!["impl"]);

        let worker_ctx =
            board::worker_board_context(db, "s_rep", field(&repair_task, "id")?)?;
        assert_eq!(
            worker_ctx
                .unread_mentions
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            vec![repair_post.id]
        );
        Ok(())
    })
}

fn sync_mcp_post(url: &str, token: &str, payload: &Value) -> Result<(u16, Value)> {
    use std::{
        io::{Read, Write},
        net::TcpStream,
    };

    let parsed_url = url::Url::parse(url)?;
    let host = parsed_url.host_str().context("missing host")?;
    let port = parsed_url.port().context("missing port")?;
    let body = serde_json::to_string(payload)?;
    let req = format!(
        "POST {} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        parsed_url.path(),
        body.len()
    );
    let mut stream = TcpStream::connect((host, port))?;
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8(raw)?;
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .context("missing HTTP header separator")?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .context("invalid HTTP status line")?;
    let json_body = if resp_body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(resp_body)?
    };
    Ok((status, json_body))
}

#[test]
fn assess_verification_failure_mounts_readonly_observer_mcp_for_recall_and_revokes_after()
-> Result<()> {
    use std::sync::Mutex;

    let tmp = tempfile::tempdir()?;
    let repo_dir = tmp.path().join("repo");
    fs::create_dir(&repo_dir)?;
    let root = repo_dir.to_string_lossy().into_owned();
    let mut st = State::open(&tmp.path().join("state"))?;

    let full_log = format!(
        "START_BUILD\n{}\nDEEP_CAUSE_SYMBOL_8821: null deref at src/engine.rs:88\n{}\nFINAL_TAIL: exit 101",
        "x".repeat(4_000),
        "y".repeat(4_000)
    );
    let full_chars = full_log.chars().count();
    let timeline_id = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES(?1)", [&root])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,lead_config)
             VALUES('s_assess',?1,'验证归因只读 MCP','building',1,'main','base',?2)",
            params![
                root,
                r#"{"provider":"antigravity","model":null,"effort":null}"#
            ],
        )?;
        crate::repo::log_with_output(
            db,
            "s_assess",
            None,
            Some("build:1"),
            &json!({
                "kind": "verification",
                "scope": "build:1",
                "candidate": "sha-assess",
                "rev": 1,
                "command": "cargo test --lib",
                "failedCommand": "cargo test --lib",
                "exitCode": 101,
                "status": "failed",
                "passed": false,
                "firstFailedCase": "engine::tests::deref",
                "keyTail": "FINAL_TAIL: exit 101",
                "fullLogChars": full_chars,
                "fullOutputChars": full_chars,
                "hasFullLog": true,
                "errorFingerprint": "fp-assess-1"
            }),
            Some(&full_log),
        )
    })?;

    let saved_endpoint: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    {
        let saved_endpoint = Arc::clone(&saved_endpoint);
        Arc::get_mut(&mut st)
            .expect("unique state")
            .agent
            .mock_session = Some(Box::new(
            move |_cfg, invocation, session, board_mcp, _control, _cancel, _emit| {
                assert!(matches!(session, process::AgentSession::Ephemeral));
                let ep = board_mcp.context("expected read-only observer board MCP endpoint")?;
                assert!(invocation.prompt.contains(&format!(
                    "context_read(source=\"timeline\", id=\"{timeline_id}\")"
                )));
                assert!(!invocation.prompt.contains("DEEP_CAUSE_SYMBOL_8821"));

                // 1. Observer can search full verification output via FTS5.
                let (search_status, search_res) = sync_mcp_post(
                    ep.url(),
                    ep.token(),
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {
                            "name": "context_search",
                            "arguments": {
                                "query": "DEEP_CAUSE_SYMBOL_8821",
                                "sources": ["verification"]
                            }
                        }
                    }),
                )?;
                assert_eq!(search_status, 200);
                assert_eq!(search_res["result"]["isError"], false, "{search_res}");
                let hits = search_res["result"]["structuredContent"]["hits"]
                    .as_array()
                    .context("missing hits")?;
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0]["id"], timeline_id.to_string());

                // 2. Observer can losslessly read full timeline output by timeline_id.
                let (read_status, read_res) = sync_mcp_post(
                    ep.url(),
                    ep.token(),
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": {
                            "name": "context_read",
                            "arguments": {
                                "source": "timeline",
                                "id": timeline_id.to_string(),
                                "offsetChars": 0,
                                "maxChars": 12000
                            }
                        }
                    }),
                )?;
                assert_eq!(read_status, 200);
                assert_eq!(read_res["result"]["isError"], false, "{read_res}");
                let content = read_res["result"]["structuredContent"]["content"]
                    .as_str()
                    .context("missing content")?;
                assert!(content.contains("DEEP_CAUSE_SYMBOL_8821"));

                // 3. Observer token is strictly read-only: board_post must fail.
                let (post_status, post_res) = sync_mcp_post(
                    ep.url(),
                    ep.token(),
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 3,
                        "method": "tools/call",
                        "params": {
                            "name": "board_post",
                            "arguments": {
                                "kind": "notice",
                                "body": "observer must not write"
                            }
                        }
                    }),
                )?;
                assert_eq!(post_status, 200);
                assert!(
                    post_res["error"].is_object() || post_res["result"]["isError"] == true,
                    "observer board_post should be denied: {post_res}"
                );

                *saved_endpoint.lock().expect("endpoint lock") =
                    Some((ep.url().to_owned(), ep.token().to_owned()));
                Ok(json!({
                    "action": "repair",
                    "reason": "修复 src/engine.rs:88 空指针解引用"
                })
                .to_string())
            },
        ));
    }

    let failure = json!({
        "kind": "verification",
        "timelineId": timeline_id,
        "scope": "build:1",
        "candidate": "sha-assess",
        "rev": 1,
        "command": "cargo test --lib",
        "failedCommand": "cargo test --lib",
        "exitCode": 101,
        "firstFailedCase": "engine::tests::deref",
        "keyTail": "FINAL_TAIL: exit 101",
        "fullLogChars": full_chars,
        "hasFullLog": true,
        "errorFingerprint": "fp-assess-1"
    });
    let cancel = Cancellation::default();
    let decision = assess_verification_failure(
        &st,
        &root,
        "s_assess",
        &repo_dir,
        &failure,
        &[],
        &cancel,
        |_| {},
    )?;
    assert!(matches!(decision.action, FailureAction::Repair));
    assert!(decision.reason.contains("src/engine.rs:88"));

    // Token guard must be revoked immediately after assess_verification_failure returns.
    let (url, token) = saved_endpoint
        .lock()
        .expect("endpoint lock")
        .clone()
        .context("missing saved endpoint")?;
    let (after_status, _) = sync_mcp_post(
        &url,
        &token,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {"query": "DEEP_CAUSE_SYMBOL_8821"}
            }
        }),
    )?;
    assert_eq!(after_status, 401);
    Ok(())
}

#[test]
fn dispatch_verification_repair_records_source_verification_id_and_slim_summary_without_raw_4k_error()
-> Result<()> {
    let tmp = tempfile::tempdir()?;
    let st = State::open(tmp.path())?;
    st.write_silent(|db| {
        db.execute("INSERT INTO projects VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id,root,goal,state,rev,branch,base,candidate)
             VALUES('s_slim','/repo','结构化返修测试','building',1,'main','base-sha','cand-sha')",
            [],
        )?;
        db.execute(
            "INSERT INTO tasks(id,requirement,plan_key,definition,ordinal,state)
             VALUES('t_base','s_slim','impl',?1,0,'artifact_ready')",
            [json!({
                "key": "impl",
                "title": "主实现",
                "delivery": "实现逻辑",
                "dependsOn": [],
                "paths": ["src/lib.rs"],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": "worktree"
            })
            .to_string()],
        )?;

        let diagnostics: Vec<Value> = (0..10)
            .map(|i| {
                json!({
                    "severity": "error",
                    "file": format!("src/sig_{i}.rs"),
                    "line": i + 20,
                    "code": format!("E9{i:02}"),
                    "message": format!("signature mismatch {i}: {}", "详细堆栈".repeat(90))
                })
            })
            .collect();
        let failure = json!({
            "timelineId": 77,
            "rev": 1,
            "candidate": "cand-sha",
            "scope": "build:slim",
            "command": "cargo test --lib",
            "failedCommand": "cargo test --lib auth",
            "exitCode": 101,
            "complete": true,
            "full": false,
            "failedPhase": "模块检查",
            "firstFailedCase": "auth::tests::verify_sig",
            "failedCases": ["auth::tests::verify_sig"],
            "retryCases": ["auth::tests::verify_sig"],
            "lastObservedState": "idle",
            "diagnostics": diagnostics,
            "keyTail": "thread 'auth::tests::verify_sig' panicked at src/sig_0.rs:20: invalid sig",
            "error": format!("候选验证失败：cargo test --lib auth: 退出码 101: RAW_MIDDLE_BLOAT_9911 {}", "z".repeat(4_500)),
            "fullLogChars": 85_000,
            "hasFullLog": true,
            "errorFingerprint": "deadbeef01234567"
        });

        let repair_post = dispatch_verification_repair(
            db,
            "s_slim",
            &failure,
            "修复签名校验失败".into(),
        )?;
        assert!(repair_post.body.contains("#77"));
        assert!(repair_post.body.contains("context_read(source=\"timeline\", id=\"77\")"));
        assert!(repair_post.body.contains("cargo test --lib"));
        assert!(repair_post.body.contains("cargo test --lib auth"));
        assert!(repair_post.body.contains("退出码：101"));
        assert!(repair_post.body.contains("auth::tests::verify_sig"));
        assert!(repair_post.body.contains("src/sig_0.rs:20"));
        assert!(repair_post.body.contains("invalid sig"));
        assert!(repair_post.body.contains("85000"));
        assert!(!repair_post.body.contains("RAW_MIDDLE_BLOAT_9911"));

        let repair_event: Value = db.query_row(
            "SELECT event FROM timeline WHERE requirement='s_slim' AND json_extract(event,'$.kind')='verification_repair' ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(repair_event["sourceVerificationId"], 77);
        assert_eq!(repair_event["command"], "cargo test --lib");
        assert_eq!(repair_event["failedCommand"], "cargo test --lib auth");
        assert_eq!(repair_event["exitCode"], 101);
        assert_eq!(repair_event["firstFailedCase"], "auth::tests::verify_sig");
        assert_eq!(repair_event["fullLogChars"], 85_000);
        assert_eq!(repair_event["hasFullLog"], true);
        assert_eq!(repair_event["errorFingerprint"], "deadbeef01234567");
        assert!(repair_event.get("error").is_none());
        let tail = repair_event["keyTail"].as_str().context("missing keyTail")?;
        assert!(tail.chars().count() <= crate::prompts::VERIFICATION_KEY_TAIL_MAX_CHARS);
        assert!(tail.contains("invalid sig"));
        let stored_diags = repair_event["diagnostics"]
            .as_array()
            .context("missing diagnostics")?;
        assert!(!stored_diags.is_empty());
        assert!(stored_diags.len() <= crate::prompts::VERIFICATION_DIAGNOSTICS_MAX_ITEMS);
        Ok(())
    })
}
