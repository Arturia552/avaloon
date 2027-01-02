//! SQLite CRUD, version retention/compression, SVG sanitization, render caching, and handoff sync.

use super::types::{
    CanvasAction, CanvasActionResult, CanvasAuthorKind, CanvasDetail, CanvasDiffHunk,
    CanvasDiffRead, CanvasExportRepoResult, CanvasFileDetail, CanvasFileSummary, CanvasKind,
    CanvasOutlineEntry, CanvasOutlineRead, CanvasPatchResult, CanvasReadHeader, CanvasReadOptions,
    CanvasReadPage, CanvasReadView, CanvasSearchMatch, CanvasSearchRead, CanvasStateResult,
    CanvasSummary, CanvasTheme, CanvasVersionMeta, CanvasVirtualFile, ExportedCanvas,
    ExportedCanvasFile, ExportedCanvasVersion, PatchCanvasInput, UpsertCanvasInput,
};
use crate::{
    files,
    state::{id as new_uuid, now},
};
use anyhow::{Context, Result, bail, ensure};
use avaloon_canvas::{
    CANVAS_CONTENT_ENCODING_PLAIN, CANVAS_DEFAULT_READ_CHARS, CANVAS_MAX_ACTIVE_PER_SESSION,
    CANVAS_MAX_BUNDLE_BYTES, CANVAS_MAX_CONTENT_BYTES, CANVAS_MAX_FILES_PER_CANVAS,
    CANVAS_MAX_READ_CHARS, CANVAS_MAX_VERSIONS_PER_CANVAS, CANVAS_UI_STATE_MAX_BYTES,
    apply_canvas_patch_edits, canvas_render_cache_key, compare_canvas_file_paths,
    compress_canvas_content, compute_line_diff_hunks, compute_multifile_diff_summary,
    count_canvas_lines, decompress_canvas_content, infer_canvas_file_language,
    merge_canvas_ui_state, normalize_canvas_virtual_path, sanitize_svg, sha256_hex,
    slice_canvas_lines, validate_canvas_bundle, validate_canvas_single_file,
    validate_canvas_ui_state, validate_chart_canvas, validate_react_canvas, validate_vue_canvas,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::LazyLock,
};

const MAX_SLUG_CHARS: usize = 128;
const MAX_TITLE_CHARS: usize = 200;
const MAX_LANGUAGE_CHARS: usize = 64;
const MAX_CHANGE_NOTE_CHARS: usize = 500;
pub(crate) const DEFAULT_READ_PAGE_CHARS: usize = CANVAS_DEFAULT_READ_CHARS;
pub(crate) const MAX_READ_PAGE_CHARS: usize = CANVAS_MAX_READ_CHARS;
pub(crate) const MAX_SEARCH_QUERY_CHARS: usize = 200;
const MAX_OUTLINE_ENTRIES: usize = 80;
const MAX_OUTLINE_LABEL_CHARS: usize = 120;
const MAX_SEARCH_MATCHES: usize = 50;
const MAX_SEARCH_LINE_CHARS: usize = 200;
const MAX_DIFF_HUNKS: usize = 32;
pub(crate) const DEFAULT_DIFF_READ_CHARS: usize = 8_000;

const SUMMARY_COLUMNS: &str = "c.id, c.requirement, c.slug, c.title, c.kind, c.language, c.entry_file, \
    (SELECT count(*) FROM session_canvas_version_files f WHERE f.canvas_id = c.id AND f.version = c.current_version) AS file_count, \
    c.current_version, c.pinned, c.archived, c.created_by_kind, c.created_by_key, c.source_message_id, c.created_at, c.updated_at";

fn ensure_session_in_root(db: &Connection, root: &str, requirement: &str) -> Result<()> {
    let exists = db
        .prepare_cached("SELECT 1 FROM sessions WHERE id = ?1 AND root = ?2 LIMIT 1")?
        .exists(params![requirement, root])?;
    ensure!(exists, "会话不存在或不属于当前仓库");
    Ok(())
}

fn normalize_slug(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "画布 slug 不能为空");
    ensure!(
        trimmed.chars().count() <= MAX_SLUG_CHARS,
        "画布 slug 超过 {MAX_SLUG_CHARS} 字符上限"
    );
    ensure!(
        !trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace()),
        "画布 slug 不能包含空白或控制字符"
    );
    Ok(trimmed.to_owned())
}

fn normalize_title(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "画布标题不能为空");
    ensure!(
        trimmed.chars().count() <= MAX_TITLE_CHARS,
        "画布标题超过 {MAX_TITLE_CHARS} 字符上限"
    );
    Ok(trimmed.to_owned())
}

fn normalize_optional_field(
    raw: Option<&str>,
    max_chars: usize,
    label: &str,
) -> Result<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    ensure!(
        trimmed.chars().count() <= max_chars,
        "{label}超过 {max_chars} 字符上限"
    );
    Ok(Some(trimmed.to_owned()))
}

fn validate_source_message(
    db: &Connection,
    requirement: &str,
    message_id: Option<i64>,
) -> Result<Option<i64>> {
    let Some(mid) = message_id.filter(|&id| id > 0) else {
        return Ok(None);
    };
    let valid = db
        .prepare_cached("SELECT 1 FROM messages WHERE id = ?1 AND requirement = ?2 LIMIT 1")?
        .exists(params![mid, requirement])?;
    Ok(valid.then_some(mid))
}

fn summary_from_row(row: &Row<'_>) -> rusqlite::Result<CanvasSummary> {
    let kind_raw: String = row.get(4)?;
    let kind = CanvasKind::from_str(&kind_raw).unwrap_or(CanvasKind::Markdown);
    let entry_file: Option<String> = row.get(6)?;
    let file_count_raw: i64 = row.get(7)?;
    let file_count = (file_count_raw > 0).then(|| usize::try_from(file_count_raw).unwrap_or(0));
    let author_raw: String = row.get(11)?;
    let created_by_kind = CanvasAuthorKind::from_str(&author_raw).unwrap_or(CanvasAuthorKind::User);
    Ok(CanvasSummary {
        id: row.get(0)?,
        requirement: row.get(1)?,
        slug: row.get(2)?,
        title: row.get(3)?,
        kind,
        language: row.get(5)?,
        entry_file,
        file_count,
        current_version: row.get(8)?,
        pinned: row.get::<_, i64>(9)? != 0,
        archived: row.get::<_, i64>(10)? != 0,
        created_by_kind,
        created_by_key: row.get(12)?,
        source_message_id: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
    })
}

fn file_summary_from_row(row: &Row<'_>) -> rusqlite::Result<CanvasFileSummary> {
    let path: String = row.get(0)?;
    let content_sha256: String = row.get(1)?;
    let bytes_raw: i64 = row.get(2)?;
    let file_version: i64 = row.get(3)?;
    let is_stub = row.get::<_, i64>(4)? != 0;
    let author_raw: String = row.get(5)?;
    let author_kind = CanvasAuthorKind::from_str(&author_raw).unwrap_or(CanvasAuthorKind::User);
    let author_key: String = row.get(6)?;
    let updated_at: i64 = row.get(7)?;
    let language = infer_canvas_file_language(&path).to_owned();
    Ok(CanvasFileSummary {
        path,
        language,
        bytes: usize::try_from(bytes_raw).unwrap_or(0),
        content_sha256,
        file_version,
        is_stub,
        author_kind,
        author_key,
        updated_at,
    })
}

fn version_meta_from_row(row: &Row<'_>) -> rusqlite::Result<CanvasVersionMeta> {
    let author_raw: String = row.get(3)?;
    let author_kind = CanvasAuthorKind::from_str(&author_raw).unwrap_or(CanvasAuthorKind::User);
    Ok(CanvasVersionMeta {
        version: row.get(0)?,
        content_sha256: row.get(1)?,
        change_note: row.get(2)?,
        author_kind,
        author_key: row.get(4)?,
        author_attempt: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn load_summary_by_id(
    db: &Connection,
    root: &str,
    requirement: &str,
    canvas_id: &str,
) -> Result<Option<CanvasSummary>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM session_canvases c WHERE c.id = ?1 AND c.root = ?2 AND c.requirement = ?3"
    ))?;
    Ok(stmt
        .query_row(params![canvas_id, root, requirement], summary_from_row)
        .optional()?)
}

fn load_summary_by_slug(
    db: &Connection,
    root: &str,
    requirement: &str,
    slug: &str,
) -> Result<Option<CanvasSummary>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM session_canvases c WHERE c.requirement = ?1 AND c.slug = ?2 AND c.root = ?3"
    ))?;
    Ok(stmt
        .query_row(params![requirement, slug, root], summary_from_row)
        .optional()?)
}

fn load_summary_by_id_or_slug(
    db: &Connection,
    root: &str,
    requirement: &str,
    needle: &str,
) -> Result<Option<CanvasSummary>> {
    match load_summary_by_id(db, root, requirement, needle)? {
        Some(found) => Ok(Some(found)),
        None => load_summary_by_slug(db, root, requirement, needle),
    }
}

