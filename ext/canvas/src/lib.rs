//! Shared high-performance canvas engine: SVG/HTML/CDN Mermaid sanitization & sandboxing,
//! OXC-powered React 19 & Vue 3 SFC compilation, declarative chart validation/downsampling,
//! UTF-16 search indexing, and content compression.

pub mod app_sandbox;
pub mod bridge;
pub mod chart;
pub mod patch;
pub mod sandbox;
pub mod stage;
pub mod svg;
pub mod types;

pub use app_sandbox::{
    validate_canvas_bundle, validate_canvas_single_file, validate_react_canvas,
    validate_vue_canvas, wrap_react_sandbox, wrap_react_sandbox_files, wrap_vue_sandbox,
    wrap_vue_sandbox_files,
};
pub use bridge::{
    CanvasBridgeAck, CanvasBridgeAckStatus, CanvasBridgeContext, CanvasBridgePromptMode,
    CanvasBridgeToastTone, CanvasViewSurface, SandboxPostMessage, bridge_ack_from_value,
    format_bridge_ack_message, format_bridge_action_text, format_bridge_context_message,
    format_bridge_prompt_text, format_bridge_state_sync_message, format_bridge_theme_message,
    merge_canvas_ui_state, parse_sandbox_post_message, validate_canvas_ui_state,
};
pub use chart::{prepare_chart_spec, validate_chart_canvas};
pub use patch::{
    AppliedCanvasPatch, CANVAS_DEFAULT_READ_CHARS, CANVAS_MAX_PATCH_EDITS, CANVAS_MAX_READ_CHARS,
    CanvasDiffHunk, CanvasLineSlice, CanvasPatchEdit, ComposedInlineDiffReview,
    DEFAULT_INLINE_DIFF_MAX_PREVIEW_LINES, INLINE_DIFF_DECORATION_ADDED,
    INLINE_DIFF_DECORATION_DELETED_MARKER, INLINE_DIFF_PLACEMENT_ABOVE, InlineDiffBlockLayout,
    InlineDiffDecision, InlineDiffDecorationRange, apply_canvas_patch_edits,
    build_canvas_file_tree, compare_canvas_file_paths, compose_inline_diff_review,
    compute_line_diff_hunks, compute_multifile_diff_summary, count_canvas_lines,
    slice_canvas_lines, sort_canvas_file_paths,
};
pub use sandbox::{wrap_html_sandbox, wrap_html_sandbox_files, wrap_mermaid_sandbox};
pub use stage::{
    BridgeDispatchAction, BridgeDispatchPlan, BridgeMessageEvalInput, CanvasAutoPresentAction,
    CanvasAutoPresentCanvas, CanvasAutoPresentDecision, CanvasAutoPresentInput, CanvasMainView,
    CanvasStageEngine, CanvasStageStatusInput, CanvasStageStatusKind, CanvasStageStatusModel,
    CanvasStageStatusTone, CanvasStageViewState, derive_stage_status,
};
pub use svg::sanitize_svg;
pub use types::{
    CANVAS_ALLOWED_VIRTUAL_EXTENSIONS, CANVAS_APP_SANDBOX_CSP, CANVAS_BRIDGE_COOLDOWN_MS,
    CANVAS_BRIDGE_GESTURE_WINDOW_MS, CANVAS_BRIDGE_PROMPT_MAX_BYTES,
    CANVAS_CONTENT_ENCODING_DEFLATE_BASE64, CANVAS_CONTENT_ENCODING_PLAIN,
    CANVAS_DEFAULT_HTML_ENTRY, CANVAS_DEFAULT_REACT_ENTRY, CANVAS_DEFAULT_VUE_ENTRY,
    CANVAS_MAX_ACTIVE_PER_SESSION, CANVAS_MAX_BUNDLE_BYTES, CANVAS_MAX_CONTENT_BYTES,
    CANVAS_MAX_FILES_PER_CANVAS, CANVAS_MAX_VERSIONS_PER_CANVAS, CANVAS_MAX_VIRTUAL_PATH_BYTES,
    CANVAS_MAX_WRITES_PER_TURN, CANVAS_POST_MESSAGE_MAX_BYTES, CANVAS_SANDBOX_CSP,
    CANVAS_SANDBOX_HOST, CANVAS_SANDBOX_ORIGIN, CANVAS_UI_STATE_MAX_BYTES,
    CHART_DOWNSAMPLE_THRESHOLD, CanvasAuthorKind, CanvasDiagnostic, CanvasFileDetail,
    CanvasFileDiffStatus, CanvasFileSummary, CanvasFileTreeInput, CanvasFileTreeNode, CanvasKind,
    CanvasMultiFileDiffEntry, CanvasMultiFileDiffSummary, CanvasTheme, CanvasValidationResult,
    CanvasVirtualFile, ChartType, NormalizedChartSpec, NormalizedSankeyLink, PreparedChartSpec,
    SanitizedSvg, Utf16Range, WrappedAppSandbox, WrappedHtmlSandbox, WrappedMermaidSandbox,
    canvas_render_cache_key, compress_canvas_content, decompress_canvas_content,
    default_canvas_entry_file, find_utf16_matches, infer_canvas_file_language,
    normalize_canvas_virtual_path, sha256_hex,
};

