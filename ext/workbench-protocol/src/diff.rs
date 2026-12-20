//! Cross-platform unified git diff statistics, single-file extraction, and cached indexing.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Per-file line change counts and binary flag parsed from a unified git patch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DiffFileStat {
    /// Repository-relative file path resolved from git headers, renames, or deletions.
    pub path: String,
    /// Number of added lines in hunks for this file.
    pub added: usize,
    /// Number of removed lines in hunks for this file.
    pub removed: usize,
    /// Whether git marked this file as binary.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

/// Aggregated file statistics across a unified git patch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DiffStats {
    /// Ordered per-file diff statistics.
    pub files: Vec<DiffFileStat>,
    /// Total added lines across all files.
    pub total_added: usize,
    /// Total removed lines across all files.
    pub total_removed: usize,
}

/// Side of a unified diff referenced by a line selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffSide {
    /// Pre-change (left / `-` and context) lines.
    #[default]
    Old,
    /// Post-change (right / `+` and context) lines.
    New,
}

impl DiffSide {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }
}

/// Hunk coordinates within a parsed [`DiffDocument`], matching `nsh/base` `DiffHunk`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DiffHunk {
    /// Zero-based file section index within the patch.
    pub file: usize,
    /// Zero-based starting index into the file's `old` line table.
    pub old_start: usize,
    /// Number of entries in the file's `old` line table covered by the hunk.
    pub old_lines: usize,
    /// Zero-based starting index into the file's `new` line table.
    pub new_start: usize,
    /// Number of entries in the file's `new` line table covered by the hunk.
    pub new_lines: usize,
}

/// Global inclusive line-index selection on one side of a [`DiffDocument`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DiffLineRange {
    /// Side (`old` or `new`) of the diff being selected.
    pub side: DiffSide,
    /// Zero-based inclusive start row across all files on `side`.
    pub start: usize,
    /// Zero-based inclusive end row across all files on `side`.
    pub end: usize,
}

/// Formatted markdown code reference ready for composer chips or review prompts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CodeReference {
    /// Stable deduplication identifier for this reference.
    pub id: String,
    /// Primary repository-relative file path.
    pub path: String,
    /// Compact `path:Lstart-Lend` label (with `(+N)` when spanning multiple spans).
    pub label: String,
    /// Markdown text containing the label and safely fenced code block(s).
    pub text: String,
}

/// Source-file line selection input for [`source_code_reference`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct SourceSelection {
    /// Repository-relative file path.
    pub path: String,
    /// One-based inclusive starting line number.
    pub start_line: usize,
    /// One-based inclusive ending line number.
    pub end_line: usize,
    /// Selected source code text.
    pub text: String,
}

/// Single-file diff row target resolved from a source line range for inline annotations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DiffAnnotationTarget {
    /// Side (`old` or `new`) of the diff containing the target row.
    pub side: DiffSide,
    /// Zero-based row index on `side`.
    pub line: usize,
}

/// One-based inclusive source line span resolved from a single-file diff row range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DiffSourceLineSpan {
    /// One-based inclusive starting source line number.
    pub start_line: usize,
    /// One-based inclusive ending source line number.
    pub end_line: usize,
}

