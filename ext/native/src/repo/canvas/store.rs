//! SQLite CRUD, version retention/compression, SVG sanitization, render caching, and handoff sync.

use super::types::{
    CanvasAction, CanvasActionResult, CanvasAuthorKind, CanvasDetail, CanvasExportRepoResult,
    CanvasKind, CanvasPatchResult, CanvasReadPage, CanvasStateResult, CanvasSummary, CanvasTheme,
    CanvasVersionMeta, ExportedCanvas, ExportedCanvasVersion, PatchCanvasInput, UpsertCanvasInput,
};
use crate::{
    files,
    state::{id as new_uuid, now},
};
use anyhow::{Context, Result, bail, ensure};
use avaloon_canvas::{
    CANVAS_CONTENT_ENCODING_PLAIN, CANVAS_MAX_ACTIVE_PER_SESSION, CANVAS_MAX_CONTENT_BYTES,
    CANVAS_MAX_VERSIONS_PER_CANVAS, CANVAS_UI_STATE_MAX_BYTES, apply_canvas_patch_edits,
    canvas_render_cache_key, compress_canvas_content, compute_line_diff_hunks, count_canvas_lines,
    decompress_canvas_content, merge_canvas_ui_state, sanitize_svg, sha256_hex, slice_canvas_lines,
    validate_canvas_ui_state, validate_chart_canvas, validate_react_canvas, validate_vue_canvas,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Component, Path, PathBuf},
    str::FromStr,
};

const MAX_SLUG_CHARS: usize = 128;
const MAX_TITLE_CHARS: usize = 200;
const MAX_LANGUAGE_CHARS: usize = 64;
const MAX_CHANGE_NOTE_CHARS: usize = 500;
#[allow(dead_code)]
pub(crate) const DEFAULT_READ_PAGE_CHARS: usize = 4_000;
#[allow(dead_code)]
pub(crate) const MAX_READ_PAGE_CHARS: usize = 12_000;

const SUMMARY_COLUMNS: &str = "id, requirement, slug, title, kind, language, current_version, pinned, archived, created_by_kind, created_by_key, source_message_id, created_at, updated_at";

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
    let author_raw: String = row.get(9)?;
    let created_by_kind = CanvasAuthorKind::from_str(&author_raw).unwrap_or(CanvasAuthorKind::User);
    Ok(CanvasSummary {
        id: row.get(0)?,
        requirement: row.get(1)?,
        slug: row.get(2)?,
        title: row.get(3)?,
        kind,
        language: row.get(5)?,
        current_version: row.get(6)?,
        pinned: row.get::<_, i64>(7)? != 0,
        archived: row.get::<_, i64>(8)? != 0,
        created_by_kind,
        created_by_key: row.get(10)?,
        source_message_id: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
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
        "SELECT {SUMMARY_COLUMNS} FROM session_canvases WHERE id = ?1 AND root = ?2 AND requirement = ?3"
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
        "SELECT {SUMMARY_COLUMNS} FROM session_canvases WHERE requirement = ?1 AND slug = ?2 AND root = ?3"
    ))?;
    Ok(stmt
        .query_row(params![requirement, slug, root], summary_from_row)
        .optional()?)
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

