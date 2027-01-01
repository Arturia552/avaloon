//! MCP tool catalog, input validation, authorization, and execution for session board
//! and repository memory tools.

use super::http::{
    BoardPrincipal, BoardTokenSpec, JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, McpHttpReply,
    jsonrpc_err, jsonrpc_ok,
};
use crate::{
    files,
    repo::{
        board::{
            self, BoardAuthorKind, BoardPost, BoardPostInput, BoardPostKind, BoardReadQuery,
            BoardSleepInput, MAX_BOARD_ATTACHMENTS, MAX_POST_BODY_CHARS, MAX_READ_LIMIT,
            MAX_SLEEP_REASON_CHARS,
        },
        canvas::{self, CanvasKind, CanvasPatchEdit, PatchCanvasInput, UpsertCanvasInput},
        context_recall::{
            self, ContextReadRequest, ContextSearchQuery, RecallItemSource, RecallScope,
            RecallSearchScope, RecallSearchSource,
        },
        memory::{
            self, ProposeRepoMemoryInput, RepoMemoryKind, RepoMemoryQuery, RepoMemoryStatus,
        },
    },
    state::State,
};
use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

/// Canonical tool names served by [`super::BoardMcpServer`] and whitelisted in ACP permissions.
pub(crate) const BOARD_MCP_TOOL_NAMES: &[&str] = &[
    "board_read",
    "board_post",
    "board_sleep",
    "memory_read",
    "memory_propose",
    "context_search",
    "context_read",
    "canvas_list",
    "canvas_read",
    "canvas_upsert",
    "canvas_patch",
];

/// Maximum number of MCP `image` content blocks appended to a single `board_read` response.
pub(super) const MAX_READ_IMAGE_BLOCKS: usize = 4;
/// Maximum raw byte length of a single image returned verbatim before thumbnail downscaling.
pub(super) const MAX_READ_IMAGE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum cumulative raw byte length across all MCP `image` blocks in one `board_read` call.
pub(super) const MAX_READ_IMAGES_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// Target max edge when downscaling oversized board images for MCP `image` blocks.
const READ_IMAGE_THUMBNAIL_MAX_DIM: u32 = 1024;
/// Default page size for `memory_read` when `limit` is omitted.
const DEFAULT_MEMORY_READ_LIMIT: usize = 50;
/// Maximum page size allowed by `memory_read`.
const MAX_MEMORY_READ_LIMIT: usize = 200;
/// Default per-post character budget for `board_read` when `maxBodyChars` is omitted.
pub(super) const DEFAULT_READ_MAX_BODY_CHARS: usize = 2_000;
/// Maximum cumulative post body characters returned in a single `board_read` response.
pub(super) const MAX_READ_TOTAL_BODY_CHARS: usize = 24_000;

fn tool_ok(payload: Value) -> Result<Value> {
    tool_ok_with_blocks(payload, Vec::new())
}

fn tool_ok_with_blocks(payload: Value, extra_blocks: Vec<Value>) -> Result<Value> {
    let text = serde_json::to_string(&payload)?;
    let mut content = Vec::with_capacity(1 + extra_blocks.len());
    content.push(json!({ "type": "text", "text": text }));
    content.extend(extra_blocks);
    Ok(json!({
        "content": content,
        "structuredContent": payload,
        "isError": false,
    }))
}

fn tool_err(message: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": message.into() }],
        "isError": true,
    })
}

