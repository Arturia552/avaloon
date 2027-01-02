//! Native canvas line slicing, atomic non-overlapping patching, minimal line-level diff hunks,
//! and inline diff review layout synthesis (display buffer, pending blocks, UTF-16 decorations).

use crate::types::{
    CanvasFileDiffStatus, CanvasFileTreeInput, CanvasFileTreeNode, CanvasMultiFileDiffEntry,
    CanvasMultiFileDiffSummary, CanvasVirtualFile, infer_canvas_file_language,
};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

/// Default UTF-8 character budget for [`slice_canvas_lines`].
pub const CANVAS_DEFAULT_READ_CHARS: usize = 4_000;
/// Maximum UTF-8 character budget for [`slice_canvas_lines`].
pub const CANVAS_MAX_READ_CHARS: usize = 12_000;
/// Maximum number of atomic edits accepted in a single [`apply_canvas_patch_edits`] call.
pub const CANVAS_MAX_PATCH_EDITS: usize = 32;
/// Default maximum number of deleted preview lines shown per pending inline diff block.
pub const DEFAULT_INLINE_DIFF_MAX_PREVIEW_LINES: usize = 6;
/// NSH editor block placement used for pending inline diff controls.
pub const INLINE_DIFF_PLACEMENT_ABOVE: &str = "above";
/// Decoration kind highlighting newly added lines in the inline diff review buffer.
pub const INLINE_DIFF_DECORATION_ADDED: &str = "added";
/// Decoration kind marking an anchor line adjacent to a pure deletion.
pub const INLINE_DIFF_DECORATION_DELETED_MARKER: &str = "deleted_marker";

const INLINE_DIFF_BLOCK_HEADER_PT: usize = 32;
const INLINE_DIFF_BLOCK_LINE_PT: usize = 18;
const INLINE_DIFF_BLOCK_PREVIEW_PAD_PT: usize = 12;
const MAX_AMBIGUOUS_REPORTED_LINES: usize = 10;
const MAX_MYERS_EDIT_DISTANCE: usize = 4_096;

/// Result returned by [`slice_canvas_lines`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasLineSlice {
    /// Sliced lines formatted with optional `"{line}| "` prefixes and joined by `'\n'`.
    pub content: String,
    /// Total 1-based line count of the full canvas (`0` for empty content).
    pub total_lines: usize,
    /// First 1-based line number included in `content`, or `None` when empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    /// Last 1-based line number included in `content`, or `None` when empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    /// Next 1-based line number remaining after `end_line`, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_line: Option<usize>,
    /// Whether additional lines remain or the first line was truncated by `max_chars`.
    pub has_more: bool,
    /// Whether `"{n}| "` line-number prefixes were applied.
    pub line_numbers: bool,
    /// UTF-8 scalar count of `content`.
    pub returned_chars: usize,
}

fn deserialize_bool_or_null<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(false))
}

/// Flat atomic edit instruction shared by MCP `canvas_patch`, `POST /canvas/patch`, and inline AI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasPatchEdit {
    /// Exact text to locate and replace (mutually exclusive with `start_line`/`end_line`).
    #[serde(default, alias = "old_text", skip_serializing_if = "Option::is_none")]
    pub old_text: Option<String>,
    /// Inclusive 1-based starting line number (mutually exclusive with `old_text`).
    #[serde(default, alias = "start_line", skip_serializing_if = "Option::is_none")]
    pub start_line: Option<usize>,
    /// Inclusive 1-based ending line number (`end_line + 1 == start_line` for pure insertion).
    #[serde(default, alias = "end_line", skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    /// Replacement or inserted text (`""` deletes a line range).
    #[serde(alias = "new_text")]
    pub new_text: String,
    /// Replace every non-overlapping occurrence of `old_text` (defaults to `false`).
    #[serde(
        default,
        alias = "replace_all",
        deserialize_with = "deserialize_bool_or_null"
    )]
    pub replace_all: bool,
}

/// Output produced by [`apply_canvas_patch_edits`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedCanvasPatch {
    /// Patched UTF-8 canvas content.
    pub content: String,
    /// Number of [`CanvasPatchEdit`] instructions evaluated.
    pub applied_edits: usize,
    /// Total number of non-overlapping spans replaced (may exceed `applied_edits` with `replace_all`).
    pub replacement_count: usize,
    /// Whether `content` differs from the original input.
    pub changed: bool,
}

/// Minimal contiguous line-level diff hunk between base and proposed canvas versions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanvasDiffHunk {
    /// Deterministic hunk identifier (`"hunk-1"`, `"hunk-2"`, ...).
    pub id: String,
    /// 1-based start line in the base document.
    pub base_start_line: usize,
    /// 1-based inclusive end line in the base document (`base_start_line - 1` for pure insertion).
    pub base_end_line: usize,
    /// 1-based start line in the proposed document.
    pub proposed_start_line: usize,
    /// 1-based inclusive end line in the proposed document (`proposed_start_line - 1` for pure deletion).
    pub proposed_end_line: usize,
    /// Lines removed from the base document.
    pub removed_lines: Vec<String>,
    /// Lines inserted in the proposed document.
    pub added_lines: Vec<String>,
}

/// User review state for a single inline diff hunk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InlineDiffDecision {
    /// Hunk is awaiting user approval (shown with review block and decorations).
    #[default]
    Pending,
    /// Hunk is accepted (keeps `added_lines` without review chrome).
    Accepted,
    /// Hunk is rejected (restores `removed_lines` without review chrome).
    Rejected,
}

/// Layout metadata for one pending inline diff review block mounted in NSH `<Editor>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineDiffBlockLayout {
    /// Identifier of the associated [`CanvasDiffHunk`].
    pub hunk_id: String,
    /// 1-based index of this hunk within the review session.
    pub hunk_index: usize,
    /// Total number of hunks in the review session.
    pub total_hunks: usize,
    /// 0-based anchor line in `display_text`.
    pub line: usize,
    /// Editor block placement (`"above"`).
    pub placement: String,
    /// Exact block height in points for `<Editor blocks>`.
    pub height: usize,
    /// 1-based start line in the base document.
    pub base_start_line: usize,
    /// 1-based end line in the base document (`base_start_line - 1` for pure insertion).
    pub base_end_line: usize,
    /// Truncated preview of removed lines shown inside the block.
    pub preview_removed_lines: Vec<String>,
    /// Number of additional removed lines hidden beyond `preview_removed_lines`.
    pub hidden_removed_count: usize,
}

