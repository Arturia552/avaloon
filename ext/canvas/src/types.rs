//! Shared canvas types, constants, compression, hashing, markup parsing, and UTF-16 search.

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::DeflateDecoder, write::DeflateEncoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fmt,
    io::{Read, Write},
    str::FromStr,
};

/// Maximum uncompressed UTF-8 byte length of a single canvas version (512 KiB).
pub const CANVAS_MAX_CONTENT_BYTES: usize = 512 * 1024;
/// Maximum combined uncompressed UTF-8 byte length across all virtual files in a canvas (2 MiB).
pub const CANVAS_MAX_BUNDLE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of virtual files allowed in a single multi-file canvas.
pub const CANVAS_MAX_FILES_PER_CANVAS: usize = 32;
/// Maximum UTF-8 byte length of a normalized virtual file path.
pub const CANVAS_MAX_VIRTUAL_PATH_BYTES: usize = 256;
/// Allowed virtual file extensions in multi-file canvases (lowercase without leading dot).
pub const CANVAS_ALLOWED_VIRTUAL_EXTENSIONS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "vue", "css", "json", "html", "svg",
];
/// Default virtual entry file path for React canvases.
pub const CANVAS_DEFAULT_REACT_ENTRY: &str = "App.tsx";
/// Default virtual entry file path for Vue 3 canvases.
pub const CANVAS_DEFAULT_VUE_ENTRY: &str = "App.vue";
/// Default virtual entry file path for HTML canvases.
pub const CANVAS_DEFAULT_HTML_ENTRY: &str = "index.html";
/// Maximum number of active (non-archived) canvases per repository session.
pub const CANVAS_MAX_ACTIVE_PER_SESSION: usize = 32;
/// Maximum number of retained versions per canvas.
pub const CANVAS_MAX_VERSIONS_PER_CANVAS: usize = 32;
/// Maximum number of canvas write operations per agent turn or worker attempt.
pub const CANVAS_MAX_WRITES_PER_TURN: usize = 6;
/// Virtual unroutable origin bound to canvas WebView sandboxes.
pub const CANVAS_SANDBOX_ORIGIN: &str = "https://canvas.avaloon.invalid/";
/// Virtual unroutable host allowed in `capabilities.webview.hosts`.
pub const CANVAS_SANDBOX_HOST: &str = "canvas.avaloon.invalid";
/// Mandatory controlled-network Content-Security-Policy injected into HTML sandbox documents.
pub const CANVAS_SANDBOX_CSP: &str = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' blob: https://esm.sh https://cdn.jsdelivr.net; style-src 'unsafe-inline' https://esm.sh https://cdn.jsdelivr.net; img-src data: blob: https:; font-src data: https:; connect-src https://esm.sh https://cdn.jsdelivr.net; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none';";
/// Content-Security-Policy injected into CDN-backed Mermaid, React, and Vue 3 sandbox documents.
pub const CANVAS_APP_SANDBOX_CSP: &str = CANVAS_SANDBOX_CSP;
/// Maximum rendered points per chart series before deterministic downsampling applies.
pub const CHART_DOWNSAMPLE_THRESHOLD: usize = 500;
/// Maximum UTF-8 byte length of runtime error / link click bridge payloads.
pub const CANVAS_POST_MESSAGE_MAX_BYTES: usize = 2_048;
/// Maximum UTF-8 byte length of persisted canvas UI state JSON (64 KiB).
pub const CANVAS_UI_STATE_MAX_BYTES: usize = 64 * 1024;
/// Maximum UTF-8 byte length of `window.avaloon` prompt and action bridge payloads (16 KiB).
pub const CANVAS_BRIDGE_PROMPT_MAX_BYTES: usize = 16 * 1024;
/// Host cooldown window in milliseconds for `sendPrompt` / `emitAction` per canvas.
pub const CANVAS_BRIDGE_COOLDOWN_MS: u64 = 1_000;
/// Trusted user gesture validity window in milliseconds inside the sandbox.
pub const CANVAS_BRIDGE_GESTURE_WINDOW_MS: u64 = 1_500;
/// Content encoding identifier for uncompressed UTF-8 canvas versions.
pub const CANVAS_CONTENT_ENCODING_PLAIN: &str = "plain";
/// Content encoding identifier for raw-deflate + base64 compressed canvas versions.
pub const CANVAS_CONTENT_ENCODING_DEFLATE_BASE64: &str = "deflate_base64";

const CANVAS_COMPRESS_THRESHOLD_BYTES: usize = 1024;
const MAX_SANITIZE_WARNINGS: usize = 32;
const MAX_UTF16_MATCHES: usize = 2_000;