pub(super) fn tool_definitions(record: &BoardTokenSpec) -> Vec<Value> {
    let all_kinds: Vec<&str> = BoardPostKind::ALL.iter().map(|k| k.as_str()).collect();
    let all_memory_kinds: Vec<&str> = RepoMemoryKind::ALL.iter().map(|k| k.as_str()).collect();
    let all_memory_statuses: Vec<&str> = RepoMemoryStatus::ALL.iter().map(|s| s.as_str()).collect();
    let all_recall_search_scopes: Vec<&str> =
        RecallSearchScope::ALL.iter().map(|s| s.as_str()).collect();
    let all_recall_search_sources: Vec<&str> =
        RecallSearchSource::ALL.iter().map(|s| s.as_str()).collect();
    let all_recall_item_sources: Vec<&str> =
        RecallItemSource::ALL.iter().map(|s| s.as_str()).collect();
    let all_canvas_kinds: Vec<&str> = CanvasKind::ALL.iter().map(|k| k.as_str()).collect();

    let mut read_props = serde_json::Map::new();
    read_props.insert(
        "afterId".into(),
        json!({
            "type": "integer",
            "minimum": 0,
            "description": "Only return posts with id strictly greater than afterId. Defaults to caller's read cursor."
        }),
    );
    if record.cursor_task_id().is_some() {
        read_props.insert(
            "advanceCursor".into(),
            json!({
                "type": "boolean",
                "description": "Advance caller's read cursor monotonically. Defaults to true for unfiltered incremental reads."
            }),
        );
    }
    read_props.insert(
        "kinds".into(),
        json!({
            "type": "array",
            "items": {
                "type": "string",
                "enum": all_kinds
            },
            "description": "Optional filter by post kinds."
        }),
    );
    read_props.insert(
        "authorKey".into(),
        json!({ "type": "string", "description": "Optional exact author key filter." }),
    );
    read_props.insert(
        "mention".into(),
        json!({ "type": "string", "description": "Optional mentioned actor key filter." }),
    );
    read_props.insert(
        "replyTo".into(),
        json!({ "type": "integer", "minimum": 1, "description": "Optional parent post ID filter." }),
    );
    read_props.insert(
        "pinnedOnly".into(),
        json!({ "type": "boolean", "description": "Restrict results to pinned posts." }),
    );
    read_props.insert(
        "includeSuperseded".into(),
        json!({ "type": "boolean", "description": "Include posts superseded by newer posts." }),
    );
    read_props.insert(
        "includeImages".into(),
        json!({
            "type": "boolean",
            "description": format!(
                "When true, append bounded MCP image blocks (up to {MAX_READ_IMAGE_BLOCKS} images, {} MiB total) for image attachments in returned posts. Defaults to false (attachment metadata only).",
                MAX_READ_IMAGES_TOTAL_BYTES / (1024 * 1024)
            )
        }),
    );
    read_props.insert(
        "limit".into(),
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": MAX_READ_LIMIT,
            "description": "Maximum number of posts to return."
        }),
    );
    read_props.insert(
        "maxBodyChars".into(),
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": MAX_POST_BODY_CHARS,
            "description": format!(
                "Maximum UTF-8 characters per post body before head-tail truncation (1..={MAX_POST_BODY_CHARS}, defaults to {DEFAULT_READ_MAX_BODY_CHARS})."
            )
        }),
    );

    let mut tools = vec![json!({
        "name": "board_read",
        "description": "Read posts from the current session's coordination board with optional cursor pagination, filters, attachment metadata, and on-demand bounded image blocks.",
        "inputSchema": {
            "type": "object",
            "properties": Value::Object(read_props),
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    })];

    if record.post_author().is_some() {
        let kinds = if record.can_post_decision() {
            json!(all_kinds)
        } else {
            let worker_kinds: Vec<&str> = BoardPostKind::ALL
                .iter()
                .filter(|k| **k != BoardPostKind::Decision)
                .map(|k| k.as_str())
                .collect();
            json!(worker_kinds)
        };
        let mut post_props = serde_json::Map::new();
        post_props.insert(
            "kind".into(),
            json!({
                "type": "string",
                "enum": kinds,
                "description": "Ask peers with question/request and reply with answer. Routine completion automatically publishes a handoff. Use a manual handoff for key details or attachments."
            }),
        );
        post_props.insert(
            "body".into(),
            json!({
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_POST_BODY_CHARS,
                "description": "Post content."
            }),
        );
        post_props.insert(
            "mentions".into(),
            json!({
                "type": "array",
                "items": { "type": "string" },
                "description": "Actor keys to notify. Only question/blocker explicitly addressed to coordinator or lead request arbitration."
            }),
        );
        post_props.insert(
            "replyTo".into(),
            json!({ "type": "integer", "minimum": 1, "description": "Optional original post ID for a reply. Replies do not close worker blockers." }),
        );
        post_props.insert(
            "supersedes".into(),
            json!({ "type": "integer", "minimum": 1, "description": "Optional older post ID to supersede. Worker blockers require resolveBlocker." }),
        );
        if record.worker_task_id().is_some() {
            post_props.insert(
                "resolveBlocker".into(),
                json!({ "type": "integer", "minimum": 1, "description": "With kind=status, close an active blocker reported by your task. Supply the original post ID. Sets replyTo and supersedes automatically. Ordinary replies do not close blockers." }),
            );
        }
        post_props.insert(
            "attachments".into(),
            json!({
                "type": "array",
                "maxItems": MAX_BOARD_ATTACHMENTS,
                "items": { "type": "string", "minLength": 1 },
                "description": "Optional file paths within the caller's workspace or repository root to snapshot and attach (max 16 files, 8 MiB each, 32 MiB total; images and UTF-8/UTF-16 text supported)."
            }),
        );
        if record.can_pin() {
            post_props.insert(
                "pinned".into(),
                json!({ "type": "boolean", "description": "Pin this post in the session board context (coordinator only)." }),
            );
        }
        tools.push(json!({
            "name": "board_post",
            "description": "Publish a post to the current session's coordination board with optional sandboxed file attachments. Author identity is bound by the active token.",
            "inputSchema": {
                "type": "object",
                "properties": Value::Object(post_props),
                "required": ["kind", "body"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        }));
    }

    if record.can_sleep() {
        tools.push(json!({
            "name": "board_sleep",
            "description": "Register a watermark-guarded sleep intent while waiting for board updates or replies. Aborts and returns new posts if relevant posts already arrived.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "afterPostId": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Last post ID observed before sleeping. Defaults to caller's read cursor."
                    },
                    "reason": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_SLEEP_REASON_CHARS,
                        "description": "Concise explanation of what this worker is waiting for."
                    },
                    "waitFor": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Actor keys whose relevant answers or handoffs this worker is waiting for."
                    }
                },
                "required": ["reason"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }));
    }

    tools.push(json!({
        "name": "memory_read",
        "description": "Read persistent repository-level memories for the current repository. Defaults to active memories only.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "statuses": {
                    "type": "array",
                    "items": { "type": "string", "enum": all_memory_statuses },
                    "description": "Optional status filter. Defaults to [\"active\"]."
                },
                "kinds": {
                    "type": "array",
                    "items": { "type": "string", "enum": all_memory_kinds },
                    "description": "Optional filter by memory categories."
                },
                "tag": {
                    "type": "string",
                    "maxLength": memory::MAX_TAG_CHARS,
                    "description": "Optional exact normalized tag filter."
                },
                "search": {
                    "type": "string",
                    "description": "Optional case-insensitive substring query across title, body, and tags."
                },
                "pinnedOnly": {
                    "type": "boolean",
                    "description": "Restrict results to pinned memories."
                },
                "includeProposed": {
                    "type": "boolean",
                    "description": "Include pending proposed memories alongside active memories."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_MEMORY_READ_LIMIT,
                    "description": "Maximum number of memories to return."
                }
            },
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    }));

    if record.memory_author().is_some() {
        let description = if record.worker_task_id().is_some() {
            format!(
                "Propose a persistent repository-level memory for user approval (status='proposed'; worker quota: max {} per attempt, {} per task in this session, capped at {} pending proposals per repository).",
                record.limits.max_memory_proposals_per_attempt,
                record.limits.max_memory_proposals_per_task,
                memory::MAX_PENDING_PROPOSALS_PER_REPO
            )
        } else {
            format!(
                "Propose a persistent repository-level memory for user approval (status='proposed'; capped at {} pending proposals per repository).",
                memory::MAX_PENDING_PROPOSALS_PER_REPO
            )
        };
        tools.push(json!({
            "name": "memory_propose",
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": all_memory_kinds,
                        "description": "Semantic category of the repository memory."
                    },
                    "title": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": memory::MAX_TITLE_CHARS,
                        "description": "Concise single-line memory title."
                    },
                    "body": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": memory::MAX_BODY_CHARS,
                        "description": "Detailed memory content."
                    },
                    "tags": {
                        "type": "array",
                        "maxItems": memory::MAX_TAGS_PER_MEMORY,
                        "items": {
                            "type": "string",
                            "maxLength": memory::MAX_TAG_CHARS
                        },
                        "description": "Optional tags for categorization and search."
                    },
                    "sourcePostId": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional board post ID in the current session that originated this proposal."
                    },
                    "supersedesId": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Optional existing repository memory ID that this proposal supersedes."
                    }
                },
                "required": ["kind", "title", "body"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }));
    }

    tools.push(json!({
        "name": "context_search",
        "description": "Search lossless historical session records (messages, board posts, verification/timeline events) and active repository memories within the current session (scope=\"session\", default) or across all sessions in the current repository (scope=\"repository\"). Uses FTS5 trigram search with automatic short-term fallback.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": context_recall::MAX_QUERY_CHARS,
                    "description": "Search query text (supports CJK, English, code symbols, and short 1-2 character terms)."
                },
                "scope": {
                    "type": "string",
                    "enum": all_recall_search_scopes,
                    "description": "Search scope: \"session\" (default, current session plus repository memories) or \"repository\" (cross-session search across all sessions in the current repository)."
                },
                "sources": {
                    "type": "array",
                    "items": {
                        "type": "string",
                        "enum": all_recall_search_sources
                    },
                    "description": "Optional corpus filters. Omit or pass an empty array to search all buckets."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": context_recall::MAX_SEARCH_LIMIT,
                    "description": format!(
                        "Maximum number of search hits to return (1..={}, defaults to {}).",
                        context_recall::MAX_SEARCH_LIMIT,
                        context_recall::DEFAULT_SEARCH_LIMIT
                    )
                },
                "beforeId": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional inclusive upper ID bound for messages, board, verification, and timeline records."
                },
                "afterId": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Optional exclusive lower ID bound for messages, board, verification, and timeline records."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    }));

    tools.push(json!({
        "name": "context_read",
        "description": "Read the full lossless content of a specific session record, repository memory, or session capsule with UTF-8 character pagination. Pass optional sessionId to read historical records from another session in the same repository.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "source": {
                    "type": "string",
                    "enum": all_recall_item_sources,
                    "description": "Record source bucket to read from."
                },
                "id": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Record identifier returned by context_search (required for message, board_post, timeline, memory; optional for capsule)."
                },
                "sessionId": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Optional session ID within the same repository to read historical records from. Defaults to the current session."
                },
                "offsetChars": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Zero-based UTF-8 character offset into the full item content. Defaults to 0."
                },
                "maxChars": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": context_recall::MAX_READ_MAX_CHARS,
                    "description": format!(
                        "Maximum UTF-8 characters to return per page (1..={}, defaults to {}).",
                        context_recall::MAX_READ_MAX_CHARS,
                        context_recall::DEFAULT_READ_MAX_CHARS
                    )
                }
            },
            "required": ["source"],
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    }));

    tools.push(json!({
        "name": "canvas_list",
        "description": "List session canvases (lightweight metadata without body) shared across native chat and orchestration mode.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "includeArchived": {
                    "type": "boolean",
                    "description": "Include archived canvases in the listing. Defaults to false."
                }
            },
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    }));

    tools.push(json!({
        "name": "canvas_read",
        "description": "Read a session canvas by canvasId or slug with 1-based line-range slicing (startLine/endLine/lineNumbers) or UTF-8 character pagination (offsetChars), version history metadata, and optional read-only persisted uiState (cross-version JSON object up to 64 KiB saved by interactive html/react/vue canvases via window.avaloon.setState).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "canvasId": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Canvas ID. Provide either canvasId or slug."
                },
                "slug": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Canvas slug within the current session. Provide either canvasId or slug."
                },
                "version": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional historical version number. Defaults to currentVersion."
                },
                "offsetChars": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Zero-based UTF-8 character offset into the canvas content. Defaults to 0. Mutually exclusive with startLine/endLine/lineNumbers when > 0."
                },
                "startLine": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional 1-based inclusive starting line number for line-range slicing. Mutually exclusive with offsetChars > 0."
                },
                "endLine": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional 1-based inclusive ending line number for line-range slicing (must be >= startLine when both are set). Mutually exclusive with offsetChars > 0."
                },
                "lineNumbers": {
                    "type": "boolean",
                    "description": "Whether to prefix each line with \"{n}| \" in line-range mode. Defaults to true when slicing by lines; setting it enables line-range mode."
                },
                "maxChars": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": canvas::MAX_READ_PAGE_CHARS,
                    "description": format!(
                        "Maximum UTF-8 characters to return per page or line slice (1..={}, defaults to {}).",
                        canvas::MAX_READ_PAGE_CHARS,
                        canvas::DEFAULT_READ_PAGE_CHARS
                    )
                }
            },
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    }));

    if record.canvas_author().is_some() {
        tools.push(json!({
            "name": "canvas_upsert",
            "description": format!(
                "Create a session canvas with a stable slug and omit expectedVersion. For updates, call canvas_read first and pass currentVersion as expectedVersion. Reuse the slug for full rewrites. Use canvas_patch for local edits. On ERR_CANVAS_VERSION_CONFLICT, reread and merge before retrying. \
Send raw content ({} KiB max, {} writes per attempt/turn shared with canvas_patch). \
Use GFM for markdown, source for code or mermaid, and static svg (scripts, events, foreignObject, SMIL and external assets stripped). \
chart requires custom JSON like {{\"chartType\":\"bar\",\"data\":[{{\"x\":\"A\",\"y\":1}}]}}. Use nonempty data with x/y for bar/line/area, label/value for pie, source/target/value for acyclic sankey, id/parent/value for treemap. \
html runs offline with inline CSS/JS only (no CDN, fetch or frames). react requires single-file TSX/JSX with export default. Use a Vue 3 SFC for vue (plain global CSS, runtime defineProps or withDefaults). Both support Tailwind v4 and npm via esm.sh/jsDelivr. No local imports or dynamic import expressions. \
In html/react/vue, storage is ephemeral. Use window.avaloon.getState()/setState() for persistent JSON state (64 KiB). sendPrompt/emitAction require a trusted user gesture (1s cooldown).",
                avaloon_canvas::CANVAS_MAX_CONTENT_BYTES / 1024,
                avaloon_canvas::CANVAS_MAX_WRITES_PER_TURN
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 128,
                        "description": "Stable kebab-case or identifier slug unique within the session (no whitespace)."
                    },
                    "title": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 200,
                        "description": "Concise human-readable canvas title."
                    },
                    "kind": {
                        "type": "string",
                        "enum": all_canvas_kinds,
                        "description": "Canvas rendering kind."
                    },
                    "language": {
                        "type": "string",
                        "maxLength": 64,
                        "description": "Optional syntax language identifier for code canvases (e.g. rust, typescript, sql)."
                    },
                    "content": {
                        "type": "string",
                        "description": "Full UTF-8 canvas body (max 512 KiB). Format specs and hard sandbox limits by kind: \
(1) markdown: GFM Markdown with math formulas (native rendered, no HTML/JS execution). \
(2) code: standalone source code or config template (syntax highlighted via `language`, not executed). \
(3) chart: custom declarative JSON spec (NOT Vega-Lite/Chart.js/ECharts; invalid specs fail with ERR_CANVAS_CHART_INVALID). Top-level object requires `chartType` ('bar'|'line'|'area'|'pie'|'sankey'|'treemap') and non-empty `data` array, plus optional `title`, `subtitle`, and `options` (`{stacked?: boolean, curve?: 'linear'|'natural'|'stepAfter', innerRadius?: number|'45%'}`). Per-type fields: bar/line/area use `xField` (default 'x'), `yField` (default 'y', finite number), optional `seriesField`; pie uses `labelField` (default 'label') and `valueField` (default 'value', positive number); sankey requires acyclic positive flows via node `data` (`labelField`, default 'name') + `links` (`[{source, target, value}]`, optional `sourceField`/`targetField`/`valueField`) or flat `data` (`[{source, target, value}]`); treemap uses `idField` (default 'id'), `parentField` (default 'parent'), `valueField` (default 'value', >=0), optional `labelField`. Minimal examples: bar `{\"chartType\":\"bar\",\"title\":\"Q1\",\"xField\":\"month\",\"yField\":\"rev\",\"seriesField\":\"region\",\"data\":[{\"month\":\"Jan\",\"rev\":120,\"region\":\"CN\"}],\"options\":{\"stacked\":false}}`; pie `{\"chartType\":\"pie\",\"labelField\":\"name\",\"valueField\":\"val\",\"data\":[{\"name\":\"A\",\"val\":60}],\"options\":{\"innerRadius\":\"45%\"}}`; sankey `{\"chartType\":\"sankey\",\"data\":[{\"name\":\"In\"},{\"name\":\"Out\"}],\"links\":[{\"source\":\"In\",\"target\":\"Out\",\"value\":10}]}`; treemap `{\"chartType\":\"treemap\",\"idField\":\"id\",\"parentField\":\"parent\",\"valueField\":\"size\",\"data\":[{\"id\":\"root\"},{\"id\":\"a\",\"parent\":\"root\",\"size\":40}]}`. \
(4) svg: single-pass whitelist sanitizer strips `<script>`, `<foreignObject>`, `<iframe>`/`<object>`/`<embed>`/media/forms, SMIL animations (`<animate*>`/`<set>`), `on*` event attrs, `<!DOCTYPE>`/entities, external `href`/`xlink:href`, and non-local CSS `url()`/`@import` (only local `#id` fragments and raster `data:image/(png|jpeg|gif|webp);base64,...` on `<image>` allowed). \
(5) mermaid: Mermaid diagram source rendered in a CDN-backed WebView (`cdn.jsdelivr.net`, `securityLevel: 'strict'`, 12s CDN load timeout, in-memory ephemeral storage, SVG render cache). \
(6) html: self-contained HTML/CSS/JS document in a strict offline WebView (`connect-src 'none'`; NO external CDN, Tailwind CDN, network fetches, or frames; strips `<base>` and restricted `<meta http-equiv>`; ephemeral in-memory `localStorage`/`sessionStorage` only; `indexedDB`/`caches`/`document.cookie` disabled). Inline all CSS and JS. Supports the frozen `window.avaloon` bidirectional bridge (see below). \
(7) react: single-file React 19 TSX/JSX component compiled via OXC. MUST include a default export (`export default`, else ERR_CANVAS_COMPILE). CDN sandbox (`esm.sh`/`cdn.jsdelivr.net`, 12s timeout) with Tailwind CSS v4 and core import map (`react`, `react-dom/client`, `lucide-react`, `recharts`, `framer-motion`, `clsx`, `tailwind-merge`; other valid bare npm specifiers resolve via `esm.sh`). NO local relative/absolute imports (`./`, `../`, `/`) and NO dynamic expression `import(...)`. Ephemeral in-memory storage only (no persistent `indexedDB`/`caches`/`cookie`). Supports `window.avaloon` (see below). \
(8) vue: single-file Vue 3 SFC (`<template>`, `<script setup lang=\"ts\">` or `<script>`, optional `<style>`) compiled via OXC. Same CDN + Tailwind v4 + core map (`vue`, `lucide-vue-next`, `@vueuse/core`, `clsx`, `tailwind-merge`) + no relative/absolute/dynamic imports + ephemeral in-memory storage only. Hard limits: `<style scoped>` is NOT isolated (injected as global CSS with warning), CSS preprocessors (`scss`/`less`/etc.) are NOT precompiled, and bare generic `defineProps<T>()` without `withDefaults(defineProps<T>(), {...})` fails with ERR_CANVAS_COMPILE (use runtime object/array `defineProps` or `withDefaults`). Prefer `react` or `html` unless Vue is explicitly requested. Supports `window.avaloon` (see below). \
Interactive bridge (`window.avaloon` in `html`/`react`/`vue` only; NOT `mermaid`, without relaxing CSP or ephemeral storage): `sendPrompt(text, opts?)` and `emitAction(action, payload?, opts?)` (`opts?: {mode?: 'queue'|'interrupt'}`, <=16 KiB UTF-8) dispatch to the active session ONLY inside a trusted user gesture (`isTrusted` pointerdown/click/keydown/submit within 1.5s, NEVER on mount/effect/timer), subject to a 1s per-canvas host cooldown, resolving `{ok, status, reason?, state?}`; `fillDraft(text)` prefills composer draft (<=16 KiB); `getContext()`/`onContextChange(cb)` reads/subscribes to `{canvasId, slug, title, kind, version, theme, viewMode, sessionBusy, sessionState, readOnly, lastReplyExcerpt?}`; `getState()`/`setState(objOrNull, {replace?}?)`/`onStateChange(cb)` silently persists cross-version JSON object state (<=64 KiB, shallow merge by default, `null` clears, does not increment `currentVersion`; Agents read it read-only as `uiState` via `canvas_read`); `toast(message, tone?)` and `copyText(text)` (<=16 KiB)."
                    },
                    "changeNote": {
                        "type": "string",
                        "maxLength": 500,
                        "description": "Optional concise summary of changes in this version."
                    },
                    "expectedVersion": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Omit on creation. Required for an existing slug and must match currentVersion from canvas_read. On ERR_CANVAS_VERSION_CONFLICT, read again and merge before retrying."
                    }
                },
                "required": ["slug", "title", "kind", "content"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }));

        tools.push(json!({
            "name": "canvas_patch",
            "description": format!(
                "Apply 1..={} atomic non-overlapping edits (exact oldText replacement or 1-based startLine/endLine range edit/insertion) to an existing session canvas. Call canvas_read first and pass currentVersion as expectedVersion. On ERR_CANVAS_VERSION_CONFLICT, reread and merge before retrying. Enforces {} KiB max content, chart JSON validation, SVG sanitization, OXC compile/import validation for react/vue, and shares the max {} writes per attempt/turn quota with canvas_upsert.",
                avaloon_canvas::CANVAS_MAX_PATCH_EDITS,
                avaloon_canvas::CANVAS_MAX_CONTENT_BYTES / 1024,
                avaloon_canvas::CANVAS_MAX_WRITES_PER_TURN
            ),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "canvasId": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Canvas ID. Provide either canvasId or slug."
                    },
                    "slug": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 128,
                        "description": "Canvas slug within the current session. Provide either canvasId or slug."
                    },
                    "expectedVersion": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Required and must match currentVersion from canvas_read. On ERR_CANVAS_VERSION_CONFLICT, read again and merge before retrying."
                    },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": avaloon_canvas::CANVAS_MAX_PATCH_EDITS,
                        "description": format!(
                            "1..={} non-overlapping edits resolved against the base content and applied atomically.",
                            avaloon_canvas::CANVAS_MAX_PATCH_EDITS
                        ),
                        "items": {
                            "type": "object",
                            "properties": {
                                "oldText": {
                                    "type": "string",
                                    "minLength": 1,
                                    "description": "Exact text to locate and replace. Mutually exclusive with startLine/endLine."
                                },
                                "startLine": {
                                    "type": "integer",
                                    "minimum": 1,
                                    "description": "Inclusive 1-based starting line number (paired with endLine; mutually exclusive with oldText)."
                                },
                                "endLine": {
                                    "type": "integer",
                                    "minimum": 0,
                                    "description": "Inclusive 1-based ending line number (set endLine = startLine - 1 for pure insertion before startLine; 0 inserts before line 1). Mutually exclusive with oldText."
                                },
                                "newText": {
                                    "type": "string",
                                    "description": "Replacement or inserted text (use empty string \"\" to delete matched text or line range)."
                                },
                                "replaceAll": {
                                    "type": "boolean",
                                    "description": "Replace every non-overlapping occurrence of oldText (defaults to false; not supported in line-range mode)."
                                }
                            },
                            "required": ["newText"],
                            "additionalProperties": false
                        }
                    },
                    "title": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 200,
                        "description": "Optional updated human-readable canvas title."
                    },
                    "language": {
                        "type": "string",
                        "maxLength": 64,
                        "description": "Optional updated syntax language identifier."
                    },
                    "changeNote": {
                        "type": "string",
                        "maxLength": 500,
                        "description": "Optional concise summary of changes in this version."
                    }
                },
                "required": ["expectedVersion", "edits"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        }));
    }

    for tool in &mut tools {
        if tool["name"]
            .as_str()
            .is_some_and(|name| should_always_load(&record.principal, name))
        {
            tool["_meta"] = json!({ "antigravity/alwaysLoad": true });
        }
    }
    tools
}