/// Editor highlight decoration span with 0-based line numbers and UTF-16 `end_column`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineDiffDecorationRange {
    /// Decoration style discriminant (`"added"` or `"deleted_marker"`).
    pub kind: String,
    /// 0-based inclusive start line in `display_text`.
    pub start_line: usize,
    /// 0-based inclusive end line in `display_text`.
    pub end_line: usize,
    /// Exclusive end column on `end_line` measured in UTF-16 code units.
    pub end_column: usize,
}

/// Complete inline diff review projection synthesized natively in Rust for UI binding.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposedInlineDiffReview {
    /// Editor display buffer (`pending`/`accepted` show `added_lines`; `rejected` restores `removed_lines`).
    pub display_text: String,
    /// Whether `display_text` differs from `base_content`.
    pub has_changes: bool,
    /// Count of hunks currently in [`InlineDiffDecision::Pending`].
    pub pending_count: usize,
    /// Count of hunks currently in [`InlineDiffDecision::Accepted`].
    pub accepted_count: usize,
    /// Count of hunks currently in [`InlineDiffDecision::Rejected`].
    pub rejected_count: usize,
    /// Pending inline diff block layouts anchored to 0-based lines in `display_text`.
    pub blocks: Vec<InlineDiffBlockLayout>,
    /// Editor decoration ranges anchored to 0-based lines and UTF-16 end columns in `display_text`.
    pub decorations: Vec<InlineDiffDecorationRange>,
}

/// Splits canvas text on `'\n'` matching NSH Editor line indexing (`""` yields 0 lines).
fn split_canvas_lines(content: &str) -> Vec<&str> {
    if content.is_empty() {
        Vec::new()
    } else {
        content.split('\n').collect()
    }
}

/// Counts canvas lines matching NSH Editor indexing (`""` is `0`; `"a\nb"` and `"a\n"` are `2`).
#[must_use]
pub fn count_canvas_lines(content: &str) -> usize {
    if content.is_empty() {
        0
    } else {
        content.as_bytes().iter().filter(|&&b| b == b'\n').count() + 1
    }
}

/// Slices a 1-based inclusive line range `[start_line, end_line]` from `content` with optional
/// `"{n}| {line}"` prefixes (defaults to `true`) and whole-line `max_chars` truncation.
///
/// When the first line alone exceeds `max_chars`, it is truncated to `max_chars` UTF-8 scalar
/// values and returned with `has_more = true`.
///
/// # Errors
/// Returns an error if `start_line` or `end_line` is `0`, or if `end_line < start_line`.
pub fn slice_canvas_lines(
    content: &str,
    start_line: Option<usize>,
    end_line: Option<usize>,
    line_numbers: Option<bool>,
    max_chars: Option<usize>,
) -> Result<CanvasLineSlice> {
    if let Some(s) = start_line {
        ensure!(s >= 1, "startLine 必须 >= 1");
    }
    if let Some(e) = end_line {
        ensure!(e >= 1, "endLine 必须 >= 1");
    }
    if let (Some(s), Some(e)) = (start_line, end_line) {
        ensure!(e >= s, "endLine ({e}) 不能小于 startLine ({s})");
    }

    let max_budget = max_chars
        .unwrap_or(CANVAS_DEFAULT_READ_CHARS)
        .clamp(1, CANVAS_MAX_READ_CHARS);
    let show_numbers = line_numbers.unwrap_or(true);
    let lines = split_canvas_lines(content);
    let total_lines = lines.len();
    let req_start = start_line.unwrap_or(1);

    if total_lines == 0 || req_start > total_lines {
        return Ok(CanvasLineSlice {
            content: String::new(),
            total_lines,
            start_line: None,
            end_line: None,
            next_line: None,
            has_more: false,
            line_numbers: show_numbers,
            returned_chars: 0,
        });
    }

    let req_end = end_line.unwrap_or(total_lines).min(total_lines);
    let mut out = String::new();
    let mut out_chars = 0usize;
    let mut last_included = req_start;
    let mut first_line_truncated = false;

    for line_no in req_start..=req_end {
        let raw_line = lines[line_no - 1];
        let formatted = if show_numbers {
            format!("{line_no}| {raw_line}")
        } else {
            raw_line.to_owned()
        };
        let formatted_chars = formatted.chars().count();

        if line_no == req_start {
            if formatted_chars > max_budget {
                let truncated: String = formatted.chars().take(max_budget).collect();
                out_chars = max_budget;
                out.push_str(&truncated);
                last_included = line_no;
                first_line_truncated = true;
                break;
            }
            out.push_str(&formatted);
            out_chars = formatted_chars;
            last_included = line_no;
        } else {
            let needed = out_chars.saturating_add(1).saturating_add(formatted_chars);
            if needed > max_budget {
                break;
            }
            out.push('\n');
            out.push_str(&formatted);
            out_chars = needed;
            last_included = line_no;
        }
    }

    let next_line = (last_included < total_lines).then_some(last_included + 1);
    let has_more = next_line.is_some() || first_line_truncated;

    Ok(CanvasLineSlice {
        content: out,
        total_lines,
        start_line: Some(req_start),
        end_line: Some(last_included),
        next_line,
        has_more,
        line_numbers: show_numbers,
        returned_chars: out_chars,
    })
}

#[derive(Debug, Clone, Copy)]
struct LineSpan {
    start: usize,
    content_end: usize,
    next_start: usize,
}

fn compute_line_spans(content: &str) -> Vec<LineSpan> {
    if content.is_empty() {
        return Vec::new();
    }
    let bytes = content.as_bytes();
    let mut spans = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let content_end = if idx > start && bytes[idx - 1] == b'\r' {
                idx - 1
            } else {
                idx
            };
            spans.push(LineSpan {
                start,
                content_end,
                next_start: idx + 1,
            });
            start = idx + 1;
        }
    }
    spans.push(LineSpan {
        start,
        content_end: bytes.len(),
        next_start: bytes.len(),
    });
    spans
}