fn load_version_metas(db: &Connection, canvas_id: &str) -> Result<Vec<CanvasVersionMeta>> {
    let mut stmt = db.prepare_cached(
        "SELECT version, content_sha256, change_note, author_kind, author_key, author_attempt, created_at
         FROM session_canvas_versions
         WHERE canvas_id = ?1
         ORDER BY version DESC",
    )?;
    let rows = stmt
        .query_map([canvas_id], version_meta_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_version_content(
    db: &Connection,
    canvas_id: &str,
    version: i64,
) -> Result<Option<(String, String)>> {
    let row: Option<(String, String, String)> = db
        .prepare_cached(
            "SELECT content, content_encoding, content_sha256
             FROM session_canvas_versions
             WHERE canvas_id = ?1 AND version = ?2",
        )?
        .query_row(params![canvas_id, version], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((stored, encoding, sha)) = row else {
        return Ok(None);
    };
    let plain = decompress_canvas_content(&stored, &encoding)?;
    Ok(Some((plain, sha)))
}

pub(super) fn load_cached_svg(
    db: &Connection,
    kind: CanvasKind,
    source_content: &str,
    theme: Option<CanvasTheme>,
) -> Result<Option<String>> {
    if kind != CanvasKind::Mermaid {
        return Ok(None);
    }
    let key = canvas_render_cache_key(source_content, theme.unwrap_or(CanvasTheme::Light));
    let svg: Option<String> = db
        .prepare_cached("SELECT svg FROM session_canvas_render_cache WHERE cache_key = ?1")?
        .query_row([key], |r| r.get(0))
        .optional()?;
    Ok(svg)
}

fn parse_stored_ui_state(raw: Option<String>) -> Option<Value> {
    let text = raw?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(trimmed)
        .ok()
        .and_then(|value| validate_canvas_ui_state(&value).ok().flatten())
}

pub(super) fn load_ui_state_by_id(db: &Connection, canvas_id: &str) -> Result<Option<Value>> {
    let raw: Option<String> = db
        .prepare_cached("SELECT ui_state FROM session_canvases WHERE id = ?1")?
        .query_row([canvas_id], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(parse_stored_ui_state(raw))
}

fn load_version_file_summaries(
    db: &Connection,
    canvas_id: &str,
    version: i64,
    entry_file: Option<&str>,
) -> Result<Vec<CanvasFileSummary>> {
    let mut stmt = db.prepare_cached(
        "SELECT path, content_sha256, bytes, file_version, is_stub, author_kind, author_key, updated_at
         FROM session_canvas_version_files
         WHERE canvas_id = ?1 AND version = ?2",
    )?;
    let mut files = stmt
        .query_map(params![canvas_id, version], file_summary_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    files.sort_by(|a, b| compare_canvas_file_paths(&a.path, &b.path, entry_file));
    Ok(files)
}

fn load_version_files(
    db: &Connection,
    canvas_id: &str,
    version: i64,
    entry_file: Option<&str>,
) -> Result<Vec<CanvasFileDetail>> {
    let mut stmt = db.prepare_cached(
        "SELECT path, content_sha256, bytes, file_version, is_stub, author_kind, author_key, updated_at,
                content, content_encoding
         FROM session_canvas_version_files
         WHERE canvas_id = ?1 AND version = ?2",
    )?;
    let raw_rows = stmt
        .query_map(params![canvas_id, version], |r| {
            let summary = file_summary_from_row(r)?;
            let stored: String = r.get(8)?;
            let encoding: String = r.get(9)?;
            Ok((summary, stored, encoding))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut files = Vec::with_capacity(raw_rows.len());
    for (summary, stored, encoding) in raw_rows {
        let content = decompress_canvas_content(&stored, &encoding)?;
        files.push(CanvasFileDetail { summary, content });
    }
    files.sort_by(|a, b| compare_canvas_file_paths(&a.summary.path, &b.summary.path, entry_file));
    Ok(files)
}

pub(super) fn load_version_virtual_files(
    db: &Connection,
    canvas_id: &str,
    version: i64,
    entry_file: Option<&str>,
) -> Result<Vec<CanvasVirtualFile>> {
    let details = load_version_files(db, canvas_id, version, entry_file)?;
    Ok(details
        .into_iter()
        .map(|f| CanvasVirtualFile {
            path: f.summary.path,
            content: f.content,
            is_stub: f.summary.is_stub,
        })
        .collect())
}

fn load_single_version_file(
    db: &Connection,
    canvas_id: &str,
    version: i64,
    path: &str,
) -> Result<Option<CanvasFileDetail>> {
    let row = db
        .prepare_cached(
            "SELECT path, content_sha256, bytes, file_version, is_stub, author_kind, author_key, updated_at,
                    content, content_encoding
             FROM session_canvas_version_files
             WHERE canvas_id = ?1 AND version = ?2 AND path = ?3",
        )?
        .query_row(params![canvas_id, version, path], |r| {
            let summary = file_summary_from_row(r)?;
            let stored: String = r.get(8)?;
            let encoding: String = r.get(9)?;
            Ok((summary, stored, encoding))
        })
        .optional()?;
    let Some((summary, stored, encoding)) = row else {
        return Ok(None);
    };
    let content = decompress_canvas_content(&stored, &encoding)?;
    Ok(Some(CanvasFileDetail { summary, content }))
}

struct StoredFileMeta {
    path: String,
    content_sha256: String,
    bytes: usize,
    file_version: i64,
    is_stub: bool,
    author_kind: CanvasAuthorKind,
    author_key: String,
    author_attempt: Option<String>,
    updated_at: i64,
}

fn load_version_file_metas(
    db: &Connection,
    canvas_id: &str,
    version: i64,
) -> Result<Vec<StoredFileMeta>> {
    let mut stmt = db.prepare_cached(
        "SELECT path, content_sha256, bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
         FROM session_canvas_version_files
         WHERE canvas_id = ?1 AND version = ?2",
    )?;
    let rows = stmt
        .query_map(params![canvas_id, version], |r| {
            let author_raw: String = r.get(5)?;
            let author_kind =
                CanvasAuthorKind::from_str(&author_raw).unwrap_or(CanvasAuthorKind::User);
            let bytes_raw: i64 = r.get(2)?;
            Ok(StoredFileMeta {
                path: r.get(0)?,
                content_sha256: r.get(1)?,
                bytes: usize::try_from(bytes_raw).unwrap_or(0),
                file_version: r.get(3)?,
                is_stub: r.get::<_, i64>(4)? != 0,
                author_kind,
                author_key: r.get(6)?,
                author_attempt: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_detail(
    db: &Connection,
    summary: CanvasSummary,
    requested_version: Option<i64>,
    theme: Option<CanvasTheme>,
) -> Result<Option<CanvasDetail>> {
    let target_version = requested_version.unwrap_or(summary.current_version);
    let Some((content, _)) = load_version_content(db, &summary.id, target_version)? else {
        return Ok(None);
    };
    let version_files =
        load_version_files(db, &summary.id, target_version, summary.entry_file.as_deref())?;
    let files = (!version_files.is_empty()).then_some(version_files);
    let rendered_svg = load_cached_svg(db, summary.kind, &content, theme)?;
    let ui_state = load_ui_state_by_id(db, &summary.id)?;
    let versions = load_version_metas(db, &summary.id)?;
    Ok(Some(CanvasDetail {
        summary,
        version: target_version,
        content,
        files,
        rendered_svg,
        ui_state,
        versions,
    }))
}

fn active_canvas_count(db: &Connection, requirement: &str) -> Result<usize> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM session_canvases WHERE requirement = ?1 AND archived = 0",
        [requirement],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

fn compress_previous_version(db: &Connection, canvas_id: &str, prev_version: i64) -> Result<()> {
    let row: Option<(String, String)> = db
        .prepare_cached(
            "SELECT content, content_encoding FROM session_canvas_versions
             WHERE canvas_id = ?1 AND version = ?2",
        )?
        .query_row(params![canvas_id, prev_version], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    if let Some((raw, encoding)) = row
        && encoding == CANVAS_CONTENT_ENCODING_PLAIN
    {
        let (compressed, next_encoding) = compress_canvas_content(&raw)?;
        if next_encoding != CANVAS_CONTENT_ENCODING_PLAIN {
            db.execute(
                "UPDATE session_canvas_versions SET content = ?1, content_encoding = ?2
                 WHERE canvas_id = ?3 AND version = ?4",
                params![compressed, next_encoding, canvas_id, prev_version],
            )?;
        }
    }

    let plain_files: Vec<(String, String)> = {
        let mut stmt = db.prepare_cached(
            "SELECT path, content FROM session_canvas_version_files
             WHERE canvas_id = ?1 AND version = ?2 AND content_encoding = ?3",
        )?;
        let rows = stmt
            .query_map(
                params![canvas_id, prev_version, CANVAS_CONTENT_ENCODING_PLAIN],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    if !plain_files.is_empty() {
        let mut upd = db.prepare_cached(
            "UPDATE session_canvas_version_files
             SET content = ?1, content_encoding = ?2
             WHERE canvas_id = ?3 AND version = ?4 AND path = ?5",
        )?;
        for (path, raw) in plain_files {
            let (compressed, next_encoding) = compress_canvas_content(&raw)?;
            if next_encoding != CANVAS_CONTENT_ENCODING_PLAIN {
                upd.execute(params![
                    compressed,
                    next_encoding,
                    canvas_id,
                    prev_version,
                    path
                ])?;
            }
        }
    }
    Ok(())
}

fn prune_old_versions(db: &Connection, canvas_id: &str, current_version: i64) -> Result<()> {
    let max_versions = CANVAS_MAX_VERSIONS_PER_CANVAS as i64;
    db.execute(
        "DELETE FROM session_canvas_versions
         WHERE canvas_id = ?1
           AND version != ?2
           AND version NOT IN (
               SELECT version FROM session_canvas_versions
               WHERE canvas_id = ?1
               ORDER BY version DESC
               LIMIT ?3
           )",
        params![canvas_id, current_version, max_versions],
    )?;
    db.execute(
        "DELETE FROM session_canvas_version_files
         WHERE canvas_id = ?1
           AND version NOT IN (
               SELECT version FROM session_canvas_versions WHERE canvas_id = ?1
           )",
        [canvas_id],
    )?;
    db.execute(
        "DELETE FROM session_canvas_render_cache
         WHERE canvas_id = ?1
           AND version NOT IN (
               SELECT version FROM session_canvas_versions WHERE canvas_id = ?1
           )",
        [canvas_id],
    )?;
    super::render::prune_snapshot_cache(db, canvas_id)?;
    Ok(())
}

/// Lists canvas summaries for one session, ordered by `pinned DESC, updated_at DESC`.
pub(crate) fn list_canvases(
    db: &Connection,
    root: &str,
    requirement: &str,
    include_archived: bool,
) -> Result<Vec<CanvasSummary>> {
    ensure_session_in_root(db, root, requirement)?;
    let sql = if include_archived {
        format!(
            "SELECT {SUMMARY_COLUMNS} FROM session_canvases c
             WHERE c.root = ?1 AND c.requirement = ?2
             ORDER BY c.archived ASC, c.pinned DESC, c.updated_at DESC, c.id ASC"
        )
    } else {
        format!(
            "SELECT {SUMMARY_COLUMNS} FROM session_canvases c
             WHERE c.root = ?1 AND c.requirement = ?2 AND c.archived = 0
             ORDER BY c.pinned DESC, c.updated_at DESC, c.id ASC"
        )
    };
    let mut stmt = db.prepare_cached(&sql)?;
    let items = stmt
        .query_map(params![root, requirement], summary_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

/// Lists lightweight canvas summaries across all sessions of a repository for `RepoSnapshot`.
pub(crate) fn list_canvases_for_root(db: &Connection, root: &str) -> Result<Vec<CanvasSummary>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM session_canvases c
         WHERE c.root = ?1
         ORDER BY c.archived ASC, c.pinned DESC, c.updated_at DESC, c.id ASC"
    ))?;
    let items = stmt
        .query_map([root], summary_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

/// Returns up to `limit` active non-archived canvas summaries for prompt/capsule index injection.
#[allow(dead_code)]
pub(crate) fn list_active_index_for_prompt(
    db: &Connection,
    requirement: &str,
    limit: usize,
) -> Result<Vec<CanvasSummary>> {
    let mut stmt = db.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS} FROM session_canvases c
         WHERE c.requirement = ?1 AND c.archived = 0
         ORDER BY c.pinned DESC, c.updated_at DESC, c.id ASC
         LIMIT ?2"
    ))?;
    let items = stmt
        .query_map(params![requirement, limit as i64], summary_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items)
}

/// Reads a single canvas detail by ID, optionally selecting a historical `version` and `theme` cache.
pub(crate) fn get_canvas(
    db: &Connection,
    root: &str,
    requirement: &str,
    canvas_id: &str,
    version: Option<i64>,
    theme: Option<CanvasTheme>,
) -> Result<Option<CanvasDetail>> {
    ensure_session_in_root(db, root, requirement)?;
    let Some(summary) = load_summary_by_id(db, root, requirement, canvas_id.trim())? else {
        return Ok(None);
    };
    load_detail(db, summary, version, theme)
}

/// Reads a single canvas detail by either `canvas_id` or `slug` within `(root, requirement)`.
pub(crate) fn get_canvas_by_id_or_slug(
    db: &Connection,
    root: &str,
    requirement: &str,
    id_or_slug: &str,
    version: Option<i64>,
    theme: Option<CanvasTheme>,
) -> Result<Option<CanvasDetail>> {
    ensure_session_in_root(db, root, requirement)?;
    let needle = id_or_slug.trim();
    ensure!(!needle.is_empty(), "必须提供 canvasId 或 slug");
    let Some(summary) = load_summary_by_id_or_slug(db, root, requirement, needle)? else {
        return Ok(None);
    };
    load_detail(db, summary, version, theme)
}

/// Preloaded single-version canvas snapshot shared across MCP view builders and offscreen rendering.
pub(crate) struct CanvasReadTarget {
    summary: CanvasSummary,
    version: i64,
    content: String,
    entry_content: String,
    content_sha256: String,
    file_path: Option<String>,
    file_version: Option<i64>,
    explicit_file_path: bool,
    files: Option<Vec<CanvasFileSummary>>,
    version_count: usize,
    versions: Option<Vec<CanvasVersionMeta>>,
    ui_state: Option<Value>,
    ui_state_loaded: bool,
}

/// Unpacked read target components shared between view builders and offscreen render preparation.
pub(crate) struct LoadedCanvasReadParts {
    pub(crate) header: CanvasReadHeader,
    pub(crate) content: String,
    pub(crate) entry_content: String,
    pub(crate) content_sha256: String,
    pub(crate) explicit_file_path: bool,
    pub(crate) ui_state_loaded: bool,
}

impl CanvasReadTarget {
    pub(crate) fn into_parts(self, view: CanvasReadView) -> LoadedCanvasReadParts {
        let total_chars = self.content.chars().count();
        let total_lines = count_canvas_lines(&self.content);
        let header = CanvasReadHeader {
            summary: self.summary,
            view,
            version: self.version,
            version_count: self.version_count,
            total_chars,
            total_lines,
            file_path: self.file_path,
            file_version: self.file_version,
            files: self.files,
            ui_state: self.ui_state,
            versions: self.versions,
        };
        LoadedCanvasReadParts {
            header,
            content: self.content,
            entry_content: self.entry_content,
            content_sha256: self.content_sha256,
            explicit_file_path: self.explicit_file_path,
            ui_state_loaded: self.ui_state_loaded,
        }
    }
}

fn count_canvas_versions(db: &Connection, canvas_id: &str) -> Result<usize> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM session_canvas_versions WHERE canvas_id = ?1",
        [canvas_id],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

/// Loads one canvas version and optional metadata once for consistent view projection and rendering.
#[allow(clippy::too_many_arguments)]
pub(crate) fn load_canvas_read_target(
    db: &Connection,
    root: &str,
    requirement: &str,
    id_or_slug: &str,
    version: Option<i64>,
    file_path: Option<&str>,
    options: CanvasReadOptions,
    is_continuation: bool,
) -> Result<CanvasReadTarget> {
    ensure_session_in_root(db, root, requirement)?;
    let needle = id_or_slug.trim();
    ensure!(!needle.is_empty(), "必须提供 canvasId 或 slug");
    let summary = load_summary_by_id_or_slug(db, root, requirement, needle)?
        .context("目标画布或指定版本不存在")?;
    let target_version = version.unwrap_or(summary.current_version);
    let (entry_content, content_sha256) = load_version_content(db, &summary.id, target_version)?
        .context("目标画布或指定版本不存在")?;
    let file_summaries =
        load_version_file_summaries(db, &summary.id, target_version, summary.entry_file.as_deref())?;
    let is_multi_file = !file_summaries.is_empty();

    let requested_file = file_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_canvas_virtual_path)
        .transpose()?;
    let explicit_file_path = requested_file.is_some();

    let (content, active_file_path, active_file_version) = match requested_file {
        Some(norm_path) => {
            if is_multi_file {
                let file = load_single_version_file(db, &summary.id, target_version, &norm_path)?
                    .with_context(|| {
                        format!(
                            "画布 `{}` 版本 v{target_version} 不存在虚拟文件 `{norm_path}`",
                            summary.slug
                        )
                    })?;
                let fv = file.summary.file_version;
                (file.content, Some(norm_path), Some(fv))
            } else {
                let default_entry = summary
                    .entry_file
                    .as_deref()
                    .or_else(|| summary.kind.default_entry_file());
                if summary.kind.supports_multi_file() && default_entry == Some(norm_path.as_str()) {
                    (entry_content.clone(), Some(norm_path), Some(1))
                } else {
                    bail!(
                        "画布 `{}` 为单文件画布，不存在虚拟文件 `{norm_path}`",
                        summary.slug
                    );
                }
            }
        }
        None => {
            if is_multi_file {
                let entry_path = summary
                    .entry_file
                    .clone()
                    .or_else(|| summary.kind.default_entry_file().map(str::to_owned))
                    .or_else(|| file_summaries.first().map(|f| f.path.clone()));
                let entry_fv = entry_path.as_deref().and_then(|ep| {
                    file_summaries
                        .iter()
                        .find(|f| f.path == ep)
                        .map(|f| f.file_version)
                });
                (entry_content.clone(), entry_path, entry_fv)
            } else {
                (entry_content.clone(), None, None)
            }
        }
    };

    let (version_count, versions) = if options.include_versions {
        let metas = load_version_metas(db, &summary.id)?;
        (metas.len(), Some(metas))
    } else {
        (count_canvas_versions(db, &summary.id)?, None)
    };
    let ui_state_loaded = options.include_ui_state.unwrap_or(!is_continuation);
    let ui_state = if ui_state_loaded {
        load_ui_state_by_id(db, &summary.id)?
    } else {
        None
    };
    Ok(CanvasReadTarget {
        summary,
        version: target_version,
        content,
        entry_content,
        content_sha256,
        file_path: active_file_path,
        file_version: active_file_version,
        explicit_file_path,
        files: is_multi_file.then_some(file_summaries),
        version_count,
        versions,
        ui_state,
        ui_state_loaded,
    })
}

/// Builds a UTF-8 character-paginated slice from a preloaded canvas version (for MCP `canvas_read`).
pub(crate) fn build_canvas_page(
    header: CanvasReadHeader,
    content: &str,
    offset_chars: usize,
    max_chars: Option<usize>,
) -> CanvasReadPage {
    let window = max_chars
        .unwrap_or(DEFAULT_READ_PAGE_CHARS)
        .clamp(1, MAX_READ_PAGE_CHARS);
    let total_chars = header.total_chars;
    let start_char = offset_chars.min(total_chars);
    let end_char = start_char.saturating_add(window).min(total_chars);

    let start_byte = content
        .char_indices()
        .nth(start_char)
        .map_or(content.len(), |(idx, _)| idx);
    let end_byte = content
        .char_indices()
        .nth(end_char)
        .map_or(content.len(), |(idx, _)| idx);

    let slice = content[start_byte..end_byte].to_owned();
    let returned_chars = end_char - start_char;
    let has_more = end_char < total_chars;
    CanvasReadPage {
        header,
        content: slice,
        offset_chars: start_char,
        returned_chars,
        start_line: None,
        end_line: None,
        next_line: None,
        line_numbers: None,
        next_offset: has_more.then_some(end_char),
        has_more,
    }
}

/// Builds a 1-based line-range slice with optional `"{n}| "` line prefixes from a preloaded version.
pub(crate) fn build_canvas_lines(
    header: CanvasReadHeader,
    content: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    line_numbers: Option<bool>,
    max_chars: Option<usize>,
) -> Result<CanvasReadPage> {
    let slice = slice_canvas_lines(content, start_line, end_line, line_numbers, max_chars)?;
    let offset_chars = match slice.start_line {
        Some(start) if start >= 1 => content
            .split('\n')
            .take(start - 1)
            .map(|line| line.chars().count() + 1)
            .sum(),
        _ => header.total_chars,
    };

    Ok(CanvasReadPage {
        header,
        content: slice.content,
        offset_chars,
        returned_chars: slice.returned_chars,
        start_line: slice.start_line,
        end_line: slice.end_line,
        next_line: slice.next_line,
        line_numbers: Some(slice.line_numbers),
        next_offset: None,
        has_more: slice.has_more,
    })
}

fn extract_css_file_outline(content: &str, out: &mut OutlineCollector) {
    for (idx, raw_line) in content.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        extract_css_outline_line(idx + 1, line, out);
    }
}

/// Extracts a compact line-numbered structural outline from a preloaded canvas version (`view="outline"`).
pub(crate) fn build_canvas_outline(header: CanvasReadHeader, content: &str) -> CanvasOutlineRead {
    let mut collector = OutlineCollector::new();
    let file_ext = header
        .file_path
        .as_deref()
        .and_then(|p| p.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase());
    match file_ext.as_deref() {
        Some("tsx" | "jsx") => extract_react_outline(content, &mut collector),
        Some("vue") => extract_vue_outline(content, &mut collector),
        Some("html") => extract_html_outline(content, &mut collector),
        Some("svg") => extract_svg_outline(content, &mut collector),
        Some("css") => extract_css_file_outline(content, &mut collector),
        Some("ts" | "js" | "mjs" | "json") => extract_code_outline(content, &mut collector),
        _ => match header.summary.kind {
            CanvasKind::Markdown => extract_markdown_outline(content, &mut collector),
            CanvasKind::Html => extract_html_outline(content, &mut collector),
            CanvasKind::React => extract_react_outline(content, &mut collector),
            CanvasKind::Vue => extract_vue_outline(content, &mut collector),
            CanvasKind::Code => extract_code_outline(content, &mut collector),
            CanvasKind::Svg => extract_svg_outline(content, &mut collector),
            CanvasKind::Chart => extract_chart_outline(content, &mut collector),
            CanvasKind::Mermaid => extract_mermaid_outline(content, &mut collector),
        },
    }
    let truncated = collector.total > collector.entries.len();
    CanvasOutlineRead {
        header,
        outline: collector.entries,
        total_entries: collector.total,
        truncated,
    }
}

/// Performs a bounded case-insensitive line search on a preloaded canvas version (`view="search"`).
pub(crate) fn build_canvas_search(
    header: CanvasReadHeader,
    content: &str,
    query: &str,
) -> Result<CanvasSearchRead> {
    let trimmed = query.trim();
    ensure!(!trimmed.is_empty(), "query 不能为空");
    ensure!(!trimmed.contains('\0'), "query 不能包含空字符");
    ensure!(
        trimmed.chars().count() <= MAX_SEARCH_QUERY_CHARS,
        "query 超过 {MAX_SEARCH_QUERY_CHARS} 字符上限"
    );
    let query_lower = trimmed.to_lowercase();
    let query_chars = query_lower.chars().count();

    let mut matches = Vec::new();
    let mut total_matches = 0usize;
    if !content.is_empty() {
        for (idx, raw_line) in content.split('\n').enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let lower = line.to_lowercase();
            let mut found = lower.match_indices(&query_lower);
            let Some((first_byte, _)) = found.next() else {
                continue;
            };
            total_matches += 1;
            if matches.len() < MAX_SEARCH_MATCHES {
                let match_count = 1 + found.count();
                let first_char = lower[..first_byte].chars().count();
                let text = format_search_snippet(line, first_char, query_chars);
                matches.push(CanvasSearchMatch {
                    line: idx + 1,
                    text,
                    match_count,
                });
            }
        }
    }

    let truncated = total_matches > matches.len();
    Ok(CanvasSearchRead {
        header,
        query: trimmed.to_owned(),
        matches,
        total_matches,
        truncated,
    })
}

fn load_version_virtual_files_or_single(
    db: &Connection,
    summary: &CanvasSummary,
    version: i64,
) -> Result<Vec<CanvasVirtualFile>> {
    let vfiles = load_version_virtual_files(db, &summary.id, version, summary.entry_file.as_deref())?;
    if !vfiles.is_empty() {
        return Ok(vfiles);
    }
    let Some((content, _)) = load_version_content(db, &summary.id, version)? else {
        return Ok(Vec::new());
    };
    let entry_path = summary
        .entry_file
        .clone()
        .or_else(|| summary.kind.default_entry_file().map(str::to_owned))
        .unwrap_or_else(|| format!("{}.txt", summary.slug));
    Ok(vec![CanvasVirtualFile {
        path: entry_path,
        content,
        is_stub: false,
    }])
}

/// Computes bounded line-level diff hunks against `compare_version` or the immediately preceding
/// retained version (`view="diff"`).
pub(crate) fn build_canvas_diff(
    db: &Connection,
    header: CanvasReadHeader,
    content: &str,
    compare_version: Option<i64>,
    max_chars: Option<usize>,
    explicit_file_path: bool,
) -> Result<CanvasDiffRead> {
    if let Some(cmp_ver) = compare_version {
        ensure!(cmp_ver >= 1, "compareVersion 必须 >= 1");
    }

    let base_version = match compare_version {
        Some(cmp_ver) => {
            ensure!(
                load_version_content(db, &header.summary.id, cmp_ver)?.is_some(),
                "找不到用于对比的画布版本 v{cmp_ver}"
            );
            Some(cmp_ver)
        }
        None => db
            .prepare_cached(
                "SELECT version FROM session_canvas_versions
                 WHERE canvas_id = ?1 AND version < ?2
                 ORDER BY version DESC
                 LIMIT 1",
            )?
            .query_row(params![header.summary.id, header.version], |r| r.get(0))
            .optional()?,
    };

    let base_content = match base_version {
        Some(bv) => {
            if explicit_file_path && let Some(target_fp) = header.file_path.as_deref() {
                if let Some(file) = load_single_version_file(db, &header.summary.id, bv, target_fp)? {
                    file.content
                } else {
                    let base_has_files = !load_version_file_summaries(
                        db,
                        &header.summary.id,
                        bv,
                        header.summary.entry_file.as_deref(),
                    )?
                    .is_empty();
                    let default_entry = header
                        .summary
                        .entry_file
                        .as_deref()
                        .or_else(|| header.summary.kind.default_entry_file());
                    if !base_has_files && default_entry == Some(target_fp) {
                        load_version_content(db, &header.summary.id, bv)?
                            .map(|(c, _)| c)
                            .unwrap_or_default()
                    } else {
                        String::new()
                    }
                }
            } else {
                load_version_content(db, &header.summary.id, bv)?
                    .with_context(|| format!("找不到画布历史版本 v{bv}"))?
                    .0
            }
        }
        None => String::new(),
    };

    let file_diff = if !explicit_file_path {
        let target_has_files = header.files.as_ref().is_some_and(|f| !f.is_empty());
        let base_has_files = match base_version {
            Some(bv) => !load_version_file_summaries(
                db,
                &header.summary.id,
                bv,
                header.summary.entry_file.as_deref(),
            )?
            .is_empty(),
            None => false,
        };
        if target_has_files || base_has_files {
            let target_vfiles =
                load_version_virtual_files_or_single(db, &header.summary, header.version)?;
            let base_vfiles = match base_version {
                Some(bv) => load_version_virtual_files_or_single(db, &header.summary, bv)?,
                None => Vec::new(),
            };
            Some(compute_multifile_diff_summary(
                &base_vfiles,
                &target_vfiles,
                header.summary.entry_file.as_deref(),
            ))
        } else {
            None
        }
    } else {
        None
    };

    let all_hunks = compute_line_diff_hunks(&base_content, content);
    let total_hunks = all_hunks.len();
    let changed = !all_hunks.is_empty() || file_diff.as_ref().is_some_and(|d| d.changed);
    let budget = max_chars
        .unwrap_or(DEFAULT_DIFF_READ_CHARS)
        .clamp(1, MAX_READ_PAGE_CHARS);
    let (hunks, truncated) = bound_diff_hunks(all_hunks, budget);

    Ok(CanvasDiffRead {
        header,
        base_version,
        changed,
        hunks,
        total_hunks,
        truncated,
        file_diff,
    })
}

fn bound_diff_hunks(all_hunks: Vec<CanvasDiffHunk>, char_budget: usize) -> (Vec<CanvasDiffHunk>, bool) {
    let total = all_hunks.len();
    let mut kept = Vec::new();
    let mut used_chars = 0usize;
    let mut truncated = false;

    for mut hunk in all_hunks.into_iter().take(MAX_DIFF_HUNKS) {
        let hunk_chars: usize = hunk
            .removed_lines
            .iter()
            .chain(hunk.added_lines.iter())
            .map(|line| line.chars().count() + 1)
            .sum();
        if !kept.is_empty() && used_chars.saturating_add(hunk_chars) > char_budget {
            truncated = true;
            break;
        }
        if kept.is_empty() && hunk_chars > char_budget {
            let mut rem_budget = char_budget;
            hunk.removed_lines = trim_diff_side(hunk.removed_lines, &mut rem_budget);
            hunk.added_lines = trim_diff_side(hunk.added_lines, &mut rem_budget);
            kept.push(hunk);
            truncated = true;
            break;
        }
        used_chars = used_chars.saturating_add(hunk_chars);
        kept.push(hunk);
    }

    if total > kept.len() {
        truncated = true;
    }
    (kept, truncated)
}

fn trim_diff_side(lines: Vec<String>, rem_budget: &mut usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in lines {
        if *rem_budget == 0 {
            break;
        }
        let chars = line.chars().count();
        if chars <= *rem_budget {
            *rem_budget = rem_budget.saturating_sub(chars.saturating_add(1));
            out.push(line);
        } else {
            out.push(truncate_single_line(&line, *rem_budget));
            *rem_budget = 0;
            break;
        }
    }
    out
}

fn truncate_single_line(raw: &str, max_chars: usize) -> String {
    let total = raw.chars().count();
    if total <= max_chars {
        return raw.to_owned();
    }
    if max_chars <= 3 {
        return raw.chars().take(max_chars).collect();
    }
    let mut out: String = raw.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

fn collapse_and_truncate(raw: &str, max_chars: usize) -> String {
    let mut compact = String::new();
    for part in raw.split_whitespace() {
        if !compact.is_empty() {
            compact.push(' ');
        }
        compact.push_str(part);
    }
    truncate_single_line(&compact, max_chars)
}

fn format_search_snippet(line: &str, match_char_pos: usize, query_chars: usize) -> String {
    let trimmed = line.trim();
    let trimmed_chars = trimmed.chars().count();
    if trimmed_chars <= MAX_SEARCH_LINE_CHARS {
        return trimmed.to_owned();
    }
    let leading_ws = line.len().saturating_sub(line.trim_start().len());
    let leading_ws_chars = line[..leading_ws].chars().count();
    let rel_pos = match_char_pos
        .saturating_sub(leading_ws_chars)
        .min(trimmed_chars);
    let window = MAX_SEARCH_LINE_CHARS.saturating_sub(6);
    let half = window / 2;
    let start = rel_pos
        .saturating_sub(half.saturating_sub(query_chars / 2))
        .min(trimmed_chars.saturating_sub(window));
    let end = start.saturating_add(window).min(trimmed_chars);

    let slice: String = trimmed.chars().skip(start).take(end - start).collect();
    let mut out = String::new();
    if start > 0 {
        out.push_str("...");
    }
    out.push_str(slice.trim());
    if end < trimmed_chars {
        out.push_str("...");
    }
    out
}

struct OutlineCollector {
    entries: Vec<CanvasOutlineEntry>,
    total: usize,
}

impl OutlineCollector {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            total: 0,
        }
    }

    fn push(&mut self, line: usize, kind: &str, label: &str, depth: Option<u8>) {
        if self.entries.len() >= MAX_OUTLINE_ENTRIES {
            if !label.trim().is_empty() {
                self.total += 1;
            }
            return;
        }
        let clean = collapse_and_truncate(label, MAX_OUTLINE_LABEL_CHARS);
        if clean.is_empty() {
            return;
        }
        self.total += 1;
        self.entries.push(CanvasOutlineEntry {
            line,
            kind: kind.to_owned(),
            label: clean,
            depth,
        });
    }

    fn push_with(
        &mut self,
        line: usize,
        kind: &str,
        depth: Option<u8>,
        make_label: impl FnOnce() -> String,
    ) {
        if self.entries.len() >= MAX_OUTLINE_ENTRIES {
            self.total += 1;
            return;
        }
        let label = make_label();
        self.push(line, kind, &label, depth);
    }
}

fn strip_inline_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn extract_tag_attr<'a>(attrs_raw: &'a str, target_name: &str) -> Option<&'a str> {
    let bytes = attrs_raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'/' | b'>')
        {
            i += 1;
        }
        let name = &attrs_raw[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = None;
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
                value = Some(&attrs_raw[val_start..i]);
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let val_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'>' | b'/')
                {
                    i += 1;
                }
                value = Some(&attrs_raw[val_start..i]);
            }
        }
        if name.eq_ignore_ascii_case(target_name) {
            return value.filter(|v| !v.trim().is_empty());
        }
        if name.is_empty() {
            i += 1;
        }
    }
    None
}

fn format_markup_label(tag: &str, attrs_raw: &str) -> String {
    let mut label = format!("<{tag}");
    if let Some(id) = extract_tag_attr(attrs_raw, "id") {
        label.push('#');
        label.push_str(id.trim());
    }
    if let Some(class) = extract_tag_attr(attrs_raw, "class") {
        let mut classes = class.split_whitespace().take(2);
        if let Some(first) = classes.next() {
            label.push('.');
            label.push_str(first);
            if let Some(second) = classes.next() {
                label.push('.');
                label.push_str(second);
            }
        }
    }
    if let Some(aria) = extract_tag_attr(attrs_raw, "aria-label") {
        label.push_str(" \"");
        label.push_str(aria.trim());
        label.push('"');
    } else if let Some(role) = extract_tag_attr(attrs_raw, "role") {
        label.push_str(" role=");
        label.push_str(role.trim());
    }
    label.push('>');
    label
}

fn find_ascii_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len())
        .position(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

fn extract_markdown_outline(content: &str, out: &mut OutlineCollector) {
    let mut fence: Option<(char, usize)> = None;
    let mut prev_plain: Option<(usize, &str)> = None;

    for (idx, raw_line) in content.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();

        let lead_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if lead_spaces <= 3
            && let Some(first) = trimmed.chars().next()
            && matches!(first, '`' | '~')
        {
            let run = trimmed.chars().take_while(|&c| c == first).count();
            if run >= 3 {
                if let Some((f_ch, f_len)) = fence {
                    if f_ch == first && run >= f_len && trimmed[run..].trim().is_empty() {
                        fence = None;
                    }
                } else {
                    fence = Some((first, run));
                    let info = trimmed[run..].trim();
                    let label = if info.is_empty() {
                        "```".to_owned()
                    } else {
                        format!("```{info}")
                    };
                    out.push(line_no, "code", &label, None);
                }
                prev_plain = None;
                continue;
            }
        }
        if fence.is_some() {
            continue;
        }

        if trimmed.starts_with('#') {
            let level = trimmed.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&level) {
                let rest = &trimmed[level..];
                if rest.is_empty() || rest.starts_with([' ', '\t']) {
                    let heading = rest.trim().trim_end_matches('#').trim();
                    if !heading.is_empty() {
                        out.push(line_no, "heading", heading, Some(level as u8));
                    }
                    prev_plain = None;
                    continue;
                }
            }
        }

        if trimmed.len() >= 3
            && (trimmed.bytes().all(|b| b == b'=') || trimmed.bytes().all(|b| b == b'-'))
            && let Some((prev_no, prev_text)) = prev_plain
        {
            let depth = if trimmed.starts_with('=') { 1 } else { 2 };
            out.push(prev_no, "heading", prev_text, Some(depth));
            prev_plain = None;
            continue;
        }

        let is_plain = !trimmed.is_empty()
            && !trimmed.starts_with(['-', '*', '+', '>', '|'])
            && !trimmed
                .split_once(". ")
                .is_some_and(|(num, _)| !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()));
        prev_plain = is_plain.then_some((line_no, trimmed));
    }
}

