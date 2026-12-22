//! Thin facade for the process-local loopback Streamable HTTP MCP server exposing
//! session coordination board and repository memory tools.

mod http;
mod tools;

#[cfg(test)]
mod tests;

/// Canonical MCP server name injected into Codex and Antigravity ACP sessions.
pub(crate) const BOARD_MCP_SERVER_NAME: &str = "workbench_board";

#[allow(unused_imports)]
pub(crate) use http::BoardPrincipal;
pub(crate) use http::{BoardMcpEndpoint, BoardMcpServer, BoardTokenGuard, BoardTokenSpec};
pub(crate) use tools::BOARD_MCP_TOOL_NAMES;
