//! Unit and integration tests for the loopback Streamable HTTP board & memory MCP server.

use super::{
    BOARD_MCP_SERVER_NAME, BOARD_MCP_TOOL_NAMES, BoardMcpEndpoint, BoardTokenSpec,
    http::find_header_end,
    tools::{MAX_READ_IMAGE_BLOCKS, collect_read_images_with_limits},
};
use crate::{
    repo::{
        TaskWorkspace,
        board::{
            self, BoardAuthorKind, BoardCircuitLimits, BoardEvent, BoardEventHook, BoardPostInput,
            BoardPostKind,
        },
        memory::{
            self, CreateRepoMemoryInput, MAX_PENDING_PROPOSALS_PER_REPO, RepoMemoryKind,
            RepoMemoryStatus,
        },
    },
    state::State,
};
use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, Rgb, RgbImage};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    fs,
    io::Cursor,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time,
};

fn setup_board_state() -> Result<(tempfile::TempDir, Arc<State>)> {
    setup_board_state_with_root("/repo")
}

fn setup_board_state_with_root(root: &str) -> Result<(tempfile::TempDir, Arc<State>)> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES(?1)", [root])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s1', ?1, 'mcp test', 'running', 3, 'main', 'base1')",
            [root],
        )?;
        for (id, key, ws, attempt) in [
            ("t-ro", "audit", "readonly", "att-ro"),
            ("t-direct", "patch", "direct", "att-direct"),
            ("t-wt", "impl", "worktree", "att-wt"),
        ] {
            let def = json!({
                "key": key,
                "title": key,
                "delivery": format!("deliver {key}"),
                "dependsOn": [],
                "paths": [],
                "reusePaths": [],
                "reuseAttempt": null,
                "workspace": ws
            })
            .to_string();
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, enabled, current_attempt)
                 VALUES(?1, 's1', ?2, ?3, 0, 'running', 1, ?4)",
                params![id, key, def, attempt],
            )?;
        }
        Ok(())
    })?;
    Ok((dir, st))
}

fn sample_png_bytes(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
    let img = RgbImage::from_pixel(width, height, Rgb(color));
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .expect("encode test png");
    out.into_inner()
}

fn sample_dithered_gradient_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = RgbImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let h = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(2_246_822_519)) >> 24;
        let r = ((x * 200 / width) as u8).saturating_add((h & 7) as u8);
        let g = ((y * 200 / height) as u8).saturating_add(((h >> 3) & 7) as u8);
        let b = 120u8.saturating_add(((h >> 6) & 7) as u8);
        *px = Rgb([r, g, b]);
    }
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .expect("encode dithered test png");
    out.into_inner()
}

async fn raw_http(addr: SocketAddr, request: &str) -> Result<(u16, String, String)> {
    let mut stream = TcpStream::connect(addr).await?;
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let text = String::from_utf8(raw)?;
    let (head, body) = text
        .split_once("\r\n\r\n")
        .context("missing HTTP header terminator")?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .context("invalid HTTP status line")?;
    Ok((status, head.to_owned(), body.to_owned()))
}

