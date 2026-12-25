//! Unit and integration tests for the loopback Streamable HTTP board & memory MCP server.

use super::{
    BOARD_MCP_SERVER_NAME, BOARD_MCP_TOOL_NAMES, BoardMcpEndpoint, BoardTokenSpec,
    http::find_header_end,
    tools::{
        DEFAULT_READ_MAX_BODY_CHARS, MAX_READ_IMAGE_BLOCKS, MAX_READ_TOTAL_BODY_CHARS,
        budget_read_posts, collect_read_images_with_limits,
    },
};
use crate::{
    repo::{
        TaskWorkspace,
        board::{
            self, BoardAuthorKind, BoardCircuitLimits, BoardEvent, BoardEventHook, BoardPostInput,
            BoardPostKind, BoardReadQuery, COORDINATOR_CURSOR_ID, MAX_POST_BODY_CHARS,
        },
        capsule::{self, CapsuleSource, CapsuleWatermarks, SessionCapsule},
        context_recall,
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
        vec![
            "board_read",
            "board_post",
            "memory_read",
            "memory_propose",
            "context_search",
            "context_read"
        ]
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
    assert_eq!(
        obs_names,
        vec![
            "board_read",
            "memory_read",
            "context_search",
            "context_read"
        ]
    );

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
            vec![
                "board_read",
                "board_post",
                "board_sleep",
                "memory_read",
                "memory_propose",
                "context_search",
                "context_read"
            ]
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

    // Observer remains denied memory_propose.
    let (_, denied) = mcp_post(
        &obs_ep,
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
                    "body": "Observers cannot propose memories."
                }
            }
        }),
    )
    .await?;
    assert_eq!(denied["result"]["isError"], true);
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

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_recall_tools_schema_and_argument_validation() -> Result<()> {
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
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "native"))?;

    // Verify JSON Schemas and read-only annotations across Coordinator, Worker, and Observer.
    for ep in [&coord_ep, &worker_ep, &obs_ep] {
        let (status, list_res) = mcp_post(
            ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        )
        .await?;
        assert_eq!(status, 200);
        let tools = list_res["result"]["tools"].as_array().unwrap();

        let search_tool = tools
            .iter()
            .find(|t| t["name"] == "context_search")
            .expect("context_search tool exposed");
        let read_tool = tools
            .iter()
            .find(|t| t["name"] == "context_read")
            .expect("context_read tool exposed");

        for tool in [search_tool, read_tool] {
            assert_eq!(tool["annotations"]["readOnlyHint"], json!(true));
            assert_eq!(tool["annotations"]["destructiveHint"], json!(false));
            assert_eq!(tool["annotations"]["idempotentHint"], json!(true));
            assert_eq!(tool["annotations"]["openWorldHint"], json!(false));
            assert!(tool.get("_meta").is_none());
            assert_eq!(tool["inputSchema"]["additionalProperties"], json!(false));
        }

        let search_validator = jsonschema::validator_for(&search_tool["inputSchema"])?;
        assert!(search_validator.is_valid(&json!({ "query": "fts5" })));
        assert!(search_validator.is_valid(&json!({
            "query": "DatabaseError",
            "scope": "repository",
            "sources": ["messages", "board", "verification", "timeline", "memories"],
            "limit": context_recall::MAX_SEARCH_LIMIT,
            "beforeId": 100,
            "afterId": 0
        })));
        assert!(search_validator.is_valid(&json!({ "query": "fts5", "scope": "session" })));
        for invalid in [
            json!({}),
            json!({ "query": "" }),
            json!({ "query": "a".repeat(context_recall::MAX_QUERY_CHARS + 1) }),
            json!({ "query": "ok", "scope": "global" }),
            json!({ "query": "ok", "limit": 0 }),
            json!({ "query": "ok", "limit": context_recall::MAX_SEARCH_LIMIT + 1 }),
            json!({ "query": "ok", "beforeId": 0 }),
            json!({ "query": "ok", "afterId": -1 }),
            json!({ "query": "ok", "sources": ["unknown_bucket"] }),
            json!({ "query": "ok", "root": "/other-repo" }),
            json!({ "query": "ok", "requirement": "s2" }),
        ] {
            assert!(
                !search_validator.is_valid(&invalid),
                "context_search schema must reject {invalid}"
            );
        }

        let read_validator = jsonschema::validator_for(&read_tool["inputSchema"])?;
        assert!(read_validator.is_valid(&json!({ "source": "capsule" })));
        assert!(read_validator.is_valid(&json!({
            "source": "message",
            "id": "42",
            "sessionId": "s2",
            "offsetChars": 0,
            "maxChars": context_recall::MAX_READ_MAX_CHARS
        })));
        for invalid in [
            json!({}),
            json!({ "source": "unknown" }),
            json!({ "source": "capsule", "id": "" }),
            json!({ "source": "capsule", "sessionId": "" }),
            json!({ "source": "message", "id": "1", "offsetChars": -1 }),
            json!({ "source": "message", "id": "1", "maxChars": 0 }),
            json!({ "source": "message", "id": "1", "maxChars": context_recall::MAX_READ_MAX_CHARS + 1 }),
            json!({ "source": "message", "id": "1", "root": "/other-repo" }),
            json!({ "source": "message", "id": "1", "path": "/etc/passwd" }),
        ] {
            assert!(
                !read_validator.is_valid(&invalid),
                "context_read schema must reject {invalid}"
            );
        }
    }

    // Verify runtime parameter validation rejects out-of-bounds and unknown arguments.
    let padded_oversized_query = format!("{}abc", " ".repeat(context_recall::MAX_QUERY_CHARS));
    for bad_search in [
        json!({}),
        json!({ "query": "" }),
        json!({ "query": "   \t\n" }),
        json!({ "query": "abc\0def" }),
        json!({ "query": "x".repeat(context_recall::MAX_QUERY_CHARS + 1) }),
        json!({ "query": padded_oversized_query }),
        json!({ "query": "ok", "limit": 0 }),
        json!({ "query": "ok", "limit": context_recall::MAX_SEARCH_LIMIT + 1 }),
        json!({ "query": "ok", "limit": -1 }),
        json!({ "query": "ok", "beforeId": 0 }),
        json!({ "query": "ok", "beforeId": -3 }),
        json!({ "query": "ok", "afterId": -1 }),
        json!({ "query": "ok", "afterId": 10, "beforeId": 10 }),
        json!({ "query": "ok", "afterId": 10, "beforeId": 5 }),
        json!({ "query": "ok", "scope": "global" }),
        json!({ "query": "ok", "sources": ["invalid"] }),
        json!({ "query": "ok", "root": "/other-repo" }),
        json!({ "query": "ok", "requirement": "s2" }),
        json!({ "query": "ok", "path": "README.md" }),
    ] {
        let (status, res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": "context_search", "arguments": bad_search }
            }),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(
            res["result"]["isError"], true,
            "context_search must reject {bad_search}"
        );
    }

    for bad_read in [
        json!({}),
        json!({ "source": "invalid" }),
        json!({ "source": "message" }),
        json!({ "source": "board_post" }),
        json!({ "source": "timeline" }),
        json!({ "source": "memory" }),
        json!({ "source": "capsule", "id": "" }),
        json!({ "source": "capsule", "id": "   " }),
        json!({ "source": "capsule", "sessionId": "" }),
        json!({ "source": "capsule", "sessionId": "   " }),
        json!({ "source": "message", "id": "0" }),
        json!({ "source": "message", "id": "-1" }),
        json!({ "source": "message", "id": "not-a-number" }),
        json!({ "source": "message", "id": "1", "offsetChars": -1 }),
        json!({ "source": "message", "id": "1", "maxChars": 0 }),
        json!({ "source": "message", "id": "1", "maxChars": context_recall::MAX_READ_MAX_CHARS + 1 }),
        json!({ "source": "message", "id": "1", "maxChars": -5 }),
        json!({ "source": "capsule", "root": "/other-repo" }),
        json!({ "source": "capsule", "requirement": "s2" }),
        json!({ "source": "capsule", "file_path": "/etc/passwd" }),
        // Capsule does not exist yet in this fresh session.
        json!({ "source": "capsule" }),
    ] {
        let (status, res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": { "name": "context_read", "arguments": bad_read }
            }),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(
            res["result"]["isError"], true,
            "context_read must reject {bad_read}"
        );
    }

    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_search_multilingual_symbols_short_fallback_and_filters() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (msg1_id, msg2_id) = st.write_silent(|db| {
        let long_prefix = "前置上下文说明。".repeat(45);
        let long_suffix = "后续补充说明。".repeat(45);
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at) VALUES(?1, 'user', ?2, 100)",
            params![
                "s1",
                format!("{long_prefix}核心错误 DatabaseError::Timeout 发生于第 42 行{long_suffix}")
            ],
        )?;
        let m1 = db.last_insert_rowid();
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at)
             VALUES('s1', 'assistant', '排查 C++ std::sync::Arc<State> 与 \"quoted-token\" AND NOT 语法，缓存命中率 98%。', 101)",
            [],
        )?;
        let m2 = db.last_insert_rowid();

        let _post = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "公告板契约：支持无损回查、DatabaseError 定位与短词缓存回退".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &BoardCircuitLimits::default(),
        )?;

        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
               ('s1', NULL, NULL, 200, '{\"kind\":\"verification\",\"status\":\"failed\",\"command\":\"cargo test\",\"error\":\"DatabaseError::Timeout in verify_suite\"}'),
               ('s1', 't-wt', 'att-wt', 201, '{\"kind\":\"summary\",\"text\":\"子任务摘要：修复 DatabaseError 重试逻辑\"}'),
               ('s1', NULL, NULL, 202, '{\"kind\":\"usage\",\"text\":\"DatabaseError ignored usage event\"}')",
            [],
        )?;

        memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Pitfall,
                title: "DatabaseError 踩坑记录".into(),
                body: "发生 timeout 时应保留 WAL 日志并核查缓存状态。".into(),
                tags: vec!["sqlite".into(), "timeout".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s1".into()),
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::Coordinator),
                author_key: Some("coordinator".into()),
            },
        )?;
        Ok((m1, m2))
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
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "native"))?;

    // All principals (Coordinator, 3 Worker workspace tiers, Observer) can invoke context_search.
    for ep in [&coord_ep, &ro_ep, &direct_ep, &wt_ep, &obs_ep] {
        let (status, res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": { "query": "DatabaseError" }
                }
            }),
        )
        .await?;
        assert_eq!(status, 200);
        assert_eq!(res["result"]["isError"], false, "{res}");
        let sc = &res["result"]["structuredContent"];
        assert_eq!(sc["usedFts"], json!(true));
        let hits = sc["hits"].as_array().unwrap();
        // message + board_post + verification + timeline summary + repo_memory (usage excluded).
        assert_eq!(hits.len(), 5, "{sc}");
        for hit in hits {
            let snippet = hit["snippet"].as_str().unwrap();
            assert!(
                snippet.chars().count() <= context_recall::MAX_SNIPPET_CHARS,
                "snippet exceeded cap: {}",
                snippet.chars().count()
            );
        }
    }

    // Code symbols, quotes, FTS5 operator keywords, and Chinese phrases run through FTS5 safely.
    for tricky in [
        "std::sync::Arc<State>",
        "\"quoted-token\"",
        "C++",
        "AND NOT",
        "无损回查",
    ] {
        let (_, res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": { "query": tricky }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "query={tricky}");
        assert_eq!(
            res["result"]["structuredContent"]["usedFts"],
            json!(true),
            "query={tricky}"
        );
        assert!(
            !res["result"]["structuredContent"]["hits"]
                .as_array()
                .unwrap()
                .is_empty(),
            "expected hits for query={tricky}"
        );
    }

    // 1-2 character CJK and ASCII queries fall back cleanly (usedFts = false).
    for (short_query, expected_hits) in [("缓", 3usize), ("缓存", 3), ("98", 1), ("42", 1)] {
        let (_, res) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": { "query": short_query }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "short={short_query}");
        assert_eq!(
            res["result"]["structuredContent"]["usedFts"],
            json!(false),
            "short={short_query}"
        );
        assert_eq!(
            res["result"]["structuredContent"]["hits"]
                .as_array()
                .unwrap()
                .len(),
            expected_hits,
            "short={short_query}"
        );
    }

    // Mixed >=3 char + <3 char terms combine FTS5 with exact short-term filtering.
    let (_, mixed) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": { "query": "DatabaseError 42" }
            }
        }),
    )
    .await?;
    assert_eq!(mixed["result"]["isError"], false);
    assert_eq!(mixed["result"]["structuredContent"]["usedFts"], json!(true));
    let mixed_hits = mixed["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(mixed_hits.len(), 1);
    assert_eq!(mixed_hits[0]["source"], "message");
    assert_eq!(mixed_hits[0]["id"], msg1_id.to_string());

    // Disjoint verification vs timeline source filters and ID range bounds (with snake_case aliases).
    let (_, only_verify) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "DatabaseError",
                    "sources": ["verification"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(only_verify["result"]["isError"], false);
    let verify_hits = only_verify["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(verify_hits.len(), 1);
    assert_eq!(verify_hits[0]["source"], "timeline");
    assert_eq!(verify_hits[0]["kind"], "verification");

    let (_, only_timeline) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "DatabaseError",
                    "sources": ["timeline"]
                }
            }
        }),
    )
    .await?;
    let tl_hits = only_timeline["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(tl_hits.len(), 1);
    assert_eq!(tl_hits[0]["kind"], "summary");

    let (_, bounded) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "缓存",
                    "sources": ["messages"],
                    "after_id": msg1_id,
                    "before_id": msg2_id
                }
            }
        }),
    )
    .await?;
    assert_eq!(bounded["result"]["isError"], false);
    let bounded_hits = bounded["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(bounded_hits.len(), 1);
    assert_eq!(bounded_hits[0]["id"], msg2_id.to_string());

    // Default limit (10) and maximum limit (30) set truncated accurately.
    st.write_silent(|db| {
        for i in 0..35 {
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES('s1', 'user', ?1, ?2)",
                params![format!("bulk_recall_marker entry #{i}"), 1000 + i],
            )?;
        }
        Ok(())
    })?;

    let (_, default_page) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "bulk_recall_marker",
                    "sources": ["messages"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(
        default_page["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .len(),
        context_recall::DEFAULT_SEARCH_LIMIT
    );
    assert_eq!(
        default_page["result"]["structuredContent"]["truncated"],
        json!(true)
    );

    let (_, max_page) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "bulk_recall_marker",
                    "sources": ["messages"],
                    "limit": context_recall::MAX_SEARCH_LIMIT
                }
            }
        }),
    )
    .await?;
    assert_eq!(
        max_page["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .len(),
        context_recall::MAX_SEARCH_LIMIT
    );
    assert_eq!(
        max_page["result"]["structuredContent"]["truncated"],
        json!(true)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_read_utf8_pagination_default_budget_and_capsule() -> Result<()> {
    let (_dir, st) = setup_board_state()?;

    let long_msg = "中文长消息片段🚀ASCII<>&\"'\n第二行含表情🎉与符号std::sync::Arc".repeat(110);
    let long_msg_chars = long_msg.chars().count();
    assert!(
        long_msg_chars > context_recall::DEFAULT_READ_MAX_CHARS,
        "test message must exceed default 4000-char page size"
    );

    let long_log_body = "FAILED test_case_🔥 详细日志输出行: 错误码 E0597\n".repeat(120);
    let (msg_id, post_id, tl_id, mem_id) = st.write_silent(|db| {
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at) VALUES('s1', 'assistant', ?1, 100)",
            [&long_msg],
        )?;
        let msg_id = db.last_insert_rowid();

        let post = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Decision,
                body: "最终裁决正文：完整 UTF-8 字符保留✅".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &BoardCircuitLimits::default(),
        )?;

        let tl_event = json!({
            "kind": "verification",
            "status": "failed",
            "command": "cargo test --workspace",
            "error": long_log_body,
        })
        .to_string();
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event) VALUES('s1', 't-wt', 'att-wt', 300, ?1)",
            [&tl_event],
        )?;
        let tl_id = db.last_insert_rowid();

        let mem = memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Architecture,
                title: "FTS5 无损回查架构".into(),
                body: "使用 trigram FTS5 与 UTF-8 字符分页实现无损回查📘".into(),
                tags: vec!["fts5".into()],
                pinned: false,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s1".into()),
                source_post_id: Some(post.id),
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::Coordinator),
                author_key: Some("coordinator".into()),
            },
        )?;

        let _saved = capsule::save_capsule(
            db,
            "s1",
            CapsuleSource::PrefixedHandoff,
            &SessionCapsule {
                goal: "完成回环 MCP 无损回查工具🚀".into(),
                decisions: vec!["对 Coordinator/Worker/Observer 全部开放只读回查".into()],
                constraints: vec!["严格校验 root 与 requirement 归属".into()],
                progress: vec!["已完成 context_search 与 context_read".into()],
                pitfalls: vec!["短词必须回退到 instr(lower(...))".into()],
                open_items: vec!["候选阶段执行全量单测".into()],
                watermarks: CapsuleWatermarks {
                    message_id: msg_id,
                    post_id: post.id,
                    timeline_id: tl_id,
                },
            },
        )?;

        Ok((msg_id, post.id, tl_id, mem.id))
    })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (wt_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g3) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "native"))?;

    // 1. Default maxChars (4000) pagination on an oversized UTF-8 message reassembles byte-for-byte.
    let (_, page1) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": {
                    "source": "message",
                    "id": msg_id.to_string()
                }
            }
        }),
    )
    .await?;
    assert_eq!(page1["result"]["isError"], false, "{page1}");
    let sc1 = &page1["result"]["structuredContent"];
    assert_eq!(sc1["offsetChars"], json!(0));
    assert_eq!(
        sc1["returnedChars"],
        json!(context_recall::DEFAULT_READ_MAX_CHARS)
    );
    assert_eq!(sc1["totalChars"], json!(long_msg_chars));
    assert_eq!(
        sc1["nextOffset"],
        json!(context_recall::DEFAULT_READ_MAX_CHARS)
    );
    assert_eq!(sc1["hasMore"], json!(true));

    let mut reassembled = sc1["content"].as_str().unwrap().to_owned();
    let mut next_offset = sc1["nextOffset"].as_u64().map(|v| v as usize);
    while let Some(offset) = next_offset {
        let (_, page) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "message",
                        "id": msg_id.to_string(),
                        "offsetChars": offset
                    }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false);
        let sc = &page["result"]["structuredContent"];
        assert_eq!(sc["offsetChars"], json!(offset));
        assert_eq!(sc["totalChars"], json!(long_msg_chars));
        reassembled.push_str(sc["content"].as_str().unwrap());
        next_offset = sc["nextOffset"].as_u64().map(|v| v as usize);
        if next_offset.is_none() {
            assert_eq!(sc["hasMore"], json!(false));
            assert!(sc["nextOffset"].is_null());
        }
    }
    assert_eq!(reassembled, long_msg);

    // 2. Paginate long UTF-8 verification timeline log in small chunks using snake_case aliases.
    let mut tl_reassembled = String::new();
    let mut tl_offset = 0usize;
    let mut tl_total = None;
    loop {
        let (_, page) = mcp_post(
            &wt_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "timeline",
                        "id": tl_id.to_string(),
                        "offset_chars": tl_offset,
                        "max_chars": 513
                    }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false, "{page}");
        let sc = &page["result"]["structuredContent"];
        let total = sc["totalChars"].as_u64().unwrap() as usize;
        if let Some(prev) = tl_total {
            assert_eq!(total, prev);
        } else {
            tl_total = Some(total);
        }
        let chunk = sc["content"].as_str().unwrap();
        assert_eq!(sc["returnedChars"], json!(chunk.chars().count()));
        tl_reassembled.push_str(chunk);
        match sc["nextOffset"].as_u64() {
            Some(next) => {
                assert_eq!(sc["hasMore"], json!(true));
                tl_offset = next as usize;
            }
            None => {
                assert_eq!(sc["hasMore"], json!(false));
                break;
            }
        }
    }
    assert_eq!(tl_reassembled.chars().count(), tl_total.unwrap());
    assert!(tl_reassembled.contains("cargo test --workspace"));
    assert!(tl_reassembled.contains("FAILED test_case_🔥"));

    // 3. Past-end offsetChars returns empty content with nextOffset = null and hasMore = false.
    let (_, past_end) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": {
                    "source": "message",
                    "id": msg_id.to_string(),
                    "offsetChars": long_msg_chars + 100
                }
            }
        }),
    )
    .await?;
    assert_eq!(past_end["result"]["isError"], false);
    assert_eq!(past_end["result"]["structuredContent"]["content"], "");
    assert_eq!(
        past_end["result"]["structuredContent"]["returnedChars"],
        json!(0)
    );
    assert_eq!(
        past_end["result"]["structuredContent"]["totalChars"],
        json!(long_msg_chars)
    );
    assert!(past_end["result"]["structuredContent"]["nextOffset"].is_null());
    assert_eq!(
        past_end["result"]["structuredContent"]["hasMore"],
        json!(false)
    );

    // 4. Read board_post and memory losslessly.
    let (_, bp_res) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": { "source": "board_post", "id": post_id.to_string() }
            }
        }),
    )
    .await?;
    assert_eq!(bp_res["result"]["isError"], false);
    assert_eq!(
        bp_res["result"]["structuredContent"]["content"],
        "最终裁决正文：完整 UTF-8 字符保留✅"
    );

    let (_, mem_res) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": { "source": "memory", "id": mem_id }
            }
        }),
    )
    .await?;
    assert_eq!(mem_res["result"]["isError"], false);
    assert_eq!(
        mem_res["result"]["structuredContent"]["content"],
        "使用 trigram FTS5 与 UTF-8 字符分页实现无损回查📘"
    );

    // 5. Capsule reads (omitted id, id="current", id="s1", and paginated UTF-8 read) across all principals.
    for (ep, cap_args) in [
        (&coord_ep, json!({ "source": "capsule" })),
        (&wt_ep, json!({ "source": "capsule", "id": "current" })),
        (&obs_ep, json!({ "source": "capsule", "id": "s1" })),
    ] {
        let (_, cap_res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": { "name": "context_read", "arguments": cap_args }
            }),
        )
        .await?;
        assert_eq!(cap_res["result"]["isError"], false, "{cap_res}");
        let sc = &cap_res["result"]["structuredContent"];
        assert_eq!(sc["source"], "capsule");
        assert_eq!(sc["id"], "s1");
        assert_eq!(sc["kind"], "prefixed_handoff");
        assert_eq!(sc["metadata"]["version"], json!(1));
        assert_eq!(sc["metadata"]["watermarks"]["messageId"], json!(msg_id));
        assert_eq!(sc["metadata"]["watermarks"]["postId"], json!(post_id));
        assert_eq!(sc["metadata"]["watermarks"]["timelineId"], json!(tl_id));
        assert_eq!(sc["hasMore"], json!(false));
        assert!(sc["nextOffset"].is_null());
        let parsed_cap: SessionCapsule = serde_json::from_str(sc["content"].as_str().unwrap())?;
        assert_eq!(parsed_cap.goal, "完成回环 MCP 无损回查工具🚀");
    }

    // Small-chunk pagination over capsule JSON reassembles valid identical JSON.
    let mut cap_joined = String::new();
    let mut cap_offset = 0usize;
    loop {
        let (_, page) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "capsule",
                        "offsetChars": cap_offset,
                        "maxChars": 45
                    }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false);
        let sc = &page["result"]["structuredContent"];
        cap_joined.push_str(sc["content"].as_str().unwrap());
        match sc["nextOffset"].as_u64() {
            Some(next) => cap_offset = next as usize,
            None => break,
        }
    }
    let reparsed_cap: SessionCapsule = serde_json::from_str(&cap_joined)?;
    assert_eq!(reparsed_cap.goal, "完成回环 MCP 无损回查工具🚀");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_recall_strict_cross_session_and_cross_repo_isolation() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (
        s2_msg_id,
        s2_post_id,
        s2_tl_id,
        other_msg_id,
        other_post_id,
        other_tl_id,
        other_mem_id,
    ) = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
               ('s2', '/repo', '同仓库另一会话', 'running', 1, 'main', 'base1'),
               ('s-other', '/other-repo', '跨仓库会话', 'running', 1, 'main', 'base1')",
            [],
        )?;

        // Seed s1 (/repo)
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at)
             VALUES('s1', 'user', 'isolation_canary_xyz in s1', 100)",
            [],
        )?;
        let _p1 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "isolation_canary_xyz board s1".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event)
             VALUES('s1', NULL, NULL, 101, '{\"kind\":\"summary\",\"text\":\"isolation_canary_xyz tl s1\"}')",
            [],
        )?;
        memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Convention,
                title: "isolation_canary_xyz repo mem".into(),
                body: "allowed for /repo".into(),
                tags: vec!["iso".into()],
                pinned: false,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s1".into()),
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        capsule::save_capsule(
            db,
            "s1",
            CapsuleSource::Deterministic,
            &SessionCapsule {
                goal: "s1 capsule".into(),
                ..SessionCapsule::default()
            },
        )?;

        // Seed s2 (/repo - same repo, different session)
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at)
             VALUES('s2', 'user', 'isolation_canary_xyz secret in s2', 200)",
            [],
        )?;
        let s2_msg_id = db.last_insert_rowid();
        let p2 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s2".into(),
                rev: Some(1),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "isolation_canary_xyz board s2".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event)
             VALUES('s2', NULL, NULL, 201, '{\"kind\":\"summary\",\"text\":\"isolation_canary_xyz tl s2\"}')",
            [],
        )?;
        let s2_tl_id = db.last_insert_rowid();
        capsule::save_capsule(
            db,
            "s2",
            CapsuleSource::Deterministic,
            &SessionCapsule {
                goal: "s2 private capsule".into(),
                ..SessionCapsule::default()
            },
        )?;

        // Seed s-other (/other-repo - different repo)
        db.execute(
            "INSERT INTO messages(requirement, role, content, created_at)
             VALUES('s-other', 'user', 'isolation_canary_xyz secret in other repo', 300)",
            [],
        )?;
        let other_msg_id = db.last_insert_rowid();
        let p_other = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s-other".into(),
                rev: Some(1),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: "isolation_canary_xyz board other".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        db.execute(
            "INSERT INTO timeline(requirement, task, attempt, at, event)
             VALUES('s-other', NULL, NULL, 301, '{\"kind\":\"summary\",\"text\":\"isolation_canary_xyz tl other\"}')",
            [],
        )?;
        let other_tl_id = db.last_insert_rowid();
        let other_mem = memory::create(
            db,
            "/other-repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Decision,
                title: "isolation_canary_xyz other repo mem".into(),
                body: "must never leak across repos".into(),
                tags: vec!["secret".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s-other".into()),
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        capsule::save_capsule(
            db,
            "s-other",
            CapsuleSource::Deterministic,
            &SessionCapsule {
                goal: "other repo capsule".into(),
                ..SessionCapsule::default()
            },
        )?;

        Ok((
            s2_msg_id,
            p2.id,
            s2_tl_id,
            other_msg_id,
            p_other.id,
            other_tl_id,
            other_mem.id,
        ))
    })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (wt_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g3) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "native"))?;

    // 1. context_search under s1 (/repo) sees only s1's records + /repo's active memory.
    for ep in [&coord_ep, &wt_ep, &obs_ep] {
        let (_, search_res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": { "query": "isolation_canary_xyz", "limit": 30 }
                }
            }),
        )
        .await?;
        assert_eq!(search_res["result"]["isError"], false);
        let hits = search_res["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap();
        assert_eq!(hits.len(), 4, "{hits:?}");
        for hit in hits {
            let text = hit.to_string();
            assert!(!text.contains("s2"), "must not leak s2: {text}");
            assert!(!text.contains("other"), "must not leak other repo: {text}");
        }
    }

    // 2. context_read from s1 rejects every cross-session and cross-repo record ID.
    let forbidden_reads = [
        json!({ "source": "message", "id": s2_msg_id.to_string() }),
        json!({ "source": "board_post", "id": s2_post_id.to_string() }),
        json!({ "source": "timeline", "id": s2_tl_id.to_string() }),
        json!({ "source": "capsule", "id": "s2" }),
        json!({ "source": "message", "id": other_msg_id.to_string() }),
        json!({ "source": "board_post", "id": other_post_id.to_string() }),
        json!({ "source": "timeline", "id": other_tl_id.to_string() }),
        json!({ "source": "capsule", "id": "s-other" }),
        json!({ "source": "memory", "id": other_mem_id }),
    ];
    for ep in [&coord_ep, &wt_ep, &obs_ep] {
        for req in &forbidden_reads {
            let (_, res) = mcp_post(
                ep,
                None,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": { "name": "context_read", "arguments": req }
                }),
            )
            .await?;
            assert_eq!(
                res["result"]["isError"], true,
                "cross-tenant read must be rejected: {req}"
            );
        }
    }

    // 3. Mismatched (root, requirement) token cannot search or read even if both exist separately.
    let (mismatch_ep, _g4) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s-other", "mismatch"))?;
    let (_, bad_search) = mcp_post(
        &mismatch_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": { "query": "isolation_canary_xyz" }
            }
        }),
    )
    .await?;
    assert_eq!(bad_search["result"]["isError"], true);

    let (_, bad_read) = mcp_post(
        &mismatch_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": { "source": "capsule" }
            }
        }),
    )
    .await?;
    assert_eq!(bad_read["result"]["isError"], true);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_recall_cross_session_repository_scope_and_session_id_read() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (s2_msg_id, s2_post_id, s2_tl_id, other_msg_id, other_post_id, other_tl_id) =
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
                   ('s2', '/repo', '历史重构会话', 'merged', 2, 'feat/v2', 'base1'),
                   ('s-other', '/other-repo', '跨仓库会话', 'running', 1, 'main', 'base1')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content, created_at) VALUES
                   ('s1', 'user', 'cross_repo_marker_99 current s1 msg', 100),
                   ('s2', 'assistant', 'cross_repo_marker_99 historical s2 full msg 🚀', 200),
                   ('s-other', 'user', 'cross_repo_marker_99 other repo secret', 300)",
                [],
            )?;
            let s2_msg_id: i64 = db.query_row(
                "SELECT id FROM messages WHERE requirement = 's2'",
                [],
                |r| r.get(0),
            )?;
            let other_msg_id: i64 = db.query_row(
                "SELECT id FROM messages WHERE requirement = 's-other'",
                [],
                |r| r.get(0),
            )?;

            let s2_post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s2".into(),
                    rev: Some(2),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body: "cross_repo_marker_99 historical s2 board contract".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &BoardCircuitLimits::default(),
            )?;
            let other_post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-other".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body: "cross_repo_marker_99 other repo board".into(),
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;

            let s2_tl_id = crate::repo::log_with_output(
                db,
                "s2",
                None,
                Some("verify-s2"),
                &json!({"kind": "verification", "status": "failed", "command": "cargo test"}),
                Some("cross_repo_marker_99 historical s2 verification stacktrace"),
            )?;
            let other_tl_id = crate::repo::log_with_output(
                db,
                "s-other",
                None,
                Some("verify-other"),
                &json!({"kind": "verification", "status": "failed"}),
                Some("cross_repo_marker_99 other repo verification"),
            )?;

            capsule::save_capsule(
                db,
                "s2",
                CapsuleSource::Deterministic,
                &SessionCapsule {
                    goal: "s2 historical capsule".into(),
                    ..SessionCapsule::default()
                },
            )?;
            capsule::save_capsule(
                db,
                "s-other",
                CapsuleSource::Deterministic,
                &SessionCapsule {
                    goal: "other repo secret capsule".into(),
                    ..SessionCapsule::default()
                },
            )?;

            Ok((
                s2_msg_id,
                s2_post.id,
                s2_tl_id,
                other_msg_id,
                other_post.id,
                other_tl_id,
            ))
        })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (obs_ep, _g2) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // 1. scope="repository" recalls s1 + s2 records with sessionId & session meta, excluding /other-repo.
    for ep in [&coord_ep, &obs_ep] {
        let (_, res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": {
                        "query": "cross_repo_marker_99",
                        "scope": "repository",
                        "limit": 20
                    }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "{res}");
        let sc = &res["result"]["structuredContent"];
        assert_eq!(sc["scope"], json!("repository"));
        let hits = sc["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 4, "{hits:?}");
        for hit in hits {
            assert_ne!(hit["sessionId"], json!("s-other"));
            assert!(!hit["snippet"].as_str().unwrap().contains("other repo"));
        }
        let s2_hit = hits
            .iter()
            .find(|h| h["source"] == "board_post" && h["id"] == s2_post_id.to_string())
            .expect("s2 board hit");
        assert_eq!(s2_hit["sessionId"], json!("s2"));
        assert_eq!(s2_hit["session"]["goal"], json!("历史重构会话"));
        assert_eq!(s2_hit["session"]["state"], json!("merged"));
        assert_eq!(s2_hit["session"]["branch"], json!("feat/v2"));
        assert_eq!(s2_hit["session"]["current"], json!(false));
    }

    // 2. context_read with sessionId="s2" succeeds losslessly for same-repo historical records.
    for (req, expected_substr) in [
        (
            json!({ "source": "message", "id": s2_msg_id.to_string(), "sessionId": "s2", "maxChars": 200 }),
            "historical s2 full msg 🚀",
        ),
        (
            json!({ "source": "board_post", "id": s2_post_id.to_string(), "sessionId": "s2" }),
            "historical s2 board contract",
        ),
        (
            json!({ "source": "timeline", "id": s2_tl_id.to_string(), "sessionId": "s2" }),
            "historical s2 verification stacktrace",
        ),
        (
            json!({ "source": "capsule", "sessionId": "s2" }),
            "s2 historical capsule",
        ),
    ] {
        let (_, res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "context_read", "arguments": req }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "req={req}, res={res}");
        let sc = &res["result"]["structuredContent"];
        assert_eq!(sc["sessionId"], json!("s2"));
        assert_eq!(sc["session"]["goal"], json!("历史重构会话"));
        assert!(sc["content"].as_str().unwrap().contains(expected_substr));
    }

    // 3. context_read with cross-repo sessionId="s-other" is strictly rejected.
    for forbidden in [
        json!({ "source": "message", "id": other_msg_id.to_string(), "sessionId": "s-other" }),
        json!({ "source": "board_post", "id": other_post_id.to_string(), "sessionId": "s-other" }),
        json!({ "source": "timeline", "id": other_tl_id.to_string(), "sessionId": "s-other" }),
        json!({ "source": "capsule", "sessionId": "s-other" }),
    ] {
        let (_, res) = mcp_post(
            &coord_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "context_read", "arguments": forbidden }
            }),
        )
        .await?;
        assert_eq!(
            res["result"]["isError"], true,
            "cross-repo context_read must be rejected: {forbidden}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_context_recall_timeline_outputs_search_dedup_and_paginated_read() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let full_verify_log = format!(
        "{}SharedVerifyToken 中间关键堆栈 DeepVerifyStack::Panic77 死锁🔥\n{}",
        "编译步骤输出行中文测试🚀\n".repeat(180),
        "测试尾部输出行 emoji 🎉\n".repeat(180),
    );
    assert!(
        full_verify_log.chars().count() > context_recall::DEFAULT_READ_MAX_CHARS,
        "test verification output must span multiple read pages"
    );
    let full_cmd_output = format!(
        "{}DeepCmdStdout::Marker88 命令完整输出行\n{}",
        "stdout line prefix\n".repeat(50),
        "stdout line suffix\n".repeat(50),
    );

    let (verify_id, cmd_id, s2_verify_id, other_verify_id) = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
               ('s2', '/repo', '同仓库另一会话', 'running', 1, 'main', 'base1'),
               ('s-other', '/other-repo', '跨仓库会话', 'running', 1, 'main', 'base1')",
            [],
        )?;

        let verify_id = crate::repo::log_with_output(
            db,
            "s1",
            None,
            Some("verify-run"),
            &json!({
                "kind": "verification",
                "status": "failed",
                "command": "cargo test --workspace",
                "exitCode": 101,
                "firstFailedCase": "suite::SharedVerifyToken",
                "keyTail": "compact tail without deep stack"
            }),
            Some(&full_verify_log),
        )?;

        let cmd_id = crate::repo::log_returning_id(
            db,
            "s1",
            Some("t-wt"),
            Some("att-wt"),
            &json!({
                "kind": "command",
                "command": "cargo check --tests",
                "output": "short 600-char inline tail",
                "_fullOutput": full_cmd_output
            }),
        )?;
        let stored_cmd_raw: String = db.query_row(
            "SELECT event FROM timeline WHERE id = ?1",
            [cmd_id],
            |r| r.get(0),
        )?;
        let stored_cmd: Value = serde_json::from_str(&stored_cmd_raw)?;
        assert!(stored_cmd.get("_fullOutput").is_none());
        assert_eq!(stored_cmd["hasFullOutput"], json!(true));

        let s2_verify_id = crate::repo::log_with_output(
            db,
            "s2",
            None,
            Some("verify-s2"),
            &json!({"kind": "verification", "status": "failed"}),
            Some("s2 leak guard DeepVerifyStack::Panic77 DeepCmdStdout::Marker88 死锁"),
        )?;
        let other_verify_id = crate::repo::log_with_output(
            db,
            "s-other",
            None,
            Some("verify-other"),
            &json!({"kind": "verification", "status": "failed"}),
            Some("other repo leak guard DeepVerifyStack::Panic77 DeepCmdStdout::Marker88 死锁"),
        )?;
        Ok((verify_id, cmd_id, s2_verify_id, other_verify_id))
    })?;

    let (coord_ep, _g1) = st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (wt_ep, _g2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt",
        TaskWorkspace::Worktree,
    ))?;
    let (obs_ep, _g3) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "verifier"))?;

    // 1. Search verification output via FTS5 across coordinator, worker, and observer tokens.
    let mut expected_total_chars = None;
    for ep in [&coord_ep, &wt_ep, &obs_ep] {
        let (_, res) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "context_search",
                    "arguments": {
                        "query": "DeepVerifyStack::Panic77",
                        "sources": ["verification"]
                    }
                }
            }),
        )
        .await?;
        assert_eq!(res["result"]["isError"], false, "{res}");
        let sc = &res["result"]["structuredContent"];
        assert_eq!(sc["usedFts"], json!(true));
        let hits = sc["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0]["source"], "timeline");
        assert_eq!(hits[0]["id"], verify_id.to_string());
        assert_eq!(hits[0]["kind"], "verification");
        let snippet = hits[0]["snippet"].as_str().unwrap();
        assert!(snippet.contains("DeepVerifyStack::Panic77"));
        assert!(snippet.chars().count() <= context_recall::MAX_SNIPPET_CHARS);
        expected_total_chars = Some(hits[0]["totalChars"].as_u64().unwrap() as usize);
    }

    // 2. Bucket separation & command output recall.
    let (_, ver_in_tl) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "DeepVerifyStack::Panic77",
                    "sources": ["timeline"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(ver_in_tl["result"]["isError"], false);
    assert!(
        ver_in_tl["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let (_, cmd_search) = mcp_post(
        &wt_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "DeepCmdStdout::Marker88",
                    "sources": ["timeline"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(cmd_search["result"]["isError"], false);
    let cmd_hits = cmd_search["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(cmd_hits.len(), 1);
    assert_eq!(cmd_hits[0]["id"], cmd_id.to_string());
    assert_eq!(cmd_hits[0]["kind"], "command");

    // 3. Deduplication across timeline_fts + timeline_outputs_fts and short-term fallback.
    let (_, dedup_res) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "SharedVerifyToken",
                    "sources": ["verification"],
                    "limit": 1
                }
            }
        }),
    )
    .await?;
    assert_eq!(dedup_res["result"]["isError"], false);
    assert_eq!(
        dedup_res["result"]["structuredContent"]["truncated"],
        json!(false)
    );
    assert_eq!(
        dedup_res["result"]["structuredContent"]["hits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (_, short_res) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": {
                    "query": "死锁",
                    "sources": ["verification"]
                }
            }
        }),
    )
    .await?;
    assert_eq!(short_res["result"]["isError"], false);
    assert_eq!(
        short_res["result"]["structuredContent"]["usedFts"],
        json!(false)
    );
    assert_eq!(
        short_res["result"]["structuredContent"]["hits"][0]["id"],
        verify_id.to_string()
    );

    // 4. Lossless UTF-8 paginated context_read returns full verification output and metadata.
    let mut joined = String::new();
    let mut offset = 0usize;
    loop {
        let (_, page) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "timeline",
                        "id": verify_id.to_string(),
                        "offsetChars": offset,
                        "maxChars": 617
                    }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false, "{page}");
        let sc = &page["result"]["structuredContent"];
        assert_eq!(sc["totalChars"], json!(expected_total_chars.unwrap()));
        assert_eq!(sc["metadata"]["hasFullOutput"], json!(true));
        assert_eq!(
            sc["metadata"]["fullOutputChars"],
            json!(full_verify_log.chars().count())
        );
        joined.push_str(sc["content"].as_str().unwrap());
        match sc["nextOffset"].as_u64() {
            Some(next) => {
                assert_eq!(sc["hasMore"], json!(true));
                offset = next as usize;
            }
            None => {
                assert_eq!(sc["hasMore"], json!(false));
                break;
            }
        }
    }
    assert_eq!(joined.chars().count(), expected_total_chars.unwrap());
    assert!(joined.ends_with(&full_verify_log));

    // 5. Cross-session & cross-repo timeline output reads remain strictly rejected.
    for forbidden in [s2_verify_id, other_verify_id] {
        let (_, denied) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "context_read",
                    "arguments": {
                        "source": "timeline",
                        "id": forbidden.to_string()
                    }
                }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_worker_memory_propose_author_binding_source_post_check_and_limits() -> Result<()> {
    let default_limits = BoardCircuitLimits::default();
    assert_eq!(default_limits.max_memory_proposals_per_attempt, 2);
    assert_eq!(default_limits.max_memory_proposals_per_task, 4);
    let legacy_limits: BoardCircuitLimits = serde_json::from_value(json!({
        "maxPostsPerTask": 10,
        "maxPostsPerSession": 100,
        "maxWakesPerTask": 5,
        "maxReworkWakesPerTask": 2,
        "maxPingPongRounds": 2
    }))?;
    assert_eq!(legacy_limits.max_memory_proposals_per_attempt, 2);
    assert_eq!(legacy_limits.max_memory_proposals_per_task, 4);

    let (_dir, st) = setup_board_state()?;
    let (s1_post_id, s2_post_id, other_repo_mem_id) = st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/other-repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', '/repo', 'other session', 'running', 1, 'main', 'base1')",
            [],
        )?;
        let p1 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "s1 contract".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &BoardCircuitLimits::default(),
        )?;
        let p2 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s2".into(),
                rev: Some(1),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "s2 contract".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        let other_mem = memory::create(
            db,
            "/other-repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Decision,
                title: "Other repo memory".into(),
                body: "Isolated to /other-repo".into(),
                tags: Vec::new(),
                pinned: false,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: None,
                source_post_id: None,
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::User),
                author_key: None,
            },
        )?;
        Ok((p1.id, p2.id, other_mem.id))
    })?;

    let (coord_ep, _g_coord) =
        st.register_board_token(BoardTokenSpec::coordinator("/repo", "s1"))?;
    let (obs_ep, _g_obs) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "candidate-reviewer"))?;
    let (ro_ep, _g_ro) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-ro",
        "audit",
        "att-ro-1",
        TaskWorkspace::Readonly,
    ))?;
    let (direct_ep, _g_direct) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-direct",
        "patch",
        "att-direct-1",
        TaskWorkspace::Direct,
    ))?;
    let (wt_att1_ep, _g_wt1) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt-1",
        TaskWorkspace::Worktree,
    ))?;

    // Observer still cannot see or call memory_propose.
    let (_, obs_list) = mcp_post(
        &obs_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await?;
    assert!(
        !obs_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "memory_propose")
    );
    let (_, obs_call) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "pitfall",
                    "title": "Observer denied",
                    "body": "Must fail"
                }
            }
        }),
    )
    .await?;
    assert_eq!(obs_call["result"]["isError"], true);

    // Worker initialize instructions and tools/list expose memory_propose across all 3 workspaces.
    for (ep, expected_key) in [
        (&ro_ep, "audit"),
        (&direct_ep, "patch"),
        (&wt_att1_ep, "impl"),
    ] {
        let (_, init_resp) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "initialize",
                "params": {"protocolVersion": "2025-06-18"}
            }),
        )
        .await?;
        assert!(
            init_resp["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("memory read/propose")
        );

        let (_, list_resp) = mcp_post(
            ep,
            None,
            &json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list"}),
        )
        .await?;
        let tool = list_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "memory_propose")
            .expect("worker must see memory_propose");
        assert!(tool.get("_meta").is_none());
        let desc = tool["description"].as_str().unwrap();
        assert!(desc.contains("2 per attempt") && desc.contains("4 per task"));

        // Each workspace tier can propose with its bound worker author identity & valid sourcePostId.
        let (_, prop_resp) = mcp_post(
            ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "memory_propose",
                    "arguments": {
                        "kind": "pitfall",
                        "title": format!("Finding from {expected_key}"),
                        "body": format!("Detailed pitfall discovered by {expected_key}"),
                        "tags": [expected_key],
                        "sourcePostId": s1_post_id
                    }
                }
            }),
        )
        .await?;
        assert_eq!(prop_resp["result"]["isError"], false, "{prop_resp}");
        let sc = &prop_resp["result"]["structuredContent"];
        assert_eq!(sc["memory"]["status"], "proposed");
        assert_eq!(sc["memory"]["pinned"], false);
        assert_eq!(sc["memory"]["authorKind"], "worker");
        assert_eq!(sc["memory"]["authorKey"], expected_key);
        assert_eq!(sc["memory"]["sourceSessionId"], "s1");
        assert_eq!(sc["memory"]["sourcePostId"], s1_post_id);
        assert_eq!(sc["attemptProposalCount"], 1);
        assert_eq!(sc["maxProposalsPerAttempt"], 2);
        assert_eq!(sc["taskProposalCount"], 1);
        assert_eq!(sc["maxProposalsPerTask"], 4);
    }

    // Invalid refs (cross-session sourcePostId, cross-repo supersedesId) and spoofed fields are rejected
    // without consuming the worker's attempt/task quota (even when title/body matches an existing proposal).
    for bad_args in [
        json!({
            "kind": "pitfall",
            "title": "Finding from impl",
            "body": "Detailed pitfall discovered by impl",
            "sourcePostId": s2_post_id
        }),
        json!({
            "kind": "pitfall",
            "title": "Bad source post",
            "body": "Cross-session post must fail",
            "sourcePostId": s2_post_id
        }),
        json!({
            "kind": "pitfall",
            "title": "Bad supersedes",
            "body": "Cross-repo supersedes must fail",
            "supersedesId": other_repo_mem_id
        }),
        json!({
            "kind": "pitfall",
            "title": "Spoof author",
            "body": "Must reject unknown authorKey field",
            "authorKey": "coordinator"
        }),
    ] {
        let (_, denied) = mcp_post(
            &wt_att1_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {"name": "memory_propose", "arguments": bad_args}
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true, "args={bad_args}");
    }

    // Worker `impl` attempt 1 proposes its 2nd distinct memory -> reaches per-attempt limit (2/2).
    let (_, att1_second) = mcp_post(
        &wt_att1_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "architecture",
                    "title": "Impl attempt 1 item 2",
                    "body": "Second proposal in attempt 1"
                }
            }
        }),
    )
    .await?;
    assert_eq!(att1_second["result"]["isError"], false, "{att1_second}");
    let att1_second_id = att1_second["result"]["structuredContent"]["memory"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        att1_second["result"]["structuredContent"]["attemptProposalCount"],
        2
    );
    assert_eq!(
        att1_second["result"]["structuredContent"]["taskProposalCount"],
        2
    );

    // Re-submitting an identical pending proposal at 2/2 deduplicates cleanly without error.
    let (_, att1_dedup) = mcp_post(
        &wt_att1_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "architecture",
                    "title": "impl attempt 1 item 2",
                    "body": "Second proposal in attempt 1"
                }
            }
        }),
    )
    .await?;
    assert_eq!(att1_dedup["result"]["isError"], false, "{att1_dedup}");
    assert_eq!(
        att1_dedup["result"]["structuredContent"]["memory"]["id"],
        att1_second_id
    );
    assert_eq!(
        att1_dedup["result"]["structuredContent"]["attemptProposalCount"],
        2
    );

    // 3rd distinct proposal in attempt 1 hits the per-attempt guardrail (2/2).
    let (_, att1_overflow) = mcp_post(
        &wt_att1_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "convention",
                    "title": "Impl attempt 1 item 3",
                    "body": "Must be blocked by attempt limit"
                }
            }
        }),
    )
    .await?;
    assert_eq!(att1_overflow["result"]["isError"], true);
    assert!(
        att1_overflow["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("2/2")
    );

    // Attempt 2 of `impl` gets a fresh attempt quota (0/2) and reaches per-task limit (4/4).
    let (wt_att2_ep, _g_wt2) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt-2",
        TaskWorkspace::Worktree,
    ))?;
    for (idx, title) in [(3, "Impl attempt 2 item 3"), (4, "Impl attempt 2 item 4")] {
        let (_, ok) = mcp_post(
            &wt_att2_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 20 + idx,
                "method": "tools/call",
                "params": {
                    "name": "memory_propose",
                    "arguments": {
                        "kind": "workflow",
                        "title": title,
                        "body": format!("Body for {title}")
                    }
                }
            }),
        )
        .await?;
        assert_eq!(ok["result"]["isError"], false, "{ok}");
        assert_eq!(ok["result"]["structuredContent"]["taskProposalCount"], idx);
    }

    // Even after one earlier proposal is accepted or rejected, attempt 3 of `impl` is blocked by the
    // per-task session limit (4/4).
    st.write_silent(|db| {
        memory::set_status(db, "/repo", &att1_second_id, RepoMemoryStatus::Rejected)?;
        Ok(())
    })?;
    let (wt_att3_ep, _g_wt3) = st.register_board_token(BoardTokenSpec::worker(
        "/repo",
        "s1",
        "t-wt",
        "impl",
        "att-wt-3",
        TaskWorkspace::Worktree,
    ))?;
    let (_, task_overflow) = mcp_post(
        &wt_att3_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "workflow",
                    "title": "Impl attempt 3 item 5",
                    "body": "Must be blocked by task limit"
                }
            }
        }),
    )
    .await?;
    assert_eq!(task_overflow["result"]["isError"], true);
    assert!(
        task_overflow["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("4/4")
    );

    // Sibling worker `audit` and Coordinator remain unaffected by `impl`'s exhausted quota.
    let (_, audit_second) = mcp_post(
        &ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "convention",
                    "title": "Audit item 2",
                    "body": "Sibling task quota is independent"
                }
            }
        }),
    )
    .await?;
    assert_eq!(audit_second["result"]["isError"], false, "{audit_second}");

    let (_, coord_ok) = mcp_post(
        &coord_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 32,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "decision",
                    "title": "Coordinator not bound by worker quota",
                    "body": "Coordinator proposals only obey repository pending cap"
                }
            }
        }),
    )
    .await?;
    assert_eq!(coord_ok["result"]["isError"], false, "{coord_ok}");

    // Custom BoardCircuitLimits overrides apply immediately.
    let (custom_ep, _g_custom) = st.register_board_token(
        BoardTokenSpec::worker(
            "/repo",
            "s1",
            "t-direct",
            "patch",
            "att-direct-custom",
            TaskWorkspace::Direct,
        )
        .with_limits(BoardCircuitLimits {
            max_memory_proposals_per_attempt: 1,
            max_memory_proposals_per_task: 2,
            ..Default::default()
        }),
    )?;
    let (_, custom_first) = mcp_post(
        &custom_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 40,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "pitfall",
                    "title": "Custom limit item 1",
                    "body": "Uses 1/1 attempt and 2/2 task"
                }
            }
        }),
    )
    .await?;
    assert_eq!(custom_first["result"]["isError"], false, "{custom_first}");
    let (_, custom_second) = mcp_post(
        &custom_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 41,
            "method": "tools/call",
            "params": {
                "name": "memory_propose",
                "arguments": {
                    "kind": "pitfall",
                    "title": "Custom limit item 2",
                    "body": "Blocked by custom 1/1 attempt cap"
                }
            }
        }),
    )
    .await?;
    assert_eq!(custom_second["result"]["isError"], true);
    assert!(
        custom_second["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("1/1")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_coordinator_readonly_denies_writes_and_advances_coordinator_cursor() -> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let (p1_id, p2_id, mem_id) = st.write_silent(|db| {
        let p1 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Contract,
                body: "Readonly coordinator contract #1".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: true,
            },
            &BoardCircuitLimits::default(),
        )?;
        let p2 = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("t-wt".into()),
                author_key: "impl".into(),
                author_attempt: Some("att-wt".into()),
                kind: BoardPostKind::Handoff,
                body: "Worker handoff #2".into(),
                mentions: vec!["coordinator".into()],
                reply_to: Some(p1.id),
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        let mem = memory::create(
            db,
            "/repo",
            &CreateRepoMemoryInput {
                kind: RepoMemoryKind::Architecture,
                title: "Readonly coordinator memory".into(),
                body: "Accessible through memory_read and context_search".into(),
                tags: vec!["coord".into()],
                pinned: true,
                status: Some(RepoMemoryStatus::Active),
                source_session_id: Some("s1".into()),
                source_post_id: Some(p1.id),
                supersedes_id: None,
                author_kind: Some(BoardAuthorKind::Coordinator),
                author_key: Some("coordinator".into()),
            },
        )?;
        Ok((p1.id, p2.id, mem.id))
    })?;

    let (coord_ro_ep, _g_ro) = st.register_board_token(
        BoardTokenSpec::coordinator_readonly("/repo", "s1").with_rev(3),
    )?;
    let (obs_ep, _g_obs) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // initialize advertises read-only coordinator instructions.
    let (status, init_res) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18" }
        }),
    )
    .await?;
    assert_eq!(status, 200);
    assert!(
        init_res["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("read-only coordinator")
    );

    // tools/list exposes only the 4 read tools, while retaining advanceCursor on board_read.
    let (_, ro_tools_res) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await?;
    let ro_tools = ro_tools_res["result"]["tools"].as_array().unwrap();
    let ro_names: Vec<&str> = ro_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        ro_names,
        vec![
            "board_read",
            "memory_read",
            "context_search",
            "context_read"
        ]
    );
    let ro_board_read = &ro_tools[0];
    assert!(
        ro_board_read["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .contains_key("advanceCursor"),
        "coordinator_readonly must retain advanceCursor in board_read schema"
    );

    let (_, obs_tools_res) = mcp_post(
        &obs_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
    )
    .await?;
    assert!(
        !obs_tools_res["result"]["tools"][0]["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .contains_key("advanceCursor"),
        "observer must not expose advanceCursor"
    );

    // Direct tools/call to write/sleep tools are rejected and leave DB state untouched.
    for (id, name, args) in [
        (
            10,
            "board_post",
            json!({"kind": "decision", "body": "illegal write", "pinned": true}),
        ),
        (
            11,
            "board_post",
            json!({"kind": "notice", "body": "illegal notice"}),
        ),
        (
            12,
            "memory_propose",
            json!({"kind": "decision", "title": "illegal proposal", "body": "denied"}),
        ),
        (13, "board_sleep", json!({"reason": "illegal sleep"})),
    ] {
        let (_, denied) = mcp_post(
            &coord_ro_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": args }
            }),
        )
        .await?;
        assert_eq!(denied["result"]["isError"], true, "tool={name} must fail");
    }

    let (post_count, pending_mem_count) = st.read_snapshot(|db| {
        Ok((
            board::list_all_posts(db, "s1")?.len(),
            memory::pending_proposal_count(db, "/repo")?,
        ))
    })?;
    assert_eq!(post_count, 2);
    assert_eq!(pending_mem_count, 0);

    // memory_read, context_search, and context_read all succeed under coordinator_readonly.
    let (_, mem_res) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": { "name": "memory_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(mem_res["result"]["isError"], false);
    assert_eq!(mem_res["result"]["structuredContent"]["count"], 1);

    let (_, search_res) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "context_search",
                "arguments": { "query": "Worker handoff #2", "sources": ["board"] }
            }
        }),
    )
    .await?;
    assert_eq!(search_res["result"]["isError"], false);
    assert_eq!(
        search_res["result"]["structuredContent"]["hits"][0]["id"],
        p2_id.to_string()
    );

    let (_, ctx_read_res) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 22,
            "method": "tools/call",
            "params": {
                "name": "context_read",
                "arguments": { "source": "memory", "id": mem_id }
            }
        }),
    )
    .await?;
    assert_eq!(ctx_read_res["result"]["isError"], false);

    // Incremental board_read advances COORDINATOR_CURSOR_ID monotonically.
    let (_, read1) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 30,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(read1["result"]["isError"], false);
    let posts1 = read1["result"]["structuredContent"]["posts"]
        .as_array()
        .unwrap();
    assert_eq!(posts1.len(), 2);
    assert_eq!(posts1[0]["id"], p1_id);
    assert_eq!(posts1[1]["id"], p2_id);
    assert_eq!(
        read1["result"]["structuredContent"]["cursorPostId"],
        json!(p2_id)
    );
    let db_cursor = st.read_snapshot(|db| board::cursor(db, "s1", COORDINATOR_CURSOR_ID))?;
    assert_eq!(
        db_cursor.as_ref().map(|c| c.last_read_post_id),
        Some(p2_id)
    );

    // Publish a 3rd post; filtered or advanceCursor=false reads do not advance COORDINATOR_CURSOR_ID.
    let p3_id = st.write_silent(|db| {
        Ok(board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("t-ro".into()),
                author_key: "audit".into(),
                author_attempt: Some("att-ro".into()),
                kind: BoardPostKind::Status,
                body: "Audit follow-up #3".into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?
        .id)
    })?;

    let (_, peek_read) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 31,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": { "advanceCursor": false } }
        }),
    )
    .await?;
    assert_eq!(peek_read["result"]["isError"], false);
    assert_eq!(
        peek_read["result"]["structuredContent"]["posts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        peek_read["result"]["structuredContent"]["cursorPostId"],
        json!(p2_id)
    );

    // Subsequent default incremental read returns post #3 and advances COORDINATOR_CURSOR_ID to p3_id.
    let (_, read2) = mcp_post(
        &coord_ro_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 32,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    assert_eq!(read2["result"]["isError"], false);
    let posts2 = read2["result"]["structuredContent"]["posts"]
        .as_array()
        .unwrap();
    assert_eq!(posts2.len(), 1);
    assert_eq!(posts2[0]["id"], p3_id);
    assert_eq!(
        read2["result"]["structuredContent"]["cursorPostId"],
        json!(p3_id)
    );
    let db_cursor_after =
        st.read_snapshot(|db| board::cursor(db, "s1", COORDINATOR_CURSOR_ID))?;
    assert_eq!(
        db_cursor_after.as_ref().map(|c| c.last_read_post_id),
        Some(p3_id)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_board_read_max_body_chars_head_tail_truncation_and_internal_read_posts_compat()
-> Result<()> {
    let (_dir, st) = setup_board_state()?;
    let short_body = "短帖正文：保持原样不截断";
    let head_marker = "HEAD_头🚀_START_";
    let tail_marker = "_END_尾🎯_TAIL";
    let long_body = format!("{head_marker}{}{tail_marker}", "中".repeat(3_200));
    let long_full_chars = long_body.chars().count();
    assert!(long_full_chars > DEFAULT_READ_MAX_BODY_CHARS);

    let (short_id, long_id) = st.write_silent(|db| {
        let p_short = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Coordinator,
                author_task_id: None,
                author_key: "coordinator".into(),
                author_attempt: None,
                kind: BoardPostKind::Notice,
                body: short_body.into(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        let p_long = board::create_post(
            db,
            &BoardPostInput {
                requirement: "s1".into(),
                rev: Some(3),
                author_kind: BoardAuthorKind::Worker,
                author_task_id: Some("t-wt".into()),
                author_key: "impl".into(),
                author_attempt: Some("att-wt".into()),
                kind: BoardPostKind::Handoff,
                body: long_body.clone(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes: None,
                pinned: false,
            },
            &BoardCircuitLimits::default(),
        )?;
        Ok((p_short.id, p_long.id))
    })?;

    let (obs_ep, _g_obs) =
        st.register_board_token(BoardTokenSpec::observer("/repo", "s1", "reviewer"))?;

    // Validate board_read inputSchema for maxBodyChars (1..=MAX_POST_BODY_CHARS).
    let (_, list_res) = mcp_post(
        &obs_ep,
        None,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await?;
    let read_schema = &list_res["result"]["tools"][0]["inputSchema"];
    let validator = jsonschema::validator_for(read_schema)?;
    assert!(validator.is_valid(&json!({ "maxBodyChars": 1 })));
    assert!(validator.is_valid(&json!({ "maxBodyChars": DEFAULT_READ_MAX_BODY_CHARS })));
    assert!(validator.is_valid(&json!({ "maxBodyChars": MAX_POST_BODY_CHARS })));
    assert!(!validator.is_valid(&json!({ "maxBodyChars": 0 })));
    assert!(!validator.is_valid(&json!({ "maxBodyChars": MAX_POST_BODY_CHARS + 1 })));

    for bad_max in [json!(0), json!(-1), json!(MAX_POST_BODY_CHARS + 1)] {
        let (_, bad_res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "board_read",
                    "arguments": { "maxBodyChars": bad_max }
                }
            }),
        )
        .await?;
        assert_eq!(
            bad_res["result"]["isError"], true,
            "maxBodyChars={bad_max} must fail"
        );
    }

    // Default board_read (maxBodyChars = 2000): short post untouched, long post head-tail truncated.
    let (_, default_res) = mcp_post(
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
    assert_eq!(default_res["result"]["isError"], false, "{default_res}");
    let posts = default_res["result"]["structuredContent"]["posts"]
        .as_array()
        .unwrap();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0]["id"], short_id);
    assert_eq!(posts[0]["body"], short_body);
    assert!(posts[0].get("truncated").is_none());
    assert!(posts[0].get("fullBodyChars").is_none());

    assert_eq!(posts[1]["id"], long_id);
    assert_eq!(posts[1]["truncated"], json!(true));
    assert_eq!(posts[1]["fullBodyChars"], json!(long_full_chars));
    let truncated_body = posts[1]["body"].as_str().unwrap();
    assert_eq!(truncated_body.chars().count(), DEFAULT_READ_MAX_BODY_CHARS);
    assert!(truncated_body.starts_with(head_marker));
    assert!(truncated_body.ends_with(tail_marker));

    // Text block payload mirrors structuredContent verbatim.
    let text_payload: Value =
        serde_json::from_str(default_res["result"]["content"][0]["text"].as_str().unwrap())?;
    assert_eq!(text_payload["posts"][1]["truncated"], json!(true));
    assert_eq!(
        text_payload["posts"][1]["fullBodyChars"],
        json!(long_full_chars)
    );

    // Small custom maxBodyChars values preserve UTF-8 safety across multi-byte CJK & emoji boundaries.
    for custom_cap in [1usize, 5, 80] {
        let (_, custom_res) = mcp_post(
            &obs_ep,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": 10 + custom_cap,
                "method": "tools/call",
                "params": {
                    "name": "board_read",
                    "arguments": { "maxBodyChars": custom_cap }
                }
            }),
        )
        .await?;
        assert_eq!(custom_res["result"]["isError"], false);
        let p_long = &custom_res["result"]["structuredContent"]["posts"][1];
        assert_eq!(p_long["truncated"], json!(true));
        assert_eq!(p_long["fullBodyChars"], json!(long_full_chars));
        let body = p_long["body"].as_str().unwrap();
        assert_eq!(body.chars().count(), custom_cap);
        if custom_cap >= 80 {
            assert!(body.starts_with(head_marker));
            assert!(body.ends_with(tail_marker));
        }
    }

    // Explicit maxBodyChars = MAX_POST_BODY_CHARS returns the full untruncated post via MCP.
    let (_, full_mcp_res) = mcp_post(
        &obs_ep,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "board_read",
                "arguments": { "maxBodyChars": MAX_POST_BODY_CHARS }
            }
        }),
    )
    .await?;
    assert_eq!(full_mcp_res["result"]["isError"], false);
    let full_mcp_long = &full_mcp_res["result"]["structuredContent"]["posts"][1];
    assert_eq!(full_mcp_long["body"], long_body);
    assert!(full_mcp_long.get("truncated").is_none());
    assert!(full_mcp_long.get("fullBodyChars").is_none());

    // Internal non-MCP board::read_posts remains completely untruncated by default.
    let internal = st.read_snapshot(|db| board::read_posts(db, "s1", &BoardReadQuery::default()))?;
    assert_eq!(internal.posts.len(), 2);
    assert_eq!(internal.posts[1].body, long_body);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_board_read_total_char_budget_paginates_cursor_without_losing_posts() -> Result<()> {
    let (_dir, st) = setup_board_state()?;

    // Seed 5 posts of 10,000 chars each in s1 (total 50,000 chars > 24,000 budget),
    // plus 15 posts of 3,000 chars each in s2 to test default 2,000-char truncation * 12 = 24,000 budget.
    let (s1_ids, s2_ids) = st.write_silent(|db| {
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s2', '/repo', 'budget default test', 'running', 1, 'main', 'base1')",
            [],
        )?;
        let mut ids1 = Vec::new();
        for idx in 1..=5 {
            let prefix = format!("S1P{idx}_HEAD_");
            let suffix = format!("_TAIL_S1P{idx}");
            let filler_len = 10_000usize - prefix.chars().count() - suffix.chars().count();
            let body = format!("{prefix}{}{suffix}", "甲".repeat(filler_len));
            assert_eq!(body.chars().count(), 10_000);
            let post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s1".into(),
                    rev: Some(3),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body,
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            ids1.push(post.id);
        }

        let mut ids2 = Vec::new();
        for idx in 1..=15 {
            let prefix = format!("S2P{idx:02}_");
            let filler_len = 3_000usize - prefix.chars().count();
            let body = format!("{prefix}{}", "乙".repeat(filler_len));
            assert_eq!(body.chars().count(), 3_000);
            let post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s2".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Status,
                    body,
                    mentions: Vec::new(),
                    reply_to: None,
                    supersedes: None,
                    pinned: false,
                },
                &BoardCircuitLimits::default(),
            )?;
            ids2.push(post.id);
        }
        Ok((ids1, ids2))
    })?;

    // 1. CoordinatorReadonly paginates 5 * 10,000-char posts with maxBodyChars=16000:
    //    Page 1 -> [0, 1] (20,000 <= 24,000), Page 2 -> [2, 3] (20,000 <= 24,000), Page 3 -> [4] (10,000).
    let (coord_ro_s1, _g1) =
        st.register_board_token(BoardTokenSpec::coordinator_readonly("/repo", "s1"))?;
    let mut collected_s1 = Vec::new();
    for (page_idx, expected_slice, expected_has_more) in [
        (1, &s1_ids[0..2], true),
        (2, &s1_ids[2..4], true),
        (3, &s1_ids[4..5], false),
    ] {
        let (_, page) = mcp_post(
            &coord_ro_s1,
            None,
            &json!({
                "jsonrpc": "2.0",
                "id": page_idx,
                "method": "tools/call",
                "params": {
                    "name": "board_read",
                    "arguments": { "maxBodyChars": MAX_POST_BODY_CHARS }
                }
            }),
        )
        .await?;
        assert_eq!(page["result"]["isError"], false, "{page}");
        let sc = &page["result"]["structuredContent"];
        assert_eq!(sc["hasMore"], json!(expected_has_more), "page={page_idx}");
        assert_eq!(sc["latestPostId"], json!(s1_ids[4]));
        let page_posts = sc["posts"].as_array().unwrap();
        let page_ids: Vec<i64> = page_posts
            .iter()
            .map(|p| p["id"].as_i64().unwrap())
            .collect();
        assert_eq!(page_ids, expected_slice, "page={page_idx}");
        let total_chars: usize = page_posts
            .iter()
            .map(|p| p["body"].as_str().unwrap().chars().count())
            .sum();
        assert!(total_chars <= MAX_READ_TOTAL_BODY_CHARS);
        let expected_cursor = *expected_slice.last().unwrap();
        assert_eq!(sc["cursorPostId"], json!(expected_cursor));
        let db_cursor =
            st.read_snapshot(|db| board::cursor(db, "s1", COORDINATOR_CURSOR_ID))?;
        assert_eq!(
            db_cursor.as_ref().map(|c| c.last_read_post_id),
            Some(expected_cursor),
            "DB cursor must only advance to last returned post on page {page_idx}"
        );
        collected_s1.extend(page_ids);
    }
    assert_eq!(collected_s1, s1_ids);

    // Next incremental read at watermark returns empty with hasMore=false.
    let (_, empty_after) = mcp_post(
        &coord_ro_s1,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "board_read",
                "arguments": { "maxBodyChars": MAX_POST_BODY_CHARS }
            }
        }),
    )
    .await?;
    assert_eq!(
        empty_after["result"]["structuredContent"]["posts"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        empty_after["result"]["structuredContent"]["hasMore"],
        json!(false)
    );

    // 2. Default maxBodyChars (2,000) across 15 * 3,000-char posts in s2:
    //    Page 1 -> 12 truncated posts (24,000 chars), hasMore=true; Page 2 -> 3 truncated posts (6,000 chars), hasMore=false.
    let (coord_ro_s2, _g2) =
        st.register_board_token(BoardTokenSpec::coordinator_readonly("/repo", "s2"))?;
    let (_, s2_page1) = mcp_post(
        &coord_ro_s2,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    let sc1 = &s2_page1["result"]["structuredContent"];
    let p_arr1 = sc1["posts"].as_array().unwrap();
    assert_eq!(p_arr1.len(), 12);
    assert_eq!(sc1["hasMore"], json!(true));
    assert_eq!(sc1["cursorPostId"], json!(s2_ids[11]));
    for p in p_arr1 {
        assert_eq!(p["truncated"], json!(true));
        assert_eq!(p["fullBodyChars"], json!(3_000));
        assert_eq!(
            p["body"].as_str().unwrap().chars().count(),
            DEFAULT_READ_MAX_BODY_CHARS
        );
    }

    let (_, s2_page2) = mcp_post(
        &coord_ro_s2,
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "board_read", "arguments": {} }
        }),
    )
    .await?;
    let sc2 = &s2_page2["result"]["structuredContent"];
    let p_arr2 = sc2["posts"].as_array().unwrap();
    assert_eq!(p_arr2.len(), 3);
    assert_eq!(sc2["hasMore"], json!(false));
    assert_eq!(sc2["cursorPostId"], json!(s2_ids[14]));

    let mut collected_s2: Vec<i64> = p_arr1
        .iter()
        .chain(p_arr2.iter())
        .map(|p| p["id"].as_i64().unwrap())
        .collect();
    assert_eq!(collected_s2.len(), 15);
    assert_eq!(collected_s2, s2_ids);
    collected_s2.dedup();
    assert_eq!(collected_s2.len(), 15);

    // 3. Direct helper verification: at-least-1-post guarantee even when a single post exceeds total_body_budget.
    let two_posts = st.read_snapshot(|db| {
        Ok(board::read_posts(
            db,
            "s1",
            &BoardReadQuery {
                limit: Some(2),
                ..Default::default()
            },
        )?
        .posts)
    })?;
    let (kept, vals, stopped) = budget_read_posts(two_posts, 2_000, 100)?;
    assert_eq!(kept.len(), 1);
    assert_eq!(vals.len(), 1);
    assert!(stopped);
    assert_eq!(kept[0].id, s1_ids[0]);
    Ok(())
}
