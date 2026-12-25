//! Unit and integration tests for the loopback Streamable HTTP board & memory MCP server.

mod board_tools;
mod context_recall;
mod http_auth;
mod memory_tools;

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
