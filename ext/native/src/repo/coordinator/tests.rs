use super::*;
use crate::state::one;

mod capsule_rebuild;
mod escalation;
mod native_context;
mod native_interrupt;

fn run_scripted_turn(
    st: &Arc<State>,
    root: &str,
    session_id: &str,
    token: &str,
    user_text: &str,
) -> Result<()> {
    let source = st.write(root, |db| {
        db.execute(
            "INSERT INTO messages(requirement,role,content,analysis_state)
             VALUES(?1,'user',?2,'running')",
            params![session_id, user_text],
        )?;
        let source = db.last_insert_rowid();
        db.execute(
            "UPDATE sessions SET analyzing=1, analysis=?1, error=NULL WHERE id=?2",
            params![token, session_id],
        )?;
        Ok(source)
    })?;
    let runtime = crate::process::runtime()?;
    analyze(
        st,
        &runtime,
        session_id.to_owned(),
        root.to_owned(),
        token.to_owned(),
        source,
        AnalysisKind::Normal,
    );
    st.drain(session_id);
    Ok(())
}

fn mcp_post_sync(
    endpoint: &crate::board_mcp::BoardMcpEndpoint,
    body: &Value,
) -> Result<(u16, Value)> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    let stripped = endpoint
        .url()
        .strip_prefix("http://")
        .context("expected http loopback URL")?;
    let (addr, path) = stripped
        .split_once('/')
        .map_or((stripped, "/"), |(a, p)| (a, p));
    let req_path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    let payload = serde_json::to_vec(body)?;
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let req = format!(
        "POST {req_path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        endpoint.bearer_header_value(),
        payload.len()
    );
    stream.write_all(req.as_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("malformed HTTP response")?;
    let head = std::str::from_utf8(&raw[..split])?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .context("missing HTTP status")?;
    let resp_body = &raw[split + 4..];
    let parsed = if resp_body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(resp_body)?
    };
    Ok((status, parsed))
}
