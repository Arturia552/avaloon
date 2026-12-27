//! Shared high-performance canvas engine: SVG/HTML/CDN Mermaid sanitization & sandboxing,
//! OXC-powered React 19 & Vue 3 SFC compilation, declarative chart validation/downsampling,
//! UTF-16 search indexing, and content compression.

pub mod app_sandbox;
pub mod chart;
pub mod sandbox;
pub mod svg;
pub mod types;

pub use app_sandbox::{
    validate_react_canvas, validate_vue_canvas, wrap_react_sandbox, wrap_vue_sandbox,
};
pub use chart::prepare_chart_spec;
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
/// inside a native extension crate (`workbench-native` and `workbench-mobile-native`).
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

        /// Native canvas sanitization, OXC compilation, sandboxing, chart normalization, and UTF-16 search module.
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
        }
    };
}
