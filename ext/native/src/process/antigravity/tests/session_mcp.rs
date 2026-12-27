use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn acp_fork_rejects_missing_capability_invalid_ids_and_rpc_error() -> Result<()> {
    let (missing, _) = run_turn_tracking(
        vec![json!(["initialize", {}, {
            "protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}
        }])],
        RoleConfig::default(),
        AgentSession::Fork {
            thread: ORIGINAL,
            session_model: None,
            model_override: false,
            effort_override: false,
        },
    )
    .await;
    assert!(missing.unwrap_err().to_string().contains("无法精确派生"));

    for capabilities in [
        json!({"loadSession":true,"sessionCapabilities":{"resume":{}}}),
        json!({"sessionCapabilities":{"fork":false}}),
        json!({"session_capabilities":{"fork":null}}),
    ] {
        let mut events = Vec::new();
        let err = call(
            scripted(&[json!([
                "initialize",
                {},
                {"protocolVersion":1,"agentCapabilities":capabilities}
            ])]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            Some("reply-1"),
            &Cancellation::default(),
            |event| events.push(event),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("session/fork"),
            "expected unsupported fork error for {capabilities}, got: {err}"
        );
        assert!(
            events.is_empty(),
            "must not emit events on failed fork: {events:?}"
        );
    }

    let mut events = Vec::new();
    let invalid_source = call(
        scripted(&[json!([
            "initialize",
            {},
            {"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}
        ])]),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "go",
            schema: None,
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::Fork {
            thread: "not-a-uuid",
            session_model: None,
            model_override: false,
            effort_override: false,
        },
        Some("reply-1"),
        &Cancellation::default(),
        |event| events.push(event),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        invalid_source.contains("任务会话 ID 无效"),
        "{invalid_source}"
    );
    assert!(events.is_empty());

    for (reply, expected_err) in [
        (Value::Null, "Antigravity session/fork 失败"),
        (json!({}), "未返回分叉后的任务会话"),
        (
            json!({"sessionId":"not-a-uuid"}),
            "分叉返回的任务会话 ID 无效",
        ),
        (json!({"sessionId":ORIGINAL}), "未返回新的任务会话"),
    ] {
        let mut events = Vec::new();
        let err = call(
            scripted(&[
                json!(["initialize",{},{"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"fork":{}}}}]),
                json!(["session/fork", {"sessionId":ORIGINAL,"mcpServers":[]}, reply]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            Some("reply-1"),
            &Cancellation::default(),
            |event| events.push(event),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(expected_err),
            "expected {expected_err}, got: {err}"
        );
        assert!(
            events.is_empty(),
            "must not emit events on error: {events:?}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn structured_reply_allows_only_one_correction_even_when_error_changes() -> Result<()> {
    let schema =
        r#"{"type":"object","required":["intent"],"properties":{"intent":{"type":"string"}}}"#;

    let schema_exhausted = run_structured_turn(
        Some(schema),
        vec![
            structured_prompt_step(
                json!({"sessionId": ORIGINAL}),
                r#"{"intent":"unterminated"#,
                &[],
            ),
            structured_prompt_step(
                json!({"sessionId": ORIGINAL}),
                r#"{"intent":42}"#,
                &["JSON 语法错误:"],
            ),
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        schema_exhausted.starts_with("Antigravity 结构化答复不符合 JSON Schema: ")
            && schema_exhausted.contains("/intent:")
            && !schema_exhausted.contains("AssertionError"),
        "unexpected schema exhaustion error: {schema_exhausted}"
    );

    let non_object_exhausted = run_structured_turn(
        Some(schema),
        vec![
            structured_prompt_step(json!({"sessionId": ORIGINAL}), "[1]", &[]),
            structured_prompt_step(
                json!({"sessionId": ORIGINAL}),
                "[2]",
                &["根节点必须是 JSON 对象"],
            ),
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert_eq!(non_object_exhausted, "Antigravity 没有返回结构化对象");

    let json_exhausted = run_structured_turn(
        Some(schema),
        vec![
            structured_prompt_step(json!({"sessionId": ORIGINAL}), "not json 1", &[]),
            structured_prompt_step(
                json!({"sessionId": ORIGINAL}),
                "not json 2",
                &["JSON 语法错误:"],
            ),
        ],
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        json_exhausted.starts_with("Antigravity 结构化答复不是有效 JSON: ")
            && !json_exhausted.contains("AssertionError"),
        "unexpected json exhaustion error: {json_exhausted}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_board_mcp_requires_http_capability_and_errors_without_fallback() -> Result<()> {
    let endpoint = BoardMcpEndpoint::new("http://127.0.0.1:41000/mcp", "tok-acp-cap");
    for caps in [
        json!({}),
        json!({"mcpCapabilities": {}}),
        json!({"mcpCapabilities": {"http": false, "sse": true}}),
        json!({"mcp_capabilities": {"http": false}}),
    ] {
        let manager = Manager::new();
        let mut events = Vec::new();
        let (res, _) = manager
            .execute(
                scripted(&[json!(["initialize", {}, {
                    "protocolVersion": 1,
                    "agentCapabilities": caps
                }])]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::New,
                CodexPolicy::Worker(crate::process::Subagents::Disabled),
                Some(&endpoint),
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |event| events.push(event),
            )
            .await;
        let err = res.unwrap_err().to_string();
        assert!(
            err.contains("mcpCapabilities.http") && err.contains("升级"),
            "expected HTTP MCP upgrade error for {caps}, got: {err}"
        );
        assert!(
            events.is_empty(),
            "must not emit events on missing mcpCapabilities.http"
        );
    }

    // Restricted policies (SourceQuestion/ComposerPredict) ignore board_mcp and send empty mcpServers.
    for policy in [CodexPolicy::SourceQuestion, CodexPolicy::ComposerPredict] {
        let manager = Manager::new();
        let (res, _) = manager
            .execute(
                scripted(&[
                    json!(["initialize", {}, {"protocolVersion": 1}]),
                    json!(["session/new", {"mcpServers": []}, {"sessionId": ORIGINAL}]),
                    json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
                ]),
                Invocation {
                    dir: Path::new("."),
                    system_prompt: None,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                AgentSession::Ephemeral,
                policy,
                Some(&endpoint),
                None,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(res?, "ok");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_board_mcp_injects_http_servers_across_new_resume_load_fork_and_reuses_pool()
-> Result<()> {
    let forked = "57aa4bf8-c7c5-453d-8017-8b504ba87113";

    // Test pooled server with resume + fork + new reusing the same ACP PID across distinct tokens.
    let script = r#"
        const assert = require('node:assert/strict');
        assert.deepEqual(process.argv.slice(-2), ['acp', '--process-per-session']);
        const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
        const initResult = {
            protocolVersion: 1,
            agentInfo: { name: 'Antigravity ACP Server', version: '1.6.0' },
            agentCapabilities: {
                loadSession: true,
                mcpCapabilities: { http: true },
                sessionCapabilities: { close: {}, resume: {}, fork: {} },
            }
        };
        const sessions = new Map();
        require('node:readline').createInterface({input:process.stdin}).on('line', line => {
            const {id, method, params} = JSON.parse(line);
            if (method === 'initialize') return send({id, result: initResult});
            if (method === 'session/new' || method === 'session/resume' || method === 'session/fork') {
                assert.equal(Array.isArray(params.mcpServers), true);
                assert.equal(params.mcpServers.length, 1);
                const srv = params.mcpServers[0];
                assert.equal(srv.type, 'http');
                assert.equal(srv.name, 'workbench_board');
                assert.equal(srv.url, 'http://127.0.0.1:41234/mcp');
                assert.equal(Array.isArray(srv.headers), true);
                assert.equal(srv.headers.length, 1);
                assert.equal(srv.headers[0].name, 'Authorization');
                const sid = method === 'session/fork'
                    ? '57aa4bf8-c7c5-453d-8017-8b504ba87113'
                    : (method === 'session/resume' ? params.sessionId : '283efe9a-38da-4fa6-91df-caf472044b13');
                sessions.set(sid, `${process.pid}:${method}:${srv.headers[0].value}`);
                return send({id, result: {sessionId: sid}});
            }
            if (method === 'session/prompt') {
                const summary = sessions.get(params.sessionId);
                send({
                    method: 'session/update',
                    params: {
                        sessionId: params.sessionId,
                        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: summary } }
                    }
                });
                return send({id, result: {stopReason: 'end_turn'}});
            }
            if (method === 'session/close') return send({id, result: {}});
            assert.fail(`unexpected method ${method}`);
        });
    "#;
    let mut cmd = Command::new("node");
    cmd.args(["-e", script]);
    let pooled_config = Config::from_command(Path::new("."), cmd);

    let manager = Manager::new();
    let ep_new = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-acp-new");
    let ep_resume = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-acp-resume");
    let ep_fork = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-acp-fork");
    let inv = Invocation {
        dir: Path::new("."),
        system_prompt: None,
        prompt: "go",
        schema: None,
        images: &[],
    };

    let (r_new, _) = manager
        .execute(
            pooled_config.clone(),
            inv,
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep_new),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    let r_new = r_new?;
    let (r_resume, _) = manager
        .execute(
            pooled_config.clone(),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::ReadOnly,
            Some(&ep_resume),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    let r_resume = r_resume?;
    let (r_fork, _) = manager
        .execute(
            pooled_config,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::Coordinator,
            Some(&ep_fork),
            Some("msg-1"),
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    let r_fork = r_fork?;

    let pid_new = r_new.split(':').next().unwrap();
    let pid_resume = r_resume.split(':').next().unwrap();
    let pid_fork = r_fork.split(':').next().unwrap();
    assert_eq!(pid_new, pid_resume);
    assert_eq!(pid_resume, pid_fork);
    assert!(
        r_new.ends_with(":session/new:Bearer tok-acp-new"),
        "{r_new}"
    );
    assert!(
        r_resume.ends_with(":session/resume:Bearer tok-acp-resume"),
        "{r_resume}"
    );
    assert!(
        r_fork.ends_with(":session/fork:Bearer tok-acp-fork"),
        "{r_fork}"
    );
    assert_ne!(forked, ORIGINAL);

    // Also verify session/load fallback path (when resume is absent and loadSession is true).
    let ep_load = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-acp-load");
    let expected_mcp = json!([{
        "type": "http",
        "name": "workbench_board",
        "url": "http://127.0.0.1:41234/mcp",
        "headers": [{"name": "Authorization", "value": "Bearer tok-acp-load"}]
    }]);
    let load_manager = Manager::new();
    let (r_load, _) = load_manager
        .execute(
            scripted(&[
                json!(["initialize", {}, {
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "mcpCapabilities": { "http": true }
                    }
                }]),
                json!(["session/load", {
                    "sessionId": ORIGINAL,
                    "mcpServers": expected_mcp
                }, {}]),
                json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep_load),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(r_load?, "ok");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_execute_approves_whitelisted_board_tool_and_cancels_other_permissions() -> Result<()> {
    let script = r#"
        const assert = require('node:assert/strict');
        const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
        const initResult = {
            protocolVersion: 1,
            agentInfo: { name: 'Antigravity ACP Server', version: '1.6.0' },
            agentCapabilities: {
                mcpCapabilities: { http: true },
                sessionCapabilities: { close: {} },
                _meta: { antigravity: { autoReview: { enabled: true } } },
            }
        };
        let state = {};
        require('node:readline').createInterface({input:process.stdin}).on('line', line => {
            const frame = JSON.parse(line);
            const {id, method, params} = frame;
            if (method === 'initialize') return send({id, result: initResult});
            if (method === 'session/new') {
                return send({id, result: {sessionId: '283efe9a-38da-4fa6-91df-caf472044b13'}});
            }
            if (method === 'session/close') return send({id, result: {}});
            if (method === 'session/prompt') {
                state.promptId = id;
                state.sid = params.sessionId;
                send({
                    id: 'perm-board',
                    method: 'session/request_permission',
                    params: {
                        sessionId: params.sessionId,
                        toolCall: { toolCallId: 'tc-board', kind: 'other', name: 'mcp__workbench_board__board_post' },
                        options: [
                            { optionId: 'allow-board-once', name: 'Allow once', kind: 'allow_once' },
                            { optionId: 'reject-board', name: 'Reject', kind: 'reject_once' },
                        ],
                    },
                });
                return;
            }
            if (!method && id === 'perm-board') {
                assert.deepEqual(frame.result, { outcome: { outcome: 'selected', optionId: 'allow-board-once' } });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: state.sid,
                        update: { sessionUpdate: 'tool_call', toolCallId: 'tc-board', kind: 'other', title: 'mcp__workbench_board__board_post', status: 'completed' }
                    }
                });
                send({
                    id: 'perm-shell',
                    method: 'session/request_permission',
                    params: {
                        sessionId: state.sid,
                        toolCall: { toolCallId: 'tc-shell', kind: 'execute', title: 'rm -rf /tmp/x' },
                        options: [{ optionId: 'allow-shell', name: 'Allow once', kind: 'allow_once' }],
                    },
                });
                return;
            }
            if (!method && id === 'perm-shell') {
                assert.deepEqual(frame.result, { outcome: { outcome: 'cancelled' } });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: state.sid,
                        update: { sessionUpdate: 'tool_call_update', toolCallId: 'tc-shell', status: 'failed' }
                    }
                });
                send({
                    method: 'session/update',
                    params: {
                        sessionId: state.sid,
                        update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'done' } }
                    }
                });
                return send({id: state.promptId, result: {stopReason: 'end_turn'}});
            }
        });
    "#;
    let mut cmd = Command::new("node");
    cmd.args(["-e", script]);
    let config = Config::from_command(Path::new("."), cmd);
    let ep = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-perm");
    let manager = Manager::new();
    let mut events = Vec::new();
    let (res, _) = manager
        .execute(
            config,
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |event| events.push(event),
        )
        .await;
    assert_eq!(res?, "done");
    assert!(
        events
            .iter()
            .any(|e| e["kind"] == "tool" && e["op"] == "tc-board" && e["exit"] == 0),
        "board tool call should complete without cancellation: {events:?}"
    );
    assert!(
        events.iter().any(|e| {
            e["kind"] == "command"
                && e["op"] == "tc-shell"
                && e["outcome"] == "declined"
                && e["autoReview"]["escalated"] == true
        }),
        "non-board shell permission should remain auto-cancelled: {events:?}"
    );
    Ok(())
}

#[test]
fn merge_eager_mcp_meta_is_non_destructive_and_skips_none() {
    let ep = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-meta");

    let mut no_mcp = json!({"cwd": ".", "mcpServers": []});
    merge_eager_mcp_meta(&mut no_mcp, None);
    assert!(no_mcp.get("_meta").is_none());

    let mut existing_no_mcp = json!({
        "cwd": ".",
        "_meta": {
            "antigravity": {"systemPrompt": {"append": "sys"}},
            "jetbrains": {"air": {"fork": {"version": 1, "messageId": "m-1"}}}
        }
    });
    merge_eager_mcp_meta(&mut existing_no_mcp, None);
    assert!(
        existing_no_mcp
            .pointer("/_meta/antigravity/eagerMcpServers")
            .is_none()
    );
    assert_eq!(
        existing_no_mcp.pointer("/_meta/antigravity/systemPrompt/append"),
        Some(&json!("sys"))
    );

    let mut merged = existing_no_mcp;
    merge_eager_mcp_meta(&mut merged, Some(&ep));
    assert_eq!(
        merged.pointer("/_meta/antigravity/systemPrompt/append"),
        Some(&json!("sys"))
    );
    assert_eq!(
        merged.pointer("/_meta/jetbrains/air/fork/messageId"),
        Some(&json!("m-1"))
    );
    assert_eq!(
        merged.pointer("/_meta/antigravity/eagerMcpServers"),
        Some(&json!(["workbench_board"]))
    );

    // Idempotent when merged again, and preserves pre-existing server names.
    merged["_meta"]["antigravity"]["eagerMcpServers"] = json!(["custom_mcp"]);
    merge_eager_mcp_meta(&mut merged, Some(&ep));
    merge_eager_mcp_meta(&mut merged, Some(&ep));
    assert_eq!(
        merged.pointer("/_meta/antigravity/eagerMcpServers"),
        Some(&json!(["custom_mcp", "workbench_board"]))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_eager_mcp_meta_flows_through_new_fork_restore_and_active_refresh() -> Result<()> {
    let ep = BoardMcpEndpoint::new("http://127.0.0.1:41234/mcp", "tok-eager");
    let expected_mcp = json!([{
        "type": "http",
        "name": "workbench_board",
        "url": "http://127.0.0.1:41234/mcp",
        "headers": [{"name": "Authorization", "value": "Bearer tok-eager"}]
    }]);
    let full_caps = json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "mcpCapabilities": { "http": true },
            "sessionCapabilities": { "close": {}, "resume": {}, "fork": {} },
            "_meta": { "antigravity": { "systemPrompt": { "append": true } } }
        }
    });

    // 1. session/new with systemPrompt.append + board_mcp coexists cleanly.
    let manager = Manager::new();
    let (res, _) = manager
        .execute(
            scripted(&[
                json!(["initialize", {}, full_caps]),
                json!(["session/new", {
                    "mcpServers": expected_mcp,
                    "_meta": {
                        "antigravity": {
                            "systemPrompt": { "append": "system instructions" },
                            "eagerMcpServers": ["workbench_board"]
                        }
                    }
                }, {"sessionId": ORIGINAL}]),
                json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
                json!(["session/close", {"sessionId": ORIGINAL}, {}]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: Some("system instructions"),
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(res?, "ok");

    // 2. session/fork with board_mcp preserves _meta.jetbrains.air.fork alongside eagerMcpServers.
    let forked = "57aa4bf8-c7c5-453d-8017-8b504ba87113";
    let manager = Manager::new();
    let (res, _) = manager
        .execute(
            scripted(&[
                json!(["initialize", {}, full_caps]),
                json!(["session/fork", {
                    "sessionId": ORIGINAL,
                    "mcpServers": expected_mcp,
                    "_meta": {
                        "jetbrains": { "air": { "fork": { "version": 1, "messageId": "reply-42" } } },
                        "antigravity": { "eagerMcpServers": ["workbench_board"] }
                    }
                }, {"sessionId": forked}]),
                json!(["session/prompt", {"sessionId": forked}, {"stopReason": "end_turn"}]),
                json!(["session/close", {"sessionId": forked}, {}]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::Coordinator,
            Some(&ep),
            Some("reply-42"),
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(res?, "ok");

    // 3. session/resume (open_restore_session) + session/load (restore_active via refresh_options) both carry eagerMcpServers.
    let manager = Manager::new();
    let (res, _) = manager
        .execute(
            scripted(&[
                json!(["initialize", {}, full_caps]),
                json!(["session/resume", {
                    "sessionId": ORIGINAL,
                    "mcpServers": expected_mcp,
                    "_meta": { "antigravity": { "eagerMcpServers": ["workbench_board"] } }
                }, {
                    "sessionId": ORIGINAL,
                    "models": {
                        "currentModelId": "model-a",
                        "availableModels": [
                            {"modelId": "model-a", "name": "Model A"},
                            {"modelId": "model-b", "name": "Model B"}
                        ]
                    }
                }]),
                json!(["session/set_model", {
                    "sessionId": ORIGINAL,
                    "modelId": "model-b"
                }, {}]),
                json!(["session/load", {
                    "sessionId": ORIGINAL,
                    "mcpServers": expected_mcp,
                    "_meta": { "antigravity": { "eagerMcpServers": ["workbench_board"] } }
                }, {
                    "sessionId": ORIGINAL,
                    "configOptions": [{
                        "id": "model",
                        "category": "model",
                        "currentValue": "model-b",
                        "options": [
                            {"value": "model-a", "name": "Model A"},
                            {"value": "model-b", "name": "Model B"}
                        ]
                    }]
                }]),
                json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
                json!(["session/close", {"sessionId": ORIGINAL}, {}]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig {
                model: Some("model-b".into()),
                effort: None,
                ..RoleConfig::default()
            },
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: Some("model-a"),
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(res?, "ok");

    // 3b. session/load fallback for open_restore_session (when resume capability is absent) also carries eagerMcpServers.
    let manager = Manager::new();
    let (res, _) = manager
        .execute(
            scripted(&[
                json!(["initialize", {}, {
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": true,
                        "mcpCapabilities": { "http": true }
                    }
                }]),
                json!(["session/load", {
                    "sessionId": ORIGINAL,
                    "mcpServers": expected_mcp,
                    "_meta": { "antigravity": { "eagerMcpServers": ["workbench_board"] } }
                }, {}]),
                json!(["session/prompt", {"sessionId": ORIGINAL}, {"stopReason": "end_turn"}]),
            ]),
            Invocation {
                dir: Path::new("."),
                system_prompt: None,
                prompt: "go",
                schema: None,
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::Worker(crate::process::Subagents::Disabled),
            Some(&ep),
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |_| {},
        )
        .await;
    assert_eq!(res?, "ok");

    // 4. Negative cases: board_mcp=None and restricted MCP policy must NOT emit eagerMcpServers.
    let verify_absent_script = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const initResult = {
                protocolVersion: 1,
                agentCapabilities: {
                    mcpCapabilities: { http: true },
                    sessionCapabilities: { close: {}, resume: {}, fork: {} },
                    _meta: { antigravity: { systemPrompt: { append: true } } }
                }
            };
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: initResult});
                if (method === 'session/new' || method === 'session/resume' || method === 'session/fork') {
                    assert.deepEqual(params.mcpServers, []);
                    assert.equal(params._meta?.antigravity?.eagerMcpServers, undefined);
                    if (method === 'session/resume') {
                        assert.equal(params._meta, undefined);
                    }
                    if (method === 'session/fork') {
                        assert.equal(params._meta?.antigravity, undefined);
                        assert.equal(params._meta?.jetbrains?.air?.fork?.messageId, 'reply-7');
                        return send({id, result: {sessionId: '57aa4bf8-c7c5-453d-8017-8b504ba87113'}});
                    }
                    return send({id, result: {sessionId: params.sessionId || '283efe9a-38da-4fa6-91df-caf472044b13'}});
                }
                if (method === 'session/prompt') {
                    send({
                        method: 'session/update',
                        params: {
                            sessionId: params.sessionId,
                            update: { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'ok' } }
                        }
                    });
                    return send({id, result: {stopReason: 'end_turn'}});
                }
                if (method === 'session/close') return send({id, result: {}});
                assert.fail(`unexpected ${method}`);
            });
        "#;
    let mut cmd = Command::new("node");
    cmd.args(["-e", verify_absent_script]);
    let server = Config::from_command(Path::new("."), cmd);
    let manager = Manager::new();

    for (session, policy, system_prompt, mcp, fork_turn) in [
        (AgentSession::New, CodexPolicy::ReadOnly, None, None, None),
        (
            AgentSession::New,
            CodexPolicy::ReadOnly,
            Some("sys"),
            None,
            None,
        ),
        (
            AgentSession::Ephemeral,
            CodexPolicy::SourceQuestion,
            Some("sys"),
            Some(&ep),
            None,
        ),
        (
            AgentSession::Resume {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::ReadOnly,
            None,
            None,
            None,
        ),
        (
            AgentSession::Fork {
                thread: ORIGINAL,
                session_model: None,
                model_override: false,
                effort_override: false,
            },
            CodexPolicy::Coordinator,
            None,
            None,
            Some("reply-7"),
        ),
    ] {
        let (res, _) = manager
            .execute(
                server.clone(),
                Invocation {
                    dir: Path::new("."),
                    system_prompt,
                    prompt: "go",
                    schema: None,
                    images: &[],
                },
                &RoleConfig::default(),
                session,
                policy,
                mcp,
                fork_turn,
                None,
                &Cancellation::default(),
                None,
                None,
                |_| {},
            )
            .await;
        assert_eq!(res?, "ok");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn coordinator_resume_omits_unchanged_inline_schema_preserves_correction_and_resends_on_change()
-> Result<()> {
    use crate::prompts::{
        CoordinatorMode, CoordinatorPrompt, SkillReference, context::ContextWindow,
        coordinator_model_context,
    };

    let schema_planning = r#"{"type":"object","required":["intent","title","message"],"properties":{"intent":{"type":"string","enum":["reply","clarify","plan","execute"]},"title":{"type":"string"},"message":{"type":"string"}},"additionalProperties":false}"#;
    let schema_with_tasks = r#"{"type":"object","required":["intent","title","message","targetTaskId"],"properties":{"intent":{"type":"string","enum":["reply","clarify","plan","execute","intervene","supplement","clarifyTarget"]},"title":{"type":"string"},"message":{"type":"string"},"targetTaskId":{"enum":[null,"t1"]}},"additionalProperties":false}"#;
    let init_caps = json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "sessionCapabilities": { "close": {}, "resume": {} },
            "_meta": { "antigravity": { "systemPrompt": { "append": true } } }
        }
    });
    let skills = [SkillReference::new(
        "review",
        "SKILL_BODY_LARGE_CONTENT_".to_owned() + &"r".repeat(1_200),
    )];

    // Turn 1 (AgentSession::New): injects static prefix via session/new and sends full rules + inline schema.
    let mut ctx = json!({
        "session": {"id": "s", "rev": 1, "candidate": null, "plan": null, "question": null},
        "messages": [{"id": 1, "role": "user", "content": "先讨论拆分方案"}],
        "tasks": [],
        "verification": [],
        "targetTask": null
    });
    fn make_input<'a>(context: &'a Value, skills: &'a [SkillReference]) -> CoordinatorPrompt<'a> {
        CoordinatorPrompt {
            mode: CoordinatorMode::Normal,
            grill_active: false,
            session_task_skills: &[],
            skills,
            handoff_section: "",
            context,
        }
    }
    let input1 = make_input(&ctx, &skills);
    let model1 = coordinator_model_context(&input1, None, ContextWindow::default());
    assert!(!model1.slim_resume);
    let (sys1, user1, _) = model1.invocation_prompt("antigravity", &input1);

    let script_turn1 = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const init = JSON.parse(process.argv[1]);
            const sid = process.argv[2];
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: init});
                if (method === 'session/new') {
                    assert.equal(
                        params._meta.antigravity.systemPrompt.append,
                        '你是只读仓库协调员。可按需联网搜索，调用工具、MCP、插件和子代理。所有调用均须遵守文件只读和本轮分工。'
                    );
                    return send({id, result: {sessionId: sid}});
                }
                if (method === 'session/prompt') {
                    assert.equal(params.prompt.length, 3);
                    const joined = params.prompt.map(b => b.text).join('\n');
                    assert.ok(joined.includes('按独立交付单元拆分 tasks'));
                    assert.ok(joined.includes('SKILL_BODY_LARGE_CONTENT_'));
                    assert.ok(joined.includes('仅输出符合 JSON Schema 的对象'));
                    send({method:'session/update', params:{sessionId:sid, update:{
                        sessionUpdate:'agent_message_chunk',
                        content:{type:'text', text:'{"intent":"reply","title":"初稿","message":"ok"}'}
                    }}});
                    return send({id, result:{stopReason:'end_turn'}});
                }
                if (method === 'session/close') return send({id, result:{}});
            });
        "#;
    let mut cmd1 = Command::new("node");
    cmd1.args(["-e", script_turn1, &init_caps.to_string(), ORIGINAL]);
    let manager = Manager::new();
    let mut events1 = Vec::new();
    let (res1, _) = manager
        .execute(
            Config::from_command(Path::new("."), cmd1),
            Invocation {
                dir: Path::new("."),
                system_prompt: sys1.as_deref(),
                prompt: &user1,
                schema: Some(schema_planning),
                images: &[],
            },
            &RoleConfig::default(),
            AgentSession::New,
            CodexPolicy::Coordinator,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |e| events1.push(e),
        )
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&res1?)?,
        json!({"intent": "reply", "title": "初稿", "message": "ok"})
    );
    let schema_bytes_1 = events1
        .iter()
        .find(|e| e["kind"] == "usage_request" && e.get("schemaBytes").is_some())
        .and_then(|e| e["schemaBytes"].as_u64());
    assert_eq!(
        schema_bytes_1,
        Some(prompts::acp_schema_instruction(schema_planning).len() as u64)
    );

    // Turn 2 (AgentSession::Resume, unchanged scene/tasks/skills): omits inline schema instruction
    // AND still validates + runs single correction turn on malformed / invalid JSON reply!
    ctx["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": 2, "role": "user", "content": "补充一句细化说明"}));
    let input2 = make_input(&ctx, &skills);
    let model2 =
        coordinator_model_context(&input2, Some(model1.snapshot), ContextWindow::default());
    assert!(model2.slim_resume);
    let (sys2, user2, _) = model2.invocation_prompt("antigravity", &input2);
    let resume_session = AgentSession::Resume {
        thread: ORIGINAL,
        session_model: None,
        model_override: false,
        effort_override: false,
    };

    let script_turn2 = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const init = JSON.parse(process.argv[1]);
            const sid = process.argv[2];
            let promptCount = 0;
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: init});
                if (method === 'session/resume') return send({id, result: {sessionId: sid}});
                if (method === 'session/prompt') {
                    promptCount += 1;
                    if (promptCount === 1) {
                        assert.equal(params.prompt.length, 2, 'unchanged Resume must omit schema block');
                        const joined = params.prompt.map(b => b.text).join('\n');
                        assert.ok(joined.includes('沿用本线程已确认的协调员场景规则'));
                        assert.ok(joined.includes('本轮为增量上下文'));
                        assert.ok(joined.includes('严禁修改工作区任何文件'));
                        assert.ok(!joined.includes('按独立交付单元拆分 tasks'));
                        assert.ok(!joined.includes('SKILL_BODY_LARGE_CONTENT_'));
                        assert.ok(!joined.includes('仅输出符合 JSON Schema 的对象'));
                        assert.ok(!joined.includes('additionalProperties'));
                        send({method:'session/update', params:{sessionId:sid, update:{
                            sessionUpdate:'agent_message_chunk',
                            content:{type:'text', text:'{"intent":"invalid_enum","title":"错"}'}
                        }}});
                        return send({id, result:{stopReason:'end_turn'}});
                    }
                    assert.equal(promptCount, 2);
                    const corr = params.prompt.map(b => b.text).join('\n');
                    assert.ok(corr.includes('仅修正上一条答复的格式'));
                    assert.ok(corr.includes('不要重新执行任务。'));
                    assert.ok(corr.includes('JSON Schema 校验失败'));
                    send({method:'session/update', params:{sessionId:sid, update:{
                        sessionUpdate:'agent_message_chunk',
                        content:{type:'text', text:'{"intent":"reply","title":"已修正","message":"续聊完成"}'}
                    }}});
                    return send({id, result:{stopReason:'end_turn'}});
                }
                if (method === 'session/close') return send({id, result:{}});
            });
        "#;
    let mut cmd2 = Command::new("node");
    cmd2.args(["-e", script_turn2, &init_caps.to_string(), ORIGINAL]);
    let mut events2 = Vec::new();
    let (res2, _) = manager
        .execute(
            Config::from_command(Path::new("."), cmd2),
            Invocation {
                dir: Path::new("."),
                system_prompt: sys2.as_deref(),
                prompt: &user2,
                schema: Some(schema_planning),
                images: &[],
            },
            &RoleConfig::default(),
            resume_session,
            CodexPolicy::Coordinator,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |e| events2.push(e),
        )
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&res2?)?,
        json!({"intent": "reply", "title": "已修正", "message": "续聊完成"})
    );
    let schema_bytes_2 = events2
        .iter()
        .find(|e| e["kind"] == "usage_request" && e.get("schemaBytes").is_some())
        .and_then(|e| e["schemaBytes"].as_u64());
    assert_eq!(schema_bytes_2, Some(0));
    assert!(
        events2
            .iter()
            .any(|e| e["kind"] == "usage_request" && e["correctionBytes"].as_u64().unwrap_or(0) > 0)
    );

    // Turn 3 (AgentSession::Resume, available targetTaskId list changes): automatically re-sends full rules + schema.
    ctx["tasks"] = json!([{"id": "t1", "definition": {"key": "impl", "delivery": "实现"}, "state": "running"}]);
    ctx["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": 3, "role": "user", "content": "向任务补充说明"}));
    let input3 = make_input(&ctx, &skills);
    let model3 =
        coordinator_model_context(&input3, Some(model2.snapshot), ContextWindow::default());
    assert!(!model3.slim_resume);
    let (sys3, user3, _) = model3.invocation_prompt("antigravity", &input3);

    let script_turn3 = r#"
            const assert = require('node:assert/strict');
            const send = msg => console.log(JSON.stringify({jsonrpc:'2.0', ...msg}));
            const init = JSON.parse(process.argv[1]);
            const sid = process.argv[2];
            require('node:readline').createInterface({input:process.stdin}).on('line', line => {
                const {id, method, params} = JSON.parse(line);
                if (method === 'initialize') return send({id, result: init});
                if (method === 'session/resume') return send({id, result: {sessionId: sid}});
                if (method === 'session/prompt') {
                    assert.equal(params.prompt.length, 3, 'changed Resume must resend inline schema block');
                    const joined = params.prompt.map(b => b.text).join('\n');
                    assert.ok(joined.includes('按独立交付单元拆分 tasks'));
                    assert.ok(joined.includes('targetTaskId 填该任务的 id'));
                    assert.ok(joined.includes('SKILL_BODY_LARGE_CONTENT_'));
                    assert.ok(joined.includes('仅输出符合 JSON Schema 的对象'));
                    assert.ok(joined.includes('"targetTaskId"'));
                    send({method:'session/update', params:{sessionId:sid, update:{
                        sessionUpdate:'agent_message_chunk',
                        content:{type:'text', text:'{"intent":"supplement","title":"补充","message":"已补充","targetTaskId":"t1"}'}
                    }}});
                    return send({id, result:{stopReason:'end_turn'}});
                }
                if (method === 'session/close') return send({id, result:{}});
            });
        "#;
    let mut cmd3 = Command::new("node");
    cmd3.args(["-e", script_turn3, &init_caps.to_string(), ORIGINAL]);
    let mut events3 = Vec::new();
    let (res3, _) = manager
        .execute(
            Config::from_command(Path::new("."), cmd3),
            Invocation {
                dir: Path::new("."),
                system_prompt: sys3.as_deref(),
                prompt: &user3,
                schema: Some(schema_with_tasks),
                images: &[],
            },
            &RoleConfig::default(),
            resume_session,
            CodexPolicy::Coordinator,
            None,
            None,
            None,
            &Cancellation::default(),
            None,
            None,
            |e| events3.push(e),
        )
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&res3?)?,
        json!({"intent": "supplement", "title": "补充", "message": "已补充", "targetTaskId": "t1"})
    );
    let schema_bytes_3 = events3
        .iter()
        .find(|e| e["kind"] == "usage_request" && e.get("schemaBytes").is_some())
        .and_then(|e| e["schemaBytes"].as_u64());
    assert_eq!(
        schema_bytes_3,
        Some(prompts::acp_schema_instruction(schema_with_tasks).len() as u64)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn structured_validator_emits_turn_status_message_id_on_success_and_correction_only()
-> Result<()> {
    let schema = r#"{"type":"object","required":["intent","message"],"properties":{"intent":{"type":"string","enum":["reply"]},"message":{"type":"string"}},"additionalProperties":false}"#;
    let reply_with_id = |text: &str, message_id: Option<&str>| {
        let mut update = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": text},
        });
        if let Some(mid) = message_id {
            update["messageId"] = json!(mid);
        }
        update
    };
    let prompt_step = |reply: &str, message_id: Option<&str>| {
        json!([
            "session/prompt",
            {"sessionId": ORIGINAL},
            {"stopReason": "end_turn"},
            reply_with_id(reply, message_id)
        ])
    };

    // 1. Non-ephemeral structured first turn succeeds -> emits turn_status with messageId.
    let mut events_ok = Vec::new();
    let reply_ok = call(
        scripted(&[
            json!(["initialize", {}, {"protocolVersion": 1}]),
            json!(["session/new", {}, {"sessionId": ORIGINAL}]),
            prompt_step(r#"{"intent":"reply","message":"ok"}"#, Some("msg-coord-1")),
        ]),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "plan",
            schema: Some(schema),
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::New,
        None,
        &Cancellation::default(),
        |event| events_ok.push(event),
    )
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&reply_ok)?,
        json!({"intent": "reply", "message": "ok"})
    );
    let ok_statuses: Vec<&Value> = events_ok
        .iter()
        .filter(|e| e["kind"] == "turn_status")
        .collect();
    assert_eq!(
        ok_statuses,
        vec![&json!({
            "kind": "turn_status",
            "thread": ORIGINAL,
            "messageId": "msg-coord-1",
            "status": "completed",
        })]
    );

    // 2. Non-ephemeral structured correction retry succeeds with new messageId -> emits fixed_message_id.
    let mut events_fixed = Vec::new();
    let reply_fixed = call(
        scripted(&[
            json!(["initialize", {}, {"protocolVersion": 1, "agentCapabilities": {"sessionCapabilities": {"resume": {}}}}]),
            json!(["session/resume", {"sessionId": ORIGINAL}, {"sessionId": ORIGINAL}]),
            prompt_step(r#"{"intent":"invalid"}"#, Some("msg-bad-1")),
            prompt_step(r#"{"intent":"reply","message":"fixed"}"#, Some("msg-fixed-2")),
        ]),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "plan",
            schema: Some(schema),
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::Resume {
            thread: ORIGINAL,
            session_model: None,
            model_override: false,
            effort_override: false,
        },
        None,
        &Cancellation::default(),
        |event| events_fixed.push(event),
    )
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&reply_fixed)?,
        json!({"intent": "reply", "message": "fixed"})
    );
    let fixed_statuses: Vec<&Value> = events_fixed
        .iter()
        .filter(|e| e["kind"] == "turn_status")
        .collect();
    assert_eq!(
        fixed_statuses,
        vec![&json!({
            "kind": "turn_status",
            "thread": ORIGINAL,
            "messageId": "msg-fixed-2",
            "status": "completed",
        })]
    );

    // 3. Correction retry omits messageId -> falls back to initial turn's message_id.
    let mut events_fallback_id = Vec::new();
    let reply_fallback_id = call(
        scripted(&[
            json!(["initialize", {}, {"protocolVersion": 1}]),
            json!(["session/new", {}, {"sessionId": ORIGINAL}]),
            prompt_step(r#"{"intent":"invalid"}"#, Some("msg-orig-1")),
            prompt_step(r#"{"intent":"reply","message":"fixed-no-id"}"#, None),
        ]),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "plan",
            schema: Some(schema),
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::New,
        None,
        &Cancellation::default(),
        |event| events_fallback_id.push(event),
    )
    .await?;
    assert_eq!(
        serde_json::from_str::<Value>(&reply_fallback_id)?,
        json!({"intent": "reply", "message": "fixed-no-id"})
    );
    let fallback_statuses: Vec<&Value> = events_fallback_id
        .iter()
        .filter(|e| e["kind"] == "turn_status")
        .collect();
    assert_eq!(
        fallback_statuses,
        vec![&json!({
            "kind": "turn_status",
            "thread": ORIGINAL,
            "messageId": "msg-orig-1",
            "status": "completed",
        })]
    );

    // 4. Ephemeral structured turn succeeds -> must NOT emit turn_status.
    let mut events_ephemeral = Vec::new();
    let _ = call(
        scripted(&[
            json!(["initialize", {}, {"protocolVersion": 1}]),
            json!(["session/new", {}, {"sessionId": ORIGINAL}]),
            prompt_step(
                r#"{"intent":"reply","message":"ephemeral"}"#,
                Some("msg-ephemeral-1"),
            ),
        ]),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "predict",
            schema: Some(schema),
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::Ephemeral,
        None,
        &Cancellation::default(),
        |event| events_ephemeral.push(event),
    )
    .await?;
    assert!(
        !events_ephemeral.iter().any(|e| e["kind"] == "turn_status"),
        "ephemeral turn must not emit turn_status: {events_ephemeral:?}"
    );

    // 5. Structured validation fails even after correction retry -> must NOT emit turn_status.
    let mut events_fail = Vec::new();
    let err = call(
        scripted(&[
            json!(["initialize", {}, {"protocolVersion": 1}]),
            json!(["session/new", {}, {"sessionId": ORIGINAL}]),
            prompt_step(r#"{"intent":"bad"}"#, Some("msg-fail-1")),
            prompt_step(r#"{"intent":"still-bad"}"#, Some("msg-fail-2")),
        ]),
        Invocation {
            dir: Path::new("."),
            system_prompt: None,
            prompt: "plan",
            schema: Some(schema),
            images: &[],
        },
        &RoleConfig::default(),
        AgentSession::New,
        None,
        &Cancellation::default(),
        |event| events_fail.push(event),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("JSON Schema"), "{err}");
    assert!(
        !events_fail.iter().any(|e| e["kind"] == "turn_status"),
        "failed validation must not emit turn_status: {events_fail:?}"
    );
    Ok(())
}