fn byte_offset_to_line_1based(content: &str, offset: usize) -> usize {
    content.as_bytes()[..offset.min(content.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

struct NormalizedCrlf {
    text: String,
    norm_to_orig: Vec<usize>,
}

fn normalize_crlf_with_map(content: &str) -> NormalizedCrlf {
    let bytes = content.as_bytes();
    let mut text = String::with_capacity(content.len());
    let mut norm_to_orig = Vec::with_capacity(content.len() + 1);
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            text.push('\n');
            norm_to_orig.push(i);
            i += 2;
        } else {
            let ch = content[i..].chars().next().expect("valid UTF-8 char");
            let len = ch.len_utf8();
            text.push(ch);
            for b_off in 0..len {
                norm_to_orig.push(i + b_off);
            }
            i += len;
        }
    }
    norm_to_orig.push(content.len());
    NormalizedCrlf { text, norm_to_orig }
}

fn normalize_crlf_str(raw: &str) -> String {
    if raw.contains("\r\n") {
        raw.replace("\r\n", "\n")
    } else {
        raw.to_owned()
    }
}

fn adapt_line_endings(text: &str, use_crlf: bool) -> String {
    let lf = normalize_crlf_str(text);
    if use_crlf {
        lf.replace('\n', "\r\n")
    } else {
        lf
    }
}

#[derive(Debug, Clone)]
struct PlannedEdit {
    start: usize,
    end: usize,
    replacement: String,
    edit_index: usize,
}

fn format_ambiguous_lines(content: &str, matches: &[(usize, usize)]) -> String {
    let mut lines: Vec<String> = matches
        .iter()
        .take(MAX_AMBIGUOUS_REPORTED_LINES)
        .map(|(start, _)| format!("L{}", byte_offset_to_line_1based(content, *start)))
        .collect();
    if matches.len() > MAX_AMBIGUOUS_REPORTED_LINES {
        lines.push("...".to_owned());
    }
    lines.join(", ")
}

/// Validates and atomically applies 1..=32 non-overlapping edits against `content`.
///
/// Every edit is resolved against the original `content` before any byte is modified; overlapping
/// spans fail with `ERR_CANVAS_PATCH_OVERLAP`, and validated edits are applied in descending byte
/// order.
///
/// # Errors
/// Returns an error prefixed with one of:
/// - `ERR_CANVAS_PATCH_INVALID`
/// - `ERR_CANVAS_PATCH_NO_MATCH`
/// - `ERR_CANVAS_PATCH_AMBIGUOUS`
/// - `ERR_CANVAS_PATCH_RANGE`
/// - `ERR_CANVAS_PATCH_OVERLAP`
pub fn apply_canvas_patch_edits(
    content: &str,
    edits: &[CanvasPatchEdit],
) -> Result<AppliedCanvasPatch> {
    ensure!(
        !edits.is_empty() && edits.len() <= CANVAS_MAX_PATCH_EDITS,
        "ERR_CANVAS_PATCH_INVALID: edits 数量必须在 1..={CANVAS_MAX_PATCH_EDITS} 之间"
    );

    let uses_crlf = content.contains("\r\n");
    let mut line_spans_cache: Option<Vec<LineSpan>> = None;
    let mut norm_cache: Option<NormalizedCrlf> = None;
    let mut planned: Vec<PlannedEdit> = Vec::with_capacity(edits.len());

    for (idx, edit) in edits.iter().enumerate() {
        let old_text = edit.old_text.as_deref().filter(|s| !s.is_empty());
        let has_line_target = edit.start_line.is_some() || edit.end_line.is_some();

        match (old_text, edit.start_line, edit.end_line) {
            (Some(needle), None, None) => {
                let exact_matches: Vec<(usize, usize)> = content
                    .match_indices(needle)
                    .map(|(s, m)| (s, s + m.len()))
                    .collect();

                if !exact_matches.is_empty() {
                    if !edit.replace_all && exact_matches.len() > 1 {
                        let line_desc = format_ambiguous_lines(content, &exact_matches);
                        bail!(
                            "ERR_CANVAS_PATCH_AMBIGUOUS: edits[{idx}] 的 oldText 命中 {} 处（{line_desc}），请补充上下文、启用 replaceAll 或改用 startLine/endLine",
                            exact_matches.len()
                        );
                    }
                    for (start, end) in exact_matches {
                        planned.push(PlannedEdit {
                            start,
                            end,
                            replacement: edit.new_text.clone(),
                            edit_index: idx,
                        });
                    }
                    continue;
                }

                // Fallback to CRLF-normalized matching and preserve the matched line-ending style.
                let norm = norm_cache.get_or_insert_with(|| normalize_crlf_with_map(content));
                let norm_needle = normalize_crlf_str(needle);
                let norm_matches: Vec<(usize, usize)> = norm
                    .text
                    .match_indices(&norm_needle)
                    .map(|(s, m)| (norm.norm_to_orig[s], norm.norm_to_orig[s + m.len()]))
                    .collect();

                if norm_matches.is_empty() {
                    bail!(
                        "ERR_CANVAS_PATCH_NO_MATCH: edits[{idx}] 未找到匹配的 oldText"
                    );
                }
                if !edit.replace_all && norm_matches.len() > 1 {
                    let line_desc = format_ambiguous_lines(content, &norm_matches);
                    bail!(
                        "ERR_CANVAS_PATCH_AMBIGUOUS: edits[{idx}] 的 oldText 命中 {} 处（{line_desc}），请补充上下文、启用 replaceAll 或改用 startLine/endLine",
                        norm_matches.len()
                    );
                }
                for (start, end) in norm_matches {
                    let matched_uses_crlf = content[start..end].contains("\r\n")
                        || (!content[start..end].contains('\n') && uses_crlf);
                    planned.push(PlannedEdit {
                        start,
                        end,
                        replacement: adapt_line_endings(&edit.new_text, matched_uses_crlf),
                        edit_index: idx,
                    });
                }
            }
            (None, Some(start_line), Some(end_line)) => {
                ensure!(
                    !edit.replace_all,
                    "ERR_CANVAS_PATCH_INVALID: edits[{idx}] 行区间模式不支持 replaceAll=true"
                );
                let spans = line_spans_cache.get_or_insert_with(|| compute_line_spans(content));
                let total_lines = spans.len();

                if start_line == 0 {
                    bail!("ERR_CANVAS_PATCH_RANGE: edits[{idx}] 的 startLine 必须 >= 1");
                }

                if end_line.checked_add(1) == Some(start_line) {
                    // Pure insertion before `start_line` (or append when `start_line == total_lines + 1`).
                    ensure!(
                        start_line <= total_lines.saturating_add(1),
                        "ERR_CANVAS_PATCH_RANGE: edits[{idx}] 纯插入位置 startLine={start_line} 超出范围 1..={}",
                        total_lines.saturating_add(1)
                    );
                    let eol = if uses_crlf { "\r\n" } else { "\n" };
                    let adapted = if uses_crlf {
                        adapt_line_endings(&edit.new_text, true)
                    } else {
                        edit.new_text.clone()
                    };
                    let (pos, replacement) = if total_lines == 0 {
                        (0, adapted)
                    } else if start_line <= total_lines {
                        (spans[start_line - 1].start, format!("{adapted}{eol}"))
                    } else {
                        (content.len(), format!("{eol}{adapted}"))
                    };
                    planned.push(PlannedEdit {
                        start: pos,
                        end: pos,
                        replacement,
                        edit_index: idx,
                    });
                } else if start_line <= end_line {
                    ensure!(
                        end_line <= total_lines,
                        "ERR_CANVAS_PATCH_RANGE: edits[{idx}] 行区间 {start_line}..={end_line} 超出总行数 {total_lines}"
                    );
                    if edit.new_text.is_empty() {
                        // Line-range deletion removes adjacent newline separator.
                        let (del_start, del_end) = if start_line == 1 && end_line == total_lines {
                            (0, content.len())
                        } else if end_line < total_lines {
                            (spans[start_line - 1].start, spans[end_line - 1].next_start)
                        } else {
                            (
                                spans[start_line - 2].content_end,
                                spans[end_line - 1].content_end,
                            )
                        };
                        planned.push(PlannedEdit {
                            start: del_start,
                            end: del_end,
                            replacement: String::new(),
                            edit_index: idx,
                        });
                    } else {
                        let replacement = if uses_crlf {
                            adapt_line_endings(&edit.new_text, true)
                        } else {
                            edit.new_text.clone()
                        };
                        planned.push(PlannedEdit {
                            start: spans[start_line - 1].start,
                            end: spans[end_line - 1].content_end,
                            replacement,
                            edit_index: idx,
                        });
                    }
                } else {
                    bail!(
                        "ERR_CANVAS_PATCH_RANGE: edits[{idx}] 行区间无效 (startLine={start_line}, endLine={end_line})"
                    );
                }
            }
            (Some(_), _, _) if has_line_target => {
                bail!(
                    "ERR_CANVAS_PATCH_INVALID: edits[{idx}] 不能同时指定 oldText 与 startLine/endLine"
                );
            }
            _ => {
                bail!(
                    "ERR_CANVAS_PATCH_INVALID: edits[{idx}] 必须提供非空 oldText，或同时提供 startLine 与 endLine"
                );
            }
        }
    }

    planned.sort_by_key(|p| (p.start, p.end, p.edit_index));
    for pair in planned.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        let overlaps = if a.start == a.end {
            b.start == b.end && a.start == b.start
        } else {
            b.start < a.end
        };
        if overlaps {
            bail!(
                "ERR_CANVAS_PATCH_OVERLAP: edits[{}] 与 edits[{}] 的修改区间重叠",
                a.edit_index,
                b.edit_index
            );
        }
    }

    let replacement_count = planned.len();
    let mut patched = content.to_owned();
    for item in planned.into_iter().rev() {
        patched.replace_range(item.start..item.end, &item.replacement);
    }
    let changed = patched != content;

    Ok(AppliedCanvasPatch {
        content: patched,
        applied_edits: edits.len(),
        replacement_count,
        changed,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal(usize),
    Delete(usize),
    Insert(usize),
}

fn push_diff_op(ops: &mut Vec<DiffOp>, op: DiffOp) {
    match (ops.last_mut(), op) {
        (_, DiffOp::Equal(0) | DiffOp::Delete(0) | DiffOp::Insert(0)) => {}
        (Some(DiffOp::Equal(prev)), DiffOp::Equal(n))
        | (Some(DiffOp::Delete(prev)), DiffOp::Delete(n))
        | (Some(DiffOp::Insert(prev)), DiffOp::Insert(n)) => *prev += n,
        _ => ops.push(op),
    }
}

struct MiddleSnake {
    x_start: usize,
    y_start: usize,
    x_end: usize,
    y_end: usize,
}

/// Linear-space Myers middle-snake search bounded strictly within `[0..=a.len()] x [0..=b.len()]`.
fn find_middle_snake(a: &[u32], b: &[u32]) -> Option<MiddleSnake> {
    let na = a.len() as isize;
    let mb = b.len() as isize;
    let max_d = ((a.len() + b.len()).div_ceil(2)) as isize;
    if max_d as usize > MAX_MYERS_EDIT_DISTANCE {
        return None;
    }

    let delta = na - mb;
    let odd = (delta & 1) != 0;
    let offset = max_d + 1;
    let vec_len = (2 * max_d + 3) as usize;
    let mut vf = vec![-1isize; vec_len];
    let mut vb = vec![na + 1; vec_len];

    // Depth 0: common prefix/suffix are already trimmed, so neither snake slides.
    vf[offset as usize] = 0;
    vb[offset as usize] = na;

    for d in 1..=max_d {
        // Forward step on diagonal k = x - y.
        let mut k = -d;
        while k <= d {
            let right = if k > -d {
                let prev = vf[(k - 1 + offset) as usize];
                (prev >= 0 && prev < na).then_some(prev + 1)
            } else {
                None
            };
            let down = if k < d {
                let prev = vf[(k + 1 + offset) as usize];
                let prev_y = prev - (k + 1);
                (prev >= 0 && prev_y >= 0 && prev_y < mb).then_some(prev)
            } else {
                None
            };

            let x_start = match (right, down) {
                (Some(r), Some(dn)) => r.max(dn),
                (Some(r), None) => r,
                (None, Some(dn)) => dn,
                (None, None) => {
                    vf[(k + offset) as usize] = -1;
                    k += 2;
                    continue;
                }
            };
            let y_start = x_start - k;
            let mut x = x_start;
            let mut y = y_start;
            while x < na && y < mb && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            vf[(k + offset) as usize] = x;

            if odd {
                let c = k - delta;
                if c >= -(d - 1) && c <= d - 1 {
                    let bx = vb[(c + offset) as usize];
                    if bx <= na && x >= bx {
                        return Some(MiddleSnake {
                            x_start: x_start as usize,
                            y_start: y_start as usize,
                            x_end: x as usize,
                            y_end: y as usize,
                        });
                    }
                }
            }
            k += 2;
        }

        // Reverse step on reverse diagonal c = k - delta (so k = c + delta).
        let mut c = -d;
        while c <= d {
            let k_cur = c + delta;
            let left = if c < d {
                let prev = vb[(c + 1 + offset) as usize];
                (prev <= na && prev > 0).then_some(prev - 1)
            } else {
                None
            };
            let up = if c > -d {
                let prev = vb[(c - 1 + offset) as usize];
                let prev_y = prev - (k_cur - 1);
                (prev <= na && prev_y > 0 && prev_y <= mb).then_some(prev)
            } else {
                None
            };

            let x_before = match (left, up) {
                (Some(l), Some(u)) => l.min(u),
                (Some(l), None) => l,
                (None, Some(u)) => u,
                (None, None) => {
                    vb[(c + offset) as usize] = na + 1;
                    c += 2;
                    continue;
                }
            };
            let y_before = x_before - k_cur;
            let mut x = x_before;
            let mut y = y_before;
            while x > 0 && y > 0 && a[(x - 1) as usize] == b[(y - 1) as usize] {
                x -= 1;
                y -= 1;
            }
            vb[(c + offset) as usize] = x;

            if !odd && k_cur >= -d && k_cur <= d {
                let fx = vf[(k_cur + offset) as usize];
                if fx >= 0 && fx >= x {
                    return Some(MiddleSnake {
                        x_start: x as usize,
                        y_start: y as usize,
                        x_end: x_before as usize,
                        y_end: y_before as usize,
                    });
                }
            }
            c += 2;
        }
    }

    None
}

fn myers_diff_slices(a: &[u32], b: &[u32], ops: &mut Vec<DiffOp>) {
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    if prefix > 0 {
        push_diff_op(ops, DiffOp::Equal(prefix));
    }

    let a_rest = &a[prefix..];
    let b_rest = &b[prefix..];
    let mut suffix = 0usize;
    while suffix < a_rest.len()
        && suffix < b_rest.len()
        && a_rest[a_rest.len() - 1 - suffix] == b_rest[b_rest.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_mid = &a_rest[..a_rest.len() - suffix];
    let b_mid = &b_rest[..b_rest.len() - suffix];

    if a_mid.is_empty() {
        push_diff_op(ops, DiffOp::Insert(b_mid.len()));
    } else if b_mid.is_empty() {
        push_diff_op(ops, DiffOp::Delete(a_mid.len()));
    } else if let Some(snake) = find_middle_snake(a_mid, b_mid)
        && snake.x_start + snake.y_start < a_mid.len() + b_mid.len()
        && snake.x_end + snake.y_end > 0
    {
        myers_diff_slices(&a_mid[..snake.x_start], &b_mid[..snake.y_start], ops);
        push_diff_op(ops, DiffOp::Equal(snake.x_end - snake.x_start));
        myers_diff_slices(&a_mid[snake.x_end..], &b_mid[snake.y_end..], ops);
    } else {
        push_diff_op(ops, DiffOp::Delete(a_mid.len()));
        push_diff_op(ops, DiffOp::Insert(b_mid.len()));
    }

    if suffix > 0 {
        push_diff_op(ops, DiffOp::Equal(suffix));
    }
}

/// Computes the minimal contiguous line-level diff hunks from `base` to `proposed`.
///
/// Uses the same `'\n'` line splitting as NSH Editor (`""` has 0 lines). Pure insertions set
/// `base_end_line = base_start_line - 1`; pure deletions set `proposed_end_line = proposed_start_line - 1`.
#[must_use]
pub fn compute_line_diff_hunks(base: &str, proposed: &str) -> Vec<CanvasDiffHunk> {
    if base == proposed {
        return Vec::new();
    }

    let base_lines = split_canvas_lines(base);
    let proposed_lines = split_canvas_lines(proposed);

    let mut interner: HashMap<&str, u32> =
        HashMap::with_capacity(base_lines.len().saturating_add(proposed_lines.len()));
    let mut next_id = 0u32;

    let mut base_ids = Vec::with_capacity(base_lines.len());
    for &line in &base_lines {
        let id = *interner.entry(line).or_insert_with(|| {
            let assigned = next_id;
            next_id += 1;
            assigned
        });
        base_ids.push(id);
    }
    let mut proposed_ids = Vec::with_capacity(proposed_lines.len());
    for &line in &proposed_lines {
        let id = *interner.entry(line).or_insert_with(|| {
            let assigned = next_id;
            next_id += 1;
            assigned
        });
        proposed_ids.push(id);
    }

    let mut ops = Vec::new();
    myers_diff_slices(&base_ids, &proposed_ids, &mut ops);

    let mut hunks = Vec::new();
    let mut base_line = 1usize;
    let mut proposed_line = 1usize;
    let mut i = 0usize;

    while i < ops.len() {
        match ops[i] {
            DiffOp::Equal(n) => {
                base_line += n;
                proposed_line += n;
                i += 1;
            }
            DiffOp::Delete(_) | DiffOp::Insert(_) => {
                let mut del_count = 0usize;
                let mut ins_count = 0usize;
                while i < ops.len() {
                    match ops[i] {
                        DiffOp::Delete(n) => {
                            del_count += n;
                            i += 1;
                        }
                        DiffOp::Insert(n) => {
                            ins_count += n;
                            i += 1;
                        }
                        DiffOp::Equal(_) => break,
                    }
                }
                let base_start_line = base_line;
                let base_end_line = if del_count == 0 {
                    base_line - 1
                } else {
                    base_line + del_count - 1
                };
                let proposed_start_line = proposed_line;
                let proposed_end_line = if ins_count == 0 {
                    proposed_line - 1
                } else {
                    proposed_line + ins_count - 1
                };
                let removed_lines = base_lines[base_line - 1..base_line - 1 + del_count]
                    .iter()
                    .map(|&s| s.to_owned())
                    .collect();
                let added_lines =
                    proposed_lines[proposed_line - 1..proposed_line - 1 + ins_count]
                        .iter()
                        .map(|&s| s.to_owned())
                        .collect();

                hunks.push(CanvasDiffHunk {
                    id: format!("hunk-{}", hunks.len() + 1),
                    base_start_line,
                    base_end_line,
                    proposed_start_line,
                    proposed_end_line,
                    removed_lines,
                    added_lines,
                });
                base_line += del_count;
                proposed_line += ins_count;
            }
        }
    }

    hunks
}

/// Synthesizes the complete inline diff review buffer, pending block layouts (exact point heights),
/// and editor decoration ranges (0-based lines + UTF-16 end columns) natively in Rust.
#[must_use]
pub fn compose_inline_diff_review(
    base_content: &str,
    hunks: &[CanvasDiffHunk],
    decisions: &[InlineDiffDecision],
    max_preview_lines: Option<usize>,
) -> ComposedInlineDiffReview {
    let base_lines = split_canvas_lines(base_content);
    let base_total = base_lines.len();
    let total_hunks = hunks.len();
    let preview_limit = max_preview_lines.unwrap_or(DEFAULT_INLINE_DIFF_MAX_PREVIEW_LINES);

    let mut out_lines: Vec<String> = Vec::with_capacity(base_total);
    let mut base_cursor = 0usize;
    let mut pending_count = 0usize;
    let mut accepted_count = 0usize;
    let mut rejected_count = 0usize;

    struct PendingAnchor<'a> {
        hunk_index: usize,
        hunk: &'a CanvasDiffHunk,
        out_start: usize,
        added_len: usize,
    }
    let mut pending_anchors: Vec<PendingAnchor<'_>> = Vec::new();

    for (idx, hunk) in hunks.iter().enumerate() {
        let decision = decisions
            .get(idx)
            .copied()
            .unwrap_or(InlineDiffDecision::Pending);
        match decision {
            InlineDiffDecision::Pending => pending_count += 1,
            InlineDiffDecision::Accepted => accepted_count += 1,
            InlineDiffDecision::Rejected => rejected_count += 1,
        }

        let (raw_start, raw_end) = if hunk.base_end_line < hunk.base_start_line {
            let start = hunk.base_start_line.saturating_sub(1).min(base_total);
            (start, start)
        } else {
            let start = hunk.base_start_line.saturating_sub(1).min(base_total);
            let end = hunk.base_end_line.min(base_total).max(start);
            (start, end)
        };
        let hunk_base_start = raw_start.max(base_cursor);
        let hunk_base_end = raw_end.max(hunk_base_start);

        for &line in &base_lines[base_cursor..hunk_base_start] {
            out_lines.push(line.to_owned());
        }

        let out_start = out_lines.len();
        match decision {
            InlineDiffDecision::Pending => {
                out_lines.extend(hunk.added_lines.iter().cloned());
                pending_anchors.push(PendingAnchor {
                    hunk_index: idx + 1,
                    hunk,
                    out_start,
                    added_len: hunk.added_lines.len(),
                });
            }
            InlineDiffDecision::Accepted => {
                out_lines.extend(hunk.added_lines.iter().cloned());
            }
            InlineDiffDecision::Rejected => {
                out_lines.extend(hunk.removed_lines.iter().cloned());
            }
        }
        base_cursor = hunk_base_end;
    }

    for &line in &base_lines[base_cursor..] {
        out_lines.push(line.to_owned());
    }

    let total_out_lines = out_lines.len();
    let mut blocks = Vec::with_capacity(pending_anchors.len());
    let mut decorations = Vec::with_capacity(pending_anchors.len());

    for anchor in pending_anchors {
        let removed_total = anchor.hunk.removed_lines.len();
        let preview_count = removed_total.min(preview_limit);
        let preview_removed_lines: Vec<String> = anchor.hunk.removed_lines[..preview_count]
            .iter()
            .map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned())
            .collect();
        let hidden_removed_count = removed_total.saturating_sub(preview_count);

        let height = if removed_total > 0 {
            INLINE_DIFF_BLOCK_HEADER_PT
                + preview_removed_lines.len() * INLINE_DIFF_BLOCK_LINE_PT
                + if hidden_removed_count > 0 {
                    INLINE_DIFF_BLOCK_LINE_PT
                } else {
                    0
                }
                + INLINE_DIFF_BLOCK_PREVIEW_PAD_PT
        } else {
            INLINE_DIFF_BLOCK_HEADER_PT
        };

        let (block_line, decoration) = if anchor.added_len > 0 {
            let start_line = anchor.out_start;
            let end_line = anchor.out_start + anchor.added_len - 1;
            let end_column = out_lines[end_line].encode_utf16().count();
            (
                start_line,
                InlineDiffDecorationRange {
                    kind: INLINE_DIFF_DECORATION_ADDED.to_owned(),
                    start_line,
                    end_line,
                    end_column,
                },
            )
        } else {
            let anchor_line = if total_out_lines == 0 {
                0
            } else {
                anchor.out_start.min(total_out_lines - 1)
            };
            let end_column = out_lines
                .get(anchor_line)
                .map_or(0, |line| line.encode_utf16().count());
            (
                anchor_line,
                InlineDiffDecorationRange {
                    kind: INLINE_DIFF_DECORATION_DELETED_MARKER.to_owned(),
                    start_line: anchor_line,
                    end_line: anchor_line,
                    end_column,
                },
            )
        };

        blocks.push(InlineDiffBlockLayout {
            hunk_id: anchor.hunk.id.clone(),
            hunk_index: anchor.hunk_index,
            total_hunks,
            line: block_line,
            placement: INLINE_DIFF_PLACEMENT_ABOVE.to_owned(),
            height,
            base_start_line: anchor.hunk.base_start_line,
            base_end_line: anchor.hunk.base_end_line,
            preview_removed_lines,
            hidden_removed_count,
        });
        decorations.push(decoration);
    }

    let display_text = out_lines.join("\n");
    let has_changes = display_text != base_content;

    ComposedInlineDiffReview {
        display_text,
        has_changes,
        pending_count,
        accepted_count,
        rejected_count,
        blocks,
        decorations,
    }
}

fn clean_tree_path(raw: &str) -> String {
    raw.trim()
        .trim_start_matches("./")
        .trim_matches('/')
        .to_owned()
}

fn compare_segment_names(a: &str, b: &str) -> Ordering {
    a.to_ascii_lowercase()
        .cmp(&b.to_ascii_lowercase())
        .then_with(|| a.cmp(b))
}

/// Deterministically orders two virtual file paths with the entry file (and its ancestor
/// directories) pinned first, followed by directories before files, then case-insensitive
/// alphabetical order with exact-case tie-breaking.
#[must_use]
pub fn compare_canvas_file_paths(a: &str, b: &str, entry_file: Option<&str>) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let a_segs: Vec<&str> = a.split('/').filter(|s| !s.is_empty()).collect();
    let b_segs: Vec<&str> = b.split('/').filter(|s| !s.is_empty()).collect();
    let entry_segs: Option<Vec<&str>> = entry_file
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|e| e.split('/').filter(|s| !s.is_empty()).collect());

    let shared = a_segs.len().min(b_segs.len());
    for i in 0..shared {
        if a_segs[i] == b_segs[i] {
            continue;
        }
        let a_on_entry = entry_segs
            .as_ref()
            .is_some_and(|e| i < e.len() && a_segs[..=i] == e[..=i]);
        let b_on_entry = entry_segs
            .as_ref()
            .is_some_and(|e| i < e.len() && b_segs[..=i] == e[..=i]);
        if a_on_entry != b_on_entry {
            return if a_on_entry {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }

        let a_is_dir = i + 1 < a_segs.len();
        let b_is_dir = i + 1 < b_segs.len();
        if a_is_dir != b_is_dir {
            return if a_is_dir {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }

        return compare_segment_names(a_segs[i], b_segs[i]);
    }

    a_segs.len().cmp(&b_segs.len()).then_with(|| a.cmp(b))
}

/// Sorts virtual file paths in-place using [`compare_canvas_file_paths`].
pub fn sort_canvas_file_paths(paths: &mut [String], entry_file: Option<&str>) {
    paths.sort_by(|a, b| compare_canvas_file_paths(a, b, entry_file));
}

#[derive(Default)]
struct FileTreeDirNode {
    subdirs: BTreeMap<String, FileTreeDirNode>,
    files: BTreeMap<String, FileTreeLeaf>,
    total_files: usize,
}

struct FileTreeLeaf {
    path: String,
    name: String,
    bytes: usize,
    is_stub: bool,
    language: String,
}

fn emit_file_tree_nodes(
    dir: &FileTreeDirNode,
    parent_path: Option<&str>,
    depth: usize,
    entry_segs: Option<&[&str]>,
    entry_full: Option<&str>,
    out: &mut Vec<CanvasFileTreeNode>,
) {
    enum ChildRef<'a> {
        Dir(&'a str, &'a FileTreeDirNode),
        File(&'a str, &'a FileTreeLeaf),
    }

    let mut children: Vec<ChildRef<'_>> =
        Vec::with_capacity(dir.subdirs.len() + dir.files.len());
    for (name, sub) in &dir.subdirs {
        children.push(ChildRef::Dir(name.as_str(), sub));
    }
    for (name, leaf) in &dir.files {
        children.push(ChildRef::File(name.as_str(), leaf));
    }

    let parent_matches_entry = match (parent_path, entry_segs) {
        (None, Some(_)) => true,
        (Some(parent), Some(e)) => {
            let p_segs: Vec<&str> = parent.split('/').collect();
            p_segs.len() < e.len() && p_segs.as_slice() == &e[..p_segs.len()]
        }
        _ => false,
    };

    children.sort_by_cached_key(|child| {
        let (name, is_dir) = match child {
            ChildRef::Dir(n, _) => (*n, true),
            ChildRef::File(n, _) => (*n, false),
        };
        let on_entry = parent_matches_entry
            && entry_segs.is_some_and(|e| {
                depth < e.len() && e[depth] == name && (is_dir == (depth + 1 < e.len()))
            });
        (!on_entry, !is_dir, name.to_ascii_lowercase(), name.to_owned())
    });

    for child in children {
        match child {
            ChildRef::Dir(name, sub) => {
                let full_path = match parent_path {
                    Some(parent) => format!("{parent}/{name}"),
                    None => name.to_owned(),
                };
                out.push(CanvasFileTreeNode {
                    path: full_path.clone(),
                    name: name.to_owned(),
                    parent_dir: parent_path.map(str::to_owned),
                    depth,
                    is_dir: true,
                    is_entry: false,
                    is_stub: false,
                    language: None,
                    bytes: 0,
                    file_count: sub.total_files,
                });
                emit_file_tree_nodes(
                    sub,
                    Some(&full_path),
                    depth + 1,
                    entry_segs,
                    entry_full,
                    out,
                );
            }
            ChildRef::File(_, leaf) => {
                out.push(CanvasFileTreeNode {
                    path: leaf.path.clone(),
                    name: leaf.name.clone(),
                    parent_dir: parent_path.map(str::to_owned),
                    depth,
                    is_dir: false,
                    is_entry: entry_full.is_some_and(|e| e == leaf.path),
                    is_stub: leaf.is_stub,
                    language: Some(leaf.language.clone()),
                    bytes: leaf.bytes,
                    file_count: 0,
                });
            }
        }
    }
}