/// Supported canvas content types across native views and WebView sandbox views.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasKind {
    /// GFM Markdown document with math formulas.
    #[default]
    Markdown,
    /// Standalone source code snippet or template.
    Code,
    /// Sanitized standalone SVG vector graphic.
    Svg,
    /// Declarative JSON chart rendered via native `nsh/base/plot`.
    Chart,
    /// Mermaid diagram rendered via CDN WebView shell with SVG cache.
    Mermaid,
    /// Interactive HTML/CSS/JS prototype in a controlled-network WebView sandbox.
    Html,
    /// Single-file React 19 TSX/JSX interactive component compiled via OXC.
    React,
    /// Single-file Vue 3 SFC interactive component compiled via OXC.
    Vue,
}

impl CanvasKind {
    /// Canonical list of all supported canvas kinds.
    pub const ALL: &'static [Self] = &[
        Self::Markdown,
        Self::Code,
        Self::Svg,
        Self::Chart,
        Self::Mermaid,
        Self::Html,
        Self::React,
        Self::Vue,
    ];

    /// Returns the lowercase wire name of this canvas kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Code => "code",
            Self::Svg => "svg",
            Self::Chart => "chart",
            Self::Mermaid => "mermaid",
            Self::Html => "html",
            Self::React => "react",
            Self::Vue => "vue",
        }
    }

    /// Returns whether this canvas kind runs in an interactive `window.avaloon`-capable sandbox.
    #[must_use]
    pub const fn is_interactive_sandbox(self) -> bool {
        matches!(self, Self::Html | Self::React | Self::Vue)
    }

    /// Returns whether this canvas kind supports multi-file virtual bundles (`html`, `react`, `vue`).
    #[must_use]
    pub const fn supports_multi_file(self) -> bool {
        self.is_interactive_sandbox()
    }

    /// Returns the default virtual entry file name for multi-file capable canvas kinds.
    #[must_use]
    pub const fn default_entry_file(self) -> Option<&'static str> {
        match self {
            Self::React => Some(CANVAS_DEFAULT_REACT_ENTRY),
            Self::Vue => Some(CANVAS_DEFAULT_VUE_ENTRY),
            Self::Html => Some(CANVAS_DEFAULT_HTML_ENTRY),
            _ => None,
        }
    }
}

impl fmt::Display for CanvasKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasKind {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" => Ok(Self::Markdown),
            "code" => Ok(Self::Code),
            "svg" => Ok(Self::Svg),
            "chart" => Ok(Self::Chart),
            "mermaid" => Ok(Self::Mermaid),
            "html" => Ok(Self::Html),
            "react" => Ok(Self::React),
            "vue" => Ok(Self::Vue),
            _ => bail!("不支持的画布类型: {raw}"),
        }
    }
}

/// Author category recorded on canvas metadata and immutable version entries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasAuthorKind {
    /// Orchestration coordinator agent.
    Coordinator,
    /// Direct native chat agent.
    Native,
    /// Execution worker subagent.
    Worker,
    /// Human user editing or promoting content directly.
    #[default]
    User,
}

impl CanvasAuthorKind {
    /// Canonical list of all supported canvas author kinds.
    pub const ALL: &'static [Self] = &[Self::Coordinator, Self::Native, Self::Worker, Self::User];

    /// Returns the lowercase wire name of this author kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Native => "native",
            Self::Worker => "worker",
            Self::User => "user",
        }
    }
}

impl fmt::Display for CanvasAuthorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasAuthorKind {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "coordinator" => Ok(Self::Coordinator),
            "native" => Ok(Self::Native),
            "worker" => Ok(Self::Worker),
            "user" => Ok(Self::User),
            _ => bail!("不支持的画布作者类型: {raw}"),
        }
    }
}

/// Appearance theme passed to sandbox builders and render cache keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasTheme {
    /// Warm Paper light theme.
    #[default]
    Light,
    /// Warm Charcoal dark theme.
    Dark,
}

impl CanvasTheme {
    /// Returns the lowercase wire name (`"light"` or `"dark"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

impl fmt::Display for CanvasTheme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasTheme {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            _ => bail!("不支持的画布主题: {raw}"),
        }
    }
}

/// Declarative chart families supported by `prepare_chart_spec` and `nsh/base/plot`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartType {
    /// Vertical bar chart.
    #[default]
    Bar,
    /// Line chart.
    Line,
    /// Filled area chart.
    Area,
    /// Pie or donut chart.
    Pie,
    /// Directed acyclic Sankey flow chart.
    Sankey,
    /// Hierarchical squarified treemap.
    Treemap,
}