fn extract_css_outline_line(line_no: usize, line: &str, out: &mut OutlineCollector) {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("/*") || trimmed.starts_with('*') {
        return;
    }
    if trimmed.starts_with(":root")
        || trimmed.starts_with("@media")
        || trimmed.starts_with("@keyframes")
        || trimmed.starts_with("@layer")
        || trimmed.starts_with("@container")
    {
        let label = trimmed.trim_end_matches('{').trim();
        out.push(line_no, "style", label, Some(2));
    }
}

fn extract_js_outline_line(line_no: usize, line: &str, out: &mut OutlineCollector) {
    static JS_FN_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s+[A-Za-z_$][\w$]*")
            .expect("valid JS function regex")
    });
    static JS_CLASS_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:export\s+)?(?:default\s+)?class\s+[A-Za-z_$][\w$]*")
            .expect("valid JS class regex")
    });
    static JS_ARROW_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:export\s+)?(?:const|let|var)\s+[A-Za-z_$][\w$]*\s*=\s*(?:async\s+)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>|^(?:export\s+)?(?:const|let|var)\s+[A-Za-z_$][\w$]*\s*=\s*(?:async\s+)?function\b",
        )
        .expect("valid JS arrow regex")
    });

    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("/*") {
        return;
    }
    if JS_CLASS_RE.is_match(trimmed) {
        out.push(line_no, "class", trimmed.trim_end_matches('{').trim(), Some(2));
    } else if JS_FN_RE.is_match(trimmed) || JS_ARROW_RE.is_match(trimmed) {
        out.push(
            line_no,
            "function",
            trimmed.trim_end_matches('{').trim(),
            Some(2),
        );
    } else if trimmed.contains("window.avaloon.") {
        out.push(line_no, "bridge", trimmed, Some(2));
    }
}

fn is_html_landmark(tag: &str) -> bool {
    matches!(
        tag,
        "header"
            | "nav"
            | "main"
            | "section"
            | "article"
            | "aside"
            | "footer"
            | "form"
            | "dialog"
            | "table"
            | "canvas"
    )
}

fn heading_level(tag: &str) -> Option<u8> {
    match tag {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

enum NextOpeningTag<'a> {
    Tag {
        tag_lower: String,
        attrs_raw: &'a str,
        self_closing: bool,
        after_tag: usize,
    },
    UnclosedComment,
    Done,
}

fn next_opening_tag(segment: &str, mut i: usize) -> NextOpeningTag<'_> {
    let bytes = segment.as_bytes();
    while i < bytes.len() {
        let Some(rel_lt) = segment[i..].find('<') else {
            return NextOpeningTag::Done;
        };
        let pos = i + rel_lt;
        if segment[pos..].starts_with("<!--") {
            if let Some(close) = segment[pos + 4..].find("-->") {
                i = pos + 4 + close + 3;
                continue;
            }
            return NextOpeningTag::UnclosedComment;
        }
        if segment[pos + 1..].starts_with(['/', '!', '?']) {
            i = segment[pos + 1..]
                .find('>')
                .map_or(bytes.len(), |end| pos + 2 + end);
            continue;
        }
        let name_start = pos + 1;
        let mut name_end = name_start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric()
                || matches!(bytes[name_end], b'-' | b'_' | b':'))
        {
            name_end += 1;
        }
        if name_end == name_start {
            i = pos + 1;
            continue;
        }
        let Some(gt_rel) = segment[name_end..].find('>') else {
            return NextOpeningTag::Done;
        };
        let gt_pos = name_end + gt_rel;
        let raw_attrs = segment[name_end..gt_pos].trim_end();
        let (attrs_raw, self_closing) = match raw_attrs.strip_suffix('/') {
            Some(stripped) => (stripped, true),
            None => (raw_attrs, false),
        };
        return NextOpeningTag::Tag {
            tag_lower: segment[name_start..name_end].to_ascii_lowercase(),
            attrs_raw,
            self_closing,
            after_tag: gt_pos + 1,
        };
    }
    NextOpeningTag::Done
}

fn extract_inline_tag_text(segment: &str, after_tag: usize, tag_lower: &str) -> String {
    let close_pat = format!("</{tag_lower}");
    let inner = find_ascii_ci(&segment[after_tag..], &close_pat)
        .map_or(&segment[after_tag..], |c| &segment[after_tag..after_tag + c]);
    strip_inline_html_tags(inner)
}

fn scan_html_markup_line(
    line_no: usize,
    segment: &str,
    template_mode: bool,
    out: &mut OutlineCollector,
) -> (bool, bool, bool) {
    let mut i = 0usize;
    let mut entered_style = false;
    let mut entered_script = false;
    let mut entered_comment = false;

    loop {
        let (tag_lower, attrs_raw, self_closing, after_tag) = match next_opening_tag(segment, i) {
            NextOpeningTag::Tag {
                tag_lower,
                attrs_raw,
                self_closing,
                after_tag,
            } => (tag_lower, attrs_raw, self_closing, after_tag),
            NextOpeningTag::UnclosedComment => {
                entered_comment = true;
                break;
            }
            NextOpeningTag::Done => break,
        };

        if !template_mode && matches!(tag_lower.as_str(), "style" | "script") {
            out.push_with(line_no, &tag_lower, Some(1), || {
                if tag_lower == "script"
                    && let Some(src) = extract_tag_attr(attrs_raw, "src")
                {
                    format!("<script src=\"{src}\">")
                } else {
                    format_markup_label(&tag_lower, attrs_raw)
                }
            });
            if self_closing {
                i = after_tag;
                continue;
            }
            let close_pat = format!("</{tag_lower}");
            if let Some(close_rel) = find_ascii_ci(&segment[after_tag..], &close_pat) {
                let close_start = after_tag + close_rel;
                i = segment[close_start..]
                    .find('>')
                    .map_or(segment.len(), |gt| close_start + gt + 1);
            } else {
                if tag_lower == "style" {
                    entered_style = true;
                } else {
                    entered_script = true;
                }
                break;
            }
            continue;
        }
        if !template_mode && tag_lower == "title" {
            if !self_closing {
                out.push_with(line_no, "title", Some(1), || {
                    extract_inline_tag_text(segment, after_tag, "title")
                });
            }
        } else if let Some(level) = heading_level(&tag_lower) {
            let kind = if template_mode { "template" } else { "heading" };
            let depth = Some(if template_mode { 2 } else { level });
            out.push_with(line_no, kind, depth, || {
                if self_closing {
                    format_markup_label(&tag_lower, attrs_raw)
                } else {
                    let text = extract_inline_tag_text(segment, after_tag, &tag_lower);
                    if text.trim().is_empty() {
                        format_markup_label(&tag_lower, attrs_raw)
                    } else {
                        format!("<{tag_lower}> {}", text.trim())
                    }
                }
            });
        } else if is_html_landmark(&tag_lower) {
            let kind = if template_mode {
                "template"
            } else {
                "landmark"
            };
            out.push_with(line_no, kind, Some(2), || {
                format_markup_label(&tag_lower, attrs_raw)
            });
        } else if extract_tag_attr(attrs_raw, "id").is_some() {
            let kind = if template_mode { "template" } else { "element" };
            out.push_with(line_no, kind, template_mode.then_some(2), || {
                format_markup_label(&tag_lower, attrs_raw)
            });
        }
        i = after_tag;
    }

    (entered_style, entered_script, entered_comment)
}

fn extract_html_outline(content: &str, out: &mut OutlineCollector) {
    let mut in_style = false;
    let mut in_script = false;
    let mut in_comment = false;

    for (idx, raw_line) in content.split('\n').enumerate() {
        let line_no = idx + 1;
        let mut line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if in_comment {
            if let Some(end) = line.find("-->") {
                line = &line[end + 3..];
                in_comment = false;
            } else {
                continue;
            }
        }
        if in_style {
            if let Some(close) = find_ascii_ci(line, "</style") {
                extract_css_outline_line(line_no, &line[..close], out);
                in_style = false;
                if let Some(gt) = line[close..].find('>') {
                    line = &line[close + gt + 1..];
                } else {
                    continue;
                }
            } else {
                extract_css_outline_line(line_no, line, out);
                continue;
            }
        }
        if in_script {
            if let Some(close) = find_ascii_ci(line, "</script") {
                extract_js_outline_line(line_no, &line[..close], out);
                in_script = false;
                if let Some(gt) = line[close..].find('>') {
                    line = &line[close + gt + 1..];
                } else {
                    continue;
                }
            } else {
                extract_js_outline_line(line_no, line, out);
                continue;
            }
        }
        let (next_style, next_script, next_comment) =
            scan_html_markup_line(line_no, line, false, out);
        in_style = next_style;
        in_script = next_script;
        in_comment = next_comment;
    }
}

static TS_TYPE_DECL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:export\s+)?(?:interface|type|enum)\s+[A-Za-z_$][\w$]*")
        .expect("valid TS type regex")
});