/// Borrowed view of an indexed line in a [`DiffDocument`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct DiffLine<'a> {
    /// One-based line number in the old or new file.
    pub number: usize,
    /// Line text without the unified diff prefix character or trailing line ending.
    pub text: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexedLine {
    number: usize,
    text: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HunkRun {
    first: usize,
    offset: usize,
    count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SideRuns {
    old: Vec<HunkRun>,
    new: Vec<HunkRun>,
}

impl SideRuns {
    fn is_empty(&self) -> bool {
        self.old.is_empty() && self.new.is_empty()
    }

    fn side(&self, side: DiffSide) -> &[HunkRun] {
        match side {
            DiffSide::Old => &self.old,
            DiffSide::New => &self.new,
        }
    }

    fn target(&self, side: DiffSide, start: usize, end: usize) -> Option<DiffAnnotationTarget> {
        let run = self
            .side(side)
            .iter()
            .rev()
            .find(|r| r.count > 0 && r.first <= end)?;
        let last_number = run.first.saturating_add(run.count - 1);
        let number = end.min(last_number);
        if number < start {
            return None;
        }
        Some(DiffAnnotationTarget {
            side,
            line: run.offset.saturating_add(number - run.first),
        })
    }

    fn annotation_target(
        &self,
        start_line: usize,
        end_line: usize,
        side: Option<DiffSide>,
    ) -> Option<DiffAnnotationTarget> {
        let start = start_line.max(1);
        let end = end_line.max(start);
        if let Some(side) = side {
            return self.target(side, start, end);
        }
        self.target(DiffSide::New, end, end)
            .or_else(|| self.target(DiffSide::Old, end, end))
            .or_else(|| {
                (end > start)
                    .then(|| {
                        self.target(DiffSide::New, start, end)
                            .or_else(|| self.target(DiffSide::Old, start, end))
                    })
                    .flatten()
            })
    }

    fn source_range(
        &self,
        side: DiffSide,
        start: usize,
        end: usize,
    ) -> Option<DiffSourceLineSpan> {
        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let side_runs = self.side(side);
        let first = side_runs
            .iter()
            .rev()
            .find(|r| r.count > 0 && r.offset <= lo)?;
        let last = side_runs
            .iter()
            .rev()
            .find(|r| r.count > 0 && r.offset <= hi)?;
        if lo >= first.offset.saturating_add(first.count) {
            return None;
        }
        Some(DiffSourceLineSpan {
            start_line: first.first.saturating_add(lo - first.offset),
            end_line: last
                .first
                .saturating_add((last.count - 1).min(hi - last.offset)),
        })
    }
}

/// Indexed metadata and line-offset tables for one `diff --git` file section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFileIndex {
    path: String,
    added: usize,
    removed: usize,
    binary: bool,
    section: Range<usize>,
    old_offset: usize,
    new_offset: usize,
    old_lines: Vec<IndexedLine>,
    new_lines: Vec<IndexedLine>,
    runs: SideRuns,
}

impl DiffFileIndex {
    /// Returns the resolved file path for this section.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Builds a [`DiffFileStat`] for this section.
    #[must_use]
    pub fn stat(&self) -> DiffFileStat {
        DiffFileStat {
            path: self.path.clone(),
            added: self.added,
            removed: self.removed,
            binary: self.binary,
        }
    }

    const fn side_start(&self, side: DiffSide) -> usize {
        match side {
            DiffSide::Old => self.old_offset,
            DiffSide::New => self.new_offset,
        }
    }

    fn side_end(&self, side: DiffSide) -> usize {
        self.side_start(side) + self.side_lines(side).len()
    }

    fn side_lines(&self, side: DiffSide) -> &[IndexedLine] {
        match side {
            DiffSide::Old => &self.old_lines,
            DiffSide::New => &self.new_lines,
        }
    }
}

/// Cacheable parsed index of a unified git diff.
///
/// Builds per-file `old`/`new` line number and byte-slice tables in a single pass over the
/// owned patch text, enabling `O(log files + selected lines)` [`CodeReference`] generation
/// and zero-copy single-file diff lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffDocument {
    source: String,
    files: Vec<DiffFileIndex>,
    raw_runs: Option<SideRuns>,
    total_added: usize,
    total_removed: usize,
}

impl DiffDocument {
    /// Parses `patch` into a cacheable [`DiffDocument`], resolving paths from git headers.
    #[must_use]
    pub fn parse(patch: impl Into<String>) -> Self {
        Self::build(patch.into(), None)
    }

    /// Parses `patch` into a cacheable [`DiffDocument`], overriding section paths with `paths`.
    #[must_use]
    pub fn parse_with_paths<'a, I>(patch: impl Into<String>, paths: I) -> Self
    where
        I: IntoIterator<Item = &'a str>,
    {
        let overrides: Vec<&str> = paths.into_iter().collect();
        Self::build(patch.into(), Some(&overrides))
    }

    fn build(source: String, path_overrides: Option<&[&str]>) -> Self {
        let mut files = Vec::new();
        let mut total_added = 0usize;
        let mut total_removed = 0usize;
        let mut old_offset = 0usize;
        let mut new_offset = 0usize;

        for (index, section_range) in diff_section_ranges(&source).enumerate() {
            let mut parsed = index_section(&source, section_range, old_offset, new_offset);
            if let Some(overrides) = path_overrides
                && let Some(&override_path) = overrides.get(index)
            {
                parsed.path = override_path.to_owned();
            }
            old_offset = old_offset.saturating_add(parsed.old_lines.len());
            new_offset = new_offset.saturating_add(parsed.new_lines.len());
            if !parsed.path.is_empty() {
                total_added = total_added.saturating_add(parsed.added);
                total_removed = total_removed.saturating_add(parsed.removed);
            }
            files.push(parsed);
        }

        let raw_runs = if files.is_empty() {
            index_raw_runs(&source)
        } else {
            None
        };

        Self {
            source,
            files,
            raw_runs,
            total_added,
            total_removed,
        }
    }

    fn single_file_runs(&self) -> Option<&SideRuns> {
        match self.files.as_slice() {
            [single] => Some(&single.runs),
            [] => self.raw_runs.as_ref(),
            _ => None,
        }
    }

    /// Returns the number of indexed `diff --git` sections.
    #[must_use]
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// Returns all indexed file sections in patch order.
    #[must_use]
    pub fn files(&self) -> &[DiffFileIndex] {
        &self.files
    }

    /// Returns aggregated [`DiffStats`] across all sections with a non-empty resolved path.
    #[must_use]
    pub fn stats(&self) -> DiffStats {
        let files = self
            .files
            .iter()
            .filter(|file| !file.path.is_empty())
            .map(DiffFileIndex::stat)
            .collect();
        DiffStats {
            files,
            total_added: self.total_added,
            total_removed: self.total_removed,
        }
    }

    /// Returns the total added lines across all named files.
    #[must_use]
    pub const fn total_added(&self) -> usize {
        self.total_added
    }

    /// Returns the total removed lines across all named files.
    #[must_use]
    pub const fn total_removed(&self) -> usize {
        self.total_removed
    }

    /// Returns the raw `diff --git` section slice for `target_path`, if present.
    #[must_use]
    pub fn file_diff(&self, target_path: &str) -> Option<&str> {
        if target_path.is_empty() {
            return None;
        }
        self.files
            .iter()
            .find(|file| file.path == target_path)
            .map(|file| &self.source[file.section.clone()])
    }