impl ChartType {
    /// Returns the lowercase wire name of this chart type.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Line => "line",
            Self::Area => "area",
            Self::Pie => "pie",
            Self::Sankey => "sankey",
            Self::Treemap => "treemap",
        }
    }
}

impl fmt::Display for ChartType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ChartType {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bar" => Ok(Self::Bar),
            "line" => Ok(Self::Line),
            "area" => Ok(Self::Area),
            "pie" => Ok(Self::Pie),
            "sankey" => Ok(Self::Sankey),
            "treemap" => Ok(Self::Treemap),
            _ => bail!("不支持的图表类型: {raw}"),
        }
    }
}

/// Result returned by [`crate::sanitize_svg`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SanitizedSvg {
    /// Sanitized SVG markup safe for native `resvg` / `<Image>` rendering.
    pub svg: String,
    /// Deduplicated warnings describing stripped unsafe elements or attributes.
    pub warnings: Vec<String>,
}

/// Result returned by [`crate::wrap_html_sandbox`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WrappedHtmlSandbox {
    /// Complete HTML document with controlled-network CSP and rate-limited bridge script.
    pub html: String,
    /// Deduplicated warnings describing stripped `<meta>` or `<base>` directives.
    pub warnings: Vec<String>,
}

/// Result returned by [`crate::wrap_mermaid_sandbox`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WrappedMermaidSandbox {
    /// Self-contained HTML document rendering the Mermaid diagram via pinned CDN ESM.
    pub html: String,
}

/// Result returned by [`crate::wrap_react_sandbox`] and [`crate::wrap_vue_sandbox`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct WrappedAppSandbox {
    /// Whether the component source parsed, validated, and transpiled cleanly.
    pub ok: bool,
    /// Renderable HTML sandbox document (or formatted compile-error view when `ok` is `false`).
    pub html: String,
    /// Human-readable compile or import diagnostic when `ok` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Deduplicated non-fatal warnings emitted during compilation or SFC splitting.
    pub warnings: Vec<String>,
}

/// Virtual file entry inside a multi-file canvas bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasVirtualFile {
    /// Relative `/`-separated virtual file path (e.g. `"App.tsx"`, `"components/ChartPanel.tsx"`).
    pub path: String,
    /// Uncompressed UTF-8 file content.
    pub content: String,
    /// Whether this file is a placeholder stub awaiting population.
    #[serde(default)]
    pub is_stub: bool,
}

/// Metadata summary for a single virtual file stored in a canvas version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasFileSummary {
    /// Normalized relative `/`-separated virtual file path.
    pub path: String,
    /// Editor syntax language inferred from the file extension.
    pub language: String,
    /// Uncompressed UTF-8 byte length of the file content.
    pub bytes: usize,
    /// Lowercase hex SHA-256 digest of the file content.
    pub content_sha256: String,
    /// Monotonically increasing per-file version counter.
    pub file_version: i64,
    /// Whether this file is still an unpopulated placeholder stub.
    #[serde(default)]
    pub is_stub: bool,
    /// Author category of the latest write to this file.
    pub author_kind: CanvasAuthorKind,
    /// Author key (user / coordinator / native / worker task key).
    pub author_key: String,
    /// Last modification timestamp in milliseconds since Unix epoch.
    pub updated_at: i64,
}

/// Full virtual file payload combining [`CanvasFileSummary`] metadata with UTF-8 content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasFileDetail {
    /// File metadata summary flattened onto the wire JSON object.
    #[serde(flatten)]
    pub summary: CanvasFileSummary,
    /// Full uncompressed UTF-8 file content.
    pub content: String,
}

/// Lightweight file entry accepted by [`crate::build_canvas_file_tree`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasFileTreeInput {
    /// Relative `/`-separated virtual file path.
    pub path: String,
    /// Uncompressed UTF-8 byte length of the file.
    #[serde(default)]
    pub bytes: usize,
    /// Whether this file is a placeholder stub.
    #[serde(default)]
    pub is_stub: bool,
    /// Optional syntax language override (inferred from `path` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

impl From<&CanvasVirtualFile> for CanvasFileTreeInput {
    fn from(file: &CanvasVirtualFile) -> Self {
        Self {
            path: file.path.clone(),
            bytes: file.content.len(),
            is_stub: file.is_stub,
            language: None,
        }
    }
}

impl From<&CanvasFileSummary> for CanvasFileTreeInput {
    fn from(summary: &CanvasFileSummary) -> Self {
        Self {
            path: summary.path.clone(),
            bytes: summary.bytes,
            is_stub: summary.is_stub,
            language: (!summary.language.trim().is_empty()).then(|| summary.language.clone()),
        }
    }
}