async fn mcp_post(
    endpoint: &BoardMcpEndpoint,
    token_override: Option<&str>,
    payload: &Value,
) -> Result<(u16, Value)> {
    let url = url::Url::parse(endpoint.url())?;
    let addr = SocketAddr::new(
        url.host_str().context("host")?.parse()?,
        url.port().context("port")?,
    );
    let body = serde_json::to_string(payload)?;
    let auth = match token_override {
        Some("") => String::new(),
        Some(tok) => format!("Authorization: Bearer {tok}\r\n"),
        None => format!("Authorization: {}\r\n", endpoint.bearer_header_value()),
    };
    let req = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        url.path(),
        body.len()
    );
    let (status, _head, resp_body) = raw_http(addr, &req).await?;
    let parsed = if resp_body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&resp_body)?
    };
    Ok((status, parsed))
}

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
async fn mcp_tools_roundtrip_permissions_three_workspaces_and_hooks() -> Result<()> {
    struct CaptureHook(Mutex<Vec<BoardEvent>>);
    impl BoardEventHook for CaptureHook {
        fn on_board_event(&self, _st: &Arc<State>, event: BoardEvent) {
            self.0.lock().expect("hook lock").push(event);
        }
    }

    let (_dir, st) = setup_board_state()?;
    let hook = Arc::new(CaptureHook(Mutex::default()));
    st.set_board_event_hook(hook.clone());

    let (coord_ep, _coord_guard) =
        st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (ro_ep, _ro_guard) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-ro",
        "audit",
        "att-ro",
        TaskWorkspace::Readonly,
    ))?;
    let (direct_ep, _direct_guard) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-direct",
        "patch",
        "att-direct",
        TaskWorkspace::Direct,
    ))?;
    let (wt_ep, _wt_guard) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _obs_guard) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // All tokens share the single loopback server address.
    assert_eq!(coord_ep.url(), ro_ep.url());
    assert_eq!(ro_ep.url(), direct_ep.url());
    assert_eq!(direct_ep.url(), wt_ep.url());

    // tools/list reflects role capabilities.
    let (_, coord_tools) = mcp_post(
        &coord_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await?;
    let coord_names: Vec<&str> = coord_tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        coord_names,
        vec!["board_read", "board_post", "memory_read", "memory_propose"]
    );

    let (_, obs_tools) = mcp_post(
        &obs_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await?;
    let obs_names: Vec<&str> = obs_tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(obs_names, vec!["board_read", "memory_read"]);

    for worker_ep in [&ro_ep, &direct_ep, &wt_ep] {
        let (_, worker_tools) = mcp_post(
            worker_ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await?;
        let names: Vec<&str> = worker_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec!["board_read", "board_post", "board_sleep", "memory_read"]
        );
    }

    // Coordinator posts a pinned decision; cannot call board_sleep.
    let (_, post_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "decision",
                    "body": "API v2 frozen",
                    "mentions": ["@audit", "impl"],
                    "pinned": true
                }
            }
        }),
    )
    .await?;
    assert_eq!(post_res["result"]["isError"], false);
    let p1_id = post_res["result"]["structuredContent"]["post"]["id"]
        .as_i64()
        .unwrap();
    assert_eq!(
        post_res["result"]["structuredContent"]["post"]["authorKey"],
        "coordinator"
    );
    assert_eq!(
        post_res["result"]["structuredContent"]["post"]["pinned"],
        true
    );

    let (_, coord_sleep_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "board_sleep",
                "arguments": { "reason": "not allowed" }
            }
        }),
    )
    .await?;
    assert_eq!(coord_sleep_res["result"]["isError"], true);

    // Observer can read (without advancing cursor) but cannot post or sleep.
    let (_, obs_read) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(obs_read["result"]["isError"], false);
    assert_eq!(
        obs_read["result"]["structuredContent"]["posts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (_, obs_advance) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": { "advanceCursor": true } }
        }),
    )
    .await?;
    assert_eq!(obs_advance["result"]["isError"], true);

    let (_, obs_post) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": { "kind": "status", "body": "denied" }
            }
        }),
    )
    .await?;
    assert_eq!(obs_post["result"]["isError"], true);

    // Workers across all three workspace tiers cannot pin, post decision, or spoof identity fields.
    for (ep, expected_key, expected_attempt) in [
        (&ro_ep, "audit", "att-ro"),
        (&direct_ep, "patch", "att-direct"),
        (&wt_ep, "impl", "att-wt"),
    ] {
        let (_, deny_pin) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": { "kind": "status", "body": "try pin", "pinned": true }
                }
            }),
        )
        .await?;
        assert_eq!(deny_pin["result"]["isError"], true);

        let (_, deny_decision) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": { "kind": "decision", "body": "try decision" }
                }
            }),
        )
        .await?;
        assert_eq!(deny_decision["result"]["isError"], true);

        let (_, deny_spoof) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": { "kind": "status", "body": "spoof", "authorKey": "coordinator" }
                }
            }),
        )
        .await?;
        assert_eq!(deny_spoof["result"]["isError"], true);

        // Legitimate worker post binds identity from token.
        let (_, ok_post) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {
                        "kind": "handoff",
                        "body": format!("handoff from {expected_key}"),
                        "replyTo": p1_id
                    }
                }
            }),
        )
        .await?;
        assert_eq!(ok_post["result"]["isError"], false);
        assert_eq!(
            ok_post["result"]["structuredContent"]["post"]["authorKey"],
            expected_key
        );
        assert_eq!(
            ok_post["result"]["structuredContent"]["post"]["authorAttempt"],
            expected_attempt
        );
    }

    // Worktree worker reads incrementally (advances cursor) and calls board_sleep.
    let (_, wt_read) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(wt_read["result"]["isError"], false);
    let latest_id = wt_read["result"]["structuredContent"]["latestPostId"]
        .as_i64()
        .unwrap();
    assert_eq!(
        wt_read["result"]["structuredContent"]["cursorPostId"],
        json!(latest_id)
    );

    // Sleep with stale watermark (0) aborts with missed posts.
    let (_, abort_sleep) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "board_sleep",
                "arguments": {
                    "afterPostId": 0,
                    "reason": "waiting for contract",
                    "waitFor": ["coordinator"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(abort_sleep["result"]["isError"], false);
    assert_eq!(
        abort_sleep["result"]["structuredContent"]["status"],
        "abortedNewPosts"
    );

    // Sleep using current cursor succeeds.
    let (_, ok_sleep) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {
                "name": "board_sleep",
                "arguments": {
                    "reason": "waiting for audit reply",
                    "waitFor": ["audit"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(ok_sleep["result"]["isError"], false);
    assert_eq!(ok_sleep["result"]["structuredContent"]["status"], "sleeping");
    assert_eq!(
        ok_sleep["result"]["structuredContent"]["cursor"]["sleepAfterPostId"],
        json!(latest_id)
    );

    // Verify post & sleep events reached the mounted BoardEventHook.
    let events = hook.0.lock().expect("hook lock").clone();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BoardEvent::PostCreated { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BoardEvent::SleepIntentAborted { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BoardEvent::SleepIntentRecorded { .. }))
    );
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
async fn mcp_board_post_attachments_sandbox_and_workspace_resolution() -> Result<()> {
    let outer = tempfile::tempdir()?;
    let repo_root = outer.path().join("repo");
    let wt_dir = outer.path().join("wt-impl");
    let outside_dir = outer.path().join("outside");
    fs::create_dir_all(repo_root.join("screenshots"))?;
    fs::create_dir_all(repo_root.join(".git"))?;
    fs::create_dir_all(wt_dir.join("artifacts"))?;
    fs::create_dir_all(wt_dir.join(".git"))?;
    fs::create_dir_all(&outside_dir)?;

    let repo_png = repo_root.join("screenshots").join("coord.png");
    let repo_txt = repo_root.join("notes.txt");
    let repo_git = repo_root.join(".git").join("config");
    let wt_png = wt_dir.join("artifacts").join("worker.png");
    let wt_log = wt_dir.join("build.log");
    let wt_git = wt_dir.join(".git").join("HEAD");
    let outside_secret = outside_dir.join("secret.txt");

    fs::write(&repo_png, sample_png_bytes(16, 16, [20, 100, 200]))?;
    fs::write(&repo_txt, "repo line1\r\nrepo line2")?;
    fs::write(&repo_git, "[core]\n\trepositoryformatversion = 0\n")?;
    fs::write(&wt_png, sample_png_bytes(12, 12, [200, 50, 40]))?;
    fs::write(&wt_log, "ok\n")?;
    fs::write(&wt_git, "ref: refs/heads/main\n")?;
    fs::write(&outside_secret, "do not leak")?;

    let repo_str = repo_root.to_string_lossy().into_owned();
    let wt_str = wt_dir.to_string_lossy().into_owned();
    let (_state_dir, st) = setup_board_state_with_root(&repo_str)?;

    // Bind t-wt to isolated worktree dir; leave t-direct with NULL dir (fallback to repo root).
    st.write_silent(|db| {
        db.execute("UPDATE tasks SET dir = ?1 WHERE id = 't-wt'", [&wt_str])?;
        Ok(())
    })?;

    let (coord_ep, _g1) =
        st.register_board_token(BoardTokenSpec::coordinator(&repo_str, "s1"))?;
    let (wt_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        &repo_str,
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (fallback_ep, _g3) = st.register_board_token(BoardTokenSpec::worker(
        &repo_str,
        "s1",
        "t-direct",
        "patch",
        "att-direct",
        TaskWorkspace::Direct,
    ))?;
    let (obs_ep, _g4) =
        st.register_board_token(BoardTokenSpec::observer(&repo_str, "s1", "reviewer"))?;

    // Coordinator attaches relative PNG and absolute text file inside repo_root.
    let (_, coord_post) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "contract",
                    "body": "UI spec attached",
                    "attachments": [
                        "screenshots/coord.png",
                        repo_txt.to_string_lossy()
                    ]
                }
            }
        }),
    )
    .await?;
    assert_eq!(coord_post["result"]["isError"], false, "{coord_post}");
    let coord_atts = coord_post["result"]["structuredContent"]["post"]["attachments"]
        .as_array()
        .unwrap();
    assert_eq!(coord_atts.len(), 2);
    assert!(
        coord_atts[0]["path"]
            .as_str()
            .unwrap()
            .starts_with(board::BOARD_FILE_PREFIX)
    );
    assert_eq!(coord_atts[0]["name"], "coord.png");
    assert_eq!(coord_atts[0]["mime"], "image/png");
    assert_eq!(coord_atts[1]["name"], "notes.txt");
    assert_eq!(coord_atts[1]["mime"], "text/plain");

    // Worktree worker attaches files inside tasks.dir (relative and absolute).
    let (_, wt_post) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "handoff",
                    "body": "worktree screenshot",
                    "attachments": [
                        "artifacts/worker.png",
                        wt_log.to_string_lossy()
                    ]
                }
            }
        }),
    )
    .await?;
    assert_eq!(wt_post["result"]["isError"], false, "{wt_post}");
    let wt_atts = wt_post["result"]["structuredContent"]["post"]["attachments"]
        .as_array()
        .unwrap();
    assert_eq!(wt_atts.len(), 2);
    assert_eq!(wt_atts[0]["name"], "worker.png");
    assert_eq!(wt_atts[1]["name"], "build.log");

    // Worker without tasks.dir falls back to record.root cleanly.
    let (_, fallback_post) = mcp_post(
        &fallback_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "status",
                    "body": "fallback root attachment",
                    "attachments": ["notes.txt"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(fallback_post["result"]["isError"], false, "{fallback_post}");
    assert_eq!(
        fallback_post["result"]["structuredContent"]["post"]["attachments"][0]["name"],
        "notes.txt"
    );

    // Worktree worker cannot reach outside tasks.dir into repo_root, parent dir, .git, dirs, or internal handles.
    let mut blocked_paths = vec![
        repo_txt.to_string_lossy().into_owned(),
        "../outside/secret.txt".into(),
        outside_secret.to_string_lossy().into_owned(),
        ".git/HEAD".into(),
        "artifacts".into(),
        "board-file:injected".into(),
        "repo-file:injected".into(),
    ];

    let link_path = wt_dir.join("escape.txt");
    #[cfg(unix)]
    let link_created = std::os::unix::fs::symlink(&outside_secret, &link_path).is_ok();
    #[cfg(windows)]
    let link_created = std::os::windows::fs::symlink_file(&outside_secret, &link_path).is_ok();
    if link_created {
        blocked_paths.push("escape.txt".into());
    }

    for bad_path in blocked_paths {
        let (_, denied) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {
                        "kind": "status",
                        "body": "sandbox probe",
                        "attachments": [bad_path]
                    }
                }
            }),
        )
        .await?;
        assert_eq!(
            denied["result"]["isError"], true,
            "sandbox must reject path: {bad_path}"
        );
    }

    // Coordinator is also blocked from .git, outside files, and >16 attachments.
    for bad_path in [
        ".git/config".to_owned(),
        outside_secret.to_string_lossy().into_owned(),
        "../outside/secret.txt".to_owned(),
    ] {
        let (_, denied) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "board_post",
                    "arguments": {
                        "kind": "notice",
                        "body": "coord sandbox probe",
                        "attachments": [bad_path]
                    }
                }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true, "coord bad={bad_path}");
    }

    let too_many: Vec<&str> = vec!["notes.txt"; board::MAX_BOARD_ATTACHMENTS + 1];
    let (_, denied_many) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "notice",
                    "body": "too many",
                    "attachments": too_many
                }
            }
        }),
    )
    .await?;
    assert_eq!(denied_many["result"]["isError"], true);

    // Observer is denied board_post even with valid attachment paths.
    let (_, obs_denied) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "status",
                    "body": "observer post",
                    "attachments": ["notes.txt"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(obs_denied["result"]["isError"], true);

    // Exactly the 3 valid posts exist in DB.
    let total_posts = st.read_snapshot(|db| Ok(board::list_all_posts(db, "s1")?.len()))?;
    assert_eq!(total_posts, 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_board_read_attachment_metadata_and_bounded_images() -> Result<()> {
    let repo_dir = tempfile::tempdir()?;
    let mut png_paths = Vec::new();
    let mut png_raws = Vec::new();
    for idx in 0..(MAX_READ_IMAGE_BLOCKS + 2) {
        let name = format!("shot-{idx}.png");
        let raw = sample_png_bytes(16, 16, [idx as u8 * 30, 80, 180]);
        fs::write(repo_dir.path().join(&name), &raw)?;
        png_paths.push(name);
        png_raws.push(raw);
    }
    fs::write(repo_dir.path().join("summary.txt"), "plain text attachment")?;

    let repo_str = repo_dir.path().to_string_lossy().into_owned();
    let (_state_dir, st) = setup_board_state_with_root(&repo_str)?;
    let (coord_ep, _g1) =
        st.register_board_token(BoardTokenSpec::coordinator(&repo_str, "s1"))?;
    let (obs_ep, _g2) =
        st.register_board_token(BoardTokenSpec::observer(&repo_str, "s1", "reviewer"))?;

    // Post 1: 3 images + 1 text attachment.
    let (_, p1) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "board_post",
                "arguments": {
                    "kind": "status",
                    "body": "batch 1",
                    "attachments": [png_paths[0], "summary.txt", png_paths[1], png_paths[2]]
                }
            }
        }),
    )
    .await?;
    assert_eq!(p1["result"]["isError"], false);

    // Post 2: 3 more images (total 6 images across posts > MAX_READ_IMAGE_BLOCKS = 4).
    let (_, p2) = mcp_post(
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
                    "body": "batch 2",
                    "attachments": [png_paths[3], png_paths[4], png_paths[5]]
                }
            }
        }),
    )
    .await?;
    assert_eq!(p2["result"]["isError"], false);

    // Default board_read returns attachment metadata only (1 text block, 0 image blocks).
    let (_, default_read) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(default_read["result"]["isError"], false);
    let default_content = default_read["result"]["content"].as_array().unwrap();
    assert_eq!(default_content.len(), 1);
    assert_eq!(default_content[0]["type"], "text");
    assert!(
        default_read["result"]["structuredContent"]
            .get("includedImages")
            .is_none()
    );
    assert_eq!(
        default_read["result"]["structuredContent"]["posts"][0]["attachments"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    // board_read with includeImages=true appends bounded MCP image blocks and omits text files.
    let (_, img_read) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": { "includeImages": true } }
        }),
    )
    .await?;
    assert_eq!(img_read["result"]["isError"], false);
    let content = img_read["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1 + MAX_READ_IMAGE_BLOCKS);
    assert_eq!(content[0]["type"], "text");
    for (idx, block) in content[1..].iter().enumerate() {
        assert_eq!(block["type"], "image");
        assert_eq!(block["mimeType"], "image/png");
        let decoded = STANDARD.decode(block["data"].as_str().unwrap())?;
        assert_eq!(decoded, png_raws[idx]);
    }
    let included = img_read["result"]["structuredContent"]["includedImages"]
        .as_array()
        .unwrap();
    assert_eq!(included.len(), MAX_READ_IMAGE_BLOCKS);
    assert_eq!(included[0]["name"], "shot-0.png");
    assert_eq!(included[1]["name"], "shot-1.png");
    assert_eq!(included[2]["name"], "shot-2.png");
    assert_eq!(included[3]["name"], "shot-3.png");
    assert_eq!(img_read["result"]["structuredContent"]["omittedImages"], 2);

    // Byte budget cap, thumbnail downscaling fallback, and cross-session isolation.
    let big_png = sample_dithered_gradient_png(1280, 320);
    let big_raw_len = big_png.len();
    let big_post_id = st.write_silent(|db| {
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', ?1, 'other session', 'running', 1, 'main', 'base1')",
            [&repo_str],
        )?;
        let big_file = board::attachments::validate_attachment_bytes("big.png", "", big_png)?;
        let post = board::create_post_with_attachments(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "large image".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &[big_file],
            &BoardCircuitLimits::default(),
        )?;
        Ok(post.id)
    })?;

    st.read_snapshot(|db| {
        let posts = board::list_all_posts(db, "s1")?;
        let big_post = posts
            .iter()
            .find(|p| p.id == big_post_id)
            .cloned()
            .context("big post missing")?;

        // When raw image exceeds max_single_bytes, thumbnail downscaling succeeds within budget.
        let downscaled = collect_read_images_with_limits(
            db,
            "s1",
            std::slice::from_ref(&big_post),
            4,
            big_raw_len.saturating_sub(1),
            512 * 1024,
        )?;
        assert_eq!(downscaled.blocks.len(), 1);
        assert_eq!(downscaled.omitted, 0);
        assert_eq!(downscaled.blocks[0]["mimeType"], "image/jpeg");
        assert!(
            downscaled.included[0]["bytes"].as_u64().unwrap() < big_raw_len as u64,
            "expected downscaled thumbnail bytes < raw len"
        );

        // When remaining total byte budget is tiny, even thumbnails are omitted safely.
        let tight = collect_read_images_with_limits(db, "s1", &[big_post.clone()], 4, 16, 16)?;
        assert!(tight.blocks.is_empty());
        assert_eq!(tight.omitted, 1);

        // Cross-session query cannot read s1's board-file:<id> attachment.
        let cross = collect_read_images_with_limits(
            db,
            "s2",
            &[big_post],
            4,
            4 * 1024 * 1024,
            4 * 1024 * 1024,
        )?;
        assert!(cross.blocks.is_empty());
        assert_eq!(cross.omitted, 1);
        Ok(())
    })?;

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_memory_read_and_propose_permissions_dedup_and_pending_cap() -> Result<()> {
    let (_dir, st) = setup_board_state()?;

    let (active_arch_id, other_repo_mem_id, s1_post_id, s2_post_id) = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', '/repo', 'second session', 'running', 1, 'main', 'base1')",
            [],
        )?;

        let p1 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "schema contract".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        let p2 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s2".into(),
                rev: None,
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: String::new(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "other session post".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;

        let m_active_pin = memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Architecture,
                title: "Thin facade modules".into(),
                body: "Split large modules into thin facades.".into(),
                tags: vec!["rust".into(), "layout".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Pitfall,
                title: "Avoid top-level path arg".into(),
                body: "ACP forbids top-level path/file_path keys.".into(),
                tags: vec!["acp".into()],
                pinned: false,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Convention,
                title: "Archived note".into(),
                body: "Old rule no longer active.".into(),
                tags: vec!["legacy".into()],
                pinned: false,
                status: Some(RepoMemoryStatus::Archived),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        let other_mem = memory::create(
            db,
            "/other-repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Decision,
                title: "Other repo secret".into(),
                body: "Must never leak to /repo.".into(),
                tags: vec!["other".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        Ok((m_active_pin.id, other_mem.id, p1.id, p2.id))
    })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (ro_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-ro",
        "audit",
        "att-ro",
        TaskWorkspace::Readonly,
    ))?;
    let (direct_ep, _g3) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-direct",
        "patch",
        "att-direct",
        TaskWorkspace::Direct,
    ))?;
    let (wt_ep, _g4) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g5) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // All principals can call memory_read; default returns active /repo memories only.
    for ep in [&coord_ep, &ro_ep, &direct_ep, &wt_ep, &obs_ep] {
        let (_, res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "memory_read", "arguments": {} }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false);
        assert_eq!(res["result"]["structuredContent"]["count"], 2);
        assert_eq!(res["result"]["structuredContent"]["pendingProposalCount"], 0);
        let mems = res["result"]["structuredContent"]["memories"]
            .as_array()
            .unwrap();
        assert!(mems.iter().all(|m| m["root"] == "/repo"));
        assert!(mems.iter().all(|m| m["status"] == "active"));
    }

    // Filters on memory_read work and unknown root parameter is rejected.
    let (_, filtered) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "memory_read",
                "arguments": {
                    "kinds": ["pitfall"],
                    "tag": "#ACP",
                    "search": "forbids"
                }
            }
        }),
    )
    .await?;
    assert_eq!(filtered["result"]["isError"], false);
    assert_eq!(filtered["result"]["structuredContent"]["count"], 1);
    assert_eq!(
        filtered["result"]["structuredContent"]["memories"][0]["title"],
        "Avoid top-level path arg"
    );

    let (_, pinned_only) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "memory_read",
                "arguments": { "pinnedOnly": true }
            }
        }),
    )
    .await?;
    assert_eq!(pinned_only["result"]["structuredContent"]["count"], 1);
    assert_eq!(
        pinned_only["result"]["structuredContent"]["memories"][0]["id"],
        active_arch_id
    );

    let (_, bad_root_arg) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "memory_read",
                "arguments": { "root": "/other-repo" }
            }
        }),
    )
    .await?;
    assert_eq!(bad_root_arg["result"]["isError"], true);

    // Workers (all 3 workspaces) and Observer are denied memory_propose.
    for ep in [&ro_ep, &direct_ep, &wt_ep, &obs_ep] {
        let (_, denied) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "memory_propose",
                    "arguments": {
                        "kind": "convention",
                        "title": "Unauthorized proposal",
                        "body": "Workers cannot propose memories."
                    }
                }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true);
    }
    assert_eq!(
        st.read_snapshot(|db| memory::pending_proposal_count(db, "/repo"))?,
        0
    );

    // Coordinator proposes a memory with sourcePostId & supersedesId; sequence increments.
    let seq_before: i64 =
        st.read_snapshot(|db| Ok(db.query_row("SELECT n FROM sequence", [], |r| r.get(0))?))?;
    let (_, proposed) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "contract",
                    "title": "Board MCP tool names",
                    "body": "Keep BOARD_MCP_TOOL_NAMES synced with ACP whitelist.",
                    "tags": ["#MCP", "acp"],
                    "sourcePostId": s1_post_id,
                    "supersedesId": active_arch_id
                }
            }
        }),
    )
    .await?;
    assert_eq!(proposed["result"]["isError"], false, "{proposed}");
    let prop_mem = &proposed["result"]["structuredContent"]["memory"];
    let prop_id = prop_mem["id"].as_str().unwrap().to_owned();
    assert_eq!(prop_mem["status"], "proposed");
    assert_eq!(prop_mem["pinned"], false);
    assert_eq!(prop_mem["authorKind"], "coordinator");
    assert_eq!(prop_mem["authorKey"], "coordinator");
    assert_eq!(prop_mem["sourceSessionId"], "s1");
    assert_eq!(prop_mem["sourcePostId"], s1_post_id);
    assert_eq!(prop_mem["supersedesId"], active_arch_id);
    assert_eq!(prop_mem["tags"], json!(["mcp", "acp"]));
    assert_eq!(
        proposed["result"]["structuredContent"]["pendingProposalCount"],
        1
    );
    assert_eq!(
        proposed["result"]["structuredContent"]["maxPendingProposals"],
        MAX_PENDING_PROPOSALS_PER_REPO
    );
    let seq_after: i64 =
        st.read_snapshot(|db| Ok(db.query_row("SELECT n FROM sequence", [], |r| r.get(0))?))?;
    assert!(seq_after > seq_before, "memory_propose must notify state");

    // memory_read with includeProposed=true surfaces the proposed entry; default hides it.
    let (_, with_proposed) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": { "name": "memory_read", "arguments": { "includeProposed": true } }
        }),
    )
    .await?;
    assert_eq!(with_proposed["result"]["structuredContent"]["count"], 3);
    assert_eq!(
        with_proposed["result"]["structuredContent"]["pendingProposalCount"],
        1
    );

    // Identical pending proposal (case-insensitive title) deduplicates idempotently.
    let (_, deduped) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "contract",
                    "title": "board mcp tool names",
                    "body": "Keep BOARD_MCP_TOOL_NAMES synced with ACP whitelist."
                }
            }
        }),
    )
    .await?;
    assert_eq!(deduped["result"]["isError"], false);
    assert_eq!(
        deduped["result"]["structuredContent"]["memory"]["id"],
        prop_id
    );
    assert_eq!(
        deduped["result"]["structuredContent"]["pendingProposalCount"],
        1
    );

    // Cross-session sourcePostId, cross-repo supersedesId, and spoofed fields are rejected.
    for bad_args in [
        json!({
            "kind": "contract",
            "title": "cross session post",
            "body": "bad ref",
            "sourcePostId": s2_post_id
        }),
        json!({
            "kind": "contract",
            "title": "cross repo supersedes",
            "body": "bad ref",
            "supersedesId": other_repo_mem_id
        }),
        json!({
            "kind": "contract",
            "title": "spoof status",
            "body": "bad field",
            "status": "active"
        }),
        json!({
            "kind": "contract",
            "title": "spoof pinned",
            "body": "bad field",
            "pinned": true
        }),
    ] {
        let (_, denied) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 23,
                "method": "tools/call",
                "params": { "name": "memory_propose", "arguments": bad_args }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true, "args={bad_args}");
    }

    // Fill up to MAX_PENDING_PROPOSALS_PER_REPO and verify cap enforcement.
    st.write_silent(|db| {
        for idx in 1..MAX_PENDING_PROPOSALS_PER_REPO {
            memory::propose_memory(
                db,
                "/repo",
                &memory::ProposeRepoMemoryInput {
                    kind: RepoMemoryKind::Workflow,
                    title: format!("Pending item {idx}"),
                    body: format!("Proposal body {idx}"),
                    tags: Vec::new(),
                    source_session_id: Some("s1".into()),
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: BoardAuthorKind::Coordinator,
                    author_key: "coordinator".into(),
                },
            )?;
        }
        Ok(())
    })?;

    // Distinct 65th proposal fails against pending cap.
    let (_, capped) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 24,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "workflow",
                    "title": "Overflow proposal",
                    "body": "Must be blocked by pending cap."
                }
            }
        }),
    )
    .await?;
    assert_eq!(capped["result"]["isError"], true);
    assert!(
        capped["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("上限")
    );

    // Re-submitting an identical pending proposal still deduplicates cleanly even at cap.
    let (_, dedup_at_cap) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 25,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "contract",
                    "title": "Board MCP tool names",
                    "body": "Keep BOARD_MCP_TOOL_NAMES synced with ACP whitelist."
                }
            }
        }),
    )
    .await?;
    assert_eq!(dedup_at_cap["result"]["isError"], false);
    assert_eq!(
        dedup_at_cap["result"]["structuredContent"]["memory"]["id"],
        prop_id
    );

    // Accepting one pending proposal frees a slot for a new proposal.
    st.write_silent(|db| {
        memory::set_status(db, "/repo", &prop_id, RepoMemoryStatus::Active)?;
        Ok(())
    })?;
    let (_, after_free) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 26,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "workflow",
                    "title": "Now fits in cap",
                    "body": "Succeeds once one pending proposal is resolved."
                }
            }
        }),
    )
    .await?;
    assert_eq!(after_free["result"]["isError"], false, "{after_free}");
    assert_eq!(
        after_free["result"]["structuredContent"]["pendingProposalCount"],
        MAX_PENDING_PROPOSALS_PER_REPO
    );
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
async fn mcp_tool_definitions_mark_all_five_tools_always_load() -> Result<()> {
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

    let mut seen = std::collections::HashSet::new();
    for ep in [&coord_ep, &worker_ep, &obs_ep] {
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
            assert_eq!(
                tool["_meta"]["antigravity/alwaysLoad"],
                json!(true),
                "tool {name} must carry _meta.antigravity/alwaysLoad = true"
            );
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