fn should_always_load(principal: &BoardPrincipal, tool_name: &str) -> bool {
    match principal {
        BoardPrincipal::Coordinator => matches!(tool_name, "board_read" | "board_post"),
        BoardPrincipal::Orchestrator => tool_name == "board_read",
        BoardPrincipal::Worker { .. } => {
            matches!(tool_name, "board_read" | "board_post" | "board_sleep")
        }
        BoardPrincipal::NativeChat => matches!(
            tool_name,
            "canvas_list" | "canvas_read" | "canvas_upsert" | "canvas_patch"
        ),
        BoardPrincipal::Observer { .. } => false,
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoardReadToolArgs {
    #[serde(alias = "after_id")]
    after_id: Option<i64>,
    #[serde(alias = "advance_cursor")]
    advance_cursor: Option<bool>,
    #[serde(default)]
    kinds: Vec<BoardPostKind>,
    #[serde(alias = "author_key")]
    author_key: Option<String>,
    mention: Option<String>,
    #[serde(alias = "reply_to")]
    reply_to: Option<i64>,
    #[serde(default, alias = "pinned_only")]
    pinned_only: bool,
    #[serde(default, alias = "include_superseded")]
    include_superseded: bool,
    #[serde(default, alias = "include_images")]
    include_images: bool,
    limit: Option<usize>,
    #[serde(alias = "max_body_chars")]
    max_body_chars: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoardPostToolArgs {
    kind: BoardPostKind,
    body: String,
    #[serde(default)]
    mentions: Vec<String>,
    #[serde(alias = "reply_to")]
    reply_to: Option<i64>,
    supersedes: Option<i64>,
    #[serde(alias = "resolve_blocker")]
    resolve_blocker: Option<i64>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    attachments: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BoardSleepToolArgs {
    #[serde(alias = "after_post_id")]
    after_post_id: Option<i64>,
    reason: String,
    #[serde(default, alias = "wait_for")]
    wait_for: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MemoryReadToolArgs {
    #[serde(default)]
    statuses: Vec<RepoMemoryStatus>,
    #[serde(default)]
    kinds: Vec<RepoMemoryKind>,
    tag: Option<String>,
    search: Option<String>,
    #[serde(default, alias = "pinned_only")]
    pinned_only: bool,
    #[serde(default, alias = "include_proposed")]
    include_proposed: bool,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MemoryProposeToolArgs {
    kind: RepoMemoryKind,
    title: String,
    body: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(alias = "source_post_id")]
    source_post_id: Option<i64>,
    #[serde(alias = "supersedes_id")]
    supersedes_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ContextSearchToolArgs {
    query: String,
    #[serde(default)]
    scope: RecallSearchScope,
    #[serde(default)]
    sources: Vec<RecallSearchSource>,
    limit: Option<usize>,
    #[serde(alias = "before_id")]
    before_id: Option<i64>,
    #[serde(alias = "after_id")]
    after_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ContextReadToolArgs {
    source: RecallItemSource,
    #[serde(default)]
    id: Option<String>,
    #[serde(default, alias = "session_id")]
    session_id: Option<String>,
    #[serde(default, alias = "offset_chars")]
    offset_chars: usize,
    #[serde(alias = "max_chars")]
    max_chars: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CanvasListToolArgs {
    #[serde(default, alias = "include_archived")]
    include_archived: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CanvasReadToolArgs {
    #[serde(default, alias = "canvas_id")]
    canvas_id: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    version: Option<i64>,
    #[serde(default, alias = "offset_chars")]
    offset_chars: usize,
    #[serde(alias = "max_chars")]
    max_chars: Option<usize>,
    #[serde(default, alias = "start_line")]
    start_line: Option<usize>,
    #[serde(default, alias = "end_line")]
    end_line: Option<usize>,
    #[serde(default, alias = "line_numbers")]
    line_numbers: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CanvasUpsertToolArgs {
    slug: String,
    title: String,
    kind: CanvasKind,
    #[serde(default)]
    language: Option<String>,
    content: String,
    #[serde(default, alias = "change_note")]
    change_note: Option<String>,
    #[serde(alias = "expected_version")]
    expected_version: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CanvasPatchToolArgs {
    #[serde(default, alias = "canvas_id")]
    canvas_id: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(alias = "expected_version")]
    expected_version: i64,
    edits: Vec<CanvasPatchEdit>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default, alias = "change_note")]
    change_note: Option<String>,
}

pub(super) async fn handle_tools_call(
    st: &Arc<State>,
    record: &Arc<BoardTokenSpec>,
    token_hash: [u8; 32],
    id: Value,
    params: Value,
) -> McpHttpReply {
    let Some(obj) = params.as_object() else {
        return jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: expected object",
        );
    };
    let Some(name) = obj.get("name").and_then(Value::as_str) else {
        return jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: missing tool name",
        );
    };
    let arguments = match obj.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(value @ Value::Object(_)) => value.clone(),
        Some(_) => {
            return jsonrpc_err(
                200,
                "OK",
                id,
                JSONRPC_INVALID_PARAMS,
                "Invalid params: arguments must be an object",
            );
        }
    };
    if !BOARD_MCP_TOOL_NAMES.contains(&name) {
        return jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INVALID_PARAMS,
            format!("Unknown tool: {name}"),
        );
    }

    let st = Arc::clone(st);
    let record = Arc::clone(record);
    let tool_name = name.to_owned();
    let result = tokio::task::spawn_blocking(move || match tool_name.as_str() {
        "board_read" => exec_board_read(&st, &record, arguments),
        "board_post" => exec_board_post(&st, &record, arguments),
        "board_sleep" => exec_board_sleep(&st, &record, arguments),
        "memory_read" => exec_memory_read(&st, &record, arguments),
        "memory_propose" => exec_memory_propose(&st, &record, arguments),
        "context_search" => exec_context_search(&st, &record, arguments),
        "context_read" => exec_context_read(&st, &record, arguments),
        "canvas_list" => exec_canvas_list(&st, &record, arguments),
        "canvas_read" => exec_canvas_read(&st, &record, arguments),
        "canvas_upsert" => exec_canvas_upsert(&st, &record, token_hash, arguments),
        "canvas_patch" => exec_canvas_patch(&st, &record, token_hash, arguments),
        _ => unreachable!(),
    })
    .await;

    match result {
        Ok(Ok(value)) => jsonrpc_ok(id, value),
        Ok(Err(err)) => jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INTERNAL_ERROR,
            format!("Internal error: {err}"),
        ),
        Err(join_err) => jsonrpc_err(
            200,
            "OK",
            id,
            JSONRPC_INTERNAL_ERROR,
            format!("Tool task panicked: {join_err}"),
        ),
    }
}

pub(super) struct CollectedReadImages {
    pub blocks: Vec<Value>,
    pub included: Vec<Value>,
    pub omitted: usize,
}

fn collect_read_images(
    db: &Connection,
    requirement: &str,
    posts: &[BoardPost],
) -> Result<CollectedReadImages> {
    collect_read_images_with_limits(
        db,
        requirement,
        posts,
        MAX_READ_IMAGE_BLOCKS,
        MAX_READ_IMAGE_BYTES,
        MAX_READ_IMAGES_TOTAL_BYTES,
    )
}

pub(super) fn collect_read_images_with_limits(
    db: &Connection,
    requirement: &str,
    posts: &[BoardPost],
    max_blocks: usize,
    max_single_bytes: usize,
    max_total_bytes: usize,
) -> Result<CollectedReadImages> {
    let mut blocks = Vec::new();
    let mut included = Vec::new();
    let mut omitted = 0usize;
    let mut used_bytes = 0usize;

    for post in posts {
        for att in &post.attachments {
            if !att.is_image() {
                continue;
            }
            let Some(file_id) = att.file_id() else {
                omitted += 1;
                continue;
            };
            if blocks.len() >= max_blocks {
                omitted += 1;
                continue;
            }
            let Some(file) = board::attachments::load_file_in_session(db, requirement, file_id)?
            else {
                omitted += 1;
                continue;
            };
            if !file.is_image() {
                omitted += 1;
                continue;
            }
            let raw_bytes = usize::try_from(file.bytes).unwrap_or(usize::MAX);
            let remaining = max_total_bytes.saturating_sub(used_bytes);
            let chosen = if raw_bytes <= max_single_bytes && raw_bytes <= remaining {
                Some((file.mime, file.content, raw_bytes))
            } else if let Ok(decoded) = file.decode_bytes()
                && let Some((thumb_mime, thumb_bytes)) =
                    files::thumbnail_image(&decoded, READ_IMAGE_THUMBNAIL_MAX_DIM)
                && thumb_bytes.len() <= max_single_bytes
                && thumb_bytes.len() <= remaining
            {
                let len = thumb_bytes.len();
                Some((thumb_mime.to_owned(), STANDARD.encode(&thumb_bytes), len))
            } else {
                None
            };

            let Some((mime, data, byte_len)) = chosen else {
                omitted += 1;
                continue;
            };
            used_bytes = used_bytes.saturating_add(byte_len);
            included.push(json!({
                "postId": post.id,
                "path": att.path,
                "name": att.name,
                "mime": mime,
                "bytes": byte_len,
            }));
            blocks.push(json!({
                "type": "image",
                "data": data,
                "mimeType": mime,
            }));
        }
    }

    Ok(CollectedReadImages {
        blocks,
        included,
        omitted,
    })
}

fn truncate_board_post_body(body: &str, max_body_chars: usize) -> String {
    if max_body_chars >= 15 {
        return crate::prompts::truncate_head_tail_counted(body, max_body_chars)
            .0
            .into_owned();
    }
    if max_body_chars >= 3 {
        let budget = max_body_chars - 1;
        let head_chars = (budget / 2).max(1);
        let tail_chars = budget - head_chars;
        let head_end = body
            .char_indices()
            .nth(head_chars)
            .map_or(body.len(), |(idx, _)| idx);
        let tail = crate::prompts::take_suffix_chars(body, tail_chars);
        let mut out = String::with_capacity(head_end + '…'.len_utf8() + tail.len());
        out.push_str(&body[..head_end]);
        out.push('…');
        out.push_str(tail);
        return out;
    }
    let end = body
        .char_indices()
        .nth(max_body_chars)
        .map_or(body.len(), |(idx, _)| idx);
    body[..end].to_owned()
}

pub(super) fn budget_read_posts(
    posts: Vec<BoardPost>,
    max_body_chars: usize,
    total_body_budget: usize,
) -> Result<(Vec<BoardPost>, Vec<Value>, bool)> {
    let mut kept_posts = Vec::with_capacity(posts.len());
    let mut post_values = Vec::with_capacity(posts.len());
    let mut used_body_chars = 0usize;
    let mut stopped_by_budget = false;

    for mut post in posts {
        let full_chars = post.body.chars().count();
        let body_chars = full_chars.min(max_body_chars);
        if !kept_posts.is_empty() && used_body_chars.saturating_add(body_chars) > total_body_budget
        {
            stopped_by_budget = true;
            break;
        }
        used_body_chars = used_body_chars.saturating_add(body_chars);
        let truncated = full_chars > max_body_chars;
        if truncated {
            post.body = truncate_board_post_body(&post.body, max_body_chars);
        }
        let mut value = serde_json::to_value(&post)?;
        if truncated && let Some(obj) = value.as_object_mut() {
            obj.insert("truncated".into(), json!(true));
            obj.insert("fullBodyChars".into(), json!(full_chars));
        }
        kept_posts.push(post);
        post_values.push(value);
    }

    Ok((kept_posts, post_values, stopped_by_budget))
}

fn exec_board_read(st: &Arc<State>, record: &BoardTokenSpec, arguments: Value) -> Result<Value> {
    let args: BoardReadToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("board_read 参数无效: {err}"))),
    };
    if let Some(max_body_chars) = args.max_body_chars
        && !(1..=MAX_POST_BODY_CHARS).contains(&max_body_chars)
    {
        return Ok(tool_err(format!(
            "board_read 参数无效: maxBodyChars 必须在 1..={MAX_POST_BODY_CHARS} 之间"
        )));
    }
    let max_body_chars = args.max_body_chars.unwrap_or(DEFAULT_READ_MAX_BODY_CHARS);
    let cursor_task_id = record.cursor_task_id();
    let has_filter = !args.kinds.is_empty()
        || args.author_key.is_some()
        || args.mention.is_some()
        || args.reply_to.is_some()
        || args.pinned_only;
    let advance_cursor = match (args.advance_cursor, cursor_task_id) {
        (Some(true), None) => {
            return Ok(tool_err("只读观察者令牌不能推进公告板读游标"));
        }
        (Some(flag), _) => flag,
        (None, Some(_)) => !has_filter && args.after_id.is_none(),
        (None, None) => false,
    };
    let requested_after_id = args.after_id;
    let query = BoardReadQuery {
        after_id: requested_after_id,
        cursor_task_id: cursor_task_id.map(str::to_owned),
        advance_cursor: false,
        kinds: args.kinds,
        author_key: args.author_key,
        mention: args.mention,
        reply_to: args.reply_to,
        pinned_only: args.pinned_only,
        include_superseded: args.include_superseded,
        limit: args.limit,
    };
    let include_images = args.include_images;
    let read_and_shape = |db: &Connection| -> Result<(Value, Option<CollectedReadImages>)> {
        let res = board::read_posts(db, &record.requirement, &query)?;
        let (kept_posts, post_values, stopped_by_budget) =
            budget_read_posts(res.posts, max_body_chars, MAX_READ_TOTAL_BODY_CHARS)?;
        let has_more = res.has_more || stopped_by_budget;
        let cursor_post_id = if advance_cursor {
            let task_id = cursor_task_id.expect("advance_cursor requires cursor_task_id");
            let effective_after_id = requested_after_id.or(res.cursor_post_id);
            let target_id = kept_posts
                .last()
                .map(|p| p.id)
                .unwrap_or_else(|| effective_after_id.unwrap_or(0));
            Some(board::BoardCursor::advance_read(
                db,
                &record.requirement,
                task_id,
                target_id,
            )?)
        } else {
            res.cursor_post_id
        };
        let images = include_images
            .then(|| collect_read_images(db, &record.requirement, &kept_posts))
            .transpose()?;
        let payload = json!({
            "posts": post_values,
            "latestPostId": res.latest_post_id,
            "cursorPostId": cursor_post_id,
            "hasMore": has_more,
        });
        Ok((payload, images))
    };
    let read_result = if advance_cursor {
        st.write_silent(read_and_shape)
    } else {
        st.read_snapshot(read_and_shape)
    };
    match read_result {
        Ok((mut payload, Some(collected))) => {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("includedImages".into(), Value::Array(collected.included));
                obj.insert("omittedImages".into(), json!(collected.omitted));
            }
            tool_ok_with_blocks(payload, collected.blocks)
        }
        Ok((payload, None)) => tool_ok(payload),
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn resolve_attachment_root(st: &Arc<State>, record: &BoardTokenSpec) -> Result<PathBuf> {
    if let Some(task_id) = record.worker_task_id() {
        let task_dir: Option<String> = st.read_snapshot(|db| {
            Ok(db
                .query_row(
                    "SELECT dir FROM tasks WHERE id = ?1 AND requirement = ?2",
                    params![task_id, &record.requirement],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten())
        })?;
        if let Some(dir) = task_dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(PathBuf::from(dir));
        }
    }
    Ok(PathBuf::from(&record.root))
}

fn exec_board_post(st: &Arc<State>, record: &BoardTokenSpec, arguments: Value) -> Result<Value> {
    let Some((author_kind, author_task_id, author_key, author_attempt)) = record.post_author()
    else {
        return Ok(tool_err("当前令牌无公告板发帖权限"));
    };
    let args: BoardPostToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("board_post 参数无效: {err}"))),
    };
    if args.pinned && !record.can_pin() {
        return Ok(tool_err("仅协调员可以置顶公告板帖子"));
    }
    if args.kind == BoardPostKind::Decision && !record.can_post_decision() {
        return Ok(tool_err("仅协调员可以发布 decision 类型帖子"));
    }

    let prepared_files = if args.attachments.is_empty() {
        Vec::new()
    } else {
        let root = match resolve_attachment_root(st, record) {
            Ok(root) => root,
            Err(err) => return Ok(tool_err(err.to_string())),
        };
        match board::attachments::prepare_sandboxed_attachments(&[root.as_path()], &args.attachments)
        {
            Ok(files) => files,
            Err(err) => return Ok(tool_err(err.to_string())),
        }
    };

    let input = BoardPostInput {
        requirement: record.requirement.clone(),
        rev: record.rev,
        author_kind,
        author_task_id: author_task_id.map(str::to_owned),
        author_key: author_key.to_owned(),
        author_attempt: author_attempt.map(str::to_owned),
        kind: args.kind,
        body: args.body,
        mentions: args.mentions,
        reply_to: args.reply_to,
        supersedes: args.supersedes,
        pinned: args.pinned,
    };
    match board::publish_post_with_attachments(
        st,
        &record.root,
        &input,
        &prepared_files,
        args.resolve_blocker,
        &record.limits,
    ) {
        Ok(post) => tool_ok(json!({ "post": post })),
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_board_sleep(st: &Arc<State>, record: &BoardTokenSpec, arguments: Value) -> Result<Value> {
    let Some(task_id) = record.worker_task_id() else {
        return Ok(tool_err("仅 worker 任务可以调用 board_sleep"));
    };
    let args: BoardSleepToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("board_sleep 参数无效: {err}"))),
    };
    let input = BoardSleepInput {
        requirement: record.requirement.clone(),
        task_id: task_id.to_owned(),
        after_post_id: args.after_post_id,
        reason: args.reason,
        wait_for: args.wait_for,
    };
    match board::submit_sleep_intent(st, &record.root, &input) {
        Ok(outcome) => tool_ok(serde_json::to_value(outcome)?),
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_memory_read(st: &Arc<State>, record: &BoardTokenSpec, arguments: Value) -> Result<Value> {
    let args: MemoryReadToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("memory_read 参数无效: {err}"))),
    };
    let mut statuses = if args.statuses.is_empty() {
        vec![RepoMemoryStatus::Active]
    } else {
        args.statuses
    };
    if args.include_proposed && !statuses.contains(&RepoMemoryStatus::Proposed) {
        statuses.push(RepoMemoryStatus::Proposed);
    }
    let limit = args
        .limit
        .unwrap_or(DEFAULT_MEMORY_READ_LIMIT)
        .clamp(1, MAX_MEMORY_READ_LIMIT);
    let query = RepoMemoryQuery {
        statuses,
        kinds: args.kinds,
        tag: args.tag,
        search: args.search,
        pinned_only: args.pinned_only,
        limit: Some(limit),
    };
    let read_result = st.read_snapshot(|db| {
        let memories = memory::list(db, &record.root, &query)?;
        let pending = memory::pending_proposal_count(db, &record.root)?;
        Ok((memories, pending))
    });
    match read_result {
        Ok((memories, pending_proposal_count)) => {
            let count = memories.len();
            tool_ok(json!({
                "memories": memories,
                "count": count,
                "pendingProposalCount": pending_proposal_count,
            }))
        }
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_memory_propose(st: &Arc<State>, record: &BoardTokenSpec, arguments: Value) -> Result<Value> {
    let Some((author_kind, author_task_id, author_key, author_attempt)) = record.memory_author()
    else {
        return Ok(tool_err(
            "当前令牌无提议仓库记忆权限（仅协调员和 worker 可调用 memory_propose）",
        ));
    };
    let args: MemoryProposeToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("memory_propose 参数无效: {err}"))),
    };
    let input = ProposeRepoMemoryInput {
        kind: args.kind,
        title: args.title,
        body: args.body,
        tags: args.tags,
        source_session_id: Some(record.requirement.clone()),
        source_post_id: args.source_post_id,
        supersedes_id: args.supersedes_id,
        author_kind,
        author_key: author_key.to_owned(),
    };
    let worker_scope = match (author_kind, author_task_id, author_attempt) {
        (BoardAuthorKind::Worker, Some(task_id), Some(attempt)) => Some((task_id, attempt)),
        _ => None,
    };
    let mut recorded_attempt_mem_id: Option<String> = None;
    let write_result = st.write(&record.root, |db| {
        let mut pre_insert_task_count: Option<u32> = None;
        let (memory, created) = memory::propose_memory_with_guard(db, &record.root, &input, |db| {
            if let Some((task_id, attempt)) = worker_scope {
                let attempt_count = st.board_mcp.worker_memory_proposal_count(
                    &record.requirement,
                    task_id,
                    attempt,
                );
                anyhow::ensure!(
                    attempt_count < record.limits.max_memory_proposals_per_attempt,
                    "当前 worker attempt 提议仓库记忆已达上限 ({attempt_count}/{})",
                    record.limits.max_memory_proposals_per_attempt
                );
                let task_count = memory::worker_session_proposal_count(
                    db,
                    &record.root,
                    &record.requirement,
                    author_key,
                )?;
                anyhow::ensure!(
                    task_count < record.limits.max_memory_proposals_per_task,
                    "任务 {author_key} 本会话提议仓库记忆已达上限 ({task_count}/{})",
                    record.limits.max_memory_proposals_per_task
                );
                pre_insert_task_count = Some(task_count);
            }
            Ok(())
        })?;
        let worker_counts = if let Some((task_id, attempt)) = worker_scope {
            let (attempt_count, task_count) = if created {
                recorded_attempt_mem_id = Some(memory.id.clone());
                let attempt_count = st.board_mcp.record_worker_memory_proposal(
                    &record.requirement,
                    task_id,
                    attempt,
                    &memory.id,
                );
                let task_count = pre_insert_task_count
                    .map(|c| c.saturating_add(1))
                    .unwrap_or_default();
                (attempt_count, task_count)
            } else {
                let attempt_count = st.board_mcp.worker_memory_proposal_count(
                    &record.requirement,
                    task_id,
                    attempt,
                );
                let task_count = memory::worker_session_proposal_count(
                    db,
                    &record.root,
                    &record.requirement,
                    author_key,
                )?;
                (attempt_count, task_count)
            };
            Some((attempt_count, task_count))
        } else {
            None
        };
        let pending = memory::pending_proposal_count(db, &record.root)?;
        Ok((memory, pending, worker_counts))
    });
    if write_result.is_err()
        && let (Some((task_id, attempt)), Some(mem_id)) = (worker_scope, recorded_attempt_mem_id)
    {
        st.board_mcp
            .remove_worker_memory_proposal(&record.requirement, task_id, attempt, &mem_id);
    }
    match write_result {
        Ok((memory, pending_proposal_count, worker_counts)) => {
            let mut payload = json!({
                "memory": memory,
                "pendingProposalCount": pending_proposal_count,
                "maxPendingProposals": memory::MAX_PENDING_PROPOSALS_PER_REPO,
            });
            if let Some((attempt_count, task_count)) = worker_counts {
                payload["attemptProposalCount"] = json!(attempt_count);
                payload["maxProposalsPerAttempt"] =
                    json!(record.limits.max_memory_proposals_per_attempt);
                payload["taskProposalCount"] = json!(task_count);
                payload["maxProposalsPerTask"] =
                    json!(record.limits.max_memory_proposals_per_task);
            }
            tool_ok(payload)
        }
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_context_search(
    st: &Arc<State>,
    record: &BoardTokenSpec,
    arguments: Value,
) -> Result<Value> {
    let args: ContextSearchToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("context_search 参数无效: {err}"))),
    };
    if args.query.trim().is_empty() {
        return Ok(tool_err("context_search 参数无效: query 不能为空"));
    }
    if args.query.contains('\0') {
        return Ok(tool_err("context_search 参数无效: query 包含非法空字符"));
    }
    if args.query.chars().count() > context_recall::MAX_QUERY_CHARS {
        return Ok(tool_err(format!(
            "context_search 参数无效: query 超过字数上限 ({})",
            context_recall::MAX_QUERY_CHARS
        )));
    }
    if let Some(limit) = args.limit
        && !(1..=context_recall::MAX_SEARCH_LIMIT).contains(&limit)
    {
        return Ok(tool_err(format!(
            "context_search 参数无效: limit 必须在 1..={} 之间",
            context_recall::MAX_SEARCH_LIMIT
        )));
    }
    if let Some(before_id) = args.before_id
        && before_id < 1
    {
        return Ok(tool_err("context_search 参数无效: beforeId 必须 >= 1"));
    }
    if let Some(after_id) = args.after_id
        && after_id < 0
    {
        return Ok(tool_err("context_search 参数无效: afterId 不能为负数"));
    }
    if let (Some(before_id), Some(after_id)) = (args.before_id, args.after_id)
        && before_id <= after_id
    {
        return Ok(tool_err(
            "context_search 参数无效: beforeId 必须大于 afterId",
        ));
    }

    let query = ContextSearchQuery {
        query: args.query,
        scope: args.scope,
        sources: args.sources,
        limit: args.limit,
        before_id: args.before_id,
        after_id: args.after_id,
    };
    let read_result = st.read_snapshot(|db| {
        context_recall::search(
            db,
            RecallScope {
                root: &record.root,
                requirement: &record.requirement,
            },
            &query,
        )
    });
    match read_result {
        Ok(res) => tool_ok(serde_json::to_value(res)?),
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_context_read(st: &Arc<State>, record: &BoardTokenSpec, arguments: Value) -> Result<Value> {
    let args: ContextReadToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("context_read 参数无效: {err}"))),
    };
    if args.id.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Ok(tool_err("context_read 参数无效: id 不能为空字符串"));
    }
    if args
        .session_id
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        return Ok(tool_err("context_read 参数无效: sessionId 不能为空字符串"));
    }
    if let Some(max_chars) = args.max_chars
        && !(1..=context_recall::MAX_READ_MAX_CHARS).contains(&max_chars)
    {
        return Ok(tool_err(format!(
            "context_read 参数无效: maxChars 必须在 1..={} 之间",
            context_recall::MAX_READ_MAX_CHARS
        )));
    }
    let req = ContextReadRequest {
        source: args.source,
        id: args.id,
        session_id: args.session_id,
        offset_chars: args.offset_chars,
        max_chars: args.max_chars,
    };
    let read_result = st.read_snapshot(|db| {
        context_recall::read_item(
            db,
            RecallScope {
                root: &record.root,
                requirement: &record.requirement,
            },
            &req,
        )
    });
    match read_result {
        Ok(res) => tool_ok(serde_json::to_value(res)?),
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_canvas_list(st: &Arc<State>, record: &BoardTokenSpec, arguments: Value) -> Result<Value> {
    let args: CanvasListToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("canvas_list 参数无效: {err}"))),
    };
    let read_result = st.read_snapshot(|db| {
        canvas::list_canvases(db, &record.root, &record.requirement, args.include_archived)
    });
    match read_result {
        Ok(canvases) => {
            let count = canvases.len();
            tool_ok(json!({
                "canvases": canvases,
                "count": count,
            }))
        }
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_canvas_read(st: &Arc<State>, record: &BoardTokenSpec, arguments: Value) -> Result<Value> {
    let args: CanvasReadToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("canvas_read 参数无效: {err}"))),
    };
    if args
        .canvas_id
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        return Ok(tool_err("canvas_read 参数无效: canvasId 不能为空字符串"));
    }
    if args.slug.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Ok(tool_err("canvas_read 参数无效: slug 不能为空字符串"));
    }
    let Some(id_or_slug) = args.canvas_id.as_deref().or(args.slug.as_deref()) else {
        return Ok(tool_err("canvas_read 参数无效: 必须提供 canvasId 或 slug"));
    };
    if let Some(version) = args.version
        && version < 1
    {
        return Ok(tool_err("canvas_read 参数无效: version 必须 >= 1"));
    }
    if let Some(max_chars) = args.max_chars
        && !(1..=canvas::MAX_READ_PAGE_CHARS).contains(&max_chars)
    {
        return Ok(tool_err(format!(
            "canvas_read 参数无效: maxChars 必须在 1..={} 之间",
            canvas::MAX_READ_PAGE_CHARS
        )));
    }
    let use_line_range =
        args.start_line.is_some() || args.end_line.is_some() || args.line_numbers.is_some();
    if use_line_range && args.offset_chars > 0 {
        return Ok(tool_err(
            "canvas_read 参数无效: offsetChars > 0 不能与 startLine/endLine/lineNumbers 同时使用",
        ));
    }
    if let Some(start_line) = args.start_line
        && start_line < 1
    {
        return Ok(tool_err("canvas_read 参数无效: startLine 必须 >= 1"));
    }
    if let Some(end_line) = args.end_line
        && end_line < 1
    {
        return Ok(tool_err("canvas_read 参数无效: endLine 必须 >= 1"));
    }
    if let (Some(start_line), Some(end_line)) = (args.start_line, args.end_line)
        && end_line < start_line
    {
        return Ok(tool_err(format!(
            "canvas_read 参数无效: endLine ({end_line}) 不能小于 startLine ({start_line})"
        )));
    }
    let read_result = st.read_snapshot(|db| {
        if use_line_range {
            canvas::read_canvas_lines(
                db,
                &record.root,
                &record.requirement,
                id_or_slug,
                args.version,
                args.start_line,
                args.end_line,
                args.line_numbers,
                args.max_chars,
            )
        } else {
            canvas::read_canvas_page(
                db,
                &record.root,
                &record.requirement,
                id_or_slug,
                args.version,
                args.offset_chars,
                args.max_chars,
            )
        }
    });
    match read_result {
        Ok(page) => tool_ok(serde_json::to_value(page)?),
        Err(err) => Ok(tool_err(err.to_string())),
    }
}