impl From<&CanvasFileDetail> for CanvasFileTreeInput {
    fn from(detail: &CanvasFileDetail) -> Self {
        Self::from(&detail.summary)
    }
}

/// Ordered flat pre-order node returned by [`crate::build_canvas_file_tree`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasFileTreeNode {
    /// Normalized virtual path (directory prefix for directories, full relative path for files).
    pub path: String,
    /// Final segment display name.
    pub name: String,
    /// Parent directory path, or `None` for root-level entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_dir: Option<String>,
    /// Zero-based nesting depth (`0` at canvas root).
    pub depth: usize,
    /// Whether this node represents a virtual directory (`true`) or a file (`false`).
    pub is_dir: bool,
    /// Whether this file node matches the canvas entry file.
    pub is_entry: bool,
    /// Whether this file node is a placeholder stub (`false` for directories).
    pub is_stub: bool,
    /// Inferred editor syntax language for file nodes (`None` for directories).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Uncompressed UTF-8 byte length for file nodes (`0` for directories).
    pub bytes: usize,
    /// Number of descendant files under a directory node (`0` for file nodes).
    pub file_count: usize,
}

/// File-level change status between two multi-file canvas versions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CanvasFileDiffStatus {
    /// File exists only in the target version.
    Added,
    /// File exists in both versions with modified content.
    Modified,
    /// File exists only in the base version.
    Deleted,
    /// File exists in both versions with identical content.
    #[default]
    Unchanged,
}

impl CanvasFileDiffStatus {
    /// Returns the lowercase wire name (`"added"`, `"modified"`, `"deleted"`, or `"unchanged"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Unchanged => "unchanged",
        }
    }
}

impl fmt::Display for CanvasFileDiffStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CanvasFileDiffStatus {
    type Err = anyhow::Error;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "added" => Ok(Self::Added),
            "modified" => Ok(Self::Modified),
            "deleted" => Ok(Self::Deleted),
            "unchanged" => Ok(Self::Unchanged),
            _ => bail!("不支持的画布文件变更状态: {raw}"),
        }
    }
}

/// Per-file diff entry returned inside [`CanvasMultiFileDiffSummary`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasMultiFileDiffEntry {
    /// Normalized virtual file path.
    pub path: String,
    /// File change status (`added`, `modified`, `deleted`, or `unchanged`).
    pub status: CanvasFileDiffStatus,
    /// Inferred editor syntax language for the file.
    pub language: String,
    /// Added line count in the target version compared to base.
    pub added_lines: usize,
    /// Removed line count from the base version.
    pub removed_lines: usize,
    /// Total lines in the base version (`0` for added files).
    pub base_lines: usize,
    /// Total lines in the target version (`0` for deleted files).
    pub target_lines: usize,
    /// Number of contiguous diff hunks between base and target.
    pub hunk_count: usize,
}

/// Aggregate multi-file version diff summary returned by [`crate::compute_multifile_diff_summary`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasMultiFileDiffSummary {
    /// Whether any file was added, modified, or deleted between base and target.
    pub changed: bool,
    /// Number of files with status `added`, `modified`, or `deleted`.
    pub changed_files: usize,
    /// Number of added files.
    pub added_files: usize,
    /// Number of modified files.
    pub modified_files: usize,
    /// Number of deleted files.
    pub deleted_files: usize,
    /// Number of unchanged files.
    pub unchanged_files: usize,
    /// Total added lines summed across all entries.
    pub total_added_lines: usize,
    /// Total removed lines summed across all entries.
    pub total_removed_lines: usize,
    /// Deterministically ordered per-file diff entries (changed files first, entry file prioritized).
    pub entries: Vec<CanvasMultiFileDiffEntry>,
}

/// Structured compile or validation diagnostic pinpointing a virtual file location.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasDiagnostic {
    /// Virtual file path where the error originated, if attributable to a file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    /// 1-based line number inside `file_path`, if available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    /// 1-based column number inside `file_path`, if available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    /// Human-readable error message.
    pub message: String,
}

