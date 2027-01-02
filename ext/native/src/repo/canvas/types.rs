//! Data types shared across session canvas persistence, HTTP routes, MCP tools, and handoff.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};
pub(crate) use avaloon_canvas::{
    CanvasAuthorKind, CanvasDiagnostic, CanvasDiffHunk, CanvasFileDetail, CanvasFileDiffStatus,
    CanvasFileSummary, CanvasKind, CanvasMultiFileDiffEntry, CanvasMultiFileDiffSummary,
    CanvasPatchEdit, CanvasTheme, CanvasValidationResult, CanvasVirtualFile,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<CanvasFileDetail>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_svg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_state: Option<serde_json::Value>,
    pub versions: Vec<CanvasVersionMeta>,
}

/// View mode supported by MCP `canvas_read`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CanvasReadView {
    #[default]
    Source,
    Render,
    Outline,
    Search,
    Diff,
}

impl CanvasReadView {
    pub(crate) const ALL: &'static [Self] = &[
        Self::Source,
        Self::Render,
        Self::Outline,
        Self::Search,
        Self::Diff,
    ];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Render => "render",
            Self::Outline => "outline",
            Self::Search => "search",
            Self::Diff => "diff",
        }
    }
}

impl fmt::Display for CanvasReadView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasReadView {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "source" => Ok(Self::Source),
            "render" => Ok(Self::Render),
            "outline" => Ok(Self::Outline),
            "search" => Ok(Self::Search),
            "diff" => Ok(Self::Diff),
            _ => bail!("不支持的画布读取视图: {raw}"),
        }
    }
}

/// Optional metadata toggles shared across `canvas_read` views.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CanvasReadOptions {
    pub include_versions: bool,
    pub include_ui_state: Option<bool>,
}

/// Shared metadata envelope returned by all `canvas_read` views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasReadHeader {
    #[serde(flatten)]
    pub summary: CanvasSummary,
    pub view: CanvasReadView,
    pub version: i64,
    pub version_count: usize,
    pub total_chars: usize,
    pub total_lines: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_version: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<CanvasFileSummary>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_state: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<CanvasVersionMeta>>,
}

/// UTF-8 character- or line-paginated canvas read slice used by MCP `canvas_read` (`view="source"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasReadPage {
    #[serde(flatten)]
    pub header: CanvasReadHeader,
    pub content: String,
    pub offset_chars: usize,
    pub returned_chars: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_numbers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub has_more: bool,
}

/// Single structural entry with a 1-based line number returned by `canvas_read(view="outline")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasOutlineEntry {
    pub line: usize,
    pub kind: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
}

/// Compact structural outline view returned by `canvas_read(view="outline")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasOutlineRead {
    #[serde(flatten)]
    pub header: CanvasReadHeader,
    pub outline: Vec<CanvasOutlineEntry>,
    pub total_entries: usize,
    pub truncated: bool,
}

/// Single matching line entry returned by `canvas_read(view="search")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasSearchMatch {
    pub line: usize,
    pub text: String,
    pub match_count: usize,
}

/// Case-insensitive in-canvas line search result returned by `canvas_read(view="search")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasSearchRead {
    #[serde(flatten)]
    pub header: CanvasReadHeader,
    pub query: String,
    pub matches: Vec<CanvasSearchMatch>,
    pub total_matches: usize,
    pub truncated: bool,
}

/// Line-level diff result returned by `canvas_read(view="diff")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CanvasDiffRead {
    #[serde(flatten)]
    pub header: CanvasReadHeader,
    pub base_version: Option<i64>,
    pub changed: bool,
    pub hunks: Vec<CanvasDiffHunk>,
    pub total_hunks: usize,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_diff: Option<CanvasMultiFileDiffSummary>,
}

/// Input accepted by [`super::patch_canvas`].
#[derive(Debug, Clone)]
pub(crate) struct PatchCanvasInput {
    pub id_or_slug: String,
    pub expected_version: Option<i64>,
    pub file_path: Option<String>,
    pub expected_file_version: Option<i64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_version: Option<i64>,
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
    pub title: Option<String>,
    pub kind: Option<CanvasKind>,
    pub language: Option<String>,
    pub entry_file: Option<String>,
    pub content: Option<String>,
    pub files: Option<Vec<CanvasVirtualFile>>,
    pub file_path: Option<String>,
    pub expected_file_version: Option<i64>,
    pub delete_file: bool,
    pub is_stub: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_files: Option<Vec<String>>,
}

/// Serializable virtual file row embedded in [`ExportedCanvasVersion`] for cross-PC handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportedCanvasFile {
    pub path: String,
    pub content: String,
    pub content_encoding: String,
    pub content_sha256: String,
    pub bytes: usize,
    pub file_version: i64,
    #[serde(default)]
    pub is_stub: bool,
    pub author_kind: CanvasAuthorKind,
    pub author_key: String,
    #[serde(default)]
    pub author_attempt: Option<String>,
    pub updated_at: i64,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ExportedCanvasFile>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_file: Option<String>,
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