fn extract_react_outline(content: &str, out: &mut OutlineCollector) {
    static FN_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:export\s+)?(?:async\s+)?function\s+([A-Za-z_$][\w$]*)")
            .expect("valid React fn regex")
    });
    static CLASS_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:export\s+)?class\s+[A-Za-z_$][\w$]*").expect("valid React class regex")
    });
    static CONST_FN_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:export\s+)?const\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*(?:async\s+)?(?:\(|[A-Za-z_$][\w$]*\s*=>|(?:React\.)?(?:memo|forwardRef)\s*\()",
        )
        .expect("valid React const fn regex")
    });
    static HOOK_STATE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^const\s+\[[^\]]+\]\s*=\s*(?:React\.)?(?:useState|useReducer)\b")
            .expect("valid React state hook regex")
    });
    static HOOK_EFFECT_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:React\.)?useEffect\s*\(").expect("valid React effect hook regex")
    });
    static JSX_LANDMARK_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^<(header|nav|main|section|article|aside|footer|form|dialog|h[1-3])\b")
            .expect("valid JSX landmark regex")
    });

    for (idx, raw_line) in content.split('\n').enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("/*") {
            continue;
        }
        if trimmed.starts_with("import ") {
            out.push(line_no, "import", trimmed, None);
        } else if trimmed.starts_with("export default ") {
            out.push(
                line_no,
                "export",
                trimmed.trim_end_matches('{').trim(),
                Some(1),
            );
        } else if TS_TYPE_DECL_RE.is_match(trimmed) {
            out.push(
                line_no,
                "type",
                trimmed.trim_end_matches('{').trim(),
                Some(1),
            );
        } else if let Some(cap) = FN_RE.captures(trimmed) {
            let is_comp = cap
                .get(1)
                .and_then(|m| m.as_str().chars().next())
                .is_some_and(char::is_uppercase);
            out.push(
                line_no,
                if is_comp { "component" } else { "function" },
                trimmed.trim_end_matches('{').trim(),
                Some(1),
            );
        } else if CLASS_RE.is_match(trimmed) {
            out.push(
                line_no,
                "class",
                trimmed.trim_end_matches('{').trim(),
                Some(1),
            );
        } else if let Some(cap) = CONST_FN_RE.captures(trimmed) {
            let is_comp = cap
                .get(1)
                .and_then(|m| m.as_str().chars().next())
                .is_some_and(char::is_uppercase);
            out.push(
                line_no,
                if is_comp { "component" } else { "function" },
                trimmed.trim_end_matches('{').trim(),
                Some(1),
            );
        } else if HOOK_STATE_RE.is_match(trimmed) {
            out.push(line_no, "state", trimmed, Some(2));
        } else if HOOK_EFFECT_RE.is_match(trimmed) {
            out.push(line_no, "effect", trimmed, Some(2));
        } else if JSX_LANDMARK_RE.is_match(trimmed) {
            out.push(line_no, "jsx", trimmed, Some(2));
        }
    }
}

fn extract_vue_script_line(line_no: usize, line: &str, out: &mut OutlineCollector) {
    static VUE_STATE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:const|let)\s+[A-Za-z_$][\w$]*\s*=\s*(?:ref|reactive|computed|shallowRef)\b")
            .expect("valid Vue state regex")
    });
    static VUE_LIFE_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:watch|watchEffect|onMounted|onUnmounted)\s*\(")
            .expect("valid Vue lifecycle regex")
    });
    static VUE_PROPS_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:defineProps|defineEmits|withDefaults|defineModel)\b")
            .expect("valid Vue macro regex")
    });

    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("/*") {
        return;
    }
    if trimmed.starts_with("import ") {
        out.push(line_no, "import", trimmed, Some(2));
    } else if VUE_PROPS_RE.is_match(trimmed) {
        out.push(line_no, "props", trimmed, Some(2));
    } else if TS_TYPE_DECL_RE.is_match(trimmed) {
        out.push(
            line_no,
            "type",
            trimmed.trim_end_matches('{').trim(),
            Some(2),
        );
    } else if VUE_STATE_RE.is_match(trimmed) || VUE_LIFE_RE.is_match(trimmed) {
        out.push(line_no, "state", trimmed, Some(2));
    } else {
        extract_js_outline_line(line_no, trimmed, out);
    }
}

fn extract_vue_outline(content: &str, out: &mut OutlineCollector) {
    #[derive(Clone, Copy)]
    enum VueSection {
        Root,
        Template(usize),
        Script,
        Style,
    }

    let mut section = VueSection::Root;
    for (idx, raw_line) in content.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();

        match section {
            VueSection::Root => {
                if lower.starts_with("<template") {
                    out.push(line_no, "section", trimmed, Some(1));
                    if !lower.contains("</template>") {
                        section = VueSection::Template(1);
                    }
                } else if lower.starts_with("<script") {
                    out.push(line_no, "section", trimmed, Some(1));
                    if !lower.contains("</script>") {
                        section = VueSection::Script;
                    }
                } else if lower.starts_with("<style") {
                    out.push(line_no, "section", trimmed, Some(1));
                    if !lower.contains("</style>") {
                        section = VueSection::Style;
                    }
                }
            }
            VueSection::Template(mut depth) => {
                let opens = lower.matches("<template").count();
                let closes = lower.matches("</template>").count();
                depth = depth.saturating_add(opens).saturating_sub(closes);
                if depth == 0 {
                    section = VueSection::Root;
                } else {
                    section = VueSection::Template(depth);
                    let _ = scan_html_markup_line(line_no, line, true, out);
                }
            }
            VueSection::Script => {
                if lower.contains("</script>") {
                    section = VueSection::Root;
                } else {
                    extract_vue_script_line(line_no, line, out);
                }
            }
            VueSection::Style => {
                if lower.contains("</style>") {
                    section = VueSection::Root;
                } else {
                    extract_css_outline_line(line_no, line, out);
                }
            }
        }
    }
}

fn extract_code_outline(content: &str, out: &mut OutlineCollector) {
    static CODE_DECL_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(?:pub(?:\([^)]*\))?\s+)?(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|impl|mod|type|interface|class|def|func|function|macro_rules!|const\s+[A-Z_][A-Z0-9_]*|static\s+[A-Z_][A-Z0-9_]*)\b|^(?:CREATE|ALTER)\s+(?:OR\s+REPLACE\s+)?(?:TABLE|INDEX|VIEW|TRIGGER|FUNCTION|PROCEDURE)\b|^\[[^\[\]]+\]$",
        )
        .expect("valid code declaration regex")
    });
    static JS_CONST_FN_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:export\s+)?const\s+[A-Za-z_$][\w$]*\s*=\s*(?:async\s+)?\([^)]*\)\s*=>")
            .expect("valid JS const fn regex")
    });
    static KEY_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:"([^"]+)"|([A-Za-z0-9_.-]+))\s*:"#).expect("valid key regex")
    });

    for (idx, raw_line) in content.split('\n').enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
            || trimmed.starts_with('#')
            || trimmed.starts_with("--")
        {
            continue;
        }
        let indent = line.len().saturating_sub(line.trim_start().len());
        if CODE_DECL_RE.is_match(trimmed) || JS_CONST_FN_RE.is_match(trimmed) {
            let depth = if indent == 0 { 1 } else { 2 };
            let kind = if trimmed.starts_with('[') {
                "section"
            } else {
                "symbol"
            };
            out.push(
                line_no,
                kind,
                trimmed.trim_end_matches('{').trim(),
                Some(depth),
            );
        }
    }

    if out.total == 0 {
        for (idx, raw_line) in content.split('\n').enumerate() {
            let line_no = idx + 1;
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let indent = line.len().saturating_sub(line.trim_start().len());
            if indent > 2 {
                continue;
            }
            let trimmed = line.trim();
            if let Some(cap) = KEY_RE.captures(trimmed) {
                let key = cap
                    .get(1)
                    .or_else(|| cap.get(2))
                    .map_or(trimmed, |m| m.as_str());
                out.push(line_no, "key", key, Some(1));
            }
        }
    }
}

fn format_svg_root_label(attrs_raw: &str) -> String {
    let mut parts = vec!["<svg".to_owned()];
    for attr in ["id", "viewBox", "width", "height"] {
        if let Some(val) = extract_tag_attr(attrs_raw, attr) {
            parts.push(format!("{attr}=\"{}\"", val.trim()));
        }
    }
    let mut label = parts.join(" ");
    label.push('>');
    label
}

fn extract_svg_outline(content: &str, out: &mut OutlineCollector) {
    let mut in_comment = false;
    for (idx, raw_line) in content.split('\n').enumerate() {
        let line_no = idx + 1;
        let mut line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if in_comment {
            if let Some(end) = line.find("-->") {
                line = &line[end + 3..];
                in_comment = false;
            } else {
                continue;
            }
        }
        let mut i = 0usize;
        loop {
            let (tag_lower, attrs_raw, self_closing, after_tag) = match next_opening_tag(line, i) {
                NextOpeningTag::Tag {
                    tag_lower,
                    attrs_raw,
                    self_closing,
                    after_tag,
                } => (tag_lower, attrs_raw, self_closing, after_tag),
                NextOpeningTag::UnclosedComment => {
                    in_comment = true;
                    break;
                }
                NextOpeningTag::Done => break,
            };
            match tag_lower.as_str() {
                "svg" => out.push_with(line_no, "root", Some(1), || {
                    format_svg_root_label(attrs_raw)
                }),
                "defs" | "style" | "title" | "desc" => {
                    out.push_with(line_no, "meta", Some(2), || {
                        if matches!(tag_lower.as_str(), "title" | "desc") {
                            if self_closing {
                                format!("<{tag_lower}>")
                            } else {
                                let text = extract_inline_tag_text(line, after_tag, &tag_lower);
                                if text.trim().is_empty() {
                                    format!("<{tag_lower}>")
                                } else {
                                    format!("<{tag_lower}> {}", text.trim())
                                }
                            }
                        } else {
                            format_markup_label(&tag_lower, attrs_raw)
                        }
                    });
                }
                "g" | "symbol" | "lineargradient" | "radialgradient" | "clippath" | "mask"
                | "filter" | "pattern" => {
                    let kind = if tag_lower == "g" { "group" } else { "def" };
                    out.push_with(line_no, kind, Some(2), || {
                        format_markup_label(&tag_lower, attrs_raw)
                    });
                }
                "text" => {
                    out.push_with(line_no, "text", None, || {
                        if self_closing {
                            format_markup_label("text", attrs_raw)
                        } else {
                            let text = extract_inline_tag_text(line, after_tag, "text");
                            if text.trim().is_empty() {
                                format_markup_label("text", attrs_raw)
                            } else {
                                format!("<text> {}", text.trim())
                            }
                        }
                    });
                }
                _ if extract_tag_attr(attrs_raw, "id").is_some() => {
                    out.push_with(line_no, "element", None, || {
                        format_markup_label(&tag_lower, attrs_raw)
                    });
                }
                _ => {}
            }
            i = after_tag;
        }
    }
}

fn collect_json_key_lines<'a>(content: &str, targets: &[&'a str]) -> HashMap<&'a str, usize> {
    let mut found = HashMap::with_capacity(targets.len());
    if targets.is_empty() {
        return found;
    }
    for (idx, raw_line) in content.split('\n').enumerate() {
        let trimmed = raw_line.trim_start();
        let Some(after_open) = trimmed.strip_prefix('"') else {
            continue;
        };
        let Some((key, rest)) = after_open.split_once('"') else {
            continue;
        };
        if !rest.trim_start().starts_with(':') {
            continue;
        }
        if let Some(&target) = targets.iter().find(|&&t| t == key) {
            found.entry(target).or_insert(idx + 1);
            if found.len() == targets.len() {
                break;
            }
        }
    }
    found
}

fn extract_chart_outline(content: &str, out: &mut OutlineCollector) {
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(content) else {
        extract_code_outline(content, out);
        return;
    };

    let scalar_keys = [
        "chartType",
        "title",
        "subtitle",
        "xField",
        "yField",
        "seriesField",
        "labelField",
        "valueField",
        "idField",
        "parentField",
        "sourceField",
        "targetField",
    ];
    let mut needed_keys: Vec<&str> = scalar_keys
        .iter()
        .copied()
        .filter(|key| map.contains_key(*key))
        .collect();
    if matches!(map.get("options"), Some(Value::Object(_))) {
        needed_keys.push("options");
    }
    if matches!(map.get("data"), Some(Value::Array(_))) {
        needed_keys.push("data");
    }
    if matches!(map.get("links"), Some(Value::Array(_))) {
        needed_keys.push("links");
    }
    let key_lines = collect_json_key_lines(content, &needed_keys);
    let line_of = |key: &str| key_lines.get(key).copied().unwrap_or(1);

    let mut rows: Vec<(usize, usize, &'static str, String)> = Vec::new();
    for (order, key) in scalar_keys.iter().enumerate() {
        if let Some(val) = map.get(*key) {
            let rendered = match val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            rows.push((line_of(key), order, "field", format!("{key}: {rendered}")));
        }
    }
    if let Some(Value::Object(opts)) = map.get("options") {
        let keys: Vec<&str> = opts.keys().map(String::as_str).collect();
        rows.push((
            line_of("options"),
            scalar_keys.len(),
            "options",
            format!("options: {{{}}}", keys.join(", ")),
        ));
    }
    if let Some(Value::Array(items)) = map.get("data") {
        let sample_keys = items
            .first()
            .and_then(Value::as_object)
            .map(|obj| {
                let keys: Vec<&str> = obj.keys().map(String::as_str).take(6).collect();
                format!(" [{}]", keys.join(", "))
            })
            .unwrap_or_default();
        rows.push((
            line_of("data"),
            scalar_keys.len() + 1,
            "data",
            format!("data: {} items{sample_keys}", items.len()),
        ));
    }
    if let Some(Value::Array(links)) = map.get("links") {
        rows.push((
            line_of("links"),
            scalar_keys.len() + 2,
            "links",
            format!("links: {} items", links.len()),
        ));
    }

    rows.sort_by_key(|(line, order, _, _)| (*line, *order));
    for (line, _, kind, label) in rows {
        out.push(line, kind, &label, Some(1));
    }
}

fn extract_mermaid_outline(content: &str, out: &mut OutlineCollector) {
    let mut header_seen = false;
    let mut body_lines: Vec<(usize, &str)> = Vec::new();

    for (idx, raw_line) in content.split('\n').enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if trimmed.is_empty() || trimmed.starts_with("%%") {
            continue;
        }
        if !header_seen {
            header_seen = true;
            out.push(line_no, "diagram", trimmed, Some(1));
            continue;
        }
        let first_word = trimmed
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match first_word.as_str() {
            "subgraph" => out.push(line_no, "subgraph", trimmed, Some(2)),
            "section" | "title" => out.push(line_no, "section", trimmed, Some(2)),
            "participant" | "actor" | "box" | "class" | "namespace" | "state" => {
                out.push(line_no, "entity", trimmed, Some(2));
            }
            "alt" | "else" | "opt" | "loop" | "par" | "critical" | "rect" => {
                out.push(line_no, "block", trimmed, Some(2));
            }
            "classdef" => out.push(line_no, "style", trimmed, Some(2)),
            _ => {
                if body_lines.len() < 20 {
                    body_lines.push((line_no, trimmed));
                }
            }
        }
    }

    if out.total <= 1 {
        for (line_no, stmt) in body_lines {
            out.push(line_no, "statement", stmt, Some(2));
        }
    }
}

pub(super) fn prepare_validated_content(
    kind: CanvasKind,
    author_kind: CanvasAuthorKind,
    raw_content: &str,
) -> Result<String> {
    ensure!(
        raw_content.len() <= CANVAS_MAX_CONTENT_BYTES,
        "画布内容超过 512 KiB 上限"
    );

    if author_kind != CanvasAuthorKind::User {
        match kind {
            CanvasKind::Chart => {
                validate_chart_canvas(raw_content)?;
            }
            CanvasKind::React => {
                validate_react_canvas(raw_content)?;
            }
            CanvasKind::Vue => {
                validate_vue_canvas(raw_content)?;
            }
            _ => {}
        }
    }

    if kind == CanvasKind::Svg {
        let sanitized = sanitize_svg(raw_content);
        ensure!(!sanitized.svg.is_empty(), "SVG 内容净化后为空");
        ensure!(
            sanitized.svg.len() <= CANVAS_MAX_CONTENT_BYTES,
            "净化后的 SVG 超过 512 KiB 上限"
        );
        Ok(sanitized.svg)
    } else {
        Ok(raw_content.to_owned())
    }
}

fn compute_bundle_sha256(entry_file: &str, entries: &[(&str, &str, bool)]) -> String {
    let mut sorted: Vec<(&str, &str, bool)> = entries.to_vec();
    sorted.sort_by(|a, b| compare_canvas_file_paths(a.0, b.0, Some(entry_file)));
    let mut hasher = Sha256::new();
    hasher.update(b"avaloon-canvas-bundle-v1\0");
    hasher.update((entry_file.len() as u64).to_be_bytes());
    hasher.update(entry_file.as_bytes());
    for (path, sha, is_stub) in sorted {
        hasher.update((path.len() as u64).to_be_bytes());
        hasher.update(path.as_bytes());
        hasher.update(sha.as_bytes());
        hasher.update([u8::from(is_stub)]);
    }
    hex::encode(hasher.finalize())
}

fn validate_single_virtual_file(
    kind: CanvasKind,
    author_kind: CanvasAuthorKind,
    path: &str,
    content: &str,
    entry_file: &str,
    is_stub: bool,
) -> Result<()> {
    ensure!(
        content.len() <= CANVAS_MAX_CONTENT_BYTES,
        "单文件内容超过 512 KiB 上限: {path}"
    );
    if author_kind != CanvasAuthorKind::User && !(is_stub && content.trim().is_empty()) {
        let validation = validate_canvas_single_file(kind, path, content, Some(entry_file));
        if !validation.ok {
            bail!(
                "{}",
                validation
                    .error
                    .unwrap_or_else(|| format!("ERR_CANVAS_COMPILE: 单文件校验失败: {path}"))
            );
        }
    }
    Ok(())
}

fn resolve_default_entry_for_existing(existing: &CanvasSummary) -> Result<String> {
    existing
        .entry_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| existing.kind.default_entry_file())
        .map(str::to_owned)
        .with_context(|| format!("画布类型 '{}' 不支持多文件入口", existing.kind))
}

struct ExistingCanvasVersionWrite<'a> {
    root: &'a str,
    requirement: &'a str,
    existing: &'a CanvasSummary,
    kind: CanvasKind,
    title: &'a str,
    language: &'a Option<String>,
    final_content: &'a str,
    change_note: &'a Option<String>,
    author_kind: CanvasAuthorKind,
    author_key: &'a str,
    author_attempt: Option<&'a str>,
    validated_msg: Option<i64>,
    timestamp: i64,
}