/// Result returned by [`crate::validate_canvas_single_file`] and [`crate::validate_canvas_bundle`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasValidationResult {
    /// Whether validation succeeded without fatal errors.
    pub ok: bool,
    /// Combined error summary when `ok` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Structured per-file diagnostics when `ok` is `false`.
    #[serde(default)]
    pub diagnostics: Vec<CanvasDiagnostic>,
    /// Deduplicated non-fatal validation warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl CanvasValidationResult {
    /// Creates a successful validation result with optional non-fatal warnings.
    #[must_use]
    pub fn ok(warnings: Vec<String>) -> Self {
        Self {
            ok: true,
            error: None,
            diagnostics: Vec::new(),
            warnings,
        }
    }

    /// Creates a failed validation result from one or more structured diagnostics.
    #[must_use]
    pub fn from_diagnostics(diagnostics: Vec<CanvasDiagnostic>, warnings: Vec<String>) -> Self {
        let error = if diagnostics.is_empty() {
            Some("ERR_CANVAS_COMPILE: 画布校验失败".to_owned())
        } else {
            let summary = diagnostics
                .iter()
                .take(4)
                .map(|diag| match (&diag.file_path, diag.line, diag.column) {
                    (Some(path), Some(line), Some(col)) => {
                        format!("{path}:L{line}:{col}: {}", diag.message)
                    }
                    (Some(path), Some(line), None) => format!("{path}:L{line}: {}", diag.message),
                    (Some(path), None, _) => format!("{path}: {}", diag.message),
                    (None, _, _) => diag.message.clone(),
                })
                .collect::<Vec<_>>()
                .join("; ");
            if summary.starts_with("ERR_CANVAS_COMPILE:") {
                Some(summary)
            } else {
                Some(format!("ERR_CANVAS_COMPILE: {summary}"))
            }
        };
        Self {
            ok: false,
            error,
            diagnostics,
            warnings,
        }
    }
}

/// Returns the default virtual entry file name for multi-file capable [`CanvasKind`] values.
#[must_use]
pub const fn default_canvas_entry_file(kind: CanvasKind) -> Option<&'static str> {
    kind.default_entry_file()
}

/// Validates and normalizes a relative `/`-separated virtual file path for multi-file canvases.
///
/// Rejects empty paths, leading/trailing `/`, `\\`, `.`/`..` segments, empty segments, control or
/// whitespace characters, filesystem-unsafe punctuation, and disallowed file extensions.
///
/// # Errors
/// Returns an error describing the violated virtual path rule.
pub fn normalize_canvas_virtual_path(raw: &str) -> Result<String> {
    ensure!(!raw.is_empty(), "虚拟文件路径不能为空");
    ensure!(
        raw.len() <= CANVAS_MAX_VIRTUAL_PATH_BYTES,
        "虚拟文件路径超过 {CANVAS_MAX_VIRTUAL_PATH_BYTES} 字节上限"
    );
    ensure!(
        !raw.contains('\\'),
        "虚拟文件路径禁止包含反斜杠 '\\': {raw}"
    );
    ensure!(
        !raw.starts_with('/') && !raw.ends_with('/'),
        "虚拟文件路径必须为相对路径，禁止前导或尾随 '/': {raw}"
    );
    ensure!(
        !raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()),
        "虚拟文件路径禁止包含控制字符或空白: {raw}"
    );

    let mut last_seg = "";
    for seg in raw.split('/') {
        ensure!(!seg.is_empty(), "虚拟文件路径禁止包含空路径段: {raw}");
        ensure!(
            seg != "." && seg != "..",
            "虚拟文件路径禁止包含 '.' 或 '..' 路径段: {raw}"
        );
        ensure!(
            !seg.ends_with('.'),
            "虚拟文件路径段禁止以 '.' 结尾: {raw}"
        );
        ensure!(
            !seg.contains([':', '*', '?', '"', '<', '>', '|', '#']),
            "虚拟文件路径包含非法字符: {raw}"
        );
        last_seg = seg;
    }

    let Some((stem, ext)) = last_seg.rsplit_once('.') else {
        bail!("虚拟文件路径缺少扩展名: {raw}");
    };
    ensure!(!stem.is_empty(), "虚拟文件名主干不能为空: {raw}");
    let ext_lower = ext.to_ascii_lowercase();
    ensure!(
        CANVAS_ALLOWED_VIRTUAL_EXTENSIONS.contains(&ext_lower.as_str()),
        "不支持的画布虚拟文件扩展名 '.{ext}'（仅支持 .ts/.tsx/.js/.jsx/.mjs/.vue/.css/.json/.html/.svg）: {raw}"
    );

    Ok(raw.to_owned())
}

/// Extracts the lowercased extension of `path` without leading dot, if present.
pub(crate) fn virtual_path_extension_lower(path: &str) -> Option<String> {
    let filename = path.rsplit(['/', '\\']).next().unwrap_or(path);
    filename
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty())
        .map(|(_, ext)| ext.to_ascii_lowercase())
}