    /// Returns the borrowed line entry at `line_index` on `side` for `file_index`.
    #[must_use]
    pub fn line(
        &self,
        file_index: usize,
        side: DiffSide,
        line_index: usize,
    ) -> Option<DiffLine<'_>> {
        let entry = self
            .files
            .get(file_index)?
            .side_lines(side)
            .get(line_index)?;
        Some(DiffLine {
            number: entry.number,
            text: &self.source[entry.text.clone()],
        })
    }

    /// Builds a [`CodeReference`] for `hunk` in `O(hunk lines)` time.
    #[must_use]
    pub fn hunk_code_reference(&self, hunk: DiffHunk) -> Option<CodeReference> {
        let file = self.files.get(hunk.file)?;
        if file.path.is_empty() {
            return None;
        }
        let removed = slice_clamped(&file.old_lines, hunk.old_start, hunk.old_lines);
        let added = slice_clamped(&file.new_lines, hunk.new_start, hunk.new_lines);
        let span_rows = if !added.is_empty() { added } else { removed };
        let first = span_rows.first()?.number;
        let last = span_rows.last()?.number;
        let label = line_span(&file.path, first, last);

        let capacity = removed
            .iter()
            .chain(added.iter())
            .map(|line| line.text.len() + 2)
            .sum();
        let mut body = String::with_capacity(capacity);
        let mut wrote_any = false;
        for line in removed {
            if wrote_any {
                body.push('\n');
            }
            body.push('-');
            body.push_str(&self.source[line.text.clone()]);
            wrote_any = true;
        }
        for line in added {
            if wrote_any {
                body.push('\n');
            }
            body.push('+');
            body.push_str(&self.source[line.text.clone()]);
            wrote_any = true;
        }

        let text = quote_code_block(&label, &body);
        let id = format!(
            "{label}#{},{},{},{}",
            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
        );
        Some(CodeReference {
            id,
            path: file.path.clone(),
            label,
            text,
        })
    }

    /// Builds a [`CodeReference`] for a global line selection in `O(log files + selected lines)` time.
    #[must_use]
    pub fn line_code_reference(&self, range: DiffLineRange) -> Option<CodeReference> {
        if range.end < range.start || self.files.is_empty() {
            return None;
        }
        let start_file = self
            .files
            .partition_point(|file| file.side_end(range.side) <= range.start);
        let mut refs = Vec::new();
        let mut labels = Vec::new();
        let mut first_path = "";

        for file in &self.files[start_file..] {
            let file_start = file.side_start(range.side);
            if file_start > range.end {
                break;
            }
            if file.path.is_empty() {
                continue;
            }
            let side_lines = file.side_lines(range.side);
            let local_start = range.start.saturating_sub(file_start);
            let local_end = (range.end - file_start)
                .saturating_add(1)
                .min(side_lines.len());
            if local_start >= local_end {
                continue;
            }
            let rows = &side_lines[local_start..local_end];
            let mut i = 0;
            while i < rows.len() {
                let mut end = i + 1;
                while end < rows.len()
                    && rows[end - 1].number.checked_add(1) == Some(rows[end].number)
                {
                    end += 1;
                }
                if first_path.is_empty() {
                    first_path = &file.path;
                }
                let label = line_span(&file.path, rows[i].number, rows[end - 1].number);
                let joined = join_indexed_lines(&self.source, &rows[i..end]);
                refs.push(quote_code_block(&label, &joined));
                labels.push(label);
                i = end;
            }
        }

        if refs.is_empty() {
            return None;
        }
        let label = if labels.len() == 1 {
            labels[0].clone()
        } else {
            format!("{} (+{})", labels[0], labels.len() - 1)
        };
        let id = format!("{}#{}", labels.join(","), range.side.as_str());
        Some(CodeReference {
            id,
            path: first_path.to_owned(),
            label,
            text: refs.join("\n\n"),
        })
    }

    /// Maps a one-based source line span `[start_line, end_line]` to a zero-based row on a
    /// single-file diff (or headerless unified hunks), returning `None` for multi-file patches.
    #[must_use]
    pub fn annotation_target(
        &self,
        start_line: usize,
        end_line: usize,
        side: Option<DiffSide>,
    ) -> Option<DiffAnnotationTarget> {
        self.single_file_runs()?
            .annotation_target(start_line, end_line, side)
    }

    /// Maps a zero-based row range `[start, end]` on `side` of a single-file diff (or headerless
    /// unified hunks) back to one-based source line numbers, returning `None` for multi-file patches.
    #[must_use]
    pub fn source_range(
        &self,
        side: DiffSide,
        start: usize,
        end: usize,
    ) -> Option<DiffSourceLineSpan> {
        self.single_file_runs()?.source_range(side, start, end)
    }
}