/// Defines the NSH `CanvasEngine` module, `CanvasStageEngine` class, and supporting
/// `JsObject`/`PropEnum` bridge types inside a native extension crate
/// (`avaloon-native` and `avaloon-mobile-native`).
#[macro_export]
macro_rules! define_nsh_canvas_engine {
    ($registry:path) => {
        use ::nsh_core::prelude::{JsObject, PropEnum, class, module};
        use ::serde_json::Value;
        use $crate as canvas_engine;

        /// Appearance theme passed to HTML, Mermaid, React, and Vue sandbox builders.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasTheme {
            /// Warm Paper light theme.
            #[default]
            Light,
            /// Warm Charcoal dark theme.
            Dark,
        }

        impl From<CanvasTheme> for canvas_engine::CanvasTheme {
            fn from(theme: CanvasTheme) -> Self {
                match theme {
                    CanvasTheme::Light => Self::Light,
                    CanvasTheme::Dark => Self::Dark,
                }
            }
        }

        /// Result returned by [`CanvasEngine::sanitize_svg`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct SanitizedSvg {
            /// Sanitized SVG markup safe for native rendering.
            pub svg: String,
            /// Deduplicated warnings describing stripped elements or attributes.
            pub warnings: Vec<String>,
        }

        impl From<canvas_engine::SanitizedSvg> for SanitizedSvg {
            fn from(out: canvas_engine::SanitizedSvg) -> Self {
                Self {
                    svg: out.svg,
                    warnings: out.warnings,
                }
            }
        }

        /// Result returned by [`CanvasEngine::wrap_html_sandbox`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct WrappedHtmlSandbox {
            /// Self-contained HTML document with strict CSP and rate-limited monitor bridge.
            pub html: String,
            /// Deduplicated warnings describing stripped `<meta>` or `<base>` tags.
            pub warnings: Vec<String>,
        }

        impl From<canvas_engine::WrappedHtmlSandbox> for WrappedHtmlSandbox {
            fn from(out: canvas_engine::WrappedHtmlSandbox) -> Self {
                Self {
                    html: out.html,
                    warnings: out.warnings,
                }
            }
        }

        /// Result returned by [`CanvasEngine::wrap_mermaid_sandbox`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct WrappedMermaidSandbox {
            /// Self-contained CDN-backed HTML document rendering the Mermaid diagram.
            pub html: String,
        }

        impl From<canvas_engine::WrappedMermaidSandbox> for WrappedMermaidSandbox {
            fn from(out: canvas_engine::WrappedMermaidSandbox) -> Self {
                Self { html: out.html }
            }
        }

        /// Result returned by [`CanvasEngine::wrap_react_sandbox`] and [`CanvasEngine::wrap_vue_sandbox`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct WrappedAppSandbox {
            /// Whether compilation and import validation succeeded.
            pub ok: bool,
            /// Renderable HTML document or formatted compile-error view.
            pub html: String,
            /// Compile or import validation error when `ok` is `false`.
            #[prop(skip_none)]
            pub error: Option<String>,
            /// Deduplicated non-fatal compilation or SFC splitting warnings.
            pub warnings: Vec<String>,
        }

        impl From<canvas_engine::WrappedAppSandbox> for WrappedAppSandbox {
            fn from(out: canvas_engine::WrappedAppSandbox) -> Self {
                Self {
                    ok: out.ok,
                    html: out.html,
                    error: out.error,
                    warnings: out.warnings,
                }
            }
        }

        /// Half-open UTF-16 code-unit range `[start, end)` for `TextView.searchMatches`.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct Utf16Range {
            /// Inclusive UTF-16 start offset.
            pub start: usize,
            /// Exclusive UTF-16 end offset.
            pub end: usize,
        }

        impl From<canvas_engine::Utf16Range> for Utf16Range {
            fn from(range: canvas_engine::Utf16Range) -> Self {
                Self {
                    start: range.start,
                    end: range.end,
                }
            }
        }

        /// Result returned by [`CanvasEngine::prepare_chart_spec`].
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct PreparedChartSpec {
            /// Whether the chart specification is valid and ready for plotting.
            pub ok: bool,
            /// Validation error message when `ok` is `false`.
            #[prop(skip_none)]
            pub error: Option<String>,
            /// Normalized chart specification payload when `ok` is `true`.
            #[prop(skip_none)]
            pub spec: Option<Value>,
        }

        impl From<canvas_engine::PreparedChartSpec> for PreparedChartSpec {
            fn from(out: canvas_engine::PreparedChartSpec) -> Self {
                let spec = out
                    .spec
                    .and_then(|normalized| ::serde_json::to_value(normalized).ok());
                Self {
                    ok: out.ok && spec.is_some(),
                    error: out.error,
                    spec,
                }
            }
        }

        /// User decision for a single inline diff hunk (`"pending"`, `"accepted"`, or `"rejected"`).
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum InlineDiffDecision {
            /// Awaiting user review.
            #[default]
            Pending,
            /// Hunk accepted.
            Accepted,
            /// Hunk rejected.
            Rejected,
        }

        impl From<InlineDiffDecision> for canvas_engine::InlineDiffDecision {
            fn from(decision: InlineDiffDecision) -> Self {
                match decision {
                    InlineDiffDecision::Pending => Self::Pending,
                    InlineDiffDecision::Accepted => Self::Accepted,
                    InlineDiffDecision::Rejected => Self::Rejected,
                }
            }
        }

        impl From<canvas_engine::InlineDiffDecision> for InlineDiffDecision {
            fn from(decision: canvas_engine::InlineDiffDecision) -> Self {
                match decision {
                    canvas_engine::InlineDiffDecision::Pending => Self::Pending,
                    canvas_engine::InlineDiffDecision::Accepted => Self::Accepted,
                    canvas_engine::InlineDiffDecision::Rejected => Self::Rejected,
                }
            }
        }

        /// Minimal contiguous line-level diff hunk returned by [`CanvasEngine::compute_line_diff_hunks`]
        /// and consumed by [`CanvasEngine::compose_inline_diff_review`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasDiffHunk {
            /// Deterministic hunk identifier (`"hunk-1"`, `"hunk-2"`, ...).
            pub id: String,
            /// 1-based inclusive start line in the base canvas.
            pub base_start_line: usize,
            /// 1-based inclusive end line in the base canvas (`base_start_line - 1` for pure insertion).
            pub base_end_line: usize,
            /// 1-based inclusive start line in the proposed canvas.
            pub proposed_start_line: usize,
            /// 1-based inclusive end line in the proposed canvas (`proposed_start_line - 1` for pure deletion).
            pub proposed_end_line: usize,
            /// Lines removed from the base canvas.
            #[prop(default)]
            pub removed_lines: Vec<String>,
            /// Lines added in the proposed canvas.
            #[prop(default)]
            pub added_lines: Vec<String>,
        }

        impl From<canvas_engine::CanvasDiffHunk> for CanvasDiffHunk {
            fn from(hunk: canvas_engine::CanvasDiffHunk) -> Self {
                Self {
                    id: hunk.id,
                    base_start_line: hunk.base_start_line,
                    base_end_line: hunk.base_end_line,
                    proposed_start_line: hunk.proposed_start_line,
                    proposed_end_line: hunk.proposed_end_line,
                    removed_lines: hunk.removed_lines,
                    added_lines: hunk.added_lines,
                }
            }
        }

        impl From<CanvasDiffHunk> for canvas_engine::CanvasDiffHunk {
            fn from(hunk: CanvasDiffHunk) -> Self {
                Self {
                    id: hunk.id,
                    base_start_line: hunk.base_start_line,
                    base_end_line: hunk.base_end_line,
                    proposed_start_line: hunk.proposed_start_line,
                    proposed_end_line: hunk.proposed_end_line,
                    removed_lines: hunk.removed_lines,
                    added_lines: hunk.added_lines,
                }
            }
        }

        /// Pending inline diff review block layout for NSH `<Editor blocks>`.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct InlineDiffBlockLayout {
            /// Associated [`CanvasDiffHunk`] identifier.
            pub hunk_id: String,
            /// 1-based index of this hunk within the review session.
            pub hunk_index: usize,
            /// Total hunk count in the review session.
            pub total_hunks: usize,
            /// 0-based anchor line in `display_text`.
            pub line: usize,
            /// Editor block placement (`"above"`).
            pub placement: String,
            /// Exact block height in points.
            pub height: usize,
            /// 1-based start line in the base canvas.
            pub base_start_line: usize,
            /// 1-based end line in the base canvas.
            pub base_end_line: usize,
            /// Truncated preview of removed lines.
            pub preview_removed_lines: Vec<String>,
            /// Count of removed lines omitted beyond `preview_removed_lines`.
            pub hidden_removed_count: usize,
        }

        impl From<canvas_engine::InlineDiffBlockLayout> for InlineDiffBlockLayout {
            fn from(block: canvas_engine::InlineDiffBlockLayout) -> Self {
                Self {
                    hunk_id: block.hunk_id,
                    hunk_index: block.hunk_index,
                    total_hunks: block.total_hunks,
                    line: block.line,
                    placement: block.placement,
                    height: block.height,
                    base_start_line: block.base_start_line,
                    base_end_line: block.base_end_line,
                    preview_removed_lines: block.preview_removed_lines,
                    hidden_removed_count: block.hidden_removed_count,
                }
            }
        }

        /// Editor highlight decoration span with 0-based lines and UTF-16 `end_column`.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct InlineDiffDecorationRange {
            /// Decoration kind (`"added"` or `"deleted_marker"`).
            pub kind: String,
            /// 0-based inclusive start line in `display_text`.
            pub start_line: usize,
            /// 0-based inclusive end line in `display_text`.
            pub end_line: usize,
            /// Exclusive UTF-16 code-unit end column on `end_line`.
            pub end_column: usize,
        }

        impl From<canvas_engine::InlineDiffDecorationRange> for InlineDiffDecorationRange {
            fn from(range: canvas_engine::InlineDiffDecorationRange) -> Self {
                Self {
                    kind: range.kind,
                    start_line: range.start_line,
                    end_line: range.end_line,
                    end_column: range.end_column,
                }
            }
        }

        /// Complete inline diff review projection returned by [`CanvasEngine::compose_inline_diff_review`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct ComposedInlineDiffReview {
            /// Current editor display buffer text.
            pub display_text: String,
            /// Whether `display_text` differs from `base_content`.
            pub has_changes: bool,
            /// Number of pending hunks.
            pub pending_count: usize,
            /// Number of accepted hunks.
            pub accepted_count: usize,
            /// Number of rejected hunks.
            pub rejected_count: usize,
            /// Pending block layouts for `<Editor blocks>`.
            pub blocks: Vec<InlineDiffBlockLayout>,
            /// Decoration ranges for `<Editor decorations>`.
            pub decorations: Vec<InlineDiffDecorationRange>,
        }

        impl From<canvas_engine::ComposedInlineDiffReview> for ComposedInlineDiffReview {
            fn from(out: canvas_engine::ComposedInlineDiffReview) -> Self {
                Self {
                    display_text: out.display_text,
                    has_changes: out.has_changes,
                    pending_count: out.pending_count,
                    accepted_count: out.accepted_count,
                    rejected_count: out.rejected_count,
                    blocks: out
                        .blocks
                        .into_iter()
                        .map(InlineDiffBlockLayout::from)
                        .collect(),
                    decorations: out
                        .decorations
                        .into_iter()
                        .map(InlineDiffDecorationRange::from)
                        .collect(),
                }
            }
        }

        /// Virtual file input accepted by multi-file canvas sandbox, validation, and diff APIs.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasVirtualFile {
            /// Relative `/`-separated virtual file path.
            pub path: String,
            /// UTF-8 file content.
            pub content: String,
            /// Whether this file is still a placeholder stub.
            #[prop(default)]
            pub is_stub: bool,
        }

        impl From<CanvasVirtualFile> for canvas_engine::CanvasVirtualFile {
            fn from(file: CanvasVirtualFile) -> Self {
                Self {
                    path: file.path,
                    content: file.content,
                    is_stub: file.is_stub,
                }
            }
        }

        /// Lightweight file entry passed to [`CanvasEngine::build_canvas_file_tree`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasFileTreeInput {
            /// Relative `/`-separated virtual file path.
            pub path: String,
            /// Uncompressed UTF-8 byte length.
            #[prop(default)]
            pub bytes: usize,
            /// Whether this file is a placeholder stub.
            #[prop(default)]
            pub is_stub: bool,
            /// Optional syntax language override.
            #[prop(skip_none)]
            pub language: Option<String>,
        }

        impl From<CanvasFileTreeInput> for canvas_engine::CanvasFileTreeInput {
            fn from(item: CanvasFileTreeInput) -> Self {
                Self {
                    path: item.path,
                    bytes: item.bytes,
                    is_stub: item.is_stub,
                    language: item.language,
                }
            }
        }

        /// Ordered flat pre-order file tree node returned by [`CanvasEngine::build_canvas_file_tree`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasFileTreeNode {
            /// Normalized virtual path.
            pub path: String,
            /// Display basename segment.
            pub name: String,
            /// Parent directory path, if nested.
            #[prop(skip_none)]
            pub parent_dir: Option<String>,
            /// Zero-based directory nesting depth.
            pub depth: usize,
            /// Whether this node is a directory (`true`) or a file (`false`).
            pub is_dir: bool,
            /// Whether this file node matches the canvas entry file.
            pub is_entry: bool,
            /// Whether this file node is a placeholder stub.
            pub is_stub: bool,
            /// Inferred syntax language for file nodes.
            #[prop(skip_none)]
            pub language: Option<String>,
            /// File size in UTF-8 bytes (`0` for directories).
            pub bytes: usize,
            /// Descendant file count for directories (`0` for files).
            pub file_count: usize,
        }

        impl From<canvas_engine::CanvasFileTreeNode> for CanvasFileTreeNode {
            fn from(node: canvas_engine::CanvasFileTreeNode) -> Self {
                Self {
                    path: node.path,
                    name: node.name,
                    parent_dir: node.parent_dir,
                    depth: node.depth,
                    is_dir: node.is_dir,
                    is_entry: node.is_entry,
                    is_stub: node.is_stub,
                    language: node.language,
                    bytes: node.bytes,
                    file_count: node.file_count,
                }
            }
        }

        /// File-level change status between two multi-file canvas versions.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasFileDiffStatus {
            /// File added in target version.
            Added,
            /// File modified between versions.
            Modified,
            /// File deleted in target version.
            Deleted,
            /// File unchanged between versions.
            #[default]
            Unchanged,
        }

        impl From<canvas_engine::CanvasFileDiffStatus> for CanvasFileDiffStatus {
            fn from(status: canvas_engine::CanvasFileDiffStatus) -> Self {
                match status {
                    canvas_engine::CanvasFileDiffStatus::Added => Self::Added,
                    canvas_engine::CanvasFileDiffStatus::Modified => Self::Modified,
                    canvas_engine::CanvasFileDiffStatus::Deleted => Self::Deleted,
                    canvas_engine::CanvasFileDiffStatus::Unchanged => Self::Unchanged,
                }
            }
        }

        /// Per-file diff statistics entry returned inside [`CanvasMultiFileDiffSummary`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasMultiFileDiffEntry {
            /// Normalized virtual file path.
            pub path: String,
            /// Change status (`added`, `modified`, `deleted`, or `unchanged`).
            pub status: CanvasFileDiffStatus,
            /// Inferred syntax language.
            pub language: String,
            /// Added line count.
            pub added_lines: usize,
            /// Removed line count.
            pub removed_lines: usize,
            /// Total lines in base version.
            pub base_lines: usize,
            /// Total lines in target version.
            pub target_lines: usize,
            /// Contiguous diff hunk count.
            pub hunk_count: usize,
        }

        impl From<canvas_engine::CanvasMultiFileDiffEntry> for CanvasMultiFileDiffEntry {
            fn from(entry: canvas_engine::CanvasMultiFileDiffEntry) -> Self {
                Self {
                    path: entry.path,
                    status: entry.status.into(),
                    language: entry.language,
                    added_lines: entry.added_lines,
                    removed_lines: entry.removed_lines,
                    base_lines: entry.base_lines,
                    target_lines: entry.target_lines,
                    hunk_count: entry.hunk_count,
                }
            }
        }

        /// Aggregate multi-file version diff summary returned by [`CanvasEngine::compute_multifile_diff_summary`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasMultiFileDiffSummary {
            /// Whether any file changed between base and target versions.
            pub changed: bool,
            /// Total changed file count (`added + modified + deleted`).
            pub changed_files: usize,
            /// Added file count.
            pub added_files: usize,
            /// Modified file count.
            pub modified_files: usize,
            /// Deleted file count.
            pub deleted_files: usize,
            /// Unchanged file count.
            pub unchanged_files: usize,
            /// Total added lines across all entries.
            pub total_added_lines: usize,
            /// Total removed lines across all entries.
            pub total_removed_lines: usize,
            /// Ordered per-file diff entries.
            pub entries: Vec<CanvasMultiFileDiffEntry>,
        }

        impl From<canvas_engine::CanvasMultiFileDiffSummary> for CanvasMultiFileDiffSummary {
            fn from(summary: canvas_engine::CanvasMultiFileDiffSummary) -> Self {
                Self {
                    changed: summary.changed,
                    changed_files: summary.changed_files,
                    added_files: summary.added_files,
                    modified_files: summary.modified_files,
                    deleted_files: summary.deleted_files,
                    unchanged_files: summary.unchanged_files,
                    total_added_lines: summary.total_added_lines,
                    total_removed_lines: summary.total_removed_lines,
                    entries: summary
                        .entries
                        .into_iter()
                        .map(CanvasMultiFileDiffEntry::from)
                        .collect(),
                }
            }
        }

        /// Structured compile or validation diagnostic pinpointing a virtual file location.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasDiagnostic {
            /// Virtual file path where the diagnostic originated.
            #[prop(skip_none)]
            pub file_path: Option<String>,
            /// 1-based line number, if available.
            #[prop(skip_none)]
            pub line: Option<usize>,
            /// 1-based column number, if available.
            #[prop(skip_none)]
            pub column: Option<usize>,
            /// Human-readable error message.
            pub message: String,
        }

        impl From<canvas_engine::CanvasDiagnostic> for CanvasDiagnostic {
            fn from(diag: canvas_engine::CanvasDiagnostic) -> Self {
                Self {
                    file_path: diag.file_path,
                    line: diag.line,
                    column: diag.column,
                    message: diag.message,
                }
            }
        }

        /// Validation result returned by [`CanvasEngine::validate_canvas_single_file`] and
        /// [`CanvasEngine::validate_canvas_bundle`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasValidationResult {
            /// Whether validation passed with no fatal errors.
            pub ok: bool,
            /// Combined error message when `ok` is `false`.
            #[prop(skip_none)]
            pub error: Option<String>,
            /// Structured per-file diagnostics.
            pub diagnostics: Vec<CanvasDiagnostic>,
            /// Non-fatal warnings.
            pub warnings: Vec<String>,
        }

        impl From<canvas_engine::CanvasValidationResult> for CanvasValidationResult {
            fn from(res: canvas_engine::CanvasValidationResult) -> Self {
                Self {
                    ok: res.ok,
                    error: res.error,
                    diagnostics: res
                        .diagnostics
                        .into_iter()
                        .map(CanvasDiagnostic::from)
                        .collect(),
                    warnings: res.warnings,
                }
            }
        }

        /// Native canvas sanitization, OXC compilation, sandboxing, chart normalization, UTF-16 search,
        /// and inline diff review module.
        #[module]
        pub struct CanvasEngine;

        #[module]
        impl CanvasEngine {
            /// Sanitizes raw SVG markup using a single-pass whitelist scanner.
            pub fn sanitize_svg(raw: String) -> SanitizedSvg {
                SanitizedSvg::from(canvas_engine::sanitize_svg(&raw))
            }

            /// Wraps raw HTML with strict offline CSP and the rate-limited monitor bridge.
            pub fn wrap_html_sandbox(
                raw: String,
                theme: CanvasTheme,
                mobile_stage: Option<bool>,
            ) -> WrappedHtmlSandbox {
                WrappedHtmlSandbox::from(canvas_engine::sandbox::wrap_html_sandbox_for_view(
                    &raw,
                    theme.into(),
                    mobile_stage.unwrap_or(false),
                ))
            }

            /// Wraps Mermaid source inside a CDN-backed HTML shell emitting `mermaid_svg`.
            pub fn wrap_mermaid_sandbox(
                source: String,
                theme: CanvasTheme,
            ) -> WrappedMermaidSandbox {
                WrappedMermaidSandbox::from(canvas_engine::wrap_mermaid_sandbox(
                    &source,
                    theme.into(),
                ))
            }

            /// Compiles React TSX/JSX source via OXC and wraps it in a CDN-backed sandbox HTML shell.
            pub fn wrap_react_sandbox(source: String, theme: CanvasTheme) -> WrappedAppSandbox {
                WrappedAppSandbox::from(canvas_engine::wrap_react_sandbox(&source, theme.into()))
            }

            /// Compiles Vue 3 SFC or JS/TS source via OXC and wraps it in a CDN-backed sandbox HTML shell.
            pub fn wrap_vue_sandbox(source: String, theme: CanvasTheme) -> WrappedAppSandbox {
                WrappedAppSandbox::from(canvas_engine::wrap_vue_sandbox(&source, theme.into()))
            }

            /// Validates, cleans, downsamples (> 500 points/series), and computes domains for a chart JSON spec.
            pub fn prepare_chart_spec(raw_json: String) -> PreparedChartSpec {
                PreparedChartSpec::from(canvas_engine::prepare_chart_spec(&raw_json))
            }

            /// Finds case-insensitive matches in `content` as UTF-16 code-unit ranges.
            pub fn find_utf16_matches(content: String, query: String) -> Vec<Utf16Range> {
                canvas_engine::find_utf16_matches(&content, &query)
                    .into_iter()
                    .map(Utf16Range::from)
                    .collect()
            }

            /// Computes the lowercase hex SHA-256 digest of UTF-8 text.
            pub fn sha256_hex(content: String) -> String {
                canvas_engine::sha256_hex(content.as_bytes())
            }

            /// Computes minimal contiguous line-level diff hunks between `base` and `proposed`.
            pub fn compute_line_diff_hunks(
                base: String,
                proposed: String,
            ) -> Vec<CanvasDiffHunk> {
                canvas_engine::compute_line_diff_hunks(&base, &proposed)
                    .into_iter()
                    .map(CanvasDiffHunk::from)
                    .collect()
            }

            /// Synthesizes the inline diff review display buffer, pending blocks, and UTF-16 decorations.
            pub fn compose_inline_diff_review(
                base_content: String,
                hunks: Vec<CanvasDiffHunk>,
                decisions: Vec<InlineDiffDecision>,
                max_preview_lines: Option<usize>,
            ) -> ComposedInlineDiffReview {
                let core_hunks: Vec<canvas_engine::CanvasDiffHunk> =
                    hunks.into_iter().map(Into::into).collect();
                let core_decisions: Vec<canvas_engine::InlineDiffDecision> =
                    decisions.into_iter().map(Into::into).collect();
                ComposedInlineDiffReview::from(canvas_engine::compose_inline_diff_review(
                    &base_content,
                    &core_hunks,
                    &core_decisions,
                    max_preview_lines,
                ))
            }

            /// Merges, replaces, or clears canvas `ui_state` under the 64 KiB JSON object / null contract.
            pub fn merge_canvas_ui_state(
                current: Option<Value>,
                patch: Option<Value>,
                replace: Option<bool>,
            ) -> MergedCanvasUiState {
                let patch_val = patch.unwrap_or(Value::Null);
                match canvas_engine::merge_canvas_ui_state(
                    current.as_ref(),
                    &patch_val,
                    replace.unwrap_or(false),
                ) {
                    Ok(merged) => MergedCanvasUiState {
                        ok: true,
                        error: None,
                        state: merged.unwrap_or(Value::Null),
                    },
                    Err(err) => MergedCanvasUiState {
                        ok: false,
                        error: Some(err.to_string()),
                        state: Value::Null,
                    },
                }
            }

            /// Parses and validates a WebView `window.nsh.postMessage` payload string.
            pub fn parse_sandbox_post_message(raw: String) -> Option<Value> {
                canvas_engine::parse_sandbox_post_message(&raw)
                    .and_then(|msg| ::serde_json::to_value(msg).ok())
            }

            /// Formats an outgoing prompt dispatched from `window.avaloon.sendPrompt`.
            pub fn format_bridge_prompt_text(slug: String, version: i64, text: String) -> String {
                canvas_engine::format_bridge_prompt_text(&slug, version, &text)
            }

            /// Formats an outgoing action dispatched from `window.avaloon.emitAction`.
            pub fn format_bridge_action_text(
                slug: String,
                version: i64,
                action: String,
                payload: Option<Value>,
            ) -> String {
                canvas_engine::format_bridge_action_text(&slug, version, &action, payload.as_ref())
            }

            /// Serializes an `avaloon_theme` host-to-WebView JSON frame.
            pub fn format_bridge_theme_message(theme: CanvasTheme) -> String {
                canvas_engine::format_bridge_theme_message(theme.into())
            }

            /// Serializes an `avaloon_context` host-to-WebView JSON frame.
            pub fn format_bridge_context_message(context: CanvasBridgeContext) -> String {
                let core: canvas_engine::CanvasBridgeContext = context.into();
                canvas_engine::format_bridge_context_message(&core)
            }

            /// Serializes an `avaloon_state_sync` host-to-WebView JSON frame.
            pub fn format_bridge_state_sync_message(state: Option<Value>) -> String {
                canvas_engine::format_bridge_state_sync_message(state.as_ref())
            }

            /// Serializes an `avaloon_bridge_ack` host-to-WebView JSON frame.
            pub fn format_bridge_ack_message(request_id: String, ack: Value) -> String {
                let parsed = canvas_engine::bridge_ack_from_value(&ack);
                canvas_engine::format_bridge_ack_message(&request_id, &parsed)
            }

            /// Derives the pure [`CanvasStageStatusModel`] for the canvas main-stage top status bar.
            pub fn derive_stage_status(input: CanvasStageStatusInput) -> CanvasStageStatusModel {
                let core: canvas_engine::CanvasStageStatusInput = input.into();
                CanvasStageStatusModel::from(canvas_engine::derive_stage_status(&core))
            }

            /// Compiles a multi-file React virtual bundle via OXC into a Blob URL + importmap sandbox.
            pub fn wrap_react_sandbox_files(
                files: Vec<CanvasVirtualFile>,
                entry_file: Option<String>,
                theme: CanvasTheme,
                pending_paths: Option<Vec<String>>,
            ) -> WrappedAppSandbox {
                let core_files: Vec<canvas_engine::CanvasVirtualFile> =
                    files.into_iter().map(Into::into).collect();
                let pending = pending_paths.unwrap_or_default();
                WrappedAppSandbox::from(canvas_engine::wrap_react_sandbox_files(
                    &core_files,
                    entry_file.as_deref(),
                    theme.into(),
                    &pending,
                ))
            }

            /// Compiles a multi-file Vue 3 SFC virtual bundle via OXC into a Blob URL + importmap sandbox.
            pub fn wrap_vue_sandbox_files(
                files: Vec<CanvasVirtualFile>,
                entry_file: Option<String>,
                theme: CanvasTheme,
                pending_paths: Option<Vec<String>>,
            ) -> WrappedAppSandbox {
                let core_files: Vec<canvas_engine::CanvasVirtualFile> =
                    files.into_iter().map(Into::into).collect();
                let pending = pending_paths.unwrap_or_default();
                WrappedAppSandbox::from(canvas_engine::wrap_vue_sandbox_files(
                    &core_files,
                    entry_file.as_deref(),
                    theme.into(),
                    &pending,
                ))
            }

            /// Compiles and wraps a multi-file HTML virtual bundle with inlined local CSS and module scripts.
            pub fn wrap_html_sandbox_files(
                files: Vec<CanvasVirtualFile>,
                entry_file: Option<String>,
                theme: CanvasTheme,
                mobile_stage: Option<bool>,
                pending_paths: Option<Vec<String>>,
            ) -> WrappedAppSandbox {
                let core_files: Vec<canvas_engine::CanvasVirtualFile> =
                    files.into_iter().map(Into::into).collect();
                let pending = pending_paths.unwrap_or_default();
                WrappedAppSandbox::from(canvas_engine::wrap_html_sandbox_files(
                    &core_files,
                    entry_file.as_deref(),
                    theme.into(),
                    mobile_stage.unwrap_or(false),
                    &pending,
                ))
            }

            /// Validates a single virtual file in a multi-file canvas via OXC/JSON/SVG checks.
            pub fn validate_canvas_single_file(
                kind: CanvasKind,
                path: String,
                content: String,
                entry_file: Option<String>,
            ) -> CanvasValidationResult {
                CanvasValidationResult::from(canvas_engine::validate_canvas_single_file(
                    kind.into(),
                    &path,
                    &content,
                    entry_file.as_deref(),
                ))
            }

            /// Validates a complete multi-file canvas bundle and its cross-file local import graph.
            pub fn validate_canvas_bundle(
                kind: CanvasKind,
                files: Vec<CanvasVirtualFile>,
                entry_file: Option<String>,
                pending_paths: Option<Vec<String>>,
            ) -> CanvasValidationResult {
                let core_files: Vec<canvas_engine::CanvasVirtualFile> =
                    files.into_iter().map(Into::into).collect();
                let pending = pending_paths.unwrap_or_default();
                CanvasValidationResult::from(canvas_engine::validate_canvas_bundle(
                    kind.into(),
                    &core_files,
                    entry_file.as_deref(),
                    &pending,
                ))
            }

            /// Infers the editor syntax language identifier from a virtual file path.
            pub fn infer_canvas_file_language(path: String) -> String {
                canvas_engine::infer_canvas_file_language(&path).to_owned()
            }

            /// Builds a deterministically ordered pre-order file tree with entry-file priority.
            pub fn build_canvas_file_tree(
                files: Vec<CanvasFileTreeInput>,
                entry_file: Option<String>,
            ) -> Vec<CanvasFileTreeNode> {
                let core_files: Vec<canvas_engine::CanvasFileTreeInput> =
                    files.into_iter().map(Into::into).collect();
                canvas_engine::build_canvas_file_tree(&core_files, entry_file.as_deref())
                    .into_iter()
                    .map(CanvasFileTreeNode::from)
                    .collect()
            }

            /// Computes per-file diff statistics between two multi-file canvas versions.
            pub fn compute_multifile_diff_summary(
                base_files: Vec<CanvasVirtualFile>,
                target_files: Vec<CanvasVirtualFile>,
                entry_file: Option<String>,
            ) -> CanvasMultiFileDiffSummary {
                let core_base: Vec<canvas_engine::CanvasVirtualFile> =
                    base_files.into_iter().map(Into::into).collect();
                let core_target: Vec<canvas_engine::CanvasVirtualFile> =
                    target_files.into_iter().map(Into::into).collect();
                CanvasMultiFileDiffSummary::from(canvas_engine::compute_multifile_diff_summary(
                    &core_base,
                    &core_target,
                    entry_file.as_deref(),
                ))
            }
        }

        /// Supported canvas content kind across native and WebView sandbox views.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasKind {
            /// Markdown document.
            #[default]
            Markdown,
            /// Source code snippet.
            Code,
            /// Sanitized SVG graphic.
            Svg,
            /// Declarative JSON chart.
            Chart,
            /// Mermaid diagram.
            Mermaid,
            /// Self-contained HTML/CSS/JS prototype.
            Html,
            /// Single-file React 19 component.
            React,
            /// Single-file Vue 3 SFC component.
            Vue,
        }

        impl From<CanvasKind> for canvas_engine::CanvasKind {
            fn from(kind: CanvasKind) -> Self {
                match kind {
                    CanvasKind::Markdown => Self::Markdown,
                    CanvasKind::Code => Self::Code,
                    CanvasKind::Svg => Self::Svg,
                    CanvasKind::Chart => Self::Chart,
                    CanvasKind::Mermaid => Self::Mermaid,
                    CanvasKind::Html => Self::Html,
                    CanvasKind::React => Self::React,
                    CanvasKind::Vue => Self::Vue,
                }
            }
        }

        /// Author category recorded on canvas metadata.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasAuthorKind {
            /// Orchestration coordinator agent.
            Coordinator,
            /// Direct native chat agent.
            Native,
            /// Execution worker subagent.
            Worker,
            /// Human user.
            #[default]
            User,
        }

        impl From<CanvasAuthorKind> for canvas_engine::CanvasAuthorKind {
            fn from(kind: CanvasAuthorKind) -> Self {
                match kind {
                    CanvasAuthorKind::Coordinator => Self::Coordinator,
                    CanvasAuthorKind::Native => Self::Native,
                    CanvasAuthorKind::Worker => Self::Worker,
                    CanvasAuthorKind::User => Self::User,
                }
            }
        }

        /// Primary workspace view mode (`"chat"` or `"canvas"`).
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasMainView {
            /// Conversation view.
            #[default]
            Chat,
            /// Full-stage canvas view.
            Canvas,
        }

        impl From<canvas_engine::CanvasMainView> for CanvasMainView {
            fn from(view: canvas_engine::CanvasMainView) -> Self {
                match view {
                    canvas_engine::CanvasMainView::Chat => Self::Chat,
                    canvas_engine::CanvasMainView::Canvas => Self::Canvas,
                }
            }
        }

        /// Surface rendering a canvas preview (`"stage"`, `"inspector"`, or `"standalone"`).
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasViewSurface {
            /// Main workspace stage.
            Stage,
            /// Right-side inspector tab.
            #[default]
            Inspector,
            /// Standalone preview window.
            Standalone,
        }

        impl From<CanvasViewSurface> for canvas_engine::CanvasViewSurface {
            fn from(surface: CanvasViewSurface) -> Self {
                match surface {
                    CanvasViewSurface::Stage => Self::Stage,
                    CanvasViewSurface::Inspector => Self::Inspector,
                    CanvasViewSurface::Standalone => Self::Standalone,
                }
            }
        }

        /// Optional delivery mode for bridged prompts and actions (`"queue"` or `"interrupt"`).
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasBridgePromptMode {
            /// Queue behind current turn.
            #[default]
            Queue,
            /// Interrupt current turn.
            Interrupt,
        }

        impl From<canvas_engine::CanvasBridgePromptMode> for CanvasBridgePromptMode {
            fn from(mode: canvas_engine::CanvasBridgePromptMode) -> Self {
                match mode {
                    canvas_engine::CanvasBridgePromptMode::Queue => Self::Queue,
                    canvas_engine::CanvasBridgePromptMode::Interrupt => Self::Interrupt,
                }
            }
        }

        /// Semantic severity tone for bridged toast messages.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasBridgeToastTone {
            /// Standard tone.
            #[default]
            Default,
            /// Success tone.
            Success,
            /// Warning tone.
            Warning,
            /// Danger tone.
            Danger,
        }

        impl From<canvas_engine::CanvasBridgeToastTone> for CanvasBridgeToastTone {
            fn from(tone: canvas_engine::CanvasBridgeToastTone) -> Self {
                match tone {
                    canvas_engine::CanvasBridgeToastTone::Default => Self::Default,
                    canvas_engine::CanvasBridgeToastTone::Success => Self::Success,
                    canvas_engine::CanvasBridgeToastTone::Warning => Self::Warning,
                    canvas_engine::CanvasBridgeToastTone::Danger => Self::Danger,
                }
            }
        }

        /// Action recommended by [`CanvasStageEngine::evaluate_auto_present`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasAutoPresentAction {
            /// No view transition required.
            #[default]
            None,
            /// Enter or follow inside the main canvas stage.
            EnterStage,
            /// Open or focus the right-side canvas inspector tab.
            OpenInspector,
        }

        impl From<canvas_engine::CanvasAutoPresentAction> for CanvasAutoPresentAction {
            fn from(action: canvas_engine::CanvasAutoPresentAction) -> Self {
                match action {
                    canvas_engine::CanvasAutoPresentAction::None => Self::None,
                    canvas_engine::CanvasAutoPresentAction::EnterStage => Self::EnterStage,
                    canvas_engine::CanvasAutoPresentAction::OpenInspector => Self::OpenInspector,
                }
            }
        }

        /// Evaluated host dispatch action returned by [`CanvasStageEngine::evaluate_bridge_message`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum BridgeDispatchAction {
            /// Ignore message.
            #[default]
            Ignore,
            /// Sandbox initialized.
            Ready,
            /// Sandbox reported scroll height.
            Resize,
            /// Sandbox reported runtime error.
            RuntimeError,
            /// Sandbox intercepted external link click.
            LinkClick,
            /// Mermaid sandbox emitted rendered SVG.
            MermaidSvg,
            /// Dispatch formatted prompt or action text to the session.
            SendPrompt,
            /// Fill composer draft input.
            FillDraft,
            /// Show host toast notification.
            Toast,
            /// Copy text to host clipboard.
            CopyText,
            /// Persist canvas UI state via `/canvas/state`.
            PersistState,
            /// Reject request using pre-serialized `ackJson`.
            Reject,
        }

        impl From<canvas_engine::BridgeDispatchAction> for BridgeDispatchAction {
            fn from(action: canvas_engine::BridgeDispatchAction) -> Self {
                match action {
                    canvas_engine::BridgeDispatchAction::Ignore => Self::Ignore,
                    canvas_engine::BridgeDispatchAction::Ready => Self::Ready,
                    canvas_engine::BridgeDispatchAction::Resize => Self::Resize,
                    canvas_engine::BridgeDispatchAction::RuntimeError => Self::RuntimeError,
                    canvas_engine::BridgeDispatchAction::LinkClick => Self::LinkClick,
                    canvas_engine::BridgeDispatchAction::MermaidSvg => Self::MermaidSvg,
                    canvas_engine::BridgeDispatchAction::SendPrompt => Self::SendPrompt,
                    canvas_engine::BridgeDispatchAction::FillDraft => Self::FillDraft,
                    canvas_engine::BridgeDispatchAction::Toast => Self::Toast,
                    canvas_engine::BridgeDispatchAction::CopyText => Self::CopyText,
                    canvas_engine::BridgeDispatchAction::PersistState => Self::PersistState,
                    canvas_engine::BridgeDispatchAction::Reject => Self::Reject,
                }
            }
        }

        /// Category rendered by the canvas main-stage top status bar.
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasStageStatusKind {
            /// Hidden / idle.
            #[default]
            Hidden,
            /// Active run or streaming reply.
            Running,
            /// New assistant reply.
            Reply,
            /// Session or delivery error.
            Error,
            /// Choice question awaiting user answer.
            Question,
            /// Discussion or plan awaiting confirmation.
            Discussion,
            /// Candidate ready for review and merge.
            Candidate,
        }

        impl From<canvas_engine::CanvasStageStatusKind> for CanvasStageStatusKind {
            fn from(kind: canvas_engine::CanvasStageStatusKind) -> Self {
                match kind {
                    canvas_engine::CanvasStageStatusKind::Hidden => Self::Hidden,
                    canvas_engine::CanvasStageStatusKind::Running => Self::Running,
                    canvas_engine::CanvasStageStatusKind::Reply => Self::Reply,
                    canvas_engine::CanvasStageStatusKind::Error => Self::Error,
                    canvas_engine::CanvasStageStatusKind::Question => Self::Question,
                    canvas_engine::CanvasStageStatusKind::Discussion => Self::Discussion,
                    canvas_engine::CanvasStageStatusKind::Candidate => Self::Candidate,
                }
            }
        }

        /// Semantic tone for [`CanvasStageStatusModel`].
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PropEnum)]
        pub enum CanvasStageStatusTone {
            /// Muted tone.
            #[default]
            Muted,
            /// Default tone.
            Default,
            /// Primary accent tone.
            Primary,
            /// Success tone.
            Success,
            /// Warning tone.
            Warning,
            /// Danger tone.
            Danger,
        }

        impl From<canvas_engine::CanvasStageStatusTone> for CanvasStageStatusTone {
            fn from(tone: canvas_engine::CanvasStageStatusTone) -> Self {
                match tone {
                    canvas_engine::CanvasStageStatusTone::Muted => Self::Muted,
                    canvas_engine::CanvasStageStatusTone::Default => Self::Default,
                    canvas_engine::CanvasStageStatusTone::Primary => Self::Primary,
                    canvas_engine::CanvasStageStatusTone::Success => Self::Success,
                    canvas_engine::CanvasStageStatusTone::Warning => Self::Warning,
                    canvas_engine::CanvasStageStatusTone::Danger => Self::Danger,
                }
            }
        }

        /// Result returned by [`CanvasEngine::merge_canvas_ui_state`].
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct MergedCanvasUiState {
            /// Whether the state merge/validation succeeded.
            pub ok: bool,
            /// Validation error message when `ok` is `false`.
            #[prop(skip_none)]
            pub error: Option<String>,
            /// Resulting JSON object or `null`.
            pub state: Value,
        }

        /// Host context payload serialized via [`CanvasEngine::format_bridge_context_message`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasBridgeContext {
            /// Active canvas ID.
            pub canvas_id: String,
            /// Active canvas slug.
            pub slug: String,
            /// Active canvas display title.
            pub title: String,
            /// Active canvas content kind.
            pub kind: CanvasKind,
            /// Active canvas version number.
            #[prop(default)]
            pub version: i64,
            /// Active appearance theme.
            #[prop(default)]
            pub theme: CanvasTheme,
            /// Current surface (`stage`, `inspector`, or `standalone`).
            #[prop(default)]
            pub view_mode: CanvasViewSurface,
            /// Whether the backing session is busy.
            #[prop(default)]
            pub session_busy: bool,
            /// Backing session state string.
            #[prop(default)]
            pub session_state: String,
            /// Whether mutations and sends are blocked.
            #[prop(default)]
            pub read_only: bool,
            /// Optional latest assistant reply excerpt.
            #[prop(skip_none)]
            pub last_reply_excerpt: Option<String>,
        }

        impl From<CanvasBridgeContext> for canvas_engine::CanvasBridgeContext {
            fn from(ctx: CanvasBridgeContext) -> Self {
                let mut out = Self::default();
                out.canvas_id = ctx.canvas_id;
                out.slug = ctx.slug;
                out.title = ctx.title;
                out.kind = ctx.kind.into();
                out.version = ctx.version;
                out.theme = ctx.theme.into();
                out.view_mode = ctx.view_mode.into();
                out.session_busy = ctx.session_busy;
                out.session_state = ctx.session_state;
                out.read_only = ctx.read_only;
                out.last_reply_excerpt = ctx.last_reply_excerpt;
                out
            }
        }

        /// Stage view snapshot returned by [`CanvasStageEngine`] transition methods.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasStageViewState {
            /// Active primary workspace view (`chat` or `canvas`).
            pub main_view: CanvasMainView,
            /// Selected stage canvas ID, if any.
            #[prop(skip_none)]
            pub stage_canvas_id: Option<String>,
            /// Whether the caller must close any open right-side `canvas` inspector tab.
            pub should_close_canvas_inspector: bool,
            /// Whether `main_view` or `stage_canvas_id` changed.
            pub changed: bool,
        }

        impl From<canvas_engine::CanvasStageViewState> for CanvasStageViewState {
            fn from(out: canvas_engine::CanvasStageViewState) -> Self {
                Self {
                    main_view: out.main_view.into(),
                    stage_canvas_id: out.stage_canvas_id,
                    should_close_canvas_inspector: out.should_close_canvas_inspector,
                    changed: out.changed,
                }
            }
        }

        /// Canvas summary entry passed to [`CanvasStageEngine::evaluate_auto_present`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasAutoPresentCanvas {
            /// Canvas ID.
            pub id: String,
            /// Canvas content kind.
            pub kind: CanvasKind,
            /// Current version number.
            #[prop(default)]
            pub current_version: i64,
            /// Whether the canvas is archived.
            #[prop(default)]
            pub archived: bool,
            /// Creator author category.
            #[prop(default)]
            pub created_by_kind: CanvasAuthorKind,
            /// Last updated timestamp in milliseconds.
            #[prop(default)]
            pub updated_at: i64,
        }

        impl From<CanvasAutoPresentCanvas> for canvas_engine::CanvasAutoPresentCanvas {
            fn from(item: CanvasAutoPresentCanvas) -> Self {
                let mut out = Self::default();
                out.id = item.id;
                out.kind = item.kind.into();
                out.current_version = item.current_version;
                out.archived = item.archived;
                out.created_by_kind = item.created_by_kind.into();
                out.updated_at = item.updated_at;
                out
            }
        }

        /// Snapshot input passed to [`CanvasStageEngine::evaluate_auto_present`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasAutoPresentInput {
            /// Active repository root path.
            pub root: String,
            /// Active requirement ID.
            pub requirement: String,
            /// Whether the session snapshot has loaded.
            #[prop(default)]
            pub snapshot_ready: bool,
            /// Whether running on mobile.
            #[prop(default)]
            pub is_mobile: bool,
            /// Whether a choice question is pending in chat.
            #[prop(default)]
            pub has_pending_question: bool,
            /// Whether a discussion round requires user action in chat.
            #[prop(default)]
            pub has_pending_discussion: bool,
            /// Whether an execution plan requires confirmation in chat.
            #[prop(default)]
            pub has_pending_plan: bool,
            /// Whether any right-side inspector panel is open.
            #[prop(default)]
            pub inspector_open: bool,
            /// Whether the active right-side inspector tab is `canvas`.
            #[prop(default)]
            pub inspector_is_canvas: bool,
            /// Canvas ID currently focused in the right-side inspector.
            #[prop(skip_none)]
            pub inspector_canvas_id: Option<String>,
            /// Active session canvas summaries.
            #[prop(default)]
            pub canvases: Vec<CanvasAutoPresentCanvas>,
        }

        impl From<CanvasAutoPresentInput> for canvas_engine::CanvasAutoPresentInput {
            fn from(input: CanvasAutoPresentInput) -> Self {
                let mut out = Self::default();
                out.root = input.root;
                out.requirement = input.requirement;
                out.snapshot_ready = input.snapshot_ready;
                out.is_mobile = input.is_mobile;
                out.has_pending_question = input.has_pending_question;
                out.has_pending_discussion = input.has_pending_discussion;
                out.has_pending_plan = input.has_pending_plan;
                out.inspector_open = input.inspector_open;
                out.inspector_is_canvas = input.inspector_is_canvas;
                out.inspector_canvas_id = input.inspector_canvas_id;
                out.canvases = input.canvases.into_iter().map(Into::into).collect();
                out
            }
        }

        /// Decision returned by [`CanvasStageEngine::evaluate_auto_present`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasAutoPresentDecision {
            /// Recommended presentation action.
            pub action: CanvasAutoPresentAction,
            /// Target canvas ID when `action != None`.
            #[prop(skip_none)]
            pub canvas_id: Option<String>,
            /// Resulting primary view.
            pub main_view: CanvasMainView,
            /// Resulting stage canvas ID.
            #[prop(skip_none)]
            pub stage_canvas_id: Option<String>,
            /// Whether the caller must close any open right-side `canvas` inspector tab.
            pub should_close_canvas_inspector: bool,
        }

        impl From<canvas_engine::CanvasAutoPresentDecision> for CanvasAutoPresentDecision {
            fn from(out: canvas_engine::CanvasAutoPresentDecision) -> Self {
                Self {
                    action: out.action.into(),
                    canvas_id: out.canvas_id,
                    main_view: out.main_view.into(),
                    stage_canvas_id: out.stage_canvas_id,
                    should_close_canvas_inspector: out.should_close_canvas_inspector,
                }
            }
        }

        /// Input passed to [`CanvasStageEngine::evaluate_bridge_message`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct BridgeMessageEvalInput {
            /// Raw JSON string received from `WebView.onMessage`.
            pub raw: String,
            /// Active repository root path.
            #[prop(default)]
            pub root: String,
            /// Active requirement ID.
            #[prop(default)]
            pub requirement: String,
            /// Active canvas ID.
            pub canvas_id: String,
            /// Active canvas slug.
            pub slug: String,
            /// Active canvas kind.
            pub kind: CanvasKind,
            /// Active canvas version number.
            #[prop(default)]
            pub version: i64,
            /// Optional wall-clock timestamp in milliseconds.
            #[prop(skip_none)]
            pub now_ms: Option<i64>,
            /// Whether the session is read-only.
            #[prop(default)]
            pub read_only: bool,
            /// Whether the client/session is offline.
            #[prop(default)]
            pub offline: bool,
            /// Whether prompt/action dispatch is allowed on this surface (defaults to `true`).
            #[prop(skip_none)]
            pub allow_prompt_dispatch: Option<bool>,
            /// Whether draft prefill is allowed on this surface (defaults to `true`).
            #[prop(skip_none)]
            pub allow_fill_draft: Option<bool>,
            /// Whether state persistence is allowed on this surface (defaults to `true`).
            #[prop(skip_none)]
            pub allow_state_persist: Option<bool>,
        }

        impl From<BridgeMessageEvalInput> for canvas_engine::BridgeMessageEvalInput {
            fn from(input: BridgeMessageEvalInput) -> Self {
                let mut out = Self::default();
                out.raw = input.raw;
                out.root = input.root;
                out.requirement = input.requirement;
                out.canvas_id = input.canvas_id;
                out.slug = input.slug;
                out.kind = input.kind.into();
                out.version = input.version;
                out.now_ms = input.now_ms;
                out.read_only = input.read_only;
                out.offline = input.offline;
                out.allow_prompt_dispatch = input.allow_prompt_dispatch.unwrap_or(true);
                out.allow_fill_draft = input.allow_fill_draft.unwrap_or(true);
                out.allow_state_persist = input.allow_state_persist.unwrap_or(true);
                out
            }
        }

        /// Evaluated bridge dispatch plan returned by [`CanvasStageEngine::evaluate_bridge_message`].
        #[derive(Debug, Clone, Default, PartialEq, JsObject)]
        #[non_exhaustive]
        pub struct BridgeDispatchPlan {
            /// Dispatch action for the host.
            pub action: BridgeDispatchAction,
            /// Request correlation ID for ack-bearing calls.
            #[prop(skip_none)]
            pub request_id: Option<String>,
            /// Pre-serialized `avaloon_bridge_ack` JSON frame for rejected requests.
            #[prop(skip_none)]
            pub ack_json: Option<String>,
            /// Rejection reason when `action` is `reject`.
            #[prop(skip_none)]
            pub reason: Option<String>,
            /// Outgoing prompt, draft, clipboard, toast, or runtime error text.
            #[prop(skip_none)]
            pub text: Option<String>,
            /// Optional delivery mode for `sendPrompt`.
            #[prop(skip_none)]
            pub mode: Option<CanvasBridgePromptMode>,
            /// Optional toast tone for `toast`.
            #[prop(skip_none)]
            pub tone: Option<CanvasBridgeToastTone>,
            /// State JSON payload (`object` or `null`) for `persistState`.
            #[prop(skip_none)]
            pub state: Option<Value>,
            /// Whether `persistState` replaces the entire state object.
            #[prop(skip_none)]
            pub replace: Option<bool>,
            /// Scroll height for `resize`.
            #[prop(skip_none)]
            pub height: Option<u32>,
            /// Line number for `runtimeError`.
            #[prop(skip_none)]
            pub line: Option<u32>,
            /// Column number for `runtimeError`.
            #[prop(skip_none)]
            pub col: Option<u32>,
            /// External href for `linkClick`.
            #[prop(skip_none)]
            pub href: Option<String>,
            /// Rendered SVG markup for `mermaidSvg`.
            #[prop(skip_none)]
            pub svg: Option<String>,
            /// Original action identifier when `avaloon_action` produced `sendPrompt`.
            #[prop(skip_none)]
            pub bridge_action: Option<String>,
        }

        impl From<canvas_engine::BridgeDispatchPlan> for BridgeDispatchPlan {
            fn from(out: canvas_engine::BridgeDispatchPlan) -> Self {
                Self {
                    action: out.action.into(),
                    request_id: out.request_id,
                    ack_json: out.ack_json,
                    reason: out.reason,
                    text: out.text,
                    mode: out.mode.map(Into::into),
                    tone: out.tone.map(Into::into),
                    state: out.state,
                    replace: out.replace,
                    height: out.height,
                    line: out.line,
                    col: out.col,
                    href: out.href,
                    svg: out.svg,
                    bridge_action: out.bridge_action,
                }
            }
        }

        /// Session signals passed to [`CanvasStageEngine::derive_stage_status`] and
        /// [`CanvasEngine::derive_stage_status`].
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasStageStatusInput {
            /// Requirement state string.
            #[prop(default)]
            pub session_state: String,
            /// Optional execution state override.
            #[prop(skip_none)]
            pub execution_state: Option<String>,
            /// Whether the session is actively busy.
            #[prop(default)]
            pub session_busy: bool,
            /// Whether a reply is streaming.
            #[prop(default)]
            pub streaming: bool,
            /// Whether a stop operation is in progress.
            #[prop(default)]
            pub stopping: bool,
            /// Whether stopping the run is currently allowed.
            #[prop(default)]
            pub can_stop: bool,
            /// Active running/waiting task count.
            #[prop(default)]
            pub active_task_count: usize,
            /// Live streaming or stage text excerpt.
            #[prop(skip_none)]
            pub live_excerpt: Option<String>,
            /// Session or delivery error message.
            #[prop(skip_none)]
            pub error_message: Option<String>,
            /// Whether a choice question is awaiting user input.
            #[prop(default)]
            pub has_question: bool,
            /// Prompt text of the pending choice question.
            #[prop(skip_none)]
            pub question_prompt: Option<String>,
            /// Discussion round status (`awaitingAnswer`, `awaitingConfirmation`, `confirmed`).
            #[prop(skip_none)]
            pub discussion_status: Option<String>,
            /// Discussion summary or question text.
            #[prop(skip_none)]
            pub discussion_summary: Option<String>,
            /// Whether a plan awaits confirmation.
            #[prop(default)]
            pub has_pending_plan: bool,
            /// Whether a candidate commit is ready.
            #[prop(default)]
            pub has_candidate: bool,
            /// Optional candidate summary text.
            #[prop(skip_none)]
            pub candidate_summary: Option<String>,
            /// Latest assistant reply message ID.
            #[prop(skip_none)]
            pub last_reply_id: Option<i64>,
            /// Latest assistant reply text excerpt.
            #[prop(skip_none)]
            pub last_reply_excerpt: Option<String>,
            /// Assistant reply ID previously dismissed by the user.
            #[prop(skip_none)]
            pub dismissed_reply_id: Option<i64>,
            /// Whether the current error banner was dismissed by the user.
            #[prop(default)]
            pub dismissed_error: bool,
            /// Total virtual module count for an active multi-file canvas build.
            #[prop(skip_none)]
            pub canvas_build_total: Option<usize>,
            /// Completed virtual module count for an active multi-file canvas build.
            #[prop(skip_none)]
            pub canvas_build_done: Option<usize>,
            /// Active module path or self-check label for an active multi-file canvas build.
            #[prop(skip_none)]
            pub canvas_build_active_label: Option<String>,
        }

        impl From<CanvasStageStatusInput> for canvas_engine::CanvasStageStatusInput {
            fn from(input: CanvasStageStatusInput) -> Self {
                let mut out = Self::default();
                out.session_state = input.session_state;
                out.execution_state = input.execution_state;
                out.session_busy = input.session_busy;
                out.streaming = input.streaming;
                out.stopping = input.stopping;
                out.can_stop = input.can_stop;
                out.active_task_count = input.active_task_count;
                out.live_excerpt = input.live_excerpt;
                out.error_message = input.error_message;
                out.has_question = input.has_question;
                out.question_prompt = input.question_prompt;
                out.discussion_status = input.discussion_status;
                out.discussion_summary = input.discussion_summary;
                out.has_pending_plan = input.has_pending_plan;
                out.has_candidate = input.has_candidate;
                out.candidate_summary = input.candidate_summary;
                out.last_reply_id = input.last_reply_id;
                out.last_reply_excerpt = input.last_reply_excerpt;
                out.dismissed_reply_id = input.dismissed_reply_id;
                out.dismissed_error = input.dismissed_error;
                out.canvas_build_total = input.canvas_build_total;
                out.canvas_build_done = input.canvas_build_done;
                out.canvas_build_active_label = input.canvas_build_active_label;
                out
            }
        }

        /// Derived top status-bar view model for canvas main-stage view.
        #[derive(Debug, Clone, Default, PartialEq, Eq, JsObject)]
        #[non_exhaustive]
        pub struct CanvasStageStatusModel {
            /// Status strip category.
            pub kind: CanvasStageStatusKind,
            /// Visual tone token.
            pub tone: CanvasStageStatusTone,
            /// Short primary status label.
            pub label: String,
            /// Optional truncated single-line excerpt.
            #[prop(skip_none)]
            pub excerpt: Option<String>,
            /// Whether a stop button should be rendered.
            pub can_stop: bool,
            /// Whether the status strip can be dismissed.
            pub dismissible: bool,
            /// Optional action button label.
            #[prop(skip_none)]
            pub action_label: Option<String>,
        }

        impl From<canvas_engine::CanvasStageStatusModel> for CanvasStageStatusModel {
            fn from(out: canvas_engine::CanvasStageStatusModel) -> Self {
                Self {
                    kind: out.kind.into(),
                    tone: out.tone.into(),
                    label: out.label,
                    excerpt: out.excerpt,
                    can_stop: out.can_stop,
                    dismissible: out.dismissible,
                    action_label: out.action_label,
                }
            }
        }

        /// Stateful canvas main-stage view controller, auto-present engine, and
        /// `window.avaloon` bridge guardrail dispatcher backed by `avaloon_canvas`.
        #[class]
        pub struct CanvasStageEngine {
            inner: canvas_engine::CanvasStageEngine,
        }

        #[class]
        impl CanvasStageEngine {
            /// Creates a new canvas stage engine instance.
            pub fn new() -> Self {
                Self {
                    inner: canvas_engine::CanvasStageEngine::new(),
                }
            }

            /// Returns the active session's primary view (`"chat"` or `"canvas"`).
            #[getter]
            pub fn main_view(&self) -> CanvasMainView {
                self.inner.main_view().into()
            }

            /// Returns the active session's selected stage canvas ID, or `null`.
            #[getter]
            pub fn stage_canvas_id(&self) -> Option<String> {
                self.inner.stage_canvas_id().map(str::to_owned)
            }

            /// Activates a repository session and restores its remembered view state.
            pub fn activate_session(
                &mut self,
                root: String,
                requirement: String,
                active_canvas_ids: Option<Vec<String>>,
            ) -> CanvasStageViewState {
                CanvasStageViewState::from(self.inner.activate_session(
                    &root,
                    &requirement,
                    active_canvas_ids.as_deref(),
                ))
            }

            /// Reconciles the active session against the latest non-archived active canvas IDs.
            pub fn sync_canvases(&mut self, active_canvas_ids: Vec<String>) -> CanvasStageViewState {
                CanvasStageViewState::from(self.inner.sync_canvases(&active_canvas_ids))
            }

            /// Enters the main canvas stage for `canvas_id` or the remembered/first active canvas.
            pub fn enter_stage(&mut self, canvas_id: Option<String>) -> CanvasStageViewState {
                CanvasStageViewState::from(self.inner.enter_stage(canvas_id.as_deref()))
            }

            /// Exits the main canvas stage back to chat (defaults `manual` to `true`).
            pub fn exit_stage(&mut self, manual: Option<bool>) -> CanvasStageViewState {
                CanvasStageViewState::from(self.inner.exit_stage(manual.unwrap_or(true)))
            }

            /// Toggles between chat and canvas main views.
            pub fn toggle_stage(&mut self, canvas_id: Option<String>) -> CanvasStageViewState {
                CanvasStageViewState::from(self.inner.toggle_stage(canvas_id.as_deref()))
            }

            /// Sets the active session's selected stage canvas ID without switching views.
            pub fn set_stage_canvas(&mut self, canvas_id: String) -> CanvasStageViewState {
                CanvasStageViewState::from(self.inner.set_stage_canvas(&canvas_id))
            }

            /// Enforces the single-WebView invariant when opening the right-side canvas inspector.
            pub fn on_open_canvas_inspector(
                &mut self,
                canvas_id: Option<String>,
            ) -> CanvasStageViewState {
                CanvasStageViewState::from(
                    self.inner.on_open_canvas_inspector(canvas_id.as_deref()),
                )
            }

            /// Exits canvas stage when wide diff opens so WebView2 does not occlude the diff view.
            pub fn on_open_wide_diff(&mut self) -> CanvasStageViewState {
                CanvasStageViewState::from(self.inner.on_open_wide_diff())
            }

            /// Returns whether the user explicitly dismissed canvas stage back to chat in this session.
            pub fn is_canvas_stage_dismissed(&self) -> bool {
                self.inner.is_canvas_stage_dismissed()
            }

            /// Evaluates smart canvas auto-present rules on a session snapshot update.
            pub fn evaluate_auto_present(
                &mut self,
                input: CanvasAutoPresentInput,
            ) -> CanvasAutoPresentDecision {
                let core: canvas_engine::CanvasAutoPresentInput = input.into();
                CanvasAutoPresentDecision::from(self.inner.evaluate_auto_present(&core))
            }

            /// Evaluates a raw WebView `postMessage` payload against all `window.avaloon` guardrails.
            pub fn evaluate_bridge_message(
                &mut self,
                input: BridgeMessageEvalInput,
            ) -> BridgeDispatchPlan {
                let core: canvas_engine::BridgeMessageEvalInput = input.into();
                BridgeDispatchPlan::from(self.inner.evaluate_bridge_message(&core))
            }

            /// Derives the pure [`CanvasStageStatusModel`] for the canvas stage top status bar.
            pub fn derive_stage_status(
                &self,
                input: CanvasStageStatusInput,
            ) -> CanvasStageStatusModel {
                let core: canvas_engine::CanvasStageStatusInput = input.into();
                CanvasStageStatusModel::from(self.inner.derive_stage_status(&core))
            }
        }
    };
}