/// Infers the editor syntax highlight language identifier from a virtual file path.
#[must_use]
pub fn infer_canvas_file_language(path: &str) -> &'static str {
    match virtual_path_extension_lower(path).as_deref() {
        Some("tsx") => "tsx",
        Some("ts") => "typescript",
        Some("jsx") => "jsx",
        Some("js" | "mjs") => "javascript",
        Some("vue") => "html",
        Some("css") => "css",
        Some("json") => "json",
        Some("html" | "htm") => "html",
        Some("svg" | "xml") => "xml",
        Some("md" | "markdown") => "markdown",
        _ => "text",
    }
}

/// Half-open UTF-16 code-unit range `[start, end)` matching `nsh/base` `TextViewRange`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Utf16Range {
    /// Inclusive UTF-16 start code-unit offset.
    pub start: usize,
    /// Exclusive UTF-16 end code-unit offset.
    pub end: usize,
}

/// Normalized Sankey flow link referencing 0-based node indices in `NormalizedChartSpec::data`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NormalizedSankeyLink {
    /// Zero-based index of the source node in `data`.
    pub source: usize,
    /// Zero-based index of the target node in `data`.
    pub target: usize,
    /// Positive finite flow magnitude.
    pub value: f64,
}

/// Validated, cleaned, and optionally downsampled chart specification ready for `nsh/base/plot`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct NormalizedChartSpec {
    /// Chart family (`bar`, `line`, `area`, `pie`, `sankey`, `treemap`).
    pub chart_type: ChartType,
    /// Optional chart heading.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional chart subtitle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// X-axis field name for Cartesian charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x_field: Option<String>,
    /// Y-axis numeric field name for Cartesian charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y_field: Option<String>,
    /// Optional series/category grouping field name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_field: Option<String>,
    /// Numeric value field name for pie, sankey, and treemap charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_field: Option<String>,
    /// Display label field name for pie, sankey, and treemap charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_field: Option<String>,
    /// Node identifier field name for treemap charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_field: Option<String>,
    /// Parent identifier field name for treemap charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_field: Option<String>,
    /// Precomputed X scale kind (`"linear"`, `"band"`, `"point"`, or `"none"`).
    pub x_scale_type: String,
    /// Precomputed numeric X domain `[min, max]` when `x_scale_type == "linear"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x_domain: Option<[f64; 2]>,
    /// Precomputed numeric Y domain `[min, max]` for Cartesian charts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y_domain: Option<[f64; 2]>,
    /// Ordered unique X category labels for band/point scales.
    pub x_categories: Vec<String>,
    /// Ordered unique series labels when `series_field` is present.
    pub series_names: Vec<String>,
    /// Cleaned (and optionally downsampled) data rows.
    pub data: Vec<Value>,
    /// Normalized Sankey links when `chart_type == ChartType::Sankey`.
    pub links: Vec<NormalizedSankeyLink>,
    /// Sanitized presentation options object.
    pub options: Value,
    /// Whether any series exceeded [`CHART_DOWNSAMPLE_THRESHOLD`] and was downsampled.
    pub downsampled: bool,
    /// Total valid rows before downsampling.
    pub original_point_count: usize,
    /// Total rows retained after downsampling.
    pub rendered_point_count: usize,
    /// Number of malformed or non-finite rows dropped during cleaning.
    pub dropped_rows: usize,
    /// Human-readable non-fatal warnings (e.g., downsampling or dropped rows).
    pub warnings: Vec<String>,
}

/// Result returned by [`crate::prepare_chart_spec`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PreparedChartSpec {
    /// Whether `raw_json` parsed and validated into a renderable chart specification.
    pub ok: bool,
    /// Human-readable validation error when `ok` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Normalized chart specification when `ok` is `true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec: Option<NormalizedChartSpec>,
}

/// Computes the lowercase hexadecimal SHA-256 digest of `data`.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Computes the deterministic Mermaid SVG render cache key `sha256(source + ':' + theme)`.
#[must_use]
pub fn canvas_render_cache_key(source: &str, theme: CanvasTheme) -> String {
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hasher.update(b":");
    hasher.update(theme.as_str().as_bytes());
    hex::encode(hasher.finalize())
}