fn load_cached_svg(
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

fn load_ui_state_by_id(db: &Connection, canvas_id: &str) -> Result<Option<Value>> {
    let raw: Option<String> = db
        .prepare_cached("SELECT ui_state FROM session_canvases WHERE id = ?1")?
        .query_row([canvas_id], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(parse_stored_ui_state(raw))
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
    let rendered_svg = load_cached_svg(db, summary.kind, &content, theme)?;
    let ui_state = load_ui_state_by_id(db, &summary.id)?;
    let versions = load_version_metas(db, &summary.id)?;
    Ok(Some(CanvasDetail {
        summary,
        version: target_version,
        content,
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
    let Some((raw, encoding)) = row else {
        return Ok(());
    };
    if encoding != CANVAS_CONTENT_ENCODING_PLAIN {
        return Ok(());
    }
    let (compressed, next_encoding) = compress_canvas_content(&raw)?;
    if next_encoding != CANVAS_CONTENT_ENCODING_PLAIN {
        db.execute(
            "UPDATE session_canvas_versions SET content = ?1, content_encoding = ?2
             WHERE canvas_id = ?3 AND version = ?4",
            params![compressed, next_encoding, canvas_id, prev_version],
        )?;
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
        "DELETE FROM session_canvas_render_cache
         WHERE canvas_id = ?1
           AND version NOT IN (
               SELECT version FROM session_canvas_versions WHERE canvas_id = ?1
           )",
        [canvas_id],
    )?;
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
            "SELECT {SUMMARY_COLUMNS} FROM session_canvases
             WHERE root = ?1 AND requirement = ?2
             ORDER BY archived ASC, pinned DESC, updated_at DESC, id ASC"
        )
    } else {
        format!(
            "SELECT {SUMMARY_COLUMNS} FROM session_canvases
             WHERE root = ?1 AND requirement = ?2 AND archived = 0
             ORDER BY pinned DESC, updated_at DESC, id ASC"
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
        "SELECT {SUMMARY_COLUMNS} FROM session_canvases
         WHERE root = ?1
         ORDER BY archived ASC, pinned DESC, updated_at DESC, id ASC"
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
        "SELECT {SUMMARY_COLUMNS} FROM session_canvases
         WHERE requirement = ?1 AND archived = 0
         ORDER BY pinned DESC, updated_at DESC, id ASC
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
    let summary = match load_summary_by_id(db, root, requirement, needle)? {
        Some(found) => Some(found),
        None => load_summary_by_slug(db, root, requirement, needle)?,
    };
    let Some(summary) = summary else {
        return Ok(None);
    };
    load_detail(db, summary, version, theme)
}

/// Reads a UTF-8 character-paginated slice of a canvas version (for MCP `canvas_read`).
#[allow(dead_code)]
pub(crate) fn read_canvas_page(
    db: &Connection,
    root: &str,
    requirement: &str,
    id_or_slug: &str,
    version: Option<i64>,
    offset_chars: usize,
    max_chars: Option<usize>,
) -> Result<CanvasReadPage> {
    let detail = get_canvas_by_id_or_slug(db, root, requirement, id_or_slug, version, None)?
        .context("目标画布或指定版本不存在")?;
    let window = max_chars
        .unwrap_or(DEFAULT_READ_PAGE_CHARS)
        .clamp(1, MAX_READ_PAGE_CHARS);
    let total_chars = detail.content.chars().count();
    let start_char = offset_chars.min(total_chars);
    let end_char = start_char.saturating_add(window).min(total_chars);

    let start_byte = detail
        .content
        .char_indices()
        .nth(start_char)
        .map_or(detail.content.len(), |(idx, _)| idx);
    let end_byte = detail
        .content
        .char_indices()
        .nth(end_char)
        .map_or(detail.content.len(), |(idx, _)| idx);

    let slice = detail.content[start_byte..end_byte].to_owned();
    let returned_chars = end_char - start_char;
    let has_more = end_char < total_chars;
    let total_lines = count_canvas_lines(&detail.content);
    Ok(CanvasReadPage {
        summary: detail.summary,
        version: detail.version,
        content: slice,
        ui_state: detail.ui_state,
        offset_chars: start_char,
        returned_chars,
        total_chars,
        total_lines,
        start_line: None,
        end_line: None,
        next_line: None,
        line_numbers: None,
        next_offset: has_more.then_some(end_char),
        has_more,
        versions: detail.versions,
    })
}

/// Reads a 1-based line-range slice of a canvas version with optional `"{n}| "` line prefixes.
#[allow(dead_code)]
pub(crate) fn read_canvas_lines(
    db: &Connection,
    root: &str,
    requirement: &str,
    id_or_slug: &str,
    version: Option<i64>,
    start_line: Option<usize>,
    end_line: Option<usize>,
    line_numbers: Option<bool>,
    max_chars: Option<usize>,
) -> Result<CanvasReadPage> {
    let detail = get_canvas_by_id_or_slug(db, root, requirement, id_or_slug, version, None)?
        .context("目标画布或指定版本不存在")?;
    let slice = slice_canvas_lines(
        &detail.content,
        start_line,
        end_line,
        line_numbers,
        max_chars,
    )?;
    let total_chars = detail.content.chars().count();
    let offset_chars = match slice.start_line {
        Some(start) if start >= 1 => detail
            .content
            .split('\n')
            .take(start - 1)
            .map(|line| line.chars().count() + 1)
            .sum(),
        _ => total_chars,
    };

    Ok(CanvasReadPage {
        summary: detail.summary,
        version: detail.version,
        content: slice.content,
        ui_state: detail.ui_state,
        offset_chars,
        returned_chars: slice.returned_chars,
        total_chars,
        total_lines: slice.total_lines,
        start_line: slice.start_line,
        end_line: slice.end_line,
        next_line: slice.next_line,
        line_numbers: Some(slice.line_numbers),
        next_offset: None,
        has_more: slice.has_more,
        versions: detail.versions,
    })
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

    if latest_sha.as_deref() == Some(content_sha.as_str()) && existing.kind == write.kind {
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

    compress_previous_version(db, &existing.id, existing.current_version)?;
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
    let next_msg = write.validated_msg.or(existing.source_message_id);
    db.execute(
        "UPDATE session_canvases
         SET title = ?1, kind = ?2, language = ?3, current_version = ?4,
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

/// Creates or updates a session canvas by `slug` with SVG sanitization, SHA-256 deduplication,
/// optimistic version locking, history compression, and version/count limits.
pub(crate) fn upsert_canvas(
    db: &Connection,
    root: &str,
    requirement: &str,
    input: &UpsertCanvasInput,
) -> Result<CanvasDetail> {
    ensure_session_in_root(db, root, requirement)?;
    let slug = normalize_slug(&input.slug)?;
    let title = normalize_title(&input.title)?;
    let language = normalize_optional_field(input.language.as_deref(), MAX_LANGUAGE_CHARS, "语言标识")?;
    let change_note =
        normalize_optional_field(input.change_note.as_deref(), MAX_CHANGE_NOTE_CHARS, "变更说明")?;
    let author_key = input.author_key.trim();
    ensure!(!author_key.is_empty(), "画布作者标识不能为空");

    let final_content = prepare_validated_content(input.kind, input.author_kind, &input.content)?;
    let content_sha = sha256_hex(final_content.as_bytes());
    let timestamp = now();
    let validated_msg = validate_source_message(db, requirement, input.source_message_id)?;

    if let Some(existing) = load_summary_by_slug(db, root, requirement, &slug)? {
        check_canvas_version(&existing, input.expected_version, input.author_kind)?;
        let (detail, _) = persist_existing_canvas_version(
            db,
            &ExistingCanvasVersionWrite {
                root,
                requirement,
                existing: &existing,
                kind: input.kind,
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
        return Ok(detail);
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
            input.kind.as_str(),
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

/// Applies atomic non-overlapping edits to an existing canvas version (requires `expected_version >= 1`)
/// and persists the patched version with full validation, SVG sanitization, SHA-256 deduplication,
/// history compression, and 32-version retention.
pub(crate) fn patch_canvas(
    db: &Connection,
    root: &str,
    requirement: &str,
    input: &PatchCanvasInput,
) -> Result<CanvasPatchResult> {
    ensure_session_in_root(db, root, requirement)?;
    let needle = input.id_or_slug.trim();
    ensure!(!needle.is_empty(), "必须提供 canvasId 或 slug");
    ensure!(
        input.expected_version >= 1,
        "ERR_CANVAS_VERSION_CONFLICT: patch 操作必须提供 >= 1 的 expectedVersion"
    );
    let author_key = input.author_key.trim();
    ensure!(!author_key.is_empty(), "画布作者标识不能为空");
    let change_note =
        normalize_optional_field(input.change_note.as_deref(), MAX_CHANGE_NOTE_CHARS, "变更说明")?;

    let existing = match load_summary_by_id(db, root, requirement, needle)? {
        Some(found) => found,
        None => load_summary_by_slug(db, root, requirement, needle)?
            .context("目标画布不存在或不属于当前会话")?,
    };
    check_canvas_version(&existing, Some(input.expected_version), input.author_kind)?;

    let title = match input.title.as_deref() {
        Some(raw) => normalize_title(raw)?,
        None => existing.title.clone(),
    };
    let language = match input.language.as_deref() {
        Some(raw) => normalize_optional_field(Some(raw), MAX_LANGUAGE_CHARS, "语言标识")?,
        None => existing.language.clone(),
    };

    let (base_content, _) = load_version_content(db, &existing.id, existing.current_version)?
        .context("无法读取画布当前版本内容")?;
    let applied = apply_canvas_patch_edits(&base_content, &input.edits)?;
    let final_content =
        prepare_validated_content(existing.kind, input.author_kind, &applied.content)?;
    let hunks = compute_line_diff_hunks(&base_content, &final_content);
    let total_lines = count_canvas_lines(&final_content);

    let timestamp = now();
    let validated_msg = validate_source_message(db, requirement, input.source_message_id)?;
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
            compress_previous_version(db, &existing.id, existing.current_version)?;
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
            db.execute(
                "UPDATE session_canvases SET current_version = ?1, updated_at = ?2 WHERE id = ?3",
                params![next_version, timestamp, existing.id],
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

/// Writes `detail`'s UTF-8 content to `relative_path` inside `root`, rejecting symlink escapes,
/// `.git` targets, and existing targets when `overwrite` is false (`ERR_CANVAS_EXPORT_EXISTS:`).
pub(crate) fn export_canvas_detail_to_repo(
    root: &str,
    detail: &CanvasDetail,
    relative_path: &str,
    overwrite: bool,
) -> Result<CanvasExportRepoResult> {
    let norm_rel = normalize_export_relative_path(relative_path)?;
    let root_path = Path::new(root);
    ensure!(root_path.is_absolute(), "仓库根目录必须是绝对路径");
    let canon_root = files::canonicalize_local_path(root_path)
        .with_context(|| format!("无法访问仓库根目录 {root}"))?;
    ensure!(canon_root.is_dir(), "仓库根目录不存在或不是目录");

    let rel = Path::new(&norm_rel);
    let mut cur = canon_root.clone();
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
                        resolve_export_path_within_repo(&canon_root, &cur, &norm_rel, err_prefix)?;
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
                    resolve_export_path_within_repo(&canon_root, &target, &norm_rel, err_prefix)?;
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

    if !parent_exists {
        fs::create_dir_all(&cur).with_context(|| format!("无法创建导出父目录: {norm_rel}"))?;
        if let Some(parent_rel) = rel.parent()
            && !parent_rel.as_os_str().is_empty()
        {
            resolve_export_path_within_repo(
                &canon_root,
                &cur,
                &norm_rel,
                "无法解析导出父目录",
            )?;
        }
    }

    let bytes = detail.content.as_bytes();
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

    let canon_target = existing_canon_target
        .unwrap_or_else(|| files::canonicalize_local_path(&target).unwrap_or(target));
    Ok(CanvasExportRepoResult {
        ok: true,
        canvas_id: detail.summary.id.clone(),
        version: detail.version,
        relative_path: norm_rel,
        path: canon_target.to_string_lossy().into_owned(),
        bytes: bytes.len(),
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

/// Exports all canvases and version rows belonging to `requirement` for cross-PC handoff.
pub(crate) fn export_session_canvases(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<ExportedCanvas>> {
    let mut canvas_stmt = db.prepare_cached(&format!(
        "SELECT {SUMMARY_COLUMNS}, ui_state FROM session_canvases
         WHERE requirement = ?1
         ORDER BY created_at ASC, id ASC"
    ))?;
    let summaries = canvas_stmt
        .query_map([requirement], |r| {
            let summary = summary_from_row(r)?;
            let ui_state_raw: Option<String> = r.get(14)?;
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
    let mut out = Vec::with_capacity(summaries.len());
    for (summary, ui_state) in summaries {
        let versions = ver_stmt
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
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out.push(ExportedCanvas {
            id: summary.id,
            slug: summary.slug,
            title: summary.title,
            kind: summary.kind,
            language: summary.language,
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

/// Imports canvases exported during cross-PC handoff, remapping `source_message_id` and
/// ensuring the current version is stored uncompressed for FTS5 indexing.
pub(crate) fn import_session_canvases(
    db: &Connection,
    root: &str,
    requirement: &str,
    canvases: &[ExportedCanvas],
    message_ids: &HashMap<i64, i64>,
) -> Result<()> {
    let mut canvas_stmt = db.prepare_cached(
        "INSERT INTO session_canvases(
            id, root, requirement, slug, title, kind, language, current_version,
            pinned, archived, created_by_kind, created_by_key, source_message_id,
            created_at, updated_at, ui_state
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
    )?;
    let mut ver_stmt = db.prepare_cached(
        "INSERT INTO session_canvas_versions(
            canvas_id, version, content, content_encoding, content_sha256,
            change_note, author_kind, author_key, author_attempt, created_at
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;

    for item in canvases {
        let slug = normalize_slug(&item.slug)?;
        let title = normalize_title(&item.title)?;
        let author_key = item.created_by_key.trim();
        ensure!(!author_key.is_empty(), "迁移画布缺少 createdByKey");
        ensure!(item.current_version >= 1, "迁移画布版本号无效");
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
        }
    }
    Ok(())
}
