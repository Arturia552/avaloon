use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn mcp_auth_raii_revocation_and_http_guards() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (endpoint, guard) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    assert!(endpoint.url().starts_with("http://127.0.0.1:"));
    assert!(endpoint.url().ends_with("/mcp"));
    assert_eq!(endpoint.token().len(), 64);
    assert!(format!("{endpoint:?}").contains("[REDACTED]"));
    assert!(!format!("{endpoint:?}").contains(endpoint.token()));
    assert_eq!(st.board_mcp.active_token_count(), 1);

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1.0"}
        }
    });

    // Missing or wrong bearer token -> 401.
    let (status, _) = mcp_post(&endpoint, Some(""), &init_req).await?;
    assert_eq!(status, 401);
    let (status, _) = mcp_post(&endpoint, Some("wrong-token"), &init_req).await?;
    assert_eq!(status, 401);

    // Non-loopback Origin -> 403.
    let addr = st.board_mcp_addr().expect("listening");
    let (status, _, _) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
            endpoint.bearer_header_value()
        ),
    )
    .await?;
    assert_eq!(status, 403);

    // GET /mcp with valid auth -> 405 Method Not Allowed per Streamable HTTP spec.
    let (status, head, _) = raw_http(
        addr,
        &format!(
            "GET /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
            endpoint.bearer_header_value()
        ),
    )
    .await?;
    assert_eq!(status, 405);
    assert!(head.contains("Allow: POST, DELETE"));

    // Valid initialize + notifications/initialized -> 200 / 202.
    let (status, body) = mcp_post(&endpoint, None, &init_req).await?;
    assert_eq!(status, 200);
    assert_eq!(body["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(body["result"]["serverInfo"]["name"], BOARD_MCP_SERVER_NAME);

    let (status, body) = mcp_post(
        &endpoint,
        None,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await?;
    assert_eq!(status, 202);
    assert!(body.is_null());

    // Chunked transfer encoding works cleanly.
    let chunk_payload = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "ping"
    }))?;
    let chunked_req = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        endpoint.bearer_header_value(),
        chunk_payload.len(),
        chunk_payload
    );
    let (status, _, resp) = raw_http(addr, &chunked_req).await?;
    assert_eq!(status, 200);
    let ping_json: Value = serde_json::from_str(&resp)?;
    assert_eq!(ping_json["result"], json!({}));

    // Explicit revoke immediately invalidates the token before Drop.
    let (ep_rev, guard_rev) =
        st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1").with_rev(7))?;
    assert_eq!(st.board_mcp.active_token_count(), 2);
    let (status, post_rev) = mcp_post(
        &ep_rev,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {"kind": "notice", "body": "explicit rev"}
            }
        }),
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(post_rev["result"]["structuredContent"]["post"]["rev"], 7);
    guard_rev.revoke();
    assert_eq!(st.board_mcp.active_token_count(), 1);
    let (status, _) = mcp_post(&ep_rev, None, &init_req).await?;
    assert_eq!(status, 401);

    // Dropping BoardTokenGuard immediately revokes the token.
    drop(guard);
    assert_eq!(st.board_mcp.active_token_count(), 0);
    let (status, _) = mcp_post(&endpoint, None, &init_req).await?;
    assert_eq!(status, 401);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_http_and_jsonrpc_error_matrix() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (ep, _guard) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let addr = st.board_mcp_addr().expect("bound addr");
    let auth = ep.bearer_header_value();

    // Loopback Origin is permitted.
    let ping_body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let (status, _, resp) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://localhost:5173\r\nAuthorization: {auth}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ping_body}",
            ping_body.len()
        ),
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&resp)?["result"], json!({}));

    // Wrong path -> 404.
    let (status, _, _) = raw_http(
        addr,
        &format!(
            "POST /wrong HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        ),
    )
    .await?;
    assert_eq!(status, 404);

    // Unsupported HTTP method -> 405; DELETE -> 204.
    let (status, head, _) = raw_http(
        addr,
        &format!(
            "PUT /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await?;
    assert_eq!(status, 405);
    assert!(head.contains("Allow: POST, DELETE"));

    let (status, _, _) = raw_http(
        addr,
        &format!(
            "DELETE /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await?;
    assert_eq!(status, 204);

    // Non-JSON Content-Type -> 415.
    let (status, _, _) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        ),
    )
    .await?;
    assert_eq!(status, 415);

    // Unsupported Transfer-Encoding -> 501.
    let (status, _, _) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nTransfer-Encoding: gzip\r\nConnection: close\r\n\r\n"
        ),
    )
    .await?;
    assert_eq!(status, 501);

    // Oversized Content-Length -> 413.
    let (status, _, _) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nContent-Length: 2097152\r\nConnection: close\r\n\r\n"
        ),
    )
    .await?;
    assert_eq!(status, 413);

    // Parse error (-32700).
    let (status, _, resp) = raw_http(
        addr,
        &format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nContent-Length: 4\r\nConnection: close\r\n\r\n{{bad"
        ),
    )
    .await?;
    assert_eq!(status, 400);
    assert_eq!(serde_json::from_str::<Value>(&resp)?["error"]["code"], -32700);

    // JSON-RPC invalid request cases (-32600).
    for invalid_payload in [
        json!([1, 2, 3]),
        json!({"jsonrpc": "1.0", "id": 1, "method": "ping"}),
        json!({"jsonrpc": "2.0", "id": 1}),
        json!({"jsonrpc": "2.0", "id": {"bad": true}, "method": "ping"}),
    ] {
        let (status, body) = mcp_post(&ep, None, &invalid_payload).await?;
        assert_eq!(status, 400, "payload={invalid_payload}");
        assert_eq!(body["error"]["code"], -32600, "payload={invalid_payload}");
    }

    // Client-to-server JSON-RPC response without method -> 202 Accepted.
    let (status, body) = mcp_post(
        &ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 9, "result": {"ok": true}}),
    )
    .await?;
    assert_eq!(status, 202);
    assert!(body.is_null());

    // Unsupported protocolVersion falls back to default supported version.
    let (status, body) = mcp_post(
        &ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": { "protocolVersion": "1999-01-01" }
        }),
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18");

    // Unknown method -> 200 with -32601.
    let (status, body) = mcp_post(
        &ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "unknown/method"}),
    )
    .await?;
    assert_eq!(status, 200);
    assert_eq!(body["error"]["code"], -32601);

    // Invalid tools/call params & unknown tool -> 200 with -32602.
    for bad_params in [
        json!("not-an-object"),
        json!({}),
        json!({"name": "board_read", "arguments": "not-an-object"}),
        json!({"name": "drop_database", "arguments": {}}),
    ] {
        let (status, body) = mcp_post(
            &ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": bad_params
            }),
        )
        .await?;
        assert_eq!(status, 200, "params={bad_params}");
        assert_eq!(body["error"]["code"], -32602, "params={bad_params}");
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tool_names_and_schemas_avoid_acp_forbidden_input_keys() -> Result<()> {
    const ACP_FORBIDDEN_INPUT_KEYS: &[&str] = &[
        "CommandLine",
        "command",
        "cmd",
        "TargetFile",
        "Path",
        "file_path",
        "path",
        "AbsolutePath",
    ];
    for expected in [
        "board_read",
        "board_post",
        "board_sleep",
        "memory_read",
        "memory_propose",
        "context_search",
        "context_read",
    ] {
        assert!(
            BOARD_MCP_TOOL_NAMES.contains(&expected),
            "missing {expected} in BOARD_MCP_TOOL_NAMES"
        );
    }

    let (_dir, st) = setup_board_state()?;
    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (worker_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g3) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    for ep in [&coord_ep, &worker_ep, &obs_ep] {
        let (_, res) = mcp_post(
            ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await?;
        for tool in res["result"]["tools"].as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            assert!(
                BOARD_MCP_TOOL_NAMES.contains(&name),
                "tool {name} must be in BOARD_MCP_TOOL_NAMES"
            );
            let props = tool["inputSchema"]["properties"].as_object().unwrap();
            for forbidden in ACP_FORBIDDEN_INPUT_KEYS {
                assert!(
                    !props.contains_key(*forbidden),
                    "tool {name} schema must not expose ACP forbidden key {forbidden}"
                );
            }
        }
    }

    // Passing forbidden top-level keys such as path or file_path to board_post is rejected.
    for key in ["path", "file_path"] {
        let (_, res) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {
                        "kind": "status",
                        "body": "should fail",
                        key: "README.md"
                    }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], true, "key={key}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_keep_alive_and_post_circuit_breaker_emit_hook_event() -> Result<()> {
    struct CaptureHook(Mutex<Vec<BoardEvent>>);
    impl BoardEventHook for CaptureHook {
        fn on_board_event(&self, _st: &Arc<State>, event: BoardEvent) {
            self.0.lock().expect("hook lock").push(event);
        }
    }

    let (_dir, st) = setup_board_state()?;
    let hook = Arc::new(CaptureHook(Mutex::default()));
    st.set_board_event_hook(hook.clone());

    let (ep, _guard) = st.register_board_token(
        BoardTokenSpec::worker(
            "/repo",
            "s1",
            "t-wt",
            "impl",
            "att-wt",
            TaskWorkspace::Worktree,
        )
        .with_limits(BoardCircuitLimits {
            max_posts_per_task: 1,
            ..Default::default()
        }),
    )?;

    // Send initialize + notifications/initialized + two board_post calls on one keep-alive socket.
    let addr = st.board_mcp_addr().expect("bound addr");
    let auth = ep.bearer_header_value();
    let reqs = [
        (
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-06-18"}
            }),
            false,
        ),
        (
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            false,
        ),
        (
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {"kind": "status", "body": "first post"}
                }
            }),
            false,
        ),
        (
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {"kind": "status", "body": "trips breaker"}
                }
            }),
            true,
        ),
    ];

    let mut stream = TcpStream::connect(addr).await?;
    let mut responses = Vec::new();
    let mut read_buf = Vec::new();
    for (payload, close) in reqs {
        let body = serde_json::to_string(&payload)?;
        let conn = if close { "close" } else { "keep-alive" };
        let raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {conn}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(raw.as_bytes()).await?;
        stream.flush().await?;

        // Read one complete HTTP response from the persistent connection.
        let head_end = loop {
            if let Some(pos) = find_header_end(&read_buf) {
                break pos;
            }
            let mut tmp = [0u8; 4096];
            let n = stream.read(&mut tmp).await?;
            assert!(n > 0, "unexpected EOF waiting for HTTP response head");
            read_buf.extend_from_slice(&tmp[..n]);
        };
        let head = String::from_utf8(read_buf[..head_end].to_vec())?;
        read_buf.drain(..head_end + 4);
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap();
        let content_len: usize = head
            .lines()
            .skip(1)
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while read_buf.len() < content_len {
            let mut tmp = [0u8; 4096];
            let n = stream.read(&mut tmp).await?;
            assert!(n > 0, "unexpected EOF waiting for HTTP response body");
            read_buf.extend_from_slice(&tmp[..n]);
        }
        let resp_body = read_buf[..content_len].to_vec();
        read_buf.drain(..content_len);
        let parsed = if resp_body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&resp_body)?
        };
        responses.push((status, parsed));
    }

    assert_eq!(responses[0].0, 200);
    assert_eq!(responses[1].0, 202);
    assert_eq!(responses[2].0, 200);
    assert_eq!(responses[2].1["result"]["isError"], false);
    assert_eq!(responses[3].0, 200);
    assert_eq!(responses[3].1["result"]["isError"], true);
    assert!(
        responses[3].1["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("熔断")
    );

    let events = hook.0.lock().expect("hook lock").clone();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BoardEvent::PostCreated { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BoardEvent::CircuitBreakerTripped { .. }))
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_and_state_drop_reclaim_listener_and_revoke_tokens() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (ep, _guard) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let addr = st.board_mcp_addr().expect("bound addr");

    crate::bridge::shutdown_state(&st);
    assert_eq!(st.board_mcp_addr(), None);
    assert_eq!(st.board_mcp.active_token_count(), 0);
    assert!(
        st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))
            .is_err()
    );
    // Listener closes asynchronously on abort/cancel.
    let mut closed = false;
    for _ in 0..40 {
        if TcpStream::connect(addr).await.is_err() {
            closed = true;
            break;
        }
        time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        closed,
        "listener should close after shutdown_state: {}",
        ep.url()
    );

    // Separate state reclaimed automatically via State::drop without holding Arc cycle.
    let (_dir2, st2) = setup_board_state()?;
    let (_ep2, _guard2) =
        st2.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let addr2 = st2.board_mcp_addr().expect("bound addr2");
    let weak = Arc::downgrade(&st2);
    drop(st2);
    assert!(
        weak.upgrade().is_none(),
        "board MCP must not hold strong Arc<State>"
    );
    let mut closed2 = false;
    for _ in 0..40 {
        if TcpStream::connect(addr2).await.is_err() {
            closed2 = true;
            break;
        }
        time::sleep(Duration::from_millis(25)).await;
    }
    assert!(closed2, "listener should close on State::drop");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tool_definitions_mark_only_core_board_tools_always_load() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (coord_ro_ep, _g2) =
        st.register_board_token(BoardTokenSpec::coordinator_readonly("/repo", "s1"))?;
    let (worker_ep, _g3) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g4) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    let mut seen = std::collections::HashSet::new();
    for ep in [&coord_ep, &coord_ro_ep, &worker_ep, &obs_ep] {
        let (status, res) = mcp_post(
            ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await?;
        assert_eq!(status, 200);
        let tools = res["result"]["tools"]
            .as_array()
            .expect("tools array in tools/list");
        assert!(!tools.is_empty());
        for tool in tools {
            let name = tool["name"].as_str().expect("tool name");
            if matches!(name, "board_read" | "board_post" | "board_sleep") {
                assert_eq!(
                    tool["_meta"]["antigravity/alwaysLoad"],
                    json!(true),
                    "core board tool {name} must carry _meta.antigravity/alwaysLoad = true"
                );
            } else {
                assert!(
                    tool.get("_meta").is_none(),
                    "non-core tool {name} must not force _meta.antigravity/alwaysLoad"
                );
            }
            seen.insert(name.to_owned());
        }
    }

    let expected: std::collections::HashSet<String> = BOARD_MCP_TOOL_NAMES
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(seen, expected);
    Ok(())
}