/// Compresses canvas UTF-8 content with raw deflate + base64 when it strictly reduces size.
///
/// Returns `(stored_text, encoding)` where `encoding` is [`CANVAS_CONTENT_ENCODING_PLAIN`] or
/// [`CANVAS_CONTENT_ENCODING_DEFLATE_BASE64`].
///
/// # Errors
/// Returns an error if `raw` exceeds [`CANVAS_MAX_CONTENT_BYTES`] or raw deflate fails.
pub fn compress_canvas_content(raw: &str) -> Result<(String, &'static str)> {
    ensure!(
        raw.len() <= CANVAS_MAX_CONTENT_BYTES,
        "画布内容超过 512 KiB 上限"
    );
    if raw.len() < CANVAS_COMPRESS_THRESHOLD_BYTES {
        return Ok((raw.to_owned(), CANVAS_CONTENT_ENCODING_PLAIN));
    }
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(raw.as_bytes())
        .map_err(|_| anyhow!("画布内容压缩失败"))?;
    let compressed = encoder.finish().map_err(|_| anyhow!("画布内容压缩失败"))?;
    let encoded = STANDARD.encode(&compressed);
    if encoded.len() < raw.len() {
        Ok((encoded, CANVAS_CONTENT_ENCODING_DEFLATE_BASE64))
    } else {
        Ok((raw.to_owned(), CANVAS_CONTENT_ENCODING_PLAIN))
    }
}

/// Decompresses stored canvas content according to `encoding`, enforcing [`CANVAS_MAX_CONTENT_BYTES`].
///
/// # Errors
/// Returns an error if `encoding` is unsupported, base64/deflate decoding fails, the output
/// exceeds [`CANVAS_MAX_CONTENT_BYTES`], or the decoded bytes are not valid UTF-8.
pub fn decompress_canvas_content(stored: &str, encoding: &str) -> Result<String> {
    match encoding {
        CANVAS_CONTENT_ENCODING_PLAIN => {
            ensure!(
                stored.len() <= CANVAS_MAX_CONTENT_BYTES,
                "画布内容超过 512 KiB 上限"
            );
            Ok(stored.to_owned())
        }
        CANVAS_CONTENT_ENCODING_DEFLATE_BASE64 => {
            let compressed = STANDARD
                .decode(stored.as_bytes())
                .context("画布压缩内容 base64 解码失败")?;
            let decoder = DeflateDecoder::new(compressed.as_slice());
            let mut limited = decoder.take((CANVAS_MAX_CONTENT_BYTES as u64) + 1);
            let mut plain = Vec::new();
            limited
                .read_to_end(&mut plain)
                .map_err(|_| anyhow!("画布内容解压缩失败"))?;
            ensure!(
                plain.len() <= CANVAS_MAX_CONTENT_BYTES,
                "解压后画布内容超过 512 KiB 上限"
            );
            String::from_utf8(plain).context("解压后画布内容不是有效 UTF-8")
        }
        other => bail!("不支持的画布存储编码: {other}"),
    }
}

/// Finds non-overlapping case-insensitive occurrences of `query` in `content`, returning exact
/// UTF-16 code-unit ranges compatible with `nsh/base` `TextView.searchMatches`.
#[must_use]
pub fn find_utf16_matches(content: &str, query: &str) -> Vec<Utf16Range> {
    if content.is_empty() || query.is_empty() {
        return Vec::new();
    }

    if query.is_ascii() {
        let needle: Vec<u8> = query.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let needle_len = needle.len();
        let bytes = content.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut utf16 = 0usize;

        while i + needle_len <= bytes.len() && out.len() < MAX_UTF16_MATCHES {
            if bytes[i..i + needle_len]
                .iter()
                .zip(&needle)
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
            {
                out.push(Utf16Range {
                    start: utf16,
                    end: utf16 + needle_len,
                });
                i += needle_len;
                utf16 += needle_len;
                continue;
            }
            let ch = content[i..].chars().next().unwrap();
            i += ch.len_utf8();
            utf16 += ch.len_utf16();
        }
        return out;
    }

    let needle_chars: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    if needle_chars.is_empty() {
        return Vec::new();
    }

    let mut lowered: Vec<char> = Vec::with_capacity(content.len());
    let mut char_utf16_starts: Vec<usize> = Vec::with_capacity(content.len());
    let mut char_utf16_ends: Vec<usize> = Vec::with_capacity(content.len());
    let mut utf16_pos = 0usize;

    for ch in content.chars() {
        let len16 = ch.len_utf16();
        let end16 = utf16_pos + len16;
        for lc in ch.to_lowercase() {
            lowered.push(lc);
            char_utf16_starts.push(utf16_pos);
            char_utf16_ends.push(end16);
        }
        utf16_pos = end16;
    }

    let n_len = needle_chars.len();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx + n_len <= lowered.len() && out.len() < MAX_UTF16_MATCHES {
        if lowered[idx..idx + n_len] == needle_chars[..] {
            out.push(Utf16Range {
                start: char_utf16_starts[idx],
                end: char_utf16_ends[idx + n_len - 1],
            });
            idx += n_len;
        } else {
            idx += 1;
        }
    }
    out
}

