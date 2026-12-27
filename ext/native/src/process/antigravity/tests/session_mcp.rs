use super::*;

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