fn persist_existing_canvas_version(
    db: &Connection,
    write: &ExistingCanvasVersionWrite<'_>,
) -> Result<(CanvasDetail, bool)> {
    let existing = write.existing;
    if existing.archived {
        ensure!(
            active_canvas_count(db, write.requirement)? < CANVAS_MAX_ACTIVE_PER_SESSION,
            "ERR_CANVAS_LIMIT_EXCEEDED: 单会话活跃画布数已达上限 ({CANVAS_MAX_ACTIVE_PER_SESSION})"
        );
    }

    let content_sha = sha256_hex(write.final_content.as_bytes());
    let latest_sha: Option<String> = db
        .prepare_cached(
            "SELECT content_sha256 FROM session_canvas_versions
             WHERE canvas_id = ?1 AND version = ?2",
        )?
        .query_row(params![existing.id, existing.current_version], |r| r.get(0))
        .optional()?;
    let existing_is_multifile = existing.file_count.unwrap_or(0) > 0;

    if !existing_is_multifile
        && latest_sha.as_deref() == Some(content_sha.as_str())
        && existing.kind == write.kind
    {
        if existing.title != write.title
            || &existing.language != write.language
            || existing.archived
            || (write.validated_msg.is_some() && existing.source_message_id != write.validated_msg)
        {
            let next_msg = write.validated_msg.or(existing.source_message_id);
            db.execute(
                "UPDATE session_canvases
                 SET title = ?1, language = ?2, archived = 0, source_message_id = ?3, updated_at = ?4
                 WHERE id = ?5",
                params![write.title, write.language, next_msg, write.timestamp, existing.id],
            )?;
        }
        let refreshed = load_summary_by_id(db, write.root, write.requirement, &existing.id)?
            .context("更新画布后无法读取记录")?;
        let detail = load_detail(db, refreshed, None, None)?.context("更新画布后无法读取版本内容")?;
        return Ok((detail, false));
    }

    let next_version = existing.current_version + 1;
    db.execute(
        "INSERT INTO session_canvas_versions(
            canvas_id, version, content, content_encoding, content_sha256,
            change_note, author_kind, author_key, author_attempt, created_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            existing.id,
            next_version,
            write.final_content,
            CANVAS_CONTENT_ENCODING_PLAIN,
            content_sha,
            write.change_note,
            write.author_kind.as_str(),
            write.author_key,
            write.author_attempt,
            write.timestamp,
        ],
    )?;
    compress_previous_version(db, &existing.id, existing.current_version)?;
    let next_msg = write.validated_msg.or(existing.source_message_id);
    db.execute(
        "UPDATE session_canvases
         SET title = ?1, kind = ?2, language = ?3, entry_file = NULL, current_version = ?4,
             archived = 0, source_message_id = ?5, updated_at = ?6
         WHERE id = ?7",
        params![
            write.title,
            write.kind.as_str(),
            write.language,
            next_version,
            next_msg,
            write.timestamp,
            existing.id,
        ],
    )?;
    prune_old_versions(db, &existing.id, next_version)?;

    let refreshed = load_summary_by_id(db, write.root, write.requirement, &existing.id)?
        .context("更新画布后无法读取记录")?;
    let detail = load_detail(db, refreshed, Some(next_version), None)?
        .context("更新画布后无法读取新版本内容")?;
    Ok((detail, true))
}

fn check_canvas_version(
    existing: &CanvasSummary,
    expected: Option<i64>,
    author_kind: CanvasAuthorKind,
) -> Result<()> {
    let reason = match expected {
        Some(version) if version != existing.current_version => format!("期望 v{version}"),
        None if author_kind != CanvasAuthorKind::User => "缺少 expectedVersion".to_owned(),
        _ => return Ok(()),
    };
    let retry = if author_kind == CanvasAuthorKind::User {
        ""
    } else {
        "。请用 canvas_read 重新读取最新内容并合并修改，将 currentVersion 作为 expectedVersion 重试"
    };
    bail!(
        "ERR_CANVAS_VERSION_CONFLICT: 画布 `{}` 版本冲突，{reason}，当前为 v{}{retry}",
        existing.slug,
        existing.current_version
    )
}

fn check_file_version_conflict(
    slug: &str,
    target_path: &str,
    prev_meta: Option<&StoredFileMeta>,
    expected_file_version: Option<i64>,
    author_kind: CanvasAuthorKind,
    is_delete: bool,
) -> Result<()> {
    let retry = if author_kind == CanvasAuthorKind::User {
        ""
    } else {
        "。请用 canvas_read 指定该 filePath 重新读取最新内容并合并修改，将 fileVersion 作为 expectedFileVersion 重试"
    };
    match prev_meta {
        Some(prev) => match expected_file_version {
            Some(ver) if ver != prev.file_version => bail!(
                "ERR_CANVAS_VERSION_CONFLICT: 画布 `{slug}` 文件 `{target_path}` 版本冲突，期望 fileVersion v{ver}，当前为 v{}{retry}",
                prev.file_version
            ),
            None if author_kind != CanvasAuthorKind::User && !prev.is_stub => {
                let op = if is_delete { "删除" } else { "更新" };
                bail!(
                    "ERR_CANVAS_VERSION_CONFLICT: 画布 `{slug}` 文件 `{target_path}` 已存在且非占位文件，{op}时缺少 expectedFileVersion（当前为 v{}）{retry}",
                    prev.file_version
                );
            }
            _ => Ok(()),
        },
        None => {
            if let Some(ver) = expected_file_version
                && ver != 0
            {
                bail!(
                    "ERR_CANVAS_VERSION_CONFLICT: 画布 `{slug}` 文件 `{target_path}` 尚不存在，期望 fileVersion v{ver} 无效"
                );
            }
            Ok(())
        }
    }
}

struct PreparedBatchFile {
    path: String,
    content: String,
    content_sha256: String,
    bytes: usize,
    is_stub: bool,
}

#[allow(clippy::too_many_arguments)]
fn upsert_canvas_batch_files(
    db: &Connection,
    root: &str,
    requirement: &str,
    slug: &str,
    input: &UpsertCanvasInput,
    raw_files: &[CanvasVirtualFile],
    language: &Option<String>,
    change_note: &Option<String>,
    author_key: &str,
    validated_msg: Option<i64>,
    timestamp: i64,
) -> Result<CanvasDetail> {
    ensure!(
        input.file_path.is_none() && !input.delete_file,
        "files 不能与 filePath 或 deleteFile 同时使用"
    );
    ensure!(
        input.content.as_deref().is_none_or(str::is_empty),
        "files 与非空 content 不能同时提供"
    );
    ensure!(!raw_files.is_empty(), "files 不能为空");
    ensure!(
        raw_files.len() <= CANVAS_MAX_FILES_PER_CANVAS,
        "ERR_CANVAS_LIMIT_EXCEEDED: 单画布最多包含 {CANVAS_MAX_FILES_PER_CANVAS} 个虚拟文件"
    );

    let existing = load_summary_by_slug(db, root, requirement, slug)?;
    let kind = match (&existing, input.kind) {
        (_, Some(k)) => k,
        (Some(ex), None) => ex.kind,
        (None, None) => bail!("创建画布时必须提供 kind"),
    };
    ensure!(
        kind.supports_multi_file(),
        "画布类型 '{kind}' 不支持多文件，仅 react/vue/html 支持多文件"
    );

    let title = match (&existing, input.title.as_deref()) {
        (_, Some(raw)) => normalize_title(raw)?,
        (Some(ex), None) => ex.title.clone(),
        (None, None) => bail!("创建画布时必须提供 title"),
    };

    let mut seen_paths = HashSet::with_capacity(raw_files.len());
    let mut prepared = Vec::with_capacity(raw_files.len());
    let mut total_bytes = 0usize;
    let mut stub_paths = Vec::new();
    for file in raw_files {
        let path = normalize_canvas_virtual_path(&file.path)?;
        ensure!(seen_paths.insert(path.clone()), "虚拟文件路径重复: {path}");
        let bytes = file.content.len();
        ensure!(
            bytes <= CANVAS_MAX_CONTENT_BYTES,
            "单文件内容超过 512 KiB 上限: {path}"
        );
        total_bytes = total_bytes.saturating_add(bytes);
        ensure!(
            total_bytes <= CANVAS_MAX_BUNDLE_BYTES,
            "多文件画布总大小超过 {} MiB 上限",
            CANVAS_MAX_BUNDLE_BYTES / (1024 * 1024)
        );
        if file.is_stub {
            stub_paths.push(path.clone());
        }
        let content_sha256 = sha256_hex(file.content.as_bytes());
        prepared.push(PreparedBatchFile {
            path,
            content: file.content.clone(),
            content_sha256,
            bytes,
            is_stub: file.is_stub,
        });
    }

    let entry_file = if let Some(raw_entry) = input
        .entry_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let norm = normalize_canvas_virtual_path(raw_entry)?;
        ensure!(
            seen_paths.contains(&norm),
            "指定的入口文件 '{norm}' 不在 files 列表中"
        );
        norm
    } else if let Some(def) = kind.default_entry_file()
        && seen_paths.contains(def)
    {
        def.to_owned()
    } else if let Some(ex_entry) = existing
        .as_ref()
        .and_then(|e| e.entry_file.as_deref())
        .filter(|ep| seen_paths.contains(*ep))
    {
        ex_entry.to_owned()
    } else {
        let expected_hint = kind.default_entry_file().unwrap_or("App.tsx");
        bail!("多文件画布必须包含默认入口文件 '{expected_hint}' 或显式指定 entryFile");
    };

    prepared.sort_by(|a, b| compare_canvas_file_paths(&a.path, &b.path, Some(&entry_file)));

    if input.author_kind != CanvasAuthorKind::User {
        for f in &prepared {
            validate_single_virtual_file(
                kind,
                input.author_kind,
                &f.path,
                &f.content,
                &entry_file,
                f.is_stub,
            )?;
        }
        let vfiles: Vec<CanvasVirtualFile> = prepared
            .iter()
            .map(|f| CanvasVirtualFile {
                path: f.path.clone(),
                content: f.content.clone(),
                is_stub: f.is_stub,
            })
            .collect();
        let bundle_check = validate_canvas_bundle(kind, &vfiles, Some(&entry_file), &stub_paths);
        if !bundle_check.ok {
            bail!(
                "{}",
                bundle_check
                    .error
                    .unwrap_or_else(|| "ERR_CANVAS_COMPILE: 多文件画布编译校验失败".to_owned())
            );
        }
    }

    let entry_content = prepared
        .iter()
        .find(|f| f.path == entry_file)
        .map(|f| f.content.as_str())
        .context("找不到入口文件内容")?;
    let digest_entries: Vec<(&str, &str, bool)> = prepared
        .iter()
        .map(|f| (f.path.as_str(), f.content_sha256.as_str(), f.is_stub))
        .collect();
    let bundle_sha = compute_bundle_sha256(&entry_file, &digest_entries);

    if let Some(existing) = existing {
        check_canvas_version(&existing, input.expected_version, input.author_kind)?;
        if existing.archived {
            ensure!(
                active_canvas_count(db, requirement)? < CANVAS_MAX_ACTIVE_PER_SESSION,
                "ERR_CANVAS_LIMIT_EXCEEDED: 单会话活跃画布数已达上限 ({CANVAS_MAX_ACTIVE_PER_SESSION})"
            );
        }
        let latest_sha: Option<String> = db
            .prepare_cached(
                "SELECT content_sha256 FROM session_canvas_versions
                 WHERE canvas_id = ?1 AND version = ?2",
            )?
            .query_row(params![existing.id, existing.current_version], |r| r.get(0))
            .optional()?;
        let eff_lang = language.clone().or_else(|| existing.language.clone());
        if latest_sha.as_deref() == Some(bundle_sha.as_str())
            && existing.kind == kind
            && existing.entry_file.as_deref() == Some(entry_file.as_str())
        {
            if existing.title != title
                || existing.language != eff_lang
                || existing.archived
                || (validated_msg.is_some() && existing.source_message_id != validated_msg)
            {
                let next_msg = validated_msg.or(existing.source_message_id);
                db.execute(
                    "UPDATE session_canvases
                     SET title = ?1, language = ?2, archived = 0, source_message_id = ?3, updated_at = ?4
                     WHERE id = ?5",
                    params![title, eff_lang, next_msg, timestamp, existing.id],
                )?;
            }
            let refreshed = load_summary_by_id(db, root, requirement, &existing.id)?
                .context("更新画布后无法读取记录")?;
            return load_detail(db, refreshed, None, None)?.context("更新画布后无法读取版本内容");
        }

        let prev_metas: HashMap<String, StoredFileMeta> =
            load_version_file_metas(db, &existing.id, existing.current_version)?
                .into_iter()
                .map(|m| (m.path.clone(), m))
                .collect();
        let next_version = existing.current_version + 1;
        db.execute(
            "INSERT INTO session_canvas_versions(
                canvas_id, version, content, content_encoding, content_sha256,
                change_note, author_kind, author_key, author_attempt, created_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                existing.id,
                next_version,
                entry_content,
                CANVAS_CONTENT_ENCODING_PLAIN,
                bundle_sha,
                change_note,
                input.author_kind.as_str(),
                author_key,
                input.author_attempt.as_deref(),
                timestamp,
            ],
        )?;
        {
            let mut file_stmt = db.prepare_cached(
                "INSERT INTO session_canvas_version_files(
                    canvas_id, version, path, content, content_encoding, content_sha256,
                    bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;
            for f in &prepared {
                let (fv, ak, akey, aatt, uat) = match prev_metas.get(&f.path) {
                    Some(prev)
                        if prev.content_sha256 == f.content_sha256 && prev.is_stub == f.is_stub =>
                    {
                        (
                            prev.file_version,
                            prev.author_kind.as_str(),
                            prev.author_key.as_str(),
                            prev.author_attempt.as_deref(),
                            prev.updated_at,
                        )
                    }
                    Some(prev) => (
                        prev.file_version + 1,
                        input.author_kind.as_str(),
                        author_key,
                        input.author_attempt.as_deref(),
                        timestamp,
                    ),
                    None => (
                        1,
                        input.author_kind.as_str(),
                        author_key,
                        input.author_attempt.as_deref(),
                        timestamp,
                    ),
                };
                file_stmt.execute(params![
                    existing.id,
                    next_version,
                    f.path,
                    f.content,
                    CANVAS_CONTENT_ENCODING_PLAIN,
                    f.content_sha256,
                    i64::try_from(f.bytes).unwrap_or(i64::MAX),
                    fv,
                    i64::from(f.is_stub),
                    ak,
                    akey,
                    aatt,
                    uat,
                ])?;
            }
        }
        compress_previous_version(db, &existing.id, existing.current_version)?;
        let next_msg = validated_msg.or(existing.source_message_id);
        db.execute(
            "UPDATE session_canvases
             SET title = ?1, kind = ?2, language = ?3, entry_file = ?4, current_version = ?5,
                 archived = 0, source_message_id = ?6, updated_at = ?7
             WHERE id = ?8",
            params![
                title,
                kind.as_str(),
                eff_lang,
                entry_file,
                next_version,
                next_msg,
                timestamp,
                existing.id,
            ],
        )?;
        prune_old_versions(db, &existing.id, next_version)?;
        let refreshed = load_summary_by_id(db, root, requirement, &existing.id)?
            .context("更新画布后无法读取记录")?;
        return load_detail(db, refreshed, Some(next_version), None)?
            .context("更新画布后无法读取新版本内容");
    }

    if let Some(expected) = input.expected_version
        && expected != 0
    {
        bail!("ERR_CANVAS_VERSION_CONFLICT: 画布 `{slug}` 尚不存在，期望版本 v{expected} 无效");
    }
    ensure!(
        active_canvas_count(db, requirement)? < CANVAS_MAX_ACTIVE_PER_SESSION,
        "ERR_CANVAS_LIMIT_EXCEEDED: 单会话活跃画布数已达上限 ({CANVAS_MAX_ACTIVE_PER_SESSION})"
    );

    let canvas_id = new_uuid();
    db.execute(
        "INSERT INTO session_canvases(
            id, root, requirement, slug, title, kind, language, entry_file, current_version,
            pinned, archived, created_by_kind, created_by_key, source_message_id,
            created_at, updated_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, 0, 0, ?9, ?10, ?11, ?12, ?12)",
        params![
            canvas_id,
            root,
            requirement,
            slug,
            title,
            kind.as_str(),
            language,
            entry_file,
            input.author_kind.as_str(),
            author_key,
            validated_msg,
            timestamp,
        ],
    )?;
    db.execute(
        "INSERT INTO session_canvas_versions(
            canvas_id, version, content, content_encoding, content_sha256,
            change_note, author_kind, author_key, author_attempt, created_at
         ) VALUES(?1, 1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            canvas_id,
            entry_content,
            CANVAS_CONTENT_ENCODING_PLAIN,
            bundle_sha,
            change_note,
            input.author_kind.as_str(),
            author_key,
            input.author_attempt.as_deref(),
            timestamp,
        ],
    )?;
    {
        let mut file_stmt = db.prepare_cached(
            "INSERT INTO session_canvas_version_files(
                canvas_id, version, path, content, content_encoding, content_sha256,
                bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
             ) VALUES(?1, 1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for f in &prepared {
            file_stmt.execute(params![
                canvas_id,
                f.path,
                f.content,
                CANVAS_CONTENT_ENCODING_PLAIN,
                f.content_sha256,
                i64::try_from(f.bytes).unwrap_or(i64::MAX),
                i64::from(f.is_stub),
                input.author_kind.as_str(),
                author_key,
                input.author_attempt.as_deref(),
                timestamp,
            ])?;
        }
    }

    let created =
        load_summary_by_id(db, root, requirement, &canvas_id)?.context("创建画布后无法读取记录")?;
    load_detail(db, created, Some(1), None)?.context("创建画布后无法读取初始版本")
}

struct SingleFileWriteSpec<'a> {
    root: &'a str,
    requirement: &'a str,
    existing: &'a CanvasSummary,
    target_path: &'a str,
    entry_override: Option<&'a str>,
    new_content: Option<&'a str>,
    delete_file: bool,
    is_stub: bool,
    expected_file_version: Option<i64>,
    fallback_canvas_version: Option<i64>,
    title: &'a str,
    language: &'a Option<String>,
    change_note: &'a Option<String>,
    author_kind: CanvasAuthorKind,
    author_key: &'a str,
    author_attempt: Option<&'a str>,
    validated_msg: Option<i64>,
    timestamp: i64,
}

