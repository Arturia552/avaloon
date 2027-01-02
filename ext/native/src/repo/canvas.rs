//! Session canvas storage, version compression, Mermaid SVG render cache, inline AI edit, and `/canvas/*` routes.

pub(crate) mod inline_edit;
pub(crate) mod render;
pub(crate) mod routes;
pub(crate) mod store;
pub(crate) mod types;

#[allow(unused_imports)]
pub(crate) use inline_edit::{
    CanvasInlineEditResult, INLINE_EDIT_CANCEL_ROUTE, INLINE_EDIT_ROUTE, handle_inline_edit,
    handle_inline_edit_cancel, inline_edit_async,
};
#[allow(unused_imports)]
pub(crate) use render::{
    CanvasActionStepResult, CanvasBridgeEvent, CanvasInteractiveReplay, CanvasRenderAction,
    CanvasRenderActionKind, CanvasRenderDiagnostics, CanvasRenderOutcome, CanvasRenderSnapshot,
    CanvasRenderSource, CanvasRenderViewport, CanvasZeroTokenVerifyResult, MAX_ACTION_VALUE_CHARS,
    MAX_ACTION_WAIT_MS, MAX_RENDER_ACTIONS, MAX_TOTAL_ACTION_WAIT_MS, PreparedCanvasRender,
    prepare_canvas_render_from_loaded, prune_snapshot_cache, render_canvas_uncached,
    validate_render_actions, verify_canvas_bundle_zero_token,
};
#[allow(unused_imports)]
pub(crate) use routes::{
    ACTION_ROUTE, CACHE_SVG_ROUTE, EXPORT_REPO_ROUTE, GET_ROUTE, LIST_ROUTE, PATCH_ROUTE,
    SAVE_ROUTE, STATE_ROUTE, handle_route, is_route,
};
#[allow(unused_imports)]
pub(crate) use store::{
    CanvasReadTarget, DEFAULT_DIFF_READ_CHARS, DEFAULT_READ_PAGE_CHARS, LoadedCanvasReadParts,
    MAX_READ_PAGE_CHARS, MAX_SEARCH_QUERY_CHARS, apply_canvas_action, bind_canvases_source_message,
    build_canvas_diff, build_canvas_lines, build_canvas_outline, build_canvas_page,
    build_canvas_search, cache_rendered_svg, export_canvas_detail_to_repo,
    export_canvas_detail_to_repo_with_options, export_session_canvases, get_canvas,
    get_canvas_by_id_or_slug, get_canvas_ui_state, import_session_canvases,
    list_active_index_for_prompt, list_canvases, list_canvases_for_root, load_canvas_read_target,
    normalize_export_dir_relative_path, normalize_export_relative_path, patch_canvas,
    set_canvas_ui_state, upsert_canvas,
};
#[allow(unused_imports)]
pub(crate) use types::{
    CanvasAction, CanvasActionResult, CanvasAuthorKind, CanvasDetail, CanvasDiagnostic,
    CanvasDiffHunk, CanvasDiffRead, CanvasExportRepoResult, CanvasFileDetail, CanvasFileDiffStatus,
    CanvasFileSummary, CanvasKind, CanvasMultiFileDiffEntry, CanvasMultiFileDiffSummary,
    CanvasOutlineEntry, CanvasOutlineRead, CanvasPatchEdit, CanvasPatchResult, CanvasReadHeader,
    CanvasReadOptions, CanvasReadPage, CanvasReadView, CanvasSearchMatch, CanvasSearchRead,
    CanvasStateResult, CanvasSummary, CanvasTheme, CanvasValidationResult, CanvasVersionMeta,
    CanvasVirtualFile, ExportedCanvas, ExportedCanvasFile, ExportedCanvasVersion, PatchCanvasInput,
    UpsertCanvasInput,
};
