//! HTTP/bridge route handlers for `/canvas/*`.

use super::{
    inline_edit::{
        INLINE_EDIT_CANCEL_ROUTE, INLINE_EDIT_ROUTE, handle_inline_edit,
        handle_inline_edit_cancel,
    },
    store::{
        apply_canvas_action, cache_rendered_svg, export_canvas_detail_to_repo_with_options,
        get_canvas, get_canvas_ui_state, list_canvases, normalize_export_dir_relative_path,
        normalize_export_relative_path, patch_canvas, set_canvas_ui_state, upsert_canvas,
    },
    types::{
        CanvasAction, CanvasAuthorKind, CanvasKind, CanvasPatchEdit, CanvasTheme,
        CanvasVirtualFile, PatchCanvasInput, UpsertCanvasInput,
    },
};
use crate::state::{State, field};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{str::FromStr, sync::Arc};

pub(crate) const LIST_ROUTE: &str = "/canvas/list";
pub(crate) const GET_ROUTE: &str = "/canvas/get";
pub(crate) const SAVE_ROUTE: &str = "/canvas/save";
pub(crate) const PATCH_ROUTE: &str = "/canvas/patch";
pub(crate) const STATE_ROUTE: &str = "/canvas/state";
pub(crate) const ACTION_ROUTE: &str = "/canvas/action";
pub(crate) const CACHE_SVG_ROUTE: &str = "/canvas/cache-svg";
pub(crate) const EXPORT_REPO_ROUTE: &str = "/canvas/export-repo";

pub(crate) fn is_route(path: &str) -> bool {
    matches!(
        path,
        LIST_ROUTE
            | GET_ROUTE
            | SAVE_ROUTE
            | PATCH_ROUTE
            | STATE_ROUTE
            | ACTION_ROUTE
            | CACHE_SVG_ROUTE
            | EXPORT_REPO_ROUTE
            | INLINE_EDIT_ROUTE
            | INLINE_EDIT_CANCEL_ROUTE
    )
}

fn required_nonempty<'a>(body: &'a Value, key: &str) -> Result<&'a str> {
    let val = field(body, key)?;
    let trimmed = val.trim();
    ensure!(!trimmed.is_empty(), "缺少字段 {key}");
    Ok(trimmed)
}

fn optional_str(body: &Value, key: &str) -> Result<Option<String>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => bail!("字段 {key} 必须为字符串"),
    }
}

fn optional_bool(body: &Value, key: &str) -> Result<Option<bool>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_bool()
                .with_context(|| format!("字段 {key} 必须为布尔值"))?,
        )),
    }
}

fn optional_i64(body: &Value, key: &str) -> Result<Option<i64>> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_i64()
                .with_context(|| format!("字段 {key} 必须为整数"))?,
        )),
    }
}

fn optional_theme(body: &Value) -> Result<Option<CanvasTheme>> {
    match optional_str(body, "theme")? {
        None => Ok(None),
        Some(raw) if raw.trim().is_empty() => Ok(None),
        Some(raw) => Ok(Some(CanvasTheme::from_str(&raw)?)),
    }
}