/// Parses unified git patch statistics, handling git headers, renames/copies, deletions,
/// quoted octal UTF-8 paths, and binary file markers.
#[must_use]
pub fn parse_patch_stats(patch: &str) -> DiffStats {
    let mut stats = DiffStats::default();
    for range in diff_section_ranges(patch) {
        let mut lines = patch[range].lines();
        let Some(first) = lines.next() else {
            continue;
        };
        let mut header = first
            .strip_prefix("diff --git ")
            .map(SectionHeader::from_diff_git)
            .unwrap_or_default();
        let mut added = 0usize;
        let mut removed = 0usize;
        let mut in_hunk = false;
        for line in lines {
            if !in_hunk {
                if line.starts_with("@@ ") {
                    in_hunk = true;
                } else {
                    header.apply_line(line);
                }
                continue;
            }
            if line.starts_with("@@ ") {
                continue;
            }
            if line.starts_with('+') {
                added = added.saturating_add(1);
            } else if line.starts_with('-') {
                removed = removed.saturating_add(1);
            }
        }
        let binary = header.binary;
        let path = header.resolve_path();
        if path.is_empty() {
            continue;
        }
        stats.total_added = stats.total_added.saturating_add(added);
        stats.total_removed = stats.total_removed.saturating_add(removed);
        stats.files.push(DiffFileStat {
            path,
            added,
            removed,
            binary,
        });
    }
    stats
}

/// Extracts the raw `diff --git` section matching `target_path` from `patch`.
#[must_use]
pub fn extract_file_diff<'a>(patch: &'a str, target_path: &str) -> Option<&'a str> {
    if patch.is_empty() || target_path.is_empty() {
        return None;
    }
    for range in diff_section_ranges(patch) {
        let section = &patch[range];
        if parse_section_header(section).resolve_path() == target_path {
            return Some(section);
        }
    }
    None
}

/// Formats a compact `path:Lstart-Lend` (or `path:Lstart` for single lines) label.
#[must_use]
pub fn line_span(path: &str, first: usize, last: usize) -> String {
    if last != first {
        format!("{path}:L{first}-L{last}")
    } else {
        format!("{path}:L{first}")
    }
}

/// Wraps `text` under `label` in a CommonMark backtick fence that escalates past any closing
/// backtick fence line inside `text`.
#[must_use]
pub fn quote_code_block(label: &str, text: &str) -> String {
    let mut fence_len = 3usize;
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let bytes = line.as_bytes();
        let mut idx = 0;
        while idx < bytes.len() && idx < 3 && bytes[idx] == b' ' {
            idx += 1;
        }
        let ticks_start = idx;
        while idx < bytes.len() && bytes[idx] == b'`' {
            idx += 1;
        }
        let ticks = idx - ticks_start;
        if ticks >= 3 && bytes[idx..].iter().all(|&b| b == b' ' || b == b'\t') {
            fence_len = fence_len.max(ticks + 1);
        }
    }
    let fence = "`".repeat(fence_len);
    let mut out = String::with_capacity(label.len() + text.len() + fence_len * 2 + 4);
    out.push_str(label);
    out.push('\n');
    out.push_str(&fence);
    out.push('\n');
    out.push_str(text);
    out.push('\n');
    out.push_str(&fence);
    out
}

/// Validates a source-reader selection and produces a fenced [`CodeReference`].
///
/// # Errors
/// Returns an error if the file path escapes the repository or the line selection is invalid.
pub fn source_code_reference(selection: &SourceSelection) -> Result<CodeReference> {
    ensure!(is_safe_repo_path(&selection.path), "请选择仓库内的文件");
    ensure!(
        selection.start_line >= 1
            && selection.end_line >= selection.start_line
            && !selection.text.is_empty(),
        "所选代码范围无效，请重新选择代码行"
    );
    let label = line_span(&selection.path, selection.start_line, selection.end_line);
    let text = quote_code_block(&label, &selection.text);
    Ok(CodeReference {
        id: format!("{label}#source"),
        path: selection.path.clone(),
        label,
        text,
    })
}

