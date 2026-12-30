//! Shared high-performance canvas engine: SVG/HTML/CDN Mermaid sanitization & sandboxing,
//! OXC-powered React 19 & Vue 3 SFC compilation, declarative chart validation/downsampling,
//! UTF-16 search indexing, and content compression.

pub mod app_sandbox;
pub mod chart;
pub mod patch;
pub mod sandbox;
pub mod svg;
pub mod types;

pub use app_sandbox::{
    validate_react_canvas, validate_vue_canvas, wrap_react_sandbox, wrap_vue_sandbox,
};
pub use chart::{prepare_chart_spec, validate_chart_canvas};
pub use patch::{
    AppliedCanvasPatch, CANVAS_DEFAULT_READ_CHARS, CANVAS_MAX_PATCH_EDITS, CANVAS_MAX_READ_CHARS,
    CanvasDiffHunk, CanvasLineSlice, CanvasPatchEdit, ComposedInlineDiffReview,
    DEFAULT_INLINE_DIFF_MAX_PREVIEW_LINES, INLINE_DIFF_DECORATION_ADDED,
    INLINE_DIFF_DECORATION_DELETED_MARKER, INLINE_DIFF_PLACEMENT_ABOVE, InlineDiffBlockLayout,
    InlineDiffDecision, InlineDiffDecorationRange, apply_canvas_patch_edits,
    compose_inline_diff_review, compute_line_diff_hunks, count_canvas_lines, slice_canvas_lines,
};
pub use sandbox::{wrap_html_sandbox, wrap_mermaid_sandbox};
pub use svg::sanitize_svg;
pub use types::{
    CANVAS_APP_SANDBOX_CSP, CANVAS_CONTENT_ENCODING_DEFLATE_BASE64, CANVAS_CONTENT_ENCODING_PLAIN,
    CANVAS_MAX_ACTIVE_PER_SESSION, CANVAS_MAX_CONTENT_BYTES, CANVAS_MAX_VERSIONS_PER_CANVAS,
    CANVAS_MAX_WRITES_PER_TURN, CANVAS_POST_MESSAGE_MAX_BYTES, CANVAS_SANDBOX_CSP,
    CANVAS_SANDBOX_HOST, CANVAS_SANDBOX_ORIGIN, CHART_DOWNSAMPLE_THRESHOLD, CanvasAuthorKind,
    CanvasKind, CanvasTheme, ChartType, NormalizedChartSpec, NormalizedSankeyLink,
    PreparedChartSpec, SanitizedSvg, Utf16Range, WrappedAppSandbox, WrappedHtmlSandbox,
    WrappedMermaidSandbox, canvas_render_cache_key, compress_canvas_content,
    decompress_canvas_content, find_utf16_matches, sha256_hex,
};

/// Defines the NSH `CanvasEngine` module and supporting `JsObject`/`PropEnum` bridge types
/// inside a native extension crate (`avaloon-native` and `avaloon-mobile-native`).
#[macro_export]
macro_rules! define_nsh_canvas_engine {
    ($registry:path) => {
        use ::nsh_core::prelude::{JsObject, PropEnum, module};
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
            pub fn wrap_html_sandbox(raw: String, theme: CanvasTheme) -> WrappedHtmlSandbox {
                WrappedHtmlSandbox::from(canvas_engine::wrap_html_sandbox(&raw, theme.into()))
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
        }
    };
}
