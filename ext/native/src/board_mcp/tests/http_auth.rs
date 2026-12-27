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