fn is_safe_repo_path(path: &str) -> bool {
    if path.trim().is_empty() || path.contains('\0') {
        return false;
    }
    let bytes = path.as_bytes();
    if matches!(bytes.first(), Some(b'/' | b'\\')) {
        return false;
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    !path.split(['/', '\\']).any(|seg| seg == "..")
}

#[derive(Default)]
struct SectionHeader {
    path: String,
    old_path: String,
    deleted: bool,
    binary: bool,
}

impl SectionHeader {
    fn from_diff_git(rest: &str) -> Self {
        let (old_path, path) = parse_diff_git_paths(rest);
        Self {
            path,
            old_path,
            deleted: false,
            binary: false,
        }
    }

    fn set_old_token(&mut self, token: &str) {
        let raw = unquote_git_path(token);
        if raw != "/dev/null" {
            self.old_path = raw.strip_prefix("a/").unwrap_or(&raw).to_owned();
        }
    }

    fn set_new_token(&mut self, token: &str) {
        let raw = unquote_git_path(token);
        if raw == "/dev/null" {
            self.deleted = true;
        } else {
            self.path = raw.strip_prefix("b/").unwrap_or(&raw).to_owned();
        }
    }

    fn apply_line(&mut self, line: &str) {
        if let Some(to) = line.strip_prefix("rename to ") {
            self.path = unquote_git_path(to);
        } else if let Some(from) = line.strip_prefix("rename from ") {
            self.old_path = unquote_git_path(from);
        } else if let Some(to) = line.strip_prefix("copy to ") {
            self.path = unquote_git_path(to);
        } else if let Some(from) = line.strip_prefix("copy from ") {
            self.old_path = unquote_git_path(from);
        } else if let Some(from) = line.strip_prefix("--- ") {
            self.set_old_token(from.trim_end_matches('\t'));
        } else if let Some(to) = line.strip_prefix("+++ ") {
            self.set_new_token(to.trim_end_matches('\t'));
        } else if line == "GIT binary patch" {
            self.binary = true;
        } else if let Some(inner) = line
            .strip_prefix("Binary files ")
            .and_then(|s| s.strip_suffix(" differ"))
        {
            self.binary = true;
            self.apply_binary_files(inner);
        }
    }

    fn apply_binary_files(&mut self, inner: &str) {
        if let Some(left) = inner.strip_suffix(" and /dev/null") {
            self.deleted = true;
            self.set_old_token(left);
            return;
        }
        if let Some(right) = inner.strip_prefix("/dev/null and ") {
            let raw = unquote_git_path(right);
            if raw != "/dev/null" {
                self.path = raw.strip_prefix("b/").unwrap_or(&raw).to_owned();
            }
            return;
        }
        match split_git_path_pair(inner, BINARY_PAIR_SEPS) {
            Some((left, right, true)) => {
                self.set_old_token(left);
                self.set_new_token(right);
            }
            Some((_, right, false)) if self.path.is_empty() => {
                self.path = unquote_prefixed(right, "b/");
            }
            _ => {}
        }
    }

    fn resolve_path(self) -> String {
        if self.deleted && !self.old_path.is_empty() {
            self.old_path
        } else if !self.path.is_empty() {
            self.path
        } else {
            self.old_path
        }
    }
}

fn parse_section_header(section: &str) -> SectionHeader {
    let mut lines = section.lines();
    let Some(first) = lines.next() else {
        return SectionHeader::default();
    };
    let mut header = first
        .strip_prefix("diff --git ")
        .map(SectionHeader::from_diff_git)
        .unwrap_or_default();
    for line in lines {
        if line.starts_with("@@ ") {
            break;
        }
        header.apply_line(line);
    }
    header
}

#[derive(Default)]
struct HunkAccumulator {
    added: usize,
    removed: usize,
    old_lines: Vec<IndexedLine>,
    new_lines: Vec<IndexedLine>,
    old_runs: Vec<HunkRun>,
    new_runs: Vec<HunkRun>,
    old_num: usize,
    new_num: usize,
    in_hunk: bool,
    has_coords: bool,
}

impl HunkAccumulator {
    fn start_hunk(&mut self, old_start: usize, new_start: usize) {
        self.old_num = old_start;
        self.new_num = new_start;
        self.old_runs.push(HunkRun {
            first: old_start,
            offset: self.old_lines.len(),
            count: 0,
        });
        self.new_runs.push(HunkRun {
            first: new_start,
            offset: self.new_lines.len(),
            count: 0,
        });
        self.in_hunk = true;
        self.has_coords = true;
    }

    fn push_body_line(&mut self, prefix: u8, text: Range<usize>) {
        match prefix {
            b' ' if self.has_coords => {
                self.old_lines.push(IndexedLine {
                    number: self.old_num,
                    text: text.clone(),
                });
                self.new_lines.push(IndexedLine {
                    number: self.new_num,
                    text,
                });
                if let Some(run) = self.old_runs.last_mut() {
                    run.count = run.count.saturating_add(1);
                }
                if let Some(run) = self.new_runs.last_mut() {
                    run.count = run.count.saturating_add(1);
                }
                self.old_num = self.old_num.saturating_add(1);
                self.new_num = self.new_num.saturating_add(1);
            }
            b'-' => {
                self.removed = self.removed.saturating_add(1);
                if self.has_coords {
                    self.old_lines.push(IndexedLine {
                        number: self.old_num,
                        text,
                    });
                    if let Some(run) = self.old_runs.last_mut() {
                        run.count = run.count.saturating_add(1);
                    }
                    self.old_num = self.old_num.saturating_add(1);
                }
            }
            b'+' => {
                self.added = self.added.saturating_add(1);
                if self.has_coords {
                    self.new_lines.push(IndexedLine {
                        number: self.new_num,
                        text,
                    });
                    if let Some(run) = self.new_runs.last_mut() {
                        run.count = run.count.saturating_add(1);
                    }
                    self.new_num = self.new_num.saturating_add(1);
                }
            }
            _ => {}
        }
    }
}

fn index_raw_runs(source: &str) -> Option<SideRuns> {
    let mut runs = SideRuns::default();
    let mut old_offset = 0usize;
    let mut new_offset = 0usize;
    let mut in_hunk = false;

    for (line_start, line_end) in line_byte_ranges(source, 0..source.len()) {
        let trimmed_end = if line_end > line_start && source.as_bytes()[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };
        let line = &source[line_start..trimmed_end];
        if let Some((old_start, new_start)) = parse_hunk_header(line) {
            in_hunk = true;
            runs.old.push(HunkRun {
                first: old_start,
                offset: old_offset,
                count: 0,
            });
            runs.new.push(HunkRun {
                first: new_start,
                offset: new_offset,
                count: 0,
            });
            continue;
        }
        if !in_hunk || line.starts_with("@@ ") {
            continue;
        }
        match line.as_bytes().first().copied() {
            Some(b' ') => {
                if let Some(run) = runs.old.last_mut() {
                    run.count = run.count.saturating_add(1);
                    old_offset = old_offset.saturating_add(1);
                }
                if let Some(run) = runs.new.last_mut() {
                    run.count = run.count.saturating_add(1);
                    new_offset = new_offset.saturating_add(1);
                }
            }
            Some(b'-') => {
                if let Some(run) = runs.old.last_mut() {
                    run.count = run.count.saturating_add(1);
                    old_offset = old_offset.saturating_add(1);
                }
            }
            Some(b'+') => {
                if let Some(run) = runs.new.last_mut() {
                    run.count = run.count.saturating_add(1);
                    new_offset = new_offset.saturating_add(1);
                }
            }
            _ => {}
        }
    }

    (!runs.is_empty()).then_some(runs)
}

fn index_section(
    source: &str,
    section: Range<usize>,
    old_offset: usize,
    new_offset: usize,
) -> DiffFileIndex {
    let mut header = SectionHeader::default();
    let mut hunk = HunkAccumulator::default();
    let mut first_line = true;

    for (line_start, line_end) in line_byte_ranges(source, section.clone()) {
        let trimmed_end = if line_end > line_start && source.as_bytes()[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };
        let line = &source[line_start..trimmed_end];
        if first_line {
            first_line = false;
            if let Some(rest) = line.strip_prefix("diff --git ") {
                header = SectionHeader::from_diff_git(rest);
                continue;
            }
        }
        if let Some((old_start, new_start)) = parse_hunk_header(line) {
            hunk.start_hunk(old_start, new_start);
            continue;
        }
        if !hunk.in_hunk {
            if line.starts_with("@@ ") {
                hunk.in_hunk = true;
            } else {
                header.apply_line(line);
            }
            continue;
        }
        if line.starts_with("@@ ") {
            continue;
        }
        if let Some(&prefix) = line.as_bytes().first() {
            hunk.push_body_line(prefix, (line_start + 1)..trimmed_end);
        }
    }

    let binary = header.binary;
    DiffFileIndex {
        path: header.resolve_path(),
        added: hunk.added,
        removed: hunk.removed,
        binary,
        section,
        old_offset,
        new_offset,
        old_lines: hunk.old_lines,
        new_lines: hunk.new_lines,
        runs: SideRuns {
            old: hunk.old_runs,
            new: hunk.new_runs,
        },
    }
}

fn diff_section_ranges(patch: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    const MARKER: &str = "\ndiff --git ";
    let mut pos = if patch.starts_with("diff --git ") {
        Some(0)
    } else {
        patch.find(MARKER).map(|idx| idx + 1)
    };
    std::iter::from_fn(move || {
        let start = pos?;
        if let Some(rel_next) = patch[start..].find(MARKER) {
            let end = start + rel_next + 1;
            pos = Some(end);
            Some(start..end)
        } else {
            pos = None;
            Some(start..patch.len())
        }
    })
}

fn line_byte_ranges(
    source: &str,
    bounds: Range<usize>,
) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut pos = bounds.start;
    let end = bounds.end;
    std::iter::from_fn(move || {
        if pos >= end {
            return None;
        }
        let start = pos;
        if let Some(rel_nl) = source[start..end].find('\n') {
            let line_end = start + rel_nl;
            pos = line_end + 1;
            Some((start, line_end))
        } else {
            pos = end;
            Some((start, end))
        }
    })
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old_start, rest) = take_ascii_usize(rest)?;
    let rest = skip_optional_count(rest)?;
    let rest = rest.strip_prefix(" +")?;
    let (new_start, rest) = take_ascii_usize(rest)?;
    let rest = skip_optional_count(rest)?;
    rest.starts_with(" @@").then_some((old_start, new_start))
}