pub(crate) fn handle_route(st: &Arc<State>, route: &str, body: &Value) -> Result<Value> {
    ensure!(body.is_object(), "请求格式无效");
    let root = required_nonempty(body, "root")?;
    let requirement = required_nonempty(body, "requirement")?;

    match route {
        LIST_ROUTE => {
            let include_archived = optional_bool(body, "includeArchived")?.unwrap_or(false);
            let canvases =
                st.read_snapshot(|db| list_canvases(db, root, requirement, include_archived))?;
            Ok(json!({ "canvases": canvases }))
        }
        GET_ROUTE => {
            let canvas_id = required_nonempty(body, "canvasId")?;
            let version = optional_i64(body, "version")?;
            let theme = optional_theme(body)?;
            let detail = st
                .read_snapshot(|db| get_canvas(db, root, requirement, canvas_id, version, theme))?
                .context("画布或指定版本不存在")?;
            Ok(serde_json::to_value(detail)?)
        }
        SAVE_ROUTE => {
            let slug = required_nonempty(body, "slug")?.to_owned();
            let title = optional_str(body, "title")?.filter(|s| !s.trim().is_empty());
            let kind = optional_str(body, "kind")?
                .filter(|s| !s.trim().is_empty())
                .map(|raw| CanvasKind::from_str(&raw))
                .transpose()?;
            let entry_file = optional_str(body, "entryFile")?.filter(|s| !s.trim().is_empty());
            let content = optional_str(body, "content")?;
            let files: Option<Vec<CanvasVirtualFile>> = match body.get("files") {
                None | Some(Value::Null) => None,
                Some(raw) => Some(
                    serde_json::from_value(raw.clone()).context("字段 files 格式无效")?,
                ),
            };
            let file_path = optional_str(body, "filePath")?.filter(|s| !s.trim().is_empty());
            let expected_file_version = optional_i64(body, "expectedFileVersion")?;
            let delete_file = optional_bool(body, "deleteFile")?.unwrap_or(false);
            let is_stub = optional_bool(body, "isStub")?.unwrap_or(false);
            let input = UpsertCanvasInput {
                slug,
                title,
                kind,
                language: optional_str(body, "language")?,
                entry_file,
                content,
                files,
                file_path,
                expected_file_version,
                delete_file,
                is_stub,
                change_note: optional_str(body, "changeNote")?,
                expected_version: optional_i64(body, "expectedVersion")?,
                author_kind: CanvasAuthorKind::User,
                author_key: "user".to_owned(),
                author_attempt: None,
                source_message_id: optional_i64(body, "sourceMessageId")?,
            };
            let saved = st.write(root, |db| upsert_canvas(db, root, requirement, &input))?;
            Ok(serde_json::to_value(saved)?)
        }
        PATCH_ROUTE => {
            let id_or_slug = optional_str(body, "canvasId")?
                .filter(|s| !s.trim().is_empty())
                .or(optional_str(body, "slug")?.filter(|s| !s.trim().is_empty()))
                .context("缺少字段 canvasId 或 slug")?;
            let file_path = optional_str(body, "filePath")?.filter(|s| !s.trim().is_empty());
            let expected_version = optional_i64(body, "expectedVersion")?;
            let expected_file_version = optional_i64(body, "expectedFileVersion")?;
            if file_path.is_none() {
                ensure!(expected_version.is_some(), "缺少字段 expectedVersion");
            }
            let edits_value = body.get("edits").context("缺少字段 edits")?.clone();
            let edits: Vec<CanvasPatchEdit> =
                serde_json::from_value(edits_value).context("字段 edits 格式无效")?;
            let input = PatchCanvasInput {
                id_or_slug,
                expected_version,
                file_path,
                expected_file_version,
                edits,
                title: optional_str(body, "title")?,
                language: optional_str(body, "language")?,
                change_note: optional_str(body, "changeNote")?,
                author_kind: CanvasAuthorKind::User,
                author_key: "user".to_owned(),
                author_attempt: None,
                source_message_id: optional_i64(body, "sourceMessageId")?,
            };
            let patched = st.write(root, |db| patch_canvas(db, root, requirement, &input))?;
            Ok(serde_json::to_value(patched)?)
        }
        STATE_ROUTE => {
            let canvas_id = required_nonempty(body, "canvasId")?;
            let replace = optional_bool(body, "replace")?.unwrap_or(false);
            let result = match body.get("state") {
                None => st
                    .read_snapshot(|db| get_canvas_ui_state(db, root, requirement, canvas_id))?,
                Some(patch) => st.write_silent(|db| {
                    set_canvas_ui_state(db, root, requirement, canvas_id, patch, replace)
                })?,
            };
            Ok(serde_json::to_value(result)?)
        }
        ACTION_ROUTE => {
            let canvas_id = required_nonempty(body, "canvasId")?;
            let action = CanvasAction::from_str(required_nonempty(body, "action")?)?;
            let version = optional_i64(body, "version")?;
            let result = st.write(root, |db| {
                apply_canvas_action(db, root, requirement, canvas_id, action, version)
            })?;
            Ok(serde_json::to_value(result)?)
        }
        CACHE_SVG_ROUTE => {
            let canvas_id = required_nonempty(body, "canvasId")?;
            let version = optional_i64(body, "version")?.context("缺少字段 version")?;
            let theme = optional_theme(body)?.context("缺少字段 theme")?;
            let svg = required_nonempty(body, "svg")?;
            let sanitized = st.write_silent(|db| {
                cache_rendered_svg(db, root, requirement, canvas_id, version, theme, svg)
            })?;
            Ok(json!({ "ok": true, "svg": sanitized }))
        }
        EXPORT_REPO_ROUTE => {
            let canvas_id = required_nonempty(body, "canvasId")?;
            let version = optional_i64(body, "version")?;
            if let Some(ver) = version {
                ensure!(ver >= 1, "版本号无效");
            }
            let file_path = optional_str(body, "filePath")?.filter(|s| !s.trim().is_empty());
            let export_all = optional_bool(body, "exportAll")?.unwrap_or(false);
            ensure!(
                !(export_all && file_path.is_some()),
                "exportAll 与 filePath 不能同时指定"
            );
            let relative_path = field(body, "relativePath")?;
            let overwrite = optional_bool(body, "overwrite")?.unwrap_or(false);
            let normalized_path = if export_all {
                normalize_export_dir_relative_path(relative_path)?
            } else {
                normalize_export_relative_path(relative_path)?
            };
            let detail = st
                .read_snapshot(|db| get_canvas(db, root, requirement, canvas_id, version, None))?
                .context("画布或指定版本不存在")?;
            let exported = export_canvas_detail_to_repo_with_options(
                root,
                &detail,
                &normalized_path,
                file_path.as_deref(),
                export_all,
                overwrite,
            )?;
            Ok(serde_json::to_value(exported)?)
        }
        INLINE_EDIT_ROUTE => handle_inline_edit(st, body),
        INLINE_EDIT_CANCEL_ROUTE => handle_inline_edit_cancel(st, body),
        _ => bail!("未知的画布路由: {route}"),
    }
}