fn exec_canvas_upsert(
    st: &Arc<State>,
    record: &BoardTokenSpec,
    token_hash: [u8; 32],
    arguments: Value,
) -> Result<Value> {
    let Some((author_kind, author_key, author_attempt)) = record.canvas_author() else {
        return Ok(tool_err(
            "当前令牌无写入画布权限（仅协调员、worker 和原生对话可调用 canvas_upsert）",
        ));
    };
    let args: CanvasUpsertToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("canvas_upsert 参数无效: {err}"))),
    };
    if let Some(expected) = args.expected_version
        && expected < 1
    {
        return Ok(tool_err("canvas_upsert 参数无效: expectedVersion 必须 >= 1"));
    }

    let write_key = record.canvas_write_key(token_hash);
    let max_writes = avaloon_canvas::CANVAS_MAX_WRITES_PER_TURN as u32;
    let write_count = match st.board_mcp.try_reserve_canvas_write(&write_key, max_writes) {
        Ok(count) => count,
        Err(current) => {
            return Ok(tool_err(format!(
                "ERR_CANVAS_WRITE_LIMIT: 本轮/当前 attempt 写入画布次数已达上限 ({current}/{max_writes})"
            )));
        }
    };

    let input = UpsertCanvasInput {
        slug: args.slug,
        title: args.title,
        kind: args.kind,
        language: args.language,
        content: args.content,
        change_note: args.change_note,
        expected_version: args.expected_version,
        author_kind,
        author_key: author_key.to_owned(),
        author_attempt: author_attempt.map(str::to_owned),
        source_message_id: None,
    };
    let write_result = st.write(&record.root, |db| {
        canvas::upsert_canvas(db, &record.root, &record.requirement, &input)
    });
    match write_result {
        Ok(detail) => {
            st.board_mcp
                .record_canvas_write_id(&write_key, &detail.summary.id);
            tool_ok(json!({
                "canvas": detail.summary,
                "version": detail.version,
                "versions": detail.versions,
                "writeCount": write_count,
                "maxWritesPerTurn": max_writes,
            }))
        }
        Err(err) => {
            st.board_mcp.release_canvas_write(&write_key);
            Ok(tool_err(err.to_string()))
        }
    }
}