/// Builds a deterministically ordered flat pre-order file tree (directories + files with nesting
/// depth and entry-file priority) for direct UI rendering.
#[must_use]
pub fn build_canvas_file_tree(
    files: &[CanvasFileTreeInput],
    entry_file: Option<&str>,
) -> Vec<CanvasFileTreeNode> {
    let entry_clean = entry_file
        .map(clean_tree_path)
        .filter(|s| !s.is_empty());
    let entry_segs: Option<Vec<&str>> = entry_clean
        .as_deref()
        .map(|e| e.split('/').filter(|s| !s.is_empty()).collect());

    // Deduplicate by cleaned path (last entry wins) so directory counts stay exact.
    let mut dedup: BTreeMap<String, &CanvasFileTreeInput> = BTreeMap::new();
    for item in files {
        let cleaned = clean_tree_path(&item.path);
        if !cleaned.is_empty() {
            dedup.insert(cleaned, item);
        }
    }

    let mut root = FileTreeDirNode::default();
    for (path, item) in dedup {
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let Some((&filename, dirs)) = segs.split_last() else {
            continue;
        };
        let mut cursor = &mut root;
        cursor.total_files += 1;
        for &dir_seg in dirs {
            cursor = cursor.subdirs.entry(dir_seg.to_owned()).or_default();
            cursor.total_files += 1;
        }
        let language = item
            .language
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || infer_canvas_file_language(&path).to_owned(),
                str::to_owned,
            );
        let filename_owned = filename.to_owned();
        cursor.files.insert(
            filename_owned.clone(),
            FileTreeLeaf {
                path,
                name: filename_owned,
                bytes: item.bytes,
                is_stub: item.is_stub,
                language,
            },
        );
    }

    let mut out = Vec::new();
    emit_file_tree_nodes(
        &root,
        None,
        0,
        entry_segs.as_deref(),
        entry_clean.as_deref(),
        &mut out,
    );
    out
}