fn take_ascii_usize(s: &str) -> Option<(usize, &str)> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let value = s[..digits].parse::<usize>().ok()?;
    Some((value, &s[digits..]))
}

fn skip_optional_count(s: &str) -> Option<&str> {
    if let Some(after_comma) = s.strip_prefix(',') {
        let digits = after_comma.bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0).then_some(&after_comma[digits..])
    } else {
        Some(s)
    }
}

fn slice_clamped<T>(slice: &[T], start: usize, len: usize) -> &[T] {
    let s = start.min(slice.len());
    let e = start.saturating_add(len).min(slice.len());
    &slice[s..e]
}

fn join_indexed_lines(source: &str, rows: &[IndexedLine]) -> String {
    let capacity: usize = rows
        .iter()
        .map(|row| row.text.len())
        .sum::<usize>()
        .saturating_add(rows.len().saturating_sub(1));
    let mut out = String::with_capacity(capacity);
    for (idx, row) in rows.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&source[row.text.clone()]);
    }
    out
}

#[derive(Clone, Copy)]
struct PathPairSeps {
    sep: &'static str,
    quoted_b: &'static str,
    plain_b: &'static str,
    allow_unseparated_quoted: bool,
}

const DIFF_GIT_PAIR_SEPS: PathPairSeps = PathPairSeps {
    sep: " ",
    quoted_b: " \"b/",
    plain_b: " b/",
    allow_unseparated_quoted: true,
};