fn persist_concurrent_single_file_change(
    db: &Connection,
    spec: &SingleFileWriteSpec<'_>,
) -> Result<(CanvasDetail, bool, Option<i64>)> {
    let existing = spec.existing;
    ensure!(
        existing.kind.supports_multi_file(),
        "画布类型 '{}' 不支持多文件虚拟路径",
        existing.kind
    );
    if existing.archived {
        ensure!(
            active_canvas_count(db, spec.requirement)? < CANVAS_MAX_ACTIVE_PER_SESSION,
            "ERR_CANVAS_LIMIT_EXCEEDED: 单会话活跃画布数已达上限 ({CANVAS_MAX_ACTIVE_PER_SESSION})"
        );
    }

    let mut current_metas = load_version_file_metas(db, &existing.id, existing.current_version)?;
    let mut legacy_promoted_entry: Option<(String, String, String)> = None;
    let default_entry = resolve_default_entry_for_existing(existing)?;
    if current_metas.is_empty() {
        let (legacy_content, legacy_sha) =
            load_version_content(db, &existing.id, existing.current_version)?
                .context("无法读取画布当前版本内容")?;
        let legacy_bytes = legacy_content.len();
        current_metas.push(StoredFileMeta {
            path: default_entry.clone(),
            content_sha256: legacy_sha.clone(),
            bytes: legacy_bytes,
            file_version: 1,
            is_stub: false,
            author_kind: existing.created_by_kind,
            author_key: existing.created_by_key.clone(),
            author_attempt: None,
            updated_at: existing.updated_at,
        });
        legacy_promoted_entry = Some((default_entry.clone(), legacy_content, legacy_sha));
    }

    let effective_entry = match spec.entry_override {
        Some(raw) => normalize_canvas_virtual_path(raw)?,
        None => default_entry,
    };

    let prev_meta = current_metas.iter().find(|m| m.path == spec.target_path);
    if spec.expected_file_version.is_some() || spec.fallback_canvas_version.is_none() {
        check_file_version_conflict(
            &existing.slug,
            spec.target_path,
            prev_meta,
            spec.expected_file_version,
            spec.author_kind,
            spec.delete_file,
        )?;
    } else if let Some(expected_ver) = spec.fallback_canvas_version {
        check_canvas_version(existing, Some(expected_ver), spec.author_kind)?;
    }

    let mut next_entries: Vec<(String, String, usize, bool)> = Vec::with_capacity(current_metas.len() + 1);
    for meta in &current_metas {
        if meta.path != spec.target_path {
            next_entries.push((
                meta.path.clone(),
                meta.content_sha256.clone(),
                meta.bytes,
                meta.is_stub,
            ));
        }
    }

    let (target_sha, next_file_version) = if spec.delete_file {
        ensure!(
            prev_meta.is_some(),
            "画布 `{}` 中不存在虚拟文件 `{}`",
            existing.slug,
            spec.target_path
        );
        ensure!(
            spec.target_path != effective_entry,
            "不能删除画布入口文件 `{}`",
            spec.target_path
        );
        ensure!(
            !next_entries.is_empty(),
            "多文件画布至少需要保留一个虚拟文件"
        );
        (None, None)
    } else {
        let raw_content = spec.new_content.context("缺少字段 content")?;
        if prev_meta.is_none() {
            ensure!(
                current_metas.len() < CANVAS_MAX_FILES_PER_CANVAS,
                "ERR_CANVAS_LIMIT_EXCEEDED: 单画布最多包含 {CANVAS_MAX_FILES_PER_CANVAS} 个虚拟文件"
            );
        }
        validate_single_virtual_file(
            existing.kind,
            spec.author_kind,
            spec.target_path,
            raw_content,
            &effective_entry,
            spec.is_stub,
        )?;
        let sha = sha256_hex(raw_content.as_bytes());
        let bytes = raw_content.len();
        let unchanged = prev_meta.is_some_and(|p| {
            p.content_sha256 == sha
                && p.is_stub == spec.is_stub
                && existing.entry_file.as_deref() == Some(effective_entry.as_str())
                && legacy_promoted_entry.is_none()
        });
        if unchanged {
            let prev_fv = prev_meta.map(|p| p.file_version);
            if existing.title != spec.title
                || &existing.language != spec.language
                || existing.archived
                || (spec.validated_msg.is_some() && existing.source_message_id != spec.validated_msg)
            {
                let next_msg = spec.validated_msg.or(existing.source_message_id);
                db.execute(
                    "UPDATE session_canvases
                     SET title = ?1, language = ?2, archived = 0, source_message_id = ?3, updated_at = ?4
                     WHERE id = ?5",
                    params![
                        spec.title,
                        spec.language,
                        next_msg,
                        spec.timestamp,
                        existing.id
                    ],
                )?;
            }
            let refreshed = load_summary_by_id(db, spec.root, spec.requirement, &existing.id)?
                .context("更新画布后无法读取记录")?;
            let detail =
                load_detail(db, refreshed, None, None)?.context("更新画布后无法读取版本内容")?;
            return Ok((detail, false, prev_fv));
        }

        let next_fv = prev_meta.map_or(1, |p| p.file_version + 1);
        next_entries.push((spec.target_path.to_owned(), sha.clone(), bytes, spec.is_stub));
        (Some(sha), Some(next_fv))
    };

    ensure!(
        next_entries.iter().any(|(p, _, _, _)| p == &effective_entry),
        "指定的入口文件 '{effective_entry}' 不在画布文件列表中"
    );
    let total_bytes: usize = next_entries
        .iter()
        .fold(0usize, |acc, (_, _, b, _)| acc.saturating_add(*b));
    ensure!(
        total_bytes <= CANVAS_MAX_BUNDLE_BYTES,
        "多文件画布总大小超过 {} MiB 上限",
        CANVAS_MAX_BUNDLE_BYTES / (1024 * 1024)
    );

    let entry_content = if !spec.delete_file && spec.target_path == effective_entry {
        spec.new_content.unwrap_or_default().to_owned()
    } else if let Some((ref legacy_path, ref legacy_content, _)) = legacy_promoted_entry
        && legacy_path == &effective_entry
    {
        legacy_content.clone()
    } else if let Some(file) =
        load_single_version_file(db, &existing.id, existing.current_version, &effective_entry)?
    {
        file.content
    } else {
        load_version_content(db, &existing.id, existing.current_version)?
            .map(|(c, _)| c)
            .context("无法读取入口文件内容")?
    };

    let digest_refs: Vec<(&str, &str, bool)> = next_entries
        .iter()
        .map(|(p, s, _, stub)| (p.as_str(), s.as_str(), *stub))
        .collect();
    let bundle_sha = compute_bundle_sha256(&effective_entry, &digest_refs);
    let next_version = existing.current_version + 1;

    db.execute(
        "INSERT INTO session_canvas_versions(
            canvas_id, version, content, content_encoding, content_sha256,
            change_note, author_kind, author_key, author_attempt, created_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            existing.id,
            next_version,
            entry_content,
            CANVAS_CONTENT_ENCODING_PLAIN,
            bundle_sha,
            spec.change_note,
            spec.author_kind.as_str(),
            spec.author_key,
            spec.author_attempt,
            spec.timestamp,
        ],
    )?;

    if let Some((legacy_path, legacy_content, legacy_sha)) = legacy_promoted_entry {
        if legacy_path != spec.target_path {
            db.execute(
                "INSERT INTO session_canvas_version_files(
                    canvas_id, version, path, content, content_encoding, content_sha256,
                    bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, 0, ?8, ?9, NULL, ?10)",
                params![
                    existing.id,
                    next_version,
                    legacy_path,
                    legacy_content,
                    CANVAS_CONTENT_ENCODING_PLAIN,
                    legacy_sha,
                    i64::try_from(legacy_content.len()).unwrap_or(i64::MAX),
                    existing.created_by_kind.as_str(),
                    existing.created_by_key,
                    existing.updated_at,
                ],
            )?;
        }
    } else {
        db.execute(
            "INSERT INTO session_canvas_version_files(
                canvas_id, version, path, content, content_encoding, content_sha256,
                bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
             )
             SELECT canvas_id, ?3, path, content, content_encoding, content_sha256,
                    bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
             FROM session_canvas_version_files
             WHERE canvas_id = ?1 AND version = ?2 AND path != ?4",
            params![existing.id, existing.current_version, next_version, spec.target_path],
        )?;
    }

    if !spec.delete_file
        && let (Some(raw_content), Some(sha), Some(fv)) =
            (spec.new_content, target_sha, next_file_version)
    {
        db.execute(
            "INSERT INTO session_canvas_version_files(
                canvas_id, version, path, content, content_encoding, content_sha256,
                bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                existing.id,
                next_version,
                spec.target_path,
                raw_content,
                CANVAS_CONTENT_ENCODING_PLAIN,
                sha,
                i64::try_from(raw_content.len()).unwrap_or(i64::MAX),
                fv,
                i64::from(spec.is_stub),
                spec.author_kind.as_str(),
                spec.author_key,
                spec.author_attempt,
                spec.timestamp,
            ],
        )?;
    }

    compress_previous_version(db, &existing.id, existing.current_version)?;
    let next_msg = spec.validated_msg.or(existing.source_message_id);
    db.execute(
        "UPDATE session_canvases
         SET title = ?1, language = ?2, entry_file = ?3, current_version = ?4,
             archived = 0, source_message_id = ?5, updated_at = ?6
         WHERE id = ?7",
        params![
            spec.title,
            spec.language,
            effective_entry,
            next_version,
            next_msg,
            spec.timestamp,
            existing.id,
        ],
    )?;
    prune_old_versions(db, &existing.id, next_version)?;

    let refreshed = load_summary_by_id(db, spec.root, spec.requirement, &existing.id)?
        .context("更新画布后无法读取记录")?;
    let detail = load_detail(db, refreshed, Some(next_version), None)?
        .context("更新画布后无法读取新版本内容")?;
    Ok((detail, true, next_file_version))
}

#[allow(clippy::too_many_arguments)]
fn upsert_canvas_single_file(
    db: &Connection,
    root: &str,
    requirement: &str,
    slug: &str,
    input: &UpsertCanvasInput,
    language: &Option<String>,
    change_note: &Option<String>,
    author_key: &str,
    validated_msg: Option<i64>,
    timestamp: i64,
) -> Result<CanvasDetail> {
    let raw_path = input
        .file_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("缺少字段 filePath")?;
    let target_path = normalize_canvas_virtual_path(raw_path)?;

    if let Some(existing) = load_summary_by_slug(db, root, requirement, slug)? {
        if let Some(req_kind) = input.kind {
            ensure!(
                req_kind == existing.kind,
                "不能通过单文件并发写入切换画布类型（当前为 {}，传入 {}）",
                existing.kind,
                req_kind
            );
        }
        let title = match input.title.as_deref() {
            Some(raw) => normalize_title(raw)?,
            None => existing.title.clone(),
        };
        let eff_lang = language.clone().or_else(|| existing.language.clone());
        let (detail, _, _) = persist_concurrent_single_file_change(
            db,
            &SingleFileWriteSpec {
                root,
                requirement,
                existing: &existing,
                target_path: &target_path,
                entry_override: input
                    .entry_file
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                new_content: input.content.as_deref(),
                delete_file: input.delete_file,
                is_stub: input.is_stub,
                expected_file_version: input.expected_file_version,
                fallback_canvas_version: None,
                title: &title,
                language: &eff_lang,
                change_note,
                author_kind: input.author_kind,
                author_key,
                author_attempt: input.author_attempt.as_deref(),
                validated_msg,
                timestamp,
            },
        )?;
        return Ok(detail);
    }

    ensure!(
        !input.delete_file,
        "画布 `{slug}` 尚不存在，无法删除文件 `{target_path}`"
    );
    let raw_content = input.content.as_deref().context("缺少字段 content")?;
    let kind = input.kind.context("创建画布时必须提供 kind")?;
    ensure!(
        kind.supports_multi_file(),
        "画布类型 '{kind}' 不支持多文件，仅 react/vue/html 支持多文件"
    );
    let title = normalize_title(input.title.as_deref().context("创建画布时必须提供 title")?)?;
    if let Some(expected_fv) = input.expected_file_version
        && expected_fv != 0
    {
        bail!(
            "ERR_CANVAS_VERSION_CONFLICT: 画布 `{slug}` 尚不存在，期望 fileVersion v{expected_fv} 无效"
        );
    }
    let entry_file = if let Some(raw_entry) = input
        .entry_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let norm = normalize_canvas_virtual_path(raw_entry)?;
        ensure!(
            norm == target_path,
            "新建单文件多文件画布时 entryFile ('{norm}') 必须与 filePath ('{target_path}') 一致"
        );
        norm
    } else {
        target_path.clone()
    };
    let single_files = vec![CanvasVirtualFile {
        path: target_path,
        content: raw_content.to_owned(),
        is_stub: input.is_stub,
    }];
    let batch_input = UpsertCanvasInput {
        slug: slug.to_owned(),
        title: Some(title),
        kind: Some(kind),
        language: language.clone(),
        entry_file: Some(entry_file),
        content: None,
        files: Some(single_files.clone()),
        file_path: None,
        expected_file_version: None,
        delete_file: false,
        is_stub: false,
        change_note: change_note.clone(),
        expected_version: input.expected_version,
        author_kind: input.author_kind,
        author_key: author_key.to_owned(),
        author_attempt: input.author_attempt.clone(),
        source_message_id: input.source_message_id,
    };
    upsert_canvas_batch_files(
        db,
        root,
        requirement,
        slug,
        &batch_input,
        &single_files,
        language,
        change_note,
        author_key,
        validated_msg,
        timestamp,
    )
}

/// Creates or updates a session canvas by `slug` with SVG sanitization, SHA-256 deduplication,
/// optimistic version locking, multi-file bundle support, file-level lock-free concurrency,
/// history compression, and version/count limits.
pub(crate) fn upsert_canvas(
    db: &Connection,
    root: &str,
    requirement: &str,
    input: &UpsertCanvasInput,
) -> Result<CanvasDetail> {
    ensure_session_in_root(db, root, requirement)?;
    let slug = normalize_slug(&input.slug)?;
    let language = normalize_optional_field(input.language.as_deref(), MAX_LANGUAGE_CHARS, "语言标识")?;
    let change_note =
        normalize_optional_field(input.change_note.as_deref(), MAX_CHANGE_NOTE_CHARS, "变更说明")?;
    let author_key = input.author_key.trim();
    ensure!(!author_key.is_empty(), "画布作者标识不能为空");
    let timestamp = now();
    let validated_msg = validate_source_message(db, requirement, input.source_message_id)?;

    if let Some(files) = input.files.as_deref() {
        return upsert_canvas_batch_files(
            db,
            root,
            requirement,
            &slug,
            input,
            files,
            &language,
            &change_note,
            author_key,
            validated_msg,
            timestamp,
        );
    }

    if input.file_path.is_some() || input.delete_file {
        return upsert_canvas_single_file(
            db,
            root,
            requirement,
            &slug,
            input,
            &language,
            &change_note,
            author_key,
            validated_msg,
            timestamp,
        );
    }

    let raw_content = input.content.as_deref().context("缺少字段 content")?;

    if let Some(existing) = load_summary_by_slug(db, root, requirement, &slug)? {
        check_canvas_version(&existing, input.expected_version, input.author_kind)?;
        let kind = input.kind.unwrap_or(existing.kind);
        let title = match input.title.as_deref() {
            Some(raw) => normalize_title(raw)?,
            None => existing.title.clone(),
        };
        let eff_lang = language.or_else(|| existing.language.clone());
        let final_content = prepare_validated_content(kind, input.author_kind, raw_content)?;
        let (detail, _) = persist_existing_canvas_version(
            db,
            &ExistingCanvasVersionWrite {
                root,
                requirement,
                existing: &existing,
                kind,
                title: &title,
                language: &eff_lang,
                final_content: &final_content,
                change_note: &change_note,
                author_kind: input.author_kind,
                author_key,
                author_attempt: input.author_attempt.as_deref(),
                validated_msg,
                timestamp,
            },
        )?;
        return Ok(detail);
    }

    let title = normalize_title(input.title.as_deref().context("创建画布时必须提供 title")?)?;
    let kind = input.kind.context("创建画布时必须提供 kind")?;
    let final_content = prepare_validated_content(kind, input.author_kind, raw_content)?;
    let content_sha = sha256_hex(final_content.as_bytes());

    if let Some(expected) = input.expected_version
        && expected != 0
    {
        bail!("ERR_CANVAS_VERSION_CONFLICT: 画布 `{slug}` 尚不存在，期望版本 v{expected} 无效");
    }
    ensure!(
        active_canvas_count(db, requirement)? < CANVAS_MAX_ACTIVE_PER_SESSION,
        "ERR_CANVAS_LIMIT_EXCEEDED: 单会话活跃画布数已达上限 ({CANVAS_MAX_ACTIVE_PER_SESSION})"
    );

    let canvas_id = new_uuid();
    db.execute(
        "INSERT INTO session_canvases(
            id, root, requirement, slug, title, kind, language, current_version,
            pinned, archived, created_by_kind, created_by_key, source_message_id,
            created_at, updated_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, 0, 0, ?8, ?9, ?10, ?11, ?11)",
        params![
            canvas_id,
            root,
            requirement,
            slug,
            title,
            kind.as_str(),
            language,
            input.author_kind.as_str(),
            author_key,
            validated_msg,
            timestamp,
        ],
    )?;
    db.execute(
        "INSERT INTO session_canvas_versions(
            canvas_id, version, content, content_encoding, content_sha256,
            change_note, author_kind, author_key, author_attempt, created_at
         ) VALUES(?1, 1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            canvas_id,
            final_content,
            CANVAS_CONTENT_ENCODING_PLAIN,
            content_sha,
            change_note,
            input.author_kind.as_str(),
            author_key,
            input.author_attempt.as_deref(),
            timestamp,
        ],
    )?;

    let created = load_summary_by_id(db, root, requirement, &canvas_id)?
        .context("创建画布后无法读取记录")?;
    load_detail(db, created, Some(1), None)?.context("创建画布后无法读取初始版本")
}

