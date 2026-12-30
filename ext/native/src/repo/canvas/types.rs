//! Data types shared across session canvas persistence, HTTP routes, MCP tools, and handoff.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};
pub(crate) use avaloon_canvas::{
    CanvasAuthorKind, CanvasDiffHunk, CanvasKind, CanvasPatchEdit, CanvasTheme,
};

/// Lightweight canvas summary carried in `/canvas/list` and `RepoSnapshot.canvases` (no body).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasSummary {
    pub id: String,
    pub requirement: String,
    pub slug: String,
    pub title: String,
    pub kind: CanvasKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub current_version: i64,
    pub pinned: bool,
    pub archived: bool,
    pub created_by_kind: CanvasAuthorKind,
    pub created_by_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Immutable version metadata returned alongside a canvas detail payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasVersionMeta {
    pub version: i64,
    pub content_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_note: Option<String>,
    pub author_kind: CanvasAuthorKind,
    pub author_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_attempt: Option<String>,
    pub created_at: i64,
}

/// Full canvas payload returned by `/canvas/get` and `/canvas/save`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasDetail {
    #[serde(flatten)]
    pub summary: CanvasSummary,
    pub version: i64,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_svg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_state: Option<serde_json::Value>,
    pub versions: Vec<CanvasVersionMeta>,
}

/// UTF-8 character- or line-paginated canvas read slice used by MCP `canvas_read`.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasReadPage {
    #[serde(flatten)]
    pub summary: CanvasSummary,
    pub version: i64,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_state: Option<serde_json::Value>,
    pub offset_chars: usize,
    pub returned_chars: usize,
    pub total_chars: usize,
    pub total_lines: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_numbers: Option<bool>,
    pub next_offset: Option<usize>,
    pub has_more: bool,
    pub versions: Vec<CanvasVersionMeta>,
}

/// Input accepted by [`super::patch_canvas`].
#[derive(Debug, Clone)]
pub(crate) struct PatchCanvasInput {
    pub id_or_slug: String,
    pub expected_version: i64,
    pub edits: Vec<CanvasPatchEdit>,
    pub title: Option<String>,
    pub language: Option<String>,
    pub change_note: Option<String>,
    pub author_kind: CanvasAuthorKind,
    pub author_key: String,
    pub author_attempt: Option<String>,
    pub source_message_id: Option<i64>,
}

/// Result returned by [`super::patch_canvas`] and `POST /canvas/patch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasPatchResult {
    #[serde(flatten)]
    pub detail: CanvasDetail,
    pub base_version: i64,
    pub total_lines: usize,
    pub applied_edits: usize,
    pub replacement_count: usize,
    pub changed: bool,
    pub hunks: Vec<CanvasDiffHunk>,
}

/// Input accepted by [`super::upsert_canvas`].
#[derive(Debug, Clone)]
pub(crate) struct UpsertCanvasInput {
    pub slug: String,
    pub title: String,
    pub kind: CanvasKind,
    pub language: Option<String>,
    pub content: String,
    pub change_note: Option<String>,
    pub expected_version: Option<i64>,
    pub author_kind: CanvasAuthorKind,
    pub author_key: String,
    pub author_attempt: Option<String>,
    pub source_message_id: Option<i64>,
}

/// Supported lifecycle actions on `/canvas/action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CanvasAction {
    Pin,
    Unpin,
    Archive,
    RestoreArchive,
    RestoreVersion,
    Delete,
}

impl CanvasAction {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::Unpin => "unpin",
            Self::Archive => "archive",
            Self::RestoreArchive => "restore_archive",
            Self::RestoreVersion => "restore_version",
            Self::Delete => "delete",
        }
    }
}

impl fmt::Display for CanvasAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasAction {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pin" => Ok(Self::Pin),
            "unpin" => Ok(Self::Unpin),
            "archive" => Ok(Self::Archive),
            "restore_archive" => Ok(Self::RestoreArchive),
            "restore_version" => Ok(Self::RestoreVersion),
            "delete" => Ok(Self::Delete),
            _ => bail!("不支持的画布操作: {raw}"),
        }
    }
}

/// Result returned by `/canvas/action`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasActionResult {
    pub ok: bool,
    pub canvas: Option<CanvasSummary>,
}

/// Result returned by `POST /canvas/state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasStateResult {
    pub ok: bool,
    pub canvas_id: String,
    pub ui_state: Option<serde_json::Value>,
}

/// Result returned by [`super::export_canvas_detail_to_repo`] and `POST /canvas/export-repo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasExportRepoResult {
    pub ok: bool,
    pub canvas_id: String,
    pub version: i64,
    pub relative_path: String,
    pub path: String,
    pub bytes: usize,
}

/// Serializable version row embedded in [`ExportedCanvas`] for cross-PC handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportedCanvasVersion {
    pub version: i64,
    pub content: String,
    pub content_encoding: String,
    pub content_sha256: String,
    #[serde(default)]
    pub change_note: Option<String>,
    pub author_kind: CanvasAuthorKind,
    pub author_key: String,
    #[serde(default)]
    pub author_attempt: Option<String>,
    pub created_at: i64,
}

/// Serializable canvas bundle embedded in session handoff payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportedCanvas {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub kind: CanvasKind,
    #[serde(default)]
    pub language: Option<String>,
    pub current_version: i64,
    pub pinned: bool,
    pub archived: bool,
    pub created_by_kind: CanvasAuthorKind,
    pub created_by_key: String,
    #[serde(default)]
    pub source_message_id: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_state: Option<serde_json::Value>,
    pub versions: Vec<ExportedCanvasVersion>,
}
