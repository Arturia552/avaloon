//! Session canvas storage, version compression, Mermaid SVG render cache, and `/canvas/*` routes.

pub(crate) mod routes;
pub(crate) mod store;
pub(crate) mod types;

#[allow(unused_imports)]
pub(crate) use routes::{
    ACTION_ROUTE, CACHE_SVG_ROUTE, GET_ROUTE, LIST_ROUTE, SAVE_ROUTE, handle_route, is_route,
};
#[allow(unused_imports)]
pub(crate) use store::{
    DEFAULT_READ_PAGE_CHARS, MAX_READ_PAGE_CHARS, apply_canvas_action, cache_rendered_svg,
    export_session_canvases, get_canvas, get_canvas_by_id_or_slug, import_session_canvases,
    list_active_index_for_prompt, list_canvases, list_canvases_for_root, read_canvas_page,
    upsert_canvas,
};
#[allow(unused_imports)]
pub(crate) use types::{
    CanvasAction, CanvasActionResult, CanvasAuthorKind, CanvasDetail, CanvasKind, CanvasReadPage,
    CanvasSummary, CanvasTheme, CanvasVersionMeta, ExportedCanvas, ExportedCanvasVersion,
    UpsertCanvasInput,
};