/// Applies atomic non-overlapping edits to an existing canvas version (either whole/single-file via
/// `expected_version >= 1`, or lock-free file-level concurrent patch via `file_path` +
/// `expected_file_version`), persisting the patched version with full validation, SHA-256
/// deduplication, history compression, and 32-version retention.
pub(crate) fn patch_canvas(
    db: &Connection,
    root: &str,
    requirement: &str,
    input: &PatchCanvasInput,
) -> Result<CanvasPatchResult> {
    ensure_session_in_root(db, root, requirement)?;
    let needle = input.id_or_slug.trim();
    ensure!(!needle.is_empty(), "必须提供 canvasId 或 slug");
    let author_key = input.author_key.trim();
    ensure!(!author_key.is_empty(), "画布作者标识不能为空");
    let change_note =
        normalize_optional_field(input.change_note.as_deref(), MAX_CHANGE_NOTE_CHARS, "变更说明")?;

    let existing = load_summary_by_id_or_slug(db, root, requirement, needle)?
        .context("目标画布不存在或不属于当前会话")?;
    let title = match input.title.as_deref() {
        Some(raw) => normalize_title(raw)?,
        None => existing.title.clone(),
    };
    let language = match input.language.as_deref() {
        Some(raw) => normalize_optional_field(Some(raw), MAX_LANGUAGE_CHARS, "语言标识")?,
        None => existing.language.clone(),
    };
    let timestamp = now();
    let validated_msg = validate_source_message(db, requirement, input.source_message_id)?;

    let requested_file = input
        .file_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_canvas_virtual_path)
        .transpose()?;
    let existing_is_multifile = existing.file_count.unwrap_or(0) > 0;

    if let Some(target_path) = requested_file {
        ensure!(
            existing.kind.supports_multi_file(),
            "画布类型 '{}' 不支持多文件虚拟路径",
            existing.kind
        );
        if let Some(efv) = input.expected_file_version {
            ensure!(
                efv >= 1,
                "ERR_CANVAS_VERSION_CONFLICT: expectedFileVersion 必须 >= 1"
            );
        }
        if let Some(ev) = input.expected_version {
            ensure!(
                ev >= 1,
                "ERR_CANVAS_VERSION_CONFLICT: expectedVersion 必须 >= 1"
            );
        }
        let default_entry = resolve_default_entry_for_existing(&existing)?;
        let current_metas = load_version_file_metas(db, &existing.id, existing.current_version)?;
        let prev_meta_owned = if current_metas.is_empty() && target_path == default_entry {
            Some(StoredFileMeta {
                path: default_entry.clone(),
                content_sha256: String::new(),
                bytes: 0,
                file_version: 1,
                is_stub: false,
                author_kind: existing.created_by_kind,
                author_key: existing.created_by_key.clone(),
                author_attempt: None,
                updated_at: existing.updated_at,
            })
        } else {
            current_metas.into_iter().find(|m| m.path == target_path)
        };
        let Some(prev_meta) = prev_meta_owned.as_ref() else {
            bail!(
                "画布 `{}` 中不存在虚拟文件 `{target_path}`",
                existing.slug
            );
        };
        if input.expected_file_version.is_some() || input.expected_version.is_none() {
            check_file_version_conflict(
                &existing.slug,
                &target_path,
                Some(prev_meta),
                input.expected_file_version,
                input.author_kind,
                false,
            )?;
        } else if let Some(expected_ver) = input.expected_version {
            check_canvas_version(&existing, Some(expected_ver), input.author_kind)?;
        }
        let base_content = if let Some(file) =
            load_single_version_file(db, &existing.id, existing.current_version, &target_path)?
        {
            file.content
        } else if !existing_is_multifile && target_path == default_entry {
            load_version_content(db, &existing.id, existing.current_version)?
                .context("无法读取画布当前版本内容")?
                .0
        } else {
            bail!(
                "画布 `{}` 中不存在虚拟文件 `{target_path}`",
                existing.slug
            );
        };
        let applied = apply_canvas_patch_edits(&base_content, &input.edits)?;
        let hunks = compute_line_diff_hunks(&base_content, &applied.content);
        let total_lines = count_canvas_lines(&applied.content);
        let (detail, version_bumped, file_version) = persist_concurrent_single_file_change(
            db,
            &SingleFileWriteSpec {
                root,
                requirement,
                existing: &existing,
                target_path: &target_path,
                entry_override: None,
                new_content: Some(&applied.content),
                delete_file: false,
                is_stub: false,
                expected_file_version: input.expected_file_version,
                fallback_canvas_version: input.expected_version,
                title: &title,
                language: &language,
                change_note: &change_note,
                author_kind: input.author_kind,
                author_key,
                author_attempt: input.author_attempt.as_deref(),
                validated_msg,
                timestamp,
            },
        )?;
        return Ok(CanvasPatchResult {
            detail,
            base_version: existing.current_version,
            file_path: Some(target_path),
            file_version,
            total_lines,
            applied_edits: applied.applied_edits,
            replacement_count: applied.replacement_count,
            changed: version_bumped,
            hunks,
        });
    }

    let expected_version = input
        .expected_version
        .filter(|&v| v >= 1)
        .context("ERR_CANVAS_VERSION_CONFLICT: patch 操作必须提供 >= 1 的 expectedVersion")?;
    check_canvas_version(&existing, Some(expected_version), input.author_kind)?;

    if existing_is_multifile {
        let entry_path = resolve_default_entry_for_existing(&existing)?;
        let base_content =
            load_single_version_file(db, &existing.id, existing.current_version, &entry_path)?
                .map(|f| f.content)
                .or_else(|| {
                    load_version_content(db, &existing.id, existing.current_version)
                        .ok()
                        .flatten()
                        .map(|(c, _)| c)
                })
                .context("无法读取画布入口文件内容")?;
        let applied = apply_canvas_patch_edits(&base_content, &input.edits)?;
        let hunks = compute_line_diff_hunks(&base_content, &applied.content);
        let total_lines = count_canvas_lines(&applied.content);
        let (detail, version_bumped, file_version) = persist_concurrent_single_file_change(
            db,
            &SingleFileWriteSpec {
                root,
                requirement,
                existing: &existing,
                target_path: &entry_path,
                entry_override: None,
                new_content: Some(&applied.content),
                delete_file: false,
                is_stub: false,
                expected_file_version: None,
                fallback_canvas_version: Some(expected_version),
                title: &title,
                language: &language,
                change_note: &change_note,
                author_kind: input.author_kind,
                author_key,
                author_attempt: input.author_attempt.as_deref(),
                validated_msg,
                timestamp,
            },
        )?;
        return Ok(CanvasPatchResult {
            detail,
            base_version: existing.current_version,
            file_path: Some(entry_path),
            file_version,
            total_lines,
            applied_edits: applied.applied_edits,
            replacement_count: applied.replacement_count,
            changed: version_bumped,
            hunks,
        });
    }

    let (base_content, _) = load_version_content(db, &existing.id, existing.current_version)?
        .context("无法读取画布当前版本内容")?;
    let applied = apply_canvas_patch_edits(&base_content, &input.edits)?;
    let final_content =
        prepare_validated_content(existing.kind, input.author_kind, &applied.content)?;
    let hunks = compute_line_diff_hunks(&base_content, &final_content);
    let total_lines = count_canvas_lines(&final_content);

    let (detail, version_bumped) = persist_existing_canvas_version(
        db,
        &ExistingCanvasVersionWrite {
            root,
            requirement,
            existing: &existing,
            kind: existing.kind,
            title: &title,
            language: &language,
            final_content: &final_content,
            change_note: &change_note,
            author_kind: input.author_kind,
            author_key,
            author_attempt: input.author_attempt.as_deref(),
            validated_msg,
            timestamp,
        },
    )?;

    Ok(CanvasPatchResult {
        detail,
        base_version: existing.current_version,
        file_path: None,
        file_version: None,
        total_lines,
        applied_edits: applied.applied_edits,
        replacement_count: applied.replacement_count,
        changed: version_bumped,
        hunks,
    })
}

/// Applies a lifecycle action (`pin`, `unpin`, `archive`, `restore_archive`, `restore_version`, `delete`).
pub(crate) fn apply_canvas_action(
    db: &Connection,
    root: &str,
    requirement: &str,
    canvas_id: &str,
    action: CanvasAction,
    version: Option<i64>,
) -> Result<CanvasActionResult> {
    ensure_session_in_root(db, root, requirement)?;
    let existing = load_summary_by_id(db, root, requirement, canvas_id.trim())?
        .context("画布不存在或不属于当前会话")?;
    let timestamp = now();

    match action {
        CanvasAction::Pin | CanvasAction::Unpin => {
            let pinned = i64::from(action == CanvasAction::Pin);
            db.execute(
                "UPDATE session_canvases SET pinned = ?1, updated_at = ?2 WHERE id = ?3",
                params![pinned, timestamp, existing.id],
            )?;
        }
        CanvasAction::Archive => {
            db.execute(
                "UPDATE session_canvases SET archived = 1, pinned = 0, updated_at = ?1 WHERE id = ?2",
                params![timestamp, existing.id],
            )?;
        }
        CanvasAction::RestoreArchive => {
            if existing.archived {
                ensure!(
                    active_canvas_count(db, requirement)? < CANVAS_MAX_ACTIVE_PER_SESSION,
                    "ERR_CANVAS_LIMIT_EXCEEDED: 单会话活跃画布数已达上限 ({CANVAS_MAX_ACTIVE_PER_SESSION})"
                );
                db.execute(
                    "UPDATE session_canvases SET archived = 0, updated_at = ?1 WHERE id = ?2",
                    params![timestamp, existing.id],
                )?;
            }
        }
        CanvasAction::RestoreVersion => {
            let target_ver = version.context("恢复历史版本时必须提供 version")?;
            ensure!(target_ver >= 1, "版本号无效");
            let (restored_content, restored_sha) =
                load_version_content(db, &existing.id, target_ver)?
                    .with_context(|| format!("找不到画布版本 v{target_ver}"))?;
            let restored_files = load_version_files(
                db,
                &existing.id,
                target_ver,
                existing.entry_file.as_deref(),
            )?;
            let next_entry_file = if restored_files.is_empty() {
                None
            } else {
                existing
                    .entry_file
                    .as_deref()
                    .filter(|ep| restored_files.iter().any(|f| f.summary.path == *ep))
                    .or_else(|| {
                        existing
                            .kind
                            .default_entry_file()
                            .filter(|ep| restored_files.iter().any(|f| f.summary.path == *ep))
                    })
                    .or_else(|| restored_files.first().map(|f| f.summary.path.as_str()))
                    .map(str::to_owned)
            };
            let next_version = existing.current_version + 1;
            let note = format!("恢复自 v{target_ver}");
            db.execute(
                "INSERT INTO session_canvas_versions(
                    canvas_id, version, content, content_encoding, content_sha256,
                    change_note, author_kind, author_key, author_attempt, created_at
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'user', 'user', NULL, ?7)",
                params![
                    existing.id,
                    next_version,
                    restored_content,
                    CANVAS_CONTENT_ENCODING_PLAIN,
                    restored_sha,
                    note,
                    timestamp,
                ],
            )?;
            if !restored_files.is_empty() {
                let mut file_stmt = db.prepare_cached(
                    "INSERT INTO session_canvas_version_files(
                        canvas_id, version, path, content, content_encoding, content_sha256,
                        bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
                     ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'user', 'user', NULL, ?10)",
                )?;
                for f in &restored_files {
                    file_stmt.execute(params![
                        existing.id,
                        next_version,
                        f.summary.path,
                        f.content,
                        CANVAS_CONTENT_ENCODING_PLAIN,
                        f.summary.content_sha256,
                        i64::try_from(f.content.len()).unwrap_or(i64::MAX),
                        f.summary.file_version,
                        i64::from(f.summary.is_stub),
                        timestamp,
                    ])?;
                }
            }
            compress_previous_version(db, &existing.id, existing.current_version)?;
            db.execute(
                "UPDATE session_canvases SET entry_file = ?1, current_version = ?2, updated_at = ?3 WHERE id = ?4",
                params![next_entry_file, next_version, timestamp, existing.id],
            )?;
            prune_old_versions(db, &existing.id, next_version)?;
        }
        CanvasAction::Delete => {
            db.execute("DELETE FROM session_canvases WHERE id = ?1", [&existing.id])?;
            return Ok(CanvasActionResult {
                ok: true,
                canvas: None,
            });
        }
    }

    let updated = load_summary_by_id(db, root, requirement, &existing.id)?;
    Ok(CanvasActionResult {
        ok: true,
        canvas: updated,
    })
}

/// Binds `source_message_id` for the specified canvases within `requirement` without refreshing
/// `updated_at`, returning `Ok(0)` when `canvas_ids` is empty or `message_id` does not belong to
/// `requirement`.
pub(crate) fn bind_canvases_source_message(
    db: &Connection,
    requirement: &str,
    canvas_ids: &[String],
    message_id: i64,
) -> Result<usize> {
    if canvas_ids.is_empty() {
        return Ok(0);
    }
    let Some(valid_message_id) = validate_source_message(db, requirement, Some(message_id))? else {
        return Ok(0);
    };

    let mut seen = HashSet::with_capacity(canvas_ids.len());
    let mut stmt = db.prepare_cached(
        "UPDATE session_canvases
         SET source_message_id = ?1
         WHERE requirement = ?2 AND id = ?3",
    )?;
    let mut updated = 0usize;
    for raw_id in canvas_ids {
        let canvas_id = raw_id.trim();
        if canvas_id.is_empty() || !seen.insert(canvas_id) {
            continue;
        }
        updated += stmt.execute(params![valid_message_id, requirement, canvas_id])?;
    }
    Ok(updated)
}

fn is_git_segment(segment: &str) -> bool {
    segment
        .trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(".git")
}

fn is_git_internal_relative(base: &Path, target: &Path) -> bool {
    let mut base_it = base.components();
    let mut target_it = target.components();
    for b_comp in &mut base_it {
        let Some(t_comp) = target_it.next() else {
            return false;
        };
        #[cfg(windows)]
        let matched = b_comp.as_os_str().eq_ignore_ascii_case(t_comp.as_os_str());
        #[cfg(not(windows))]
        let matched = b_comp == t_comp;
        if !matched {
            return false;
        }
    }
    target_it.any(|part| {
        matches!(
            part,
            Component::Normal(name) if name.to_str().is_some_and(is_git_segment)
        )
    })
}

fn resolve_export_path_within_repo(
    canon_root: &Path,
    path: &Path,
    norm_rel: &str,
    canonicalize_err: &str,
) -> Result<PathBuf> {
    let resolved = files::canonicalize_local_path(path)
        .with_context(|| format!("{canonicalize_err}: {norm_rel}"))?;
    ensure!(
        files::canonical_path_within(canon_root, &resolved),
        "导出路径位于仓库外: {norm_rel}"
    );
    ensure!(
        !is_git_internal_relative(canon_root, &resolved),
        "禁止导出到 .git 目录: {norm_rel}"
    );
    Ok(resolved)
}

/// Validates and normalizes a repository-relative canvas export path into forward-slash form.
pub(crate) fn normalize_export_relative_path(raw: &str) -> Result<String> {
    ensure!(
        !raw.chars().any(char::is_control),
        "导出路径不能包含控制字符"
    );
    let trimmed = raw.trim();
    ensure!(!trimmed.is_empty(), "导出路径不能为空");
    ensure!(
        !trimmed.starts_with('/') && !trimmed.starts_with('\\'),
        "导出路径必须为仓库内相对路径"
    );
    ensure!(
        !trimmed.ends_with('/') && !trimmed.ends_with('\\'),
        "导出路径必须指向文件而非目录"
    );
    let bytes = trimmed.as_bytes();
    ensure!(
        !(bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'),
        "导出路径必须为仓库内相对路径"
    );
    ensure!(
        !trimmed.split(['/', '\\']).any(|seg| seg == ".."),
        "导出路径不能包含上级目录跳转"
    );

    let normalized = trimmed.replace('\\', "/");
    let mut parts = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_str().context("导出路径包含无效 UTF-8")?;
                ensure!(!s.is_empty(), "导出路径无效");
                ensure!(!is_git_segment(s), "禁止导出到 .git 目录");
                #[cfg(windows)]
                ensure!(!s.contains(':'), "导出路径包含非法字符");
                parts.push(s);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("导出路径必须为仓库内相对路径: {raw}");
            }
        }
    }
    ensure!(!parts.is_empty(), "导出路径无效");
    Ok(parts.join("/"))
}

/// Validates and normalizes a repository-relative directory path for batch multi-file export.
pub(crate) fn normalize_export_dir_relative_path(raw: &str) -> Result<String> {
    ensure!(
        !raw.chars().any(char::is_control),
        "导出目录路径不能包含控制字符"
    );
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    ensure!(!trimmed.is_empty(), "导出目录路径不能为空");
    normalize_export_relative_path(trimmed)
}

fn validate_export_file_target(
    canon_root: &Path,
    norm_rel: &str,
    overwrite: bool,
) -> Result<(PathBuf, PathBuf, bool, Option<PathBuf>)> {
    let rel = Path::new(norm_rel);
    let mut cur = canon_root.to_path_buf();
    let mut parent_exists = true;
    if let Some(parent_rel) = rel.parent()
        && !parent_rel.as_os_str().is_empty()
    {
        for comp in parent_rel.components() {
            let Component::Normal(seg) = comp else {
                bail!("导出路径必须为仓库内相对路径: {norm_rel}");
            };
            cur.push(seg);
            if !parent_exists {
                continue;
            }
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    let is_symlink = meta.file_type().is_symlink();
                    if !is_symlink {
                        ensure!(meta.is_dir(), "导出父路径不是目录: {norm_rel}");
                    }
                    let err_prefix = if is_symlink {
                        "导出父路径符号链接无效"
                    } else {
                        "无法解析导出父目录"
                    };
                    let resolved =
                        resolve_export_path_within_repo(canon_root, &cur, norm_rel, err_prefix)?;
                    if is_symlink {
                        ensure!(resolved.is_dir(), "导出父路径不是目录: {norm_rel}");
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    parent_exists = false;
                }
                Err(err) => {
                    return Err(err).with_context(|| format!("无法访问导出父目录: {norm_rel}"));
                }
            }
        }
    }

    let file_name = rel.file_name().context("导出路径无效")?;
    let target = cur.join(file_name);
    let mut existing_canon_target = None;
    if parent_exists {
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                let is_symlink = meta.file_type().is_symlink();
                if !is_symlink {
                    ensure!(!meta.is_dir(), "导出目标路径是目录而非文件: {norm_rel}");
                }
                let err_prefix = if is_symlink {
                    "导出目标符号链接无效或逃逸仓库根目录"
                } else {
                    "无法解析导出目标路径"
                };
                let resolved =
                    resolve_export_path_within_repo(canon_root, &target, norm_rel, err_prefix)?;
                if is_symlink {
                    ensure!(
                        !fs::metadata(&resolved)?.is_dir(),
                        "导出目标路径是目录而非文件: {norm_rel}"
                    );
                }
                if !overwrite {
                    bail!("ERR_CANVAS_EXPORT_EXISTS: 文件已存在: {norm_rel}");
                }
                existing_canon_target = Some(resolved);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| format!("无法访问导出目标路径: {norm_rel}"));
            }
        }
    }

    Ok((cur, target, parent_exists, existing_canon_target))
}

fn write_validated_export_file(
    canon_root: &Path,
    norm_rel: &str,
    bytes: &[u8],
    overwrite: bool,
) -> Result<PathBuf> {
    let (parent_dir, target, parent_exists, existing_canon_target) =
        validate_export_file_target(canon_root, norm_rel, overwrite)?;

    if !parent_exists {
        fs::create_dir_all(&parent_dir).with_context(|| format!("无法创建导出父目录: {norm_rel}"))?;
        if let Some(parent_rel) = Path::new(norm_rel).parent()
            && !parent_rel.as_os_str().is_empty()
        {
            resolve_export_path_within_repo(
                canon_root,
                &parent_dir,
                norm_rel,
                "无法解析导出父目录",
            )?;
        }
    }

    if overwrite {
        fs::write(&target, bytes).with_context(|| format!("无法写入导出文件: {norm_rel}"))?;
    } else {
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                bail!("ERR_CANVAS_EXPORT_EXISTS: 文件已存在: {norm_rel}");
            }
            Err(err) => {
                return Err(err).with_context(|| format!("无法创建导出文件: {norm_rel}"));
            }
        };
        file.write_all(bytes)
            .with_context(|| format!("无法写入导出文件: {norm_rel}"))?;
    }

    Ok(existing_canon_target
        .unwrap_or_else(|| files::canonicalize_local_path(&target).unwrap_or(target)))
}

