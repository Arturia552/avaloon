//! Session canvas storage, version compression, Mermaid SVG render cache, inline AI edit, and `/canvas/*` routes.

pub(crate) mod inline_edit;
pub(crate) mod routes;
pub(crate) mod store;
pub(crate) mod types;

#[allow(unused_imports)]
pub(crate) use inline_edit::{
    CanvasInlineEditResult, INLINE_EDIT_CANCEL_ROUTE, INLINE_EDIT_ROUTE, handle_inline_edit,
    handle_inline_edit_cancel, inline_edit_async,
};
#[allow(unused_imports)]
pub(crate) use routes::{
    ACTION_ROUTE, CACHE_SVG_ROUTE, EXPORT_REPO_ROUTE, GET_ROUTE, LIST_ROUTE, PATCH_ROUTE,
    SAVE_ROUTE, STATE_ROUTE, handle_route, is_route,
};
#[allow(unused_imports)]
pub(crate) use store::{
    DEFAULT_READ_PAGE_CHARS, MAX_READ_PAGE_CHARS, apply_canvas_action,
    bind_canvases_source_message, cache_rendered_svg, export_canvas_detail_to_repo,
    export_session_canvases, get_canvas, get_canvas_by_id_or_slug, get_canvas_ui_state,
    import_session_canvases, list_active_index_for_prompt, list_canvases, list_canvases_for_root,
    normalize_export_relative_path, patch_canvas, read_canvas_lines, read_canvas_page,
    set_canvas_ui_state, upsert_canvas,
};
#[allow(unused_imports)]
pub(crate) use types::{
    CanvasAction, CanvasActionResult, CanvasAuthorKind, CanvasDetail, CanvasDiffHunk,
    CanvasExportRepoResult, CanvasKind, CanvasPatchEdit, CanvasPatchResult, CanvasReadPage,
    CanvasStateResult, CanvasSummary, CanvasTheme, CanvasVersionMeta, ExportedCanvas,
    ExportedCanvasVersion, PatchCanvasInput, UpsertCanvasInput,
};