fn exec_canvas_patch(
    st: &Arc<State>,
    record: &BoardTokenSpec,
    token_hash: [u8; 32],
    arguments: Value,
) -> Result<Value> {
    let Some((author_kind, author_key, author_attempt)) = record.canvas_author() else {
        return Ok(tool_err(
            "当前令牌无写入画布权限（仅协调员、worker 和原生对话可调用 canvas_patch）",
        ));
    };
    let args: CanvasPatchToolArgs = match serde_json::from_value(arguments) {
        Ok(args) => args,
        Err(err) => return Ok(tool_err(format!("canvas_patch 参数无效: {err}"))),
    };
    if args
        .canvas_id
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        return Ok(tool_err("canvas_patch 参数无效: canvasId 不能为空字符串"));
    }
    if args.slug.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Ok(tool_err("canvas_patch 参数无效: slug 不能为空字符串"));
    }
    let Some(id_or_slug) = args.canvas_id.or(args.slug) else {
        return Ok(tool_err("canvas_patch 参数无效: 必须提供 canvasId 或 slug"));
    };
    if args.expected_version < 1 {
        return Ok(tool_err("canvas_patch 参数无效: expectedVersion 必须 >= 1"));
    }
    if args.edits.is_empty() || args.edits.len() > avaloon_canvas::CANVAS_MAX_PATCH_EDITS {
        return Ok(tool_err(format!(
            "ERR_CANVAS_PATCH_INVALID: edits 数量必须在 1..={} 之间",
            avaloon_canvas::CANVAS_MAX_PATCH_EDITS
        )));
    }

    let write_key = record.canvas_write_key(token_hash);
    let max_writes = avaloon_canvas::CANVAS_MAX_WRITES_PER_TURN as u32;
    let write_count = match st.board_mcp.try_reserve_canvas_write(&write_key, max_writes) {
        Ok(count) => count,
        Err(current) => {
            return Ok(tool_err(format!(
                "ERR_CANVAS_WRITE_LIMIT: 本轮/当前 attempt 写入画布次数已达上限 ({current}/{max_writes})"
            )));
        }
    };

    let input = PatchCanvasInput {
        id_or_slug,
        expected_version: args.expected_version,
        edits: args.edits,
        title: args.title,
        language: args.language,
        change_note: args.change_note,
        author_kind,
        author_key: author_key.to_owned(),
        author_attempt: author_attempt.map(str::to_owned),
        source_message_id: None,
    };
    let write_result = st.write(&record.root, |db| {
        canvas::patch_canvas(db, &record.root, &record.requirement, &input)
    });
    match write_result {
        Ok(patched) => {
            st.board_mcp
                .record_canvas_write_id(&write_key, &patched.detail.summary.id);
            tool_ok(json!({
                "canvas": patched.detail.summary,
                "version": patched.detail.version,
                "previousVersion": patched.base_version,
                "appliedEdits": patched.applied_edits,
                "unchanged": !patched.changed,
                "totalLines": patched.total_lines,
                "versions": patched.detail.versions,
                "writeCount": write_count,
                "maxWritesPerTurn": max_writes,
            }))
        }
        Err(err) => {
            st.board_mcp.release_canvas_write(&write_key);
            Ok(tool_err(err.to_string()))
        }
    }
}