/// Computes a per-file diff summary (added, modified, deleted, unchanged, plus added/removed line
/// counts and hunk counts) between two multi-file canvas versions.
#[must_use]
pub fn compute_multifile_diff_summary(
    base_files: &[CanvasVirtualFile],
    target_files: &[CanvasVirtualFile],
    entry_file: Option<&str>,
) -> CanvasMultiFileDiffSummary {
    let entry_clean = entry_file
        .map(clean_tree_path)
        .filter(|s| !s.is_empty());

    let mut base_map: BTreeMap<String, &str> = BTreeMap::new();
    for file in base_files {
        let path = clean_tree_path(&file.path);
        if !path.is_empty() {
            base_map.insert(path, file.content.as_str());
        }
    }
    let mut target_map: BTreeMap<String, &str> = BTreeMap::new();
    for file in target_files {
        let path = clean_tree_path(&file.path);
        if !path.is_empty() {
            target_map.insert(path, file.content.as_str());
        }
    }

    let mut all_paths: Vec<String> = base_map
        .keys()
        .chain(target_map.keys())
        .cloned()
        .collect();
    all_paths.sort();
    all_paths.dedup();

    let mut entries = Vec::with_capacity(all_paths.len());
    let mut added_files = 0usize;
    let mut modified_files = 0usize;
    let mut deleted_files = 0usize;
    let mut unchanged_files = 0usize;
    let mut total_added_lines = 0usize;
    let mut total_removed_lines = 0usize;

    for path in all_paths {
        let language = infer_canvas_file_language(&path).to_owned();
        let entry = match (base_map.get(&path).copied(), target_map.get(&path).copied()) {
            (Some(base), Some(target)) if base == target => {
                unchanged_files += 1;
                let lines = count_canvas_lines(base);
                CanvasMultiFileDiffEntry {
                    path,
                    status: CanvasFileDiffStatus::Unchanged,
                    language,
                    added_lines: 0,
                    removed_lines: 0,
                    base_lines: lines,
                    target_lines: lines,
                    hunk_count: 0,
                }
            }
            (Some(base), Some(target)) => {
                modified_files += 1;
                let hunks = compute_line_diff_hunks(base, target);
                let added_lines: usize = hunks.iter().map(|h| h.added_lines.len()).sum();
                let removed_lines: usize = hunks.iter().map(|h| h.removed_lines.len()).sum();
                total_added_lines += added_lines;
                total_removed_lines += removed_lines;
                CanvasMultiFileDiffEntry {
                    path,
                    status: CanvasFileDiffStatus::Modified,
                    language,
                    added_lines,
                    removed_lines,
                    base_lines: count_canvas_lines(base),
                    target_lines: count_canvas_lines(target),
                    hunk_count: hunks.len(),
                }
            }
            (None, Some(target)) => {
                added_files += 1;
                let target_lines = count_canvas_lines(target);
                total_added_lines += target_lines;
                CanvasMultiFileDiffEntry {
                    path,
                    status: CanvasFileDiffStatus::Added,
                    language,
                    added_lines: target_lines,
                    removed_lines: 0,
                    base_lines: 0,
                    target_lines,
                    hunk_count: usize::from(target_lines > 0),
                }
            }
            (Some(base), None) => {
                deleted_files += 1;
                let base_lines = count_canvas_lines(base);
                total_removed_lines += base_lines;
                CanvasMultiFileDiffEntry {
                    path,
                    status: CanvasFileDiffStatus::Deleted,
                    language,
                    added_lines: 0,
                    removed_lines: base_lines,
                    base_lines,
                    target_lines: 0,
                    hunk_count: usize::from(base_lines > 0),
                }
            }
            (None, None) => continue,
        };
        entries.push(entry);
    }

    entries.sort_by(|a, b| {
        let a_unchanged = a.status == CanvasFileDiffStatus::Unchanged;
        let b_unchanged = b.status == CanvasFileDiffStatus::Unchanged;
        a_unchanged
            .cmp(&b_unchanged)
            .then_with(|| compare_canvas_file_paths(&a.path, &b.path, entry_clean.as_deref()))
    });

    let changed_files = added_files + modified_files + deleted_files;
    CanvasMultiFileDiffSummary {
        changed: changed_files > 0,
        changed_files,
        added_files,
        modified_files,
        deleted_files,
        unchanged_files,
        total_added_lines,
        total_removed_lines,
        entries,
    }
}