fn default_single_export_filename(detail: &CanvasDetail) -> String {
    if let Some(entry) = detail
        .summary
        .entry_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return entry.to_owned();
    }
    if let Some(def) = detail.summary.kind.default_entry_file() {
        return def.to_owned();
    }
    let ext = match detail.summary.kind {
        CanvasKind::Markdown => "md",
        CanvasKind::Svg => "svg",
        CanvasKind::Chart => "json",
        CanvasKind::Mermaid => "mmd",
        CanvasKind::Code => "txt",
        CanvasKind::Html => "html",
        CanvasKind::React => "tsx",
        CanvasKind::Vue => "vue",
    };
    let stem = detail
        .summary
        .slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();
    let clean = stem.trim_matches('-');
    let base = if clean.is_empty() { "canvas" } else { clean };
    format!("{base}.{ext}")
}

/// Writes `detail`'s UTF-8 content to `relative_path` inside `root`, rejecting symlink escapes,
/// `.git` targets, and existing targets when `overwrite` is false (`ERR_CANVAS_EXPORT_EXISTS:`).
#[allow(dead_code)]
pub(crate) fn export_canvas_detail_to_repo(
    root: &str,
    detail: &CanvasDetail,
    relative_path: &str,
    overwrite: bool,
) -> Result<CanvasExportRepoResult> {
    export_canvas_detail_to_repo_with_options(root, detail, relative_path, None, false, overwrite)
}

/// Exports either a single canvas file (entry or specific `file_path`) or the entire multi-file
/// virtual directory tree (`export_all = true`) into `root/relative_path`, enforcing symlink,
/// `.git`, and overwrite guards across all target files.
pub(crate) fn export_canvas_detail_to_repo_with_options(
    root: &str,
    detail: &CanvasDetail,
    relative_path: &str,
    file_path: Option<&str>,
    export_all: bool,
    overwrite: bool,
) -> Result<CanvasExportRepoResult> {
    ensure!(
        !(export_all && file_path.is_some()),
        "exportAll 与 filePath 不能同时指定"
    );
    let root_path = Path::new(root);
    ensure!(root_path.is_absolute(), "仓库根目录必须是绝对路径");
    let canon_root = files::canonicalize_local_path(root_path)
        .with_context(|| format!("无法访问仓库根目录 {root}"))?;
    ensure!(canon_root.is_dir(), "仓库根目录不存在或不是目录");

    if export_all {
        let norm_dir = normalize_export_dir_relative_path(relative_path)?;
        let entries: Vec<(String, &[u8])> = match detail.files.as_deref() {
            Some(files) if !files.is_empty() => files
                .iter()
                .map(|f| {
                    let vpath = normalize_canvas_virtual_path(&f.summary.path)?;
                    let full_rel = normalize_export_relative_path(&format!("{norm_dir}/{vpath}"))?;
                    Ok((full_rel, f.content.as_bytes()))
                })
                .collect::<Result<Vec<_>>>()?,
            _ => {
                let single_name = default_single_export_filename(detail);
                let full_rel =
                    normalize_export_relative_path(&format!("{norm_dir}/{single_name}"))?;
                vec![(full_rel, detail.content.as_bytes())]
            }
        };

        // Pre-flight validate all targets before writing so partial exports do not occur on conflicts.
        for (full_rel, _) in &entries {
            let _ = validate_export_file_target(&canon_root, full_rel, overwrite)?;
        }

        let mut total_bytes = 0usize;
        let mut exported_files = Vec::with_capacity(entries.len());
        for (full_rel, bytes) in entries {
            let _ = write_validated_export_file(&canon_root, &full_rel, bytes, overwrite)?;
            total_bytes = total_bytes.saturating_add(bytes.len());
            exported_files.push(full_rel);
        }

        let dir_target = canon_root.join(&norm_dir);
        let canon_dir = files::canonicalize_local_path(&dir_target).unwrap_or(dir_target);
        return Ok(CanvasExportRepoResult {
            ok: true,
            canvas_id: detail.summary.id.clone(),
            version: detail.version,
            relative_path: norm_dir,
            path: canon_dir.to_string_lossy().into_owned(),
            bytes: total_bytes,
            file_count: Some(exported_files.len()),
            exported_files: Some(exported_files),
        });
    }

    let norm_rel = normalize_export_relative_path(relative_path)?;
    let bytes: &[u8] = if let Some(raw_fp) = file_path.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_fp = normalize_canvas_virtual_path(raw_fp)?;
        if let Some(files) = detail.files.as_deref() {
            files
                .iter()
                .find(|f| f.summary.path == norm_fp)
                .map(|f| f.content.as_bytes())
                .with_context(|| format!("画布中不存在虚拟文件: {norm_fp}"))?
        } else {
            let default_entry = detail
                .summary
                .entry_file
                .as_deref()
                .or_else(|| detail.summary.kind.default_entry_file());
            ensure!(
                default_entry == Some(norm_fp.as_str()),
                "画布中不存在虚拟文件: {norm_fp}"
            );
            detail.content.as_bytes()
        }
    } else {
        detail.content.as_bytes()
    };

    let canon_target = write_validated_export_file(&canon_root, &norm_rel, bytes, overwrite)?;
    Ok(CanvasExportRepoResult {
        ok: true,
        canvas_id: detail.summary.id.clone(),
        version: detail.version,
        relative_path: norm_rel,
        path: canon_target.to_string_lossy().into_owned(),
        bytes: bytes.len(),
        file_count: None,
        exported_files: None,
    })
}

/// Sanitizes and caches a Mermaid-rendered SVG under `sha256(source + ':' + theme)`.
pub(crate) fn cache_rendered_svg(
    db: &Connection,
    root: &str,
    requirement: &str,
    canvas_id: &str,
    version: i64,
    theme: CanvasTheme,
    raw_svg: &str,
) -> Result<String> {
    ensure_session_in_root(db, root, requirement)?;
    let existing = load_summary_by_id(db, root, requirement, canvas_id.trim())?
        .context("画布不存在或不属于当前会话")?;
    ensure!(version >= 1, "版本号无效");
    let (source_content, _) = load_version_content(db, &existing.id, version)?
        .with_context(|| format!("找不到画布版本 v{version}"))?;
    ensure!(
        raw_svg.len() <= CANVAS_MAX_CONTENT_BYTES,
        "缓存 SVG 超过 512 KiB 上限"
    );
    let sanitized = sanitize_svg(raw_svg);
    ensure!(!sanitized.svg.is_empty(), "缓存 SVG 净化后为空");
    ensure!(
        sanitized.svg.len() <= CANVAS_MAX_CONTENT_BYTES,
        "净化后的缓存 SVG 超过 512 KiB 上限"
    );

    let cache_key = canvas_render_cache_key(&source_content, theme);
    let timestamp = now();
    db.execute(
        "INSERT OR REPLACE INTO session_canvas_render_cache(
            cache_key, canvas_id, version, theme, svg, updated_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            cache_key,
            existing.id,
            version,
            theme.as_str(),
            sanitized.svg,
            timestamp,
        ],
    )?;
    Ok(sanitized.svg)
}

/// Reads the persisted cross-version `ui_state` JSON object for one canvas.
pub(crate) fn get_canvas_ui_state(
    db: &Connection,
    root: &str,
    requirement: &str,
    canvas_id: &str,
) -> Result<CanvasStateResult> {
    ensure_session_in_root(db, root, requirement)?;
    let existing = load_summary_by_id(db, root, requirement, canvas_id.trim())?
        .context("画布不存在或不属于当前会话")?;
    let ui_state = load_ui_state_by_id(db, &existing.id)?;
    Ok(CanvasStateResult {
        ok: true,
        canvas_id: existing.id,
        ui_state,
    })
}

/// Merges, replaces, or clears `session_canvases.ui_state` via `avaloon_canvas::merge_canvas_ui_state`
/// without incrementing `current_version`.
pub(crate) fn set_canvas_ui_state(
    db: &Connection,
    root: &str,
    requirement: &str,
    canvas_id: &str,
    patch: &Value,
    replace: bool,
) -> Result<CanvasStateResult> {
    ensure_session_in_root(db, root, requirement)?;
    let existing = load_summary_by_id(db, root, requirement, canvas_id.trim())?
        .context("画布不存在或不属于当前会话")?;
    let current = load_ui_state_by_id(db, &existing.id)?;
    let next = merge_canvas_ui_state(current.as_ref(), patch, replace)?;
    let serialized = match &next {
        Some(value) => {
            let raw = serde_json::to_string(value).context("画布状态序列化失败")?;
            ensure!(
                raw.len() <= CANVAS_UI_STATE_MAX_BYTES,
                "画布状态超过 64 KiB 上限"
            );
            Some(raw)
        }
        None => None,
    };
    db.execute(
        "UPDATE session_canvases SET ui_state = ?1 WHERE id = ?2",
        params![serialized, existing.id],
    )?;
    Ok(CanvasStateResult {
        ok: true,
        canvas_id: existing.id,
        ui_state: next,
    })
}

/// Exports all canvases and version rows (including multi-file virtual files and `entryFile`)
/// belonging to `requirement` for cross-PC handoff.
pub(crate) fn export_session_canvases(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<ExportedCanvas>> {
    let mut canvas_stmt = db.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS}, c.ui_state FROM session_canvases c
         WHERE c.requirement = ?1
         ORDER BY c.created_at ASC, c.id ASC"
    ))?;
    let summaries = canvas_stmt
        .query_map([requirement], |r| {
            let summary = summary_from_row(r)?;
            let ui_state_raw: Option<String> = r.get(16)?;
            Ok((summary, parse_stored_ui_state(ui_state_raw)))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut ver_stmt = db.prepare_cached(
        "SELECT version, content, content_encoding, content_sha256, change_note,
                author_kind, author_key, author_attempt, created_at
         FROM session_canvas_versions
         WHERE canvas_id = ?1
         ORDER BY version ASC",
    )?;
    let mut file_stmt = db.prepare_cached(
        "SELECT path, content, content_encoding, content_sha256, bytes, file_version,
                is_stub, author_kind, author_key, author_attempt, updated_at
         FROM session_canvas_version_files
         WHERE canvas_id = ?1 AND version = ?2",
    )?;
    let mut out = Vec::with_capacity(summaries.len());
    for (summary, ui_state) in summaries {
        let mut versions = ver_stmt
            .query_map([&summary.id], |r| {
                let author_raw: String = r.get(5)?;
                let author_kind =
                    CanvasAuthorKind::from_str(&author_raw).unwrap_or(CanvasAuthorKind::User);
                Ok(ExportedCanvasVersion {
                    version: r.get(0)?,
                    content: r.get(1)?,
                    content_encoding: r.get(2)?,
                    content_sha256: r.get(3)?,
                    change_note: r.get(4)?,
                    author_kind,
                    author_key: r.get(6)?,
                    author_attempt: r.get(7)?,
                    created_at: r.get(8)?,
                    files: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for ver in &mut versions {
            let mut files = file_stmt
                .query_map(params![&summary.id, ver.version], |r| {
                    let author_raw: String = r.get(7)?;
                    let author_kind =
                        CanvasAuthorKind::from_str(&author_raw).unwrap_or(CanvasAuthorKind::User);
                    let bytes_raw: i64 = r.get(4)?;
                    Ok(ExportedCanvasFile {
                        path: r.get(0)?,
                        content: r.get(1)?,
                        content_encoding: r.get(2)?,
                        content_sha256: r.get(3)?,
                        bytes: usize::try_from(bytes_raw).unwrap_or(0),
                        file_version: r.get(5)?,
                        is_stub: r.get::<_, i64>(6)? != 0,
                        author_kind,
                        author_key: r.get(8)?,
                        author_attempt: r.get(9)?,
                        updated_at: r.get(10)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            files.sort_by(|a, b| {
                compare_canvas_file_paths(&a.path, &b.path, summary.entry_file.as_deref())
            });
            ver.files = files;
        }
        out.push(ExportedCanvas {
            id: summary.id,
            slug: summary.slug,
            title: summary.title,
            kind: summary.kind,
            language: summary.language,
            entry_file: summary.entry_file,
            current_version: summary.current_version,
            pinned: summary.pinned,
            archived: summary.archived,
            created_by_kind: summary.created_by_kind,
            created_by_key: summary.created_by_key,
            source_message_id: summary.source_message_id,
            created_at: summary.created_at,
            updated_at: summary.updated_at,
            ui_state,
            versions,
        });
    }
    Ok(out)
}

/// Imports canvases exported during cross-PC handoff, remapping `source_message_id`, preserving
/// `entryFile` and versioned multi-file bundles, and ensuring the current version is stored
/// uncompressed for FTS5 indexing.
pub(crate) fn import_session_canvases(
    db: &Connection,
    root: &str,
    requirement: &str,
    canvases: &[ExportedCanvas],
    message_ids: &HashMap<i64, i64>,
) -> Result<()> {
    let mut canvas_stmt = db.prepare_cached(
        "INSERT INTO session_canvases(
            id, root, requirement, slug, title, kind, language, entry_file, current_version,
            pinned, archived, created_by_kind, created_by_key, source_message_id,
            created_at, updated_at, ui_state
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
    )?;
    let mut ver_stmt = db.prepare_cached(
        "INSERT INTO session_canvas_versions(
            canvas_id, version, content, content_encoding, content_sha256,
            change_note, author_kind, author_key, author_attempt, created_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    let mut file_stmt = db.prepare_cached(
        "INSERT INTO session_canvas_version_files(
            canvas_id, version, path, content, content_encoding, content_sha256,
            bytes, file_version, is_stub, author_kind, author_key, author_attempt, updated_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )?;

    for item in canvases {
        let slug = normalize_slug(&item.slug)?;
        let title = normalize_title(&item.title)?;
        let author_key = item.created_by_key.trim();
        ensure!(!author_key.is_empty(), "迁移画布缺少 createdByKey");
        ensure!(item.current_version >= 1, "迁移画布版本号无效");
        let has_any_files = item.versions.iter().any(|v| !v.files.is_empty());
        let entry_file = match item
            .entry_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                ensure!(
                    item.kind.supports_multi_file(),
                    "迁移画布类型 '{}' 不支持 entryFile",
                    item.kind
                );
                Some(normalize_canvas_virtual_path(raw)?)
            }
            None if has_any_files => {
                ensure!(
                    item.kind.supports_multi_file(),
                    "迁移画布类型 '{}' 不支持多文件版本",
                    item.kind
                );
                item.kind.default_entry_file().map(str::to_owned)
            }
            None => None,
        };
        let mapped_msg = item
            .source_message_id
            .and_then(|old_id| message_ids.get(&old_id).copied());
        let ui_state_json = match item.ui_state.as_ref() {
            Some(value) => validate_canvas_ui_state(value)
                .context("迁移画布 uiState 无效")?
                .map(|valid| serde_json::to_string(&valid))
                .transpose()
                .context("迁移画布 uiState 序列化失败")?,
            None => None,
        };

        canvas_stmt.execute(params![
            item.id,
            root,
            requirement,
            slug,
            title,
            item.kind.as_str(),
            item.language.as_deref(),
            entry_file.as_deref(),
            item.current_version,
            i64::from(item.pinned),
            i64::from(item.archived),
            item.created_by_kind.as_str(),
            author_key,
            mapped_msg,
            item.created_at,
            item.updated_at,
            ui_state_json,
        ])?;

        for ver in &item.versions {
            ensure!(ver.version >= 1, "迁移画布历史版本号无效");
            let plain = decompress_canvas_content(&ver.content, &ver.content_encoding)?;
            let final_plain = if item.kind == CanvasKind::Svg {
                sanitize_svg(&plain).svg
            } else {
                plain
            };
            let (stored_content, stored_encoding) = if ver.version == item.current_version {
                (final_plain, CANVAS_CONTENT_ENCODING_PLAIN)
            } else {
                compress_canvas_content(&final_plain)?
            };
            let ver_author_key = ver.author_key.trim();
            ensure!(!ver_author_key.is_empty(), "迁移画布版本缺少 authorKey");
            ver_stmt.execute(params![
                item.id,
                ver.version,
                stored_content,
                stored_encoding,
                ver.content_sha256,
                ver.change_note.as_deref(),
                ver.author_kind.as_str(),
                ver_author_key,
                ver.author_attempt.as_deref(),
                ver.created_at,
            ])?;

            if !ver.files.is_empty() {
                ensure!(
                    item.kind.supports_multi_file(),
                    "迁移画布类型 '{}' 不支持多文件版本",
                    item.kind
                );
                ensure!(
                    ver.files.len() <= CANVAS_MAX_FILES_PER_CANVAS,
                    "迁移画布版本虚拟文件数超过 {CANVAS_MAX_FILES_PER_CANVAS} 上限"
                );
                let mut seen_paths = HashSet::with_capacity(ver.files.len());
                let mut bundle_bytes = 0usize;
                for file in &ver.files {
                    let path = normalize_canvas_virtual_path(&file.path)?;
                    ensure!(
                        seen_paths.insert(path.clone()),
                        "迁移画布版本存在重复虚拟路径: {path}"
                    );
                    ensure!(file.file_version >= 1, "迁移画布虚拟文件版本号无效: {path}");
                    let f_plain = decompress_canvas_content(&file.content, &file.content_encoding)?;
                    ensure!(
                        f_plain.len() <= CANVAS_MAX_CONTENT_BYTES,
                        "迁移画布虚拟文件超过 512 KiB 上限: {path}"
                    );
                    bundle_bytes = bundle_bytes.saturating_add(f_plain.len());
                    ensure!(
                        bundle_bytes <= CANVAS_MAX_BUNDLE_BYTES,
                        "迁移画布版本总大小超过 {} MiB 上限",
                        CANVAS_MAX_BUNDLE_BYTES / (1024 * 1024)
                    );
                    let f_author_key = file.author_key.trim();
                    ensure!(!f_author_key.is_empty(), "迁移画布虚拟文件缺少 authorKey");
                    let f_sha = if file.content_sha256.trim().is_empty() {
                        sha256_hex(f_plain.as_bytes())
                    } else {
                        file.content_sha256.clone()
                    };
                    let f_bytes = f_plain.len();
                    let (f_stored, f_encoding) = if ver.version == item.current_version {
                        (f_plain, CANVAS_CONTENT_ENCODING_PLAIN)
                    } else {
                        compress_canvas_content(&f_plain)?
                    };
                    file_stmt.execute(params![
                        item.id,
                        ver.version,
                        path,
                        f_stored,
                        f_encoding,
                        f_sha,
                        i64::try_from(f_bytes).unwrap_or(i64::MAX),
                        file.file_version,
                        i64::from(file.is_stub),
                        file.author_kind.as_str(),
                        f_author_key,
                        file.author_attempt.as_deref(),
                        file.updated_at,
                    ])?;
                }
            }
        }
    }
    Ok(())
}