const BINARY_PAIR_SEPS: PathPairSeps = PathPairSeps {
    sep: " and ",
    quoted_b: " and \"b/",
    plain_b: " and b/",
    allow_unseparated_quoted: false,
};

fn unquote_prefixed(raw: &str, prefix: &str) -> String {
    let unquoted = unquote_git_path(raw);
    unquoted
        .strip_prefix(prefix)
        .unwrap_or(&unquoted)
        .to_owned()
}

fn split_git_path_pair(s: &str, seps: PathPairSeps) -> Option<(&str, &str, bool)> {
    if s.starts_with('"')
        && let Some((left, tail)) = split_quoted_token(s)
    {
        if let Some(right) = tail.strip_prefix(seps.sep) {
            return Some((left, right, true));
        }
        if seps.allow_unseparated_quoted {
            return Some((left, tail, true));
        }
    }
    let sep_len = seps.sep.len();
    if s.starts_with("a/") && s.len() >= sep_len + 6 && (s.len() - sep_len).is_multiple_of(2) {
        let mid = (s.len() - sep_len) / 2;
        if s.as_bytes().get(mid..mid + sep_len) == Some(seps.sep.as_bytes()) {
            let left = &s[..mid];
            let right = &s[mid + sep_len..];
            if let (Some(l), Some(r)) = (left.strip_prefix("a/"), right.strip_prefix("b/"))
                && !l.is_empty()
                && l == r
            {
                return Some((left, right, true));
            }
        }
    }
    s.rfind(seps.quoted_b)
        .or_else(|| s.rfind(seps.plain_b))
        .map(|idx| (&s[..idx], &s[idx + sep_len..], false))
}

fn parse_diff_git_paths(rest: &str) -> (String, String) {
    split_git_path_pair(rest, DIFF_GIT_PAIR_SEPS).map_or_else(
        || (String::new(), String::new()),
        |(left, right, _)| (unquote_prefixed(left, "a/"), unquote_prefixed(right, "b/")),
    )
}

fn split_quoted_token(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut i = 1;
    let mut escaped = false;
    while i < bytes.len() {
        if escaped {
            escaped = false;
        } else if bytes[i] == b'\\' {
            escaped = true;
        } else if bytes[i] == b'"' {
            return Some((&s[..=i], &s[i + 1..]));
        }
        i += 1;
    }
    None
}

