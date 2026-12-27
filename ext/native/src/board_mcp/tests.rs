//! Unit and integration tests for the loopback Streamable HTTP board & memory MCP server.

mod board_tools;
mod context_recall;
mod http_auth;
mod memory_tools;

use super::{
    BOARD_MCP_SERVER_NAME, BoardMcpEndpoint, BoardTokenSpec, tools::DEFAULT_READ_MAX_BODY_CHARS,
};
use crate::{
    repo::{
        TaskWorkspace,
        board::{
            self, BoardAuthorKind, BoardCircuitLimits, BoardEvent, BoardEventHook, BoardPostInput,
            BoardPostKind, BoardReadQuery, COORDINATOR_CURSOR_ID, MAX_POST_BODY_CHARS,
        },
        capsule::{self, CapsuleSource, SessionCapsule},
        memory::{
            self, CreateRepoMemoryInput, MAX_PENDING_PROPOSALS_PER_REPO, RepoMemoryKind,
            RepoMemoryStatus,
        },
    },
    state::State,
};
use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

fn setup_board_state() -> Result<(tempfile::TempDir, Arc<State>)> {
    let dir = tempfile::tempdir()?;
    let st = State::open(dir.path())?;
    st.write_silent(|db| {
        db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
        db.execute(
            "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
             VALUES('s1', '/repo', 'mcp test', 'running', 3, 'main', 'base1')",
            [],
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