pub(crate) fn push_warning(warnings: &mut Vec<String>, message: impl Into<String>) {
    if warnings.len() >= MAX_SANITIZE_WARNINGS {
        return;
    }
    let msg = message.into();
    if !warnings.iter().any(|existing| existing == &msg) {
        warnings.push(msg);
    }
}

pub(crate) fn decode_html_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((ch, consumed)) = parse_entity(&raw[i..])
        {
            out.push(ch);
            i += consumed;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn parse_entity(slice: &str) -> Option<(char, usize)> {
    let rest = slice.strip_prefix('&')?;
    if let Some(num) = rest.strip_prefix('#') {
        let (radix, digits_start, prefix_len) =
            if let Some(hex_part) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                (16u32, hex_part, 3usize)
            } else {
                (10u32, num, 2usize)
            };
        let digit_len = digits_start
            .bytes()
            .take(8)
            .take_while(|b| {
                if radix == 16 {
                    b.is_ascii_hexdigit()
                } else {
                    b.is_ascii_digit()
                }
            })
            .count();
        if digit_len == 0 {
            return None;
        }
        let code = u32::from_str_radix(&digits_start[..digit_len], radix).ok()?;
        let ch = char::from_u32(code)?;
        let semi = usize::from(digits_start.as_bytes().get(digit_len) == Some(&b';'));
        return Some((ch, prefix_len + digit_len + semi));
    }
    let name_len = rest
        .bytes()
        .take(16)
        .take_while(u8::is_ascii_alphanumeric)
        .count();
    if name_len == 0 || rest.as_bytes().get(name_len) != Some(&b';') {
        return None;
    }
    let ch = match rest[..name_len].to_ascii_lowercase().as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "colon" => ':',
        "tab" => '\t',
        "newline" => '\n',
        _ => return None,
    };
    Some((ch, 1 + name_len + 1))
}

#[derive(Debug)]
pub(crate) struct ParsedTag<'a> {
    pub(crate) name: &'a str,
    pub(crate) closing: bool,
    pub(crate) self_closing: bool,
    pub(crate) attrs: Vec<(&'a str, Option<&'a str>)>,
    pub(crate) end: usize,
}

pub(crate) fn parse_markup_tag(raw: &str, start: usize) -> Option<ParsedTag<'_>> {
    let bytes = raw.as_bytes();
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut i = start + 1;
    let closing = bytes.get(i) == Some(&b'/');
    if closing {
        i += 1;
    }
    let name_start = i;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric()
            || matches!(bytes[i], b'-' | b'_' | b':' | b'.'))
    {
        i += 1;
    }
    if i == name_start {
        return None;
    }
    let name = &raw[name_start..i];
    let mut attrs = Vec::new();
    let mut self_closing = false;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'>' {
            return Some(ParsedTag {
                name,
                closing,
                self_closing,
                attrs,
                end: i + 1,
            });
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
            self_closing = true;
            return Some(ParsedTag {
                name,
                closing,
                self_closing,
                attrs,
                end: i + 2,
            });
        }
        let attr_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        if i == attr_start {
            i += 1;
            continue;
        }
        let attr_name = &raw[attr_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut attr_val = None;
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                attr_val = Some(&raw[val_start..i]);
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let val_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b'>'
                {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
                        break;
                    }
                    i += 1;
                }
                attr_val = Some(&raw[val_start..i]);
            }
        }
        attrs.push((attr_name, attr_val));
    }
    None
}

pub(crate) fn find_raw_close_tag(
    raw: &str,
    start: usize,
    close_tag: &[u8],
) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let needle_len = close_tag.len();
    let mut i = start;
    while i + needle_len <= bytes.len() {
        if bytes[i] == b'<'
            && bytes.get(i + 1) == Some(&b'/')
            && bytes[i..i + needle_len].eq_ignore_ascii_case(close_tag)
        {
            let after = bytes.get(i + needle_len).copied();
            if after.is_none_or(|b| b == b'>' || b.is_ascii_whitespace()) {
                let close_end = raw[i..].find('>')? + i + 1;
                return Some((i, close_end));
            }
        }
        i += 1;
    }
    None
}

pub(crate) fn json_for_script_tag<T: Serialize + ?Sized>(value: &T) -> String {
    let raw = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned());
    if !raw.contains(['<', '>', '&', '\u{2028}', '\u{2029}']) {
        return raw;
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    out
}

pub(crate) fn escape_html_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}