fn unquote_git_path(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return s.to_owned();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] == b'\\' && i + 1 < inner.len() {
            i += 1;
            match inner[i] {
                b'"' => out.push(b'"'),
                b'\\' => out.push(b'\\'),
                b't' => out.push(b'\t'),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0c),
                b'v' => out.push(0x0b),
                b'0'..=b'7' if i + 2 < inner.len() => {
                    let d0 = inner[i] - b'0';
                    let d1 = inner[i + 1].wrapping_sub(b'0');
                    let d2 = inner[i + 2].wrapping_sub(b'0');
                    if d1 < 8 && d2 < 8 {
                        out.push((d0 << 6) | (d1 << 3) | d2);
                        i += 2;
                    } else {
                        out.push(inner[i]);
                    }
                }
                other => out.push(other),
            }
        } else {
            out.push(inner[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{
        DiffAnnotationTarget, DiffDocument, DiffFileStat, DiffSide, DiffSourceLineSpan, DiffStats,
        parse_patch_stats,
    };

    const SAMPLE_PATCH: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@
 fn a() {}
-fn old() {}
+fn new_one() {}
+fn new_two() {}
 fn tail() {}
@@ -20,2 +21,2 @@
-let before = \"旧值\";
+let after = \"新值 🚀\";
 // end
diff --git a/old_name.txt b/new_name.txt
similarity index 100%
rename from old_name.txt
rename to new_name.txt
diff --git a/orig.rs b/copied.rs
similarity index 100%
copy from orig.rs
copy to copied.rs
diff --git a/deleted.rs b/deleted.rs
deleted file mode 100644
--- a/deleted.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-gone_one
-gone_two
diff --git a/assets/logo.png b/assets/logo.png
Binary files a/assets/logo.png and b/assets/logo.png differ
diff --git a/assets/old.png b/assets/old.png
Binary files a/assets/old.png and /dev/null differ
diff --git \"a/docs/\\344\\270\\255\\346\\226\\207 \\360\\237\\232\\200.md\" \"b/docs/\\344\\270\\255\\346\\226\\207 \\360\\237\\232\\200.md\"
index 3333333..4444444 100644
--- \"a/docs/\\344\\270\\255\\346\\226\\207 \\360\\237\\232\\200.md\"
+++ \"b/docs/\\344\\270\\255\\346\\226\\207 \\360\\237\\232\\200.md\"
@@ -1 +1,3 @@
-```
+````
+hello
+````
";

    #[test]
    fn parse_patch_stats_covers_headers_renames_copies_deletions_and_binaries() {
        let stats = parse_patch_stats(SAMPLE_PATCH);
        assert_eq!(
            stats,
            DiffStats {
                files: vec![
                    DiffFileStat {
                        path: "src/lib.rs".into(),
                        added: 3,
                        removed: 2,
                        binary: false,
                    },
                    DiffFileStat {
                        path: "new_name.txt".into(),
                        added: 0,
                        removed: 0,
                        binary: false,
                    },
                    DiffFileStat {
                        path: "copied.rs".into(),
                        added: 0,
                        removed: 0,
                        binary: false,
                    },
                    DiffFileStat {
                        path: "deleted.rs".into(),
                        added: 0,
                        removed: 2,
                        binary: false,
                    },
                    DiffFileStat {
                        path: "assets/logo.png".into(),
                        added: 0,
                        removed: 0,
                        binary: true,
                    },
                    DiffFileStat {
                        path: "assets/old.png".into(),
                        added: 0,
                        removed: 0,
                        binary: true,
                    },
                    DiffFileStat {
                        path: "docs/中文 🚀.md".into(),
                        added: 3,
                        removed: 1,
                        binary: false,
                    },
                ],
                total_added: 6,
                total_removed: 5,
            }
        );

        let doc = DiffDocument::parse(SAMPLE_PATCH);
        assert_eq!(doc.stats(), stats);
        assert_eq!(doc.total_added(), 6);
        assert_eq!(doc.total_removed(), 5);
    }

    #[test]
    fn single_file_line_mapping_supports_git_sections_truncated_raw_hunks_and_rejects_multi_file() {
        let single_file = "\
diff --git a/src/sample.ts b/src/sample.ts
index 1111111..2222222 100644
--- a/src/sample.ts
+++ b/src/sample.ts
@@ -1,3 +1,4 @@
 const a = 1;
-const oldLine = 2;
+const newOne = 2;
+const newTwo = 3;
 const tail = 4;
@@ -20,2 +21,2 @@
-const gone = true;
+const kept = true;
 export {};
";
        let doc = DiffDocument::parse(single_file);
        assert_eq!(
            doc.annotation_target(2, 2, None),
            Some(DiffAnnotationTarget {
                side: DiffSide::New,
                line: 1,
            })
        );
        assert_eq!(
            doc.annotation_target(2, 3, None),
            Some(DiffAnnotationTarget {
                side: DiffSide::New,
                line: 2,
            })
        );
        assert_eq!(
            doc.annotation_target(20, 20, None),
            Some(DiffAnnotationTarget {
                side: DiffSide::Old,
                line: 3,
            })
        );
        assert_eq!(
            doc.annotation_target(21, 22, None),
            Some(DiffAnnotationTarget {
                side: DiffSide::New,
                line: 5,
            })
        );
        assert_eq!(
            doc.annotation_target(1, 10, None),
            Some(DiffAnnotationTarget {
                side: DiffSide::New,
                line: 3,
            })
        );
        assert_eq!(doc.annotation_target(99, 100, None), None);
        assert_eq!(
            doc.source_range(DiffSide::New, 4, 5),
            Some(DiffSourceLineSpan {
                start_line: 21,
                end_line: 22,
            })
        );
        assert_eq!(
            doc.source_range(DiffSide::New, 5, 4),
            Some(DiffSourceLineSpan {
                start_line: 21,
                end_line: 22,
            })
        );
        assert_eq!(
            doc.source_range(DiffSide::Old, 3, 3),
            Some(DiffSourceLineSpan {
                start_line: 20,
                end_line: 20,
            })
        );

        let truncated_raw =
            DiffDocument::parse("@@ -10 +10 @@\r\n-old\r\n+new\r\n@@ -41,0 +42,3 @@\r\n+first\r\n+second");
        assert_eq!(truncated_raw.file_count(), 0);
        assert!(truncated_raw.stats().files.is_empty());
        assert_eq!(
            truncated_raw.annotation_target(10, 10, None),
            Some(DiffAnnotationTarget {
                side: DiffSide::New,
                line: 0,
            })
        );
        assert_eq!(
            truncated_raw.annotation_target(10, 10, Some(DiffSide::Old)),
            Some(DiffAnnotationTarget {
                side: DiffSide::Old,
                line: 0,
            })
        );
        assert_eq!(
            truncated_raw.annotation_target(42, 42, Some(DiffSide::Old)),
            None
        );
        assert_eq!(truncated_raw.annotation_target(44, 44, None), None);
        assert_eq!(
            truncated_raw.annotation_target(42, 44, None),
            Some(DiffAnnotationTarget {
                side: DiffSide::New,
                line: 2,
            })
        );
        assert_eq!(
            truncated_raw.source_range(DiffSide::New, 1, 2),
            Some(DiffSourceLineSpan {
                start_line: 42,
                end_line: 43,
            })
        );
        assert_eq!(
            truncated_raw.source_range(DiffSide::New, 1, 99),
            Some(DiffSourceLineSpan {
                start_line: 42,
                end_line: 43,
            })
        );

        let deletion = DiffDocument::parse("@@ -27,2 +26,0 @@\n-one\n-two");
        assert_eq!(
            deletion.annotation_target(28, 28, None),
            Some(DiffAnnotationTarget {
                side: DiffSide::Old,
                line: 1,
            })
        );
        assert_eq!(deletion.source_range(DiffSide::New, 0, 1), None);

        let multi_file = DiffDocument::parse(SAMPLE_PATCH);
        assert_eq!(multi_file.annotation_target(1, 1, None), None);
        assert_eq!(multi_file.source_range(DiffSide::New, 0, 0), None);
    }
}
