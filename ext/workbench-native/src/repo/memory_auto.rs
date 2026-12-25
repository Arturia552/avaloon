//! Deterministic, non-blocking, low-noise automatic repository memory proposal distillation.
//!
//! Generates pending (`proposed`) repository memories via [`memory::propose_memory`] on two
//! high-signal lifecycle milestones without ever blocking or failing the main workflow:
//! 1. Verification recovery (`artifact_ready` after `>= 2` failures or `>= 1` `verification_repair`):
//!    distills at most 1 [`RepoMemoryKind::Pitfall`] proposal.
//! 2. Delivery completion (`merged` / `applied`):
//!    distills at most 2 high-value [`RepoMemoryKind::Contract`] / [`RepoMemoryKind::Decision`]
//!    proposals from pinned, non-superseded session board posts.

use crate::{
    project::git,
    repo::{
        board::{self, BoardAuthorKind, BoardPostKind},
        memory::{
            self, MAX_BODY_CHARS, MAX_TITLE_CHARS, ProposeRepoMemoryInput, RepoMemory,
            RepoMemoryKind,
        },
    },
    state::State,
};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    fmt::Write as _,
    path::Path,
    str::FromStr,
    sync::LazyLock,
};

/// Repository pending proposal high-water mark below [`memory::MAX_PENDING_PROPOSALS_PER_REPO`] (64).
/// Automatic distillation silently skips once pending proposals reach this threshold.
pub(crate) const AUTO_PROPOSAL_HIGH_WATER_MARK: usize = 48;
/// Minimum failed verification runs in the current recovery cycle required to trigger without repair.
pub(crate) const MIN_VERIFICATION_FAILURES: usize = 2;
/// Minimum `verification_repair` events in the current recovery cycle required to trigger distillation.
pub(crate) const MIN_VERIFICATION_REPAIRS: usize = 1;
/// Maximum `Pitfall` proposals emitted per verification recovery cycle.
pub(crate) const MAX_VERIFICATION_PROPOSALS: usize = 1;
/// Maximum proposals emitted per delivered session (`merged` / `applied`).
pub(crate) const MAX_DELIVERY_PROPOSALS: usize = 2;

const AUTO_TITLE_MAX_CHARS: usize = 96;
const AUTO_BODY_MAX_CHARS: usize = 2_400;
const MAX_DISTILLED_CASES: usize = 4;
const MAX_DISTILLED_DIAGNOSTICS: usize = 4;
const MAX_DISTILLED_REPAIR_SUMMARIES: usize = 3;
const MAX_DISTILLED_PATHS: usize = 12;
const SUBSTANTIVE_BOARD_POST_MIN_CHARS: usize = 24;

const TAG_AUTO_DISTILLED: &str = "auto-distilled";
const TAG_VERIFICATION_RECOVERY: &str = "verification-recovery";
const TAG_AUTO_DELIVERY: &str = "auto-delivery";
const TAG_FP_PREFIX: &str = "fp:";

const VERIFICATION_PASS_SQL: &str = "json_extract(event,'$.kind')='verification' \
    AND (json_extract(event,'$.status')='passed' \
         OR (json_extract(event,'$.status') IS NULL AND json_extract(event,'$.passed')=1))";

const VERIFICATION_FAIL_SQL: &str = "json_extract(event,'$.kind')='verification' \
    AND (json_extract(event,'$.status')='failed' \
         OR (json_extract(event,'$.status') IS NULL AND json_extract(event,'$.passed')=0))";

/// Summary of an automatic memory distillation pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AutoDistillOutcome {
    pub(crate) proposed: Vec<RepoMemory>,
    pub(crate) skipped_high_water: bool,
    pub(crate) skipped_duplicates: usize,
    pub(crate) skipped_threshold: bool,
}

#[derive(Debug, Clone)]
struct TimelineRow {
    task_id: Option<String>,
    event: Value,
}

#[derive(Debug, Clone)]
struct DistilledDiagnostic {
    file: String,
    line: Option<u64>,
    code: String,
    message: String,
    is_error: bool,
}

impl DistilledDiagnostic {
    fn render(&self) -> String {
        let mut out = String::new();
        if !self.file.is_empty() {
            out.push_str(&self.file);
            if let Some(ln) = self.line {
                let _ = write!(out, ":{ln}");
            }
            out.push(' ');
        }
        if !self.code.is_empty() {
            let _ = write!(out, "[{}] ", self.code);
        }
        out.push_str(&self.message);
        out.trim().to_owned()
    }
}

#[derive(Debug, Clone)]
struct PinnedBoardCandidate {
    id: i64,
    rev: i64,
    author_kind: BoardAuthorKind,
    kind: BoardPostKind,
    body: String,
}

impl PinnedBoardCandidate {
    fn sort_key(
        &self,
    ) -> (
        u8,
        bool,
        std::cmp::Reverse<i64>,
        std::cmp::Reverse<usize>,
        std::cmp::Reverse<i64>,
    ) {
        let author_rank = match self.author_kind {
            BoardAuthorKind::Coordinator | BoardAuthorKind::User => 0,
            BoardAuthorKind::Worker => 1,
            BoardAuthorKind::System => 2,
        };
        let trimmed = self.body.trim();
        let non_ws_chars = trimmed.chars().filter(|c| !c.is_whitespace()).count();
        let not_substantive = non_ws_chars < SUBSTANTIVE_BOARD_POST_MIN_CHARS;
        let has_structure = trimmed.lines().any(|line| {
            let l = line.trim_start();
            l.starts_with('#') || l.starts_with("- ") || l.starts_with("* ") || l.starts_with("1.")
        });
        let richness = non_ws_chars.min(600) + if has_structure { 100 } else { 0 };
        (
            author_rank,
            not_substantive,
            std::cmp::Reverse(self.rev),
            std::cmp::Reverse(richness),
            std::cmp::Reverse(self.id),
        )
    }
}

struct DeduplicationIndex {
    source_post_ids: HashSet<i64>,
    normalized_titles: HashSet<String>,
    fingerprint_tags: HashSet<String>,
    content_fingerprints: HashSet<String>,
}

impl DeduplicationIndex {
    fn load(db: &Connection, root: &str) -> Result<Self> {
        let mut index = Self {
            source_post_ids: HashSet::new(),
            normalized_titles: HashSet::new(),
            fingerprint_tags: HashSet::new(),
            content_fingerprints: HashSet::new(),
        };
        let mut stmt = db.prepare_cached(
            "SELECT kind, title, body, tags, source_post_id
             FROM repo_memories
             WHERE root = ?1 AND status IN ('active', 'proposed', 'rejected')",
        )?;
        let mut rows = stmt.query([root])?;
        while let Some(row) = rows.next()? {
            let kind_raw: String = row.get(0)?;
            let title: String = row.get(1)?;
            let body: String = row.get(2)?;
            let tags_raw: String = row.get(3)?;
            let source_post_id: Option<i64> = row.get(4)?;
            let kind = RepoMemoryKind::from_str(&kind_raw).ok();
            let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
            index.insert_parts(kind, &title, &body, &tags, source_post_id);
        }
        Ok(index)
    }

    fn insert_parts(
        &mut self,
        kind: Option<RepoMemoryKind>,
        title: &str,
        body: &str,
        tags: &[String],
        source_post_id: Option<i64>,
    ) {
        if let Some(pid) = source_post_id {
            self.source_post_ids.insert(pid);
        }
        let norm_title = normalize_title_key(title);
        if !norm_title.is_empty() {
            self.normalized_titles.insert(norm_title);
        }
        for tag in tags {
            if tag.starts_with(TAG_FP_PREFIX) {
                self.fingerprint_tags.insert(tag.to_ascii_lowercase());
            }
        }
        if let Some(kind) = kind {
            self.content_fingerprints
                .insert(content_fingerprint(kind, body));
        }
    }

    fn record(&mut self, memory: &RepoMemory) {
        self.insert_parts(
            Some(memory.kind),
            &memory.title,
            &memory.body,
            &memory.tags,
            memory.source_post_id,
        );
    }

    fn is_duplicate(
        &self,
        kind: RepoMemoryKind,
        title: &str,
        body: &str,
        source_post_id: Option<i64>,
        fp_tag: &str,
    ) -> bool {
        if let Some(pid) = source_post_id
            && self.source_post_ids.contains(&pid)
        {
            return true;
        }
        let norm_title = normalize_title_key(title);
        if !norm_title.is_empty() && self.normalized_titles.contains(&norm_title) {
            return true;
        }
        if self.fingerprint_tags.contains(fp_tag) {
            return true;
        }
        self.content_fingerprints
            .contains(&content_fingerprint(kind, body))
    }
}

fn strip_ansi_and_control(raw: &str) -> String {
    static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("valid ANSI escape regex")
    });
    let no_ansi = if raw.contains('\x1b') {
        ANSI.replace_all(raw, "")
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    no_ansi
        .chars()
        .filter(|&ch| ch == '\n' || ch == '\t' || !ch.is_control())
        .collect()
}

fn sanitize_single_line(raw: &str) -> String {
    strip_ansi_and_control(raw)
        .replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.char_indices().nth(max_chars).is_none() {
        return text.to_owned();
    }
    if max_chars <= 3 {
        let cut = text
            .char_indices()
            .nth(max_chars)
            .map_or(text.len(), |(idx, _)| idx);
        return text[..cut].to_owned();
    }
    let keep = max_chars - 3;
    let cut = text
        .char_indices()
        .nth(keep)
        .map_or(text.len(), |(idx, _)| idx);
    let prefix = text[..cut].trim_end();
    format!("{prefix}...")
}

fn normalize_title_key(raw: &str) -> String {
    let clean = strip_ansi_and_control(raw);
    let mut out = String::with_capacity(clean.len());
    let mut prev_space = true;
    for ch in clean.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn normalize_text_for_fingerprint(raw: &str) -> String {
    strip_ansi_and_control(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn sha256_short_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    hex::encode(&digest[..8])
}

fn content_fingerprint(kind: RepoMemoryKind, body: &str) -> String {
    let norm = normalize_text_for_fingerprint(body);
    sha256_short_hex(&format!("content:{}\0{norm}", kind.as_str()))
}

fn board_post_source_fingerprint(kind: RepoMemoryKind, body: &str) -> String {
    let norm = normalize_text_for_fingerprint(body);
    sha256_short_hex(&format!("delivery:{}\0{norm}", kind.as_str()))
}

fn normalize_rel_path(raw: &str) -> Option<String> {
    let normalized = sanitize_single_line(raw).replace('\\', "/");
    let trimmed = normalized
        .trim()
        .trim_matches(['"', '\'', '`'])
        .trim_start_matches("./");
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn session_is_code_session(
    db: &Connection,
    root: &str,
    requirement: &str,
) -> Result<Option<String>> {
    let row: Option<(i64, String)> = db
        .query_row(
            "SELECT coalesce(read_only, 0), coalesce(goal, '')
             FROM sessions
             WHERE id = ?1 AND root = ?2",
            params![requirement, root],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(read_only, goal)| (read_only == 0).then_some(goal)))
}

fn session_state_if_code(db: &Connection, root: &str, requirement: &str) -> Result<Option<String>> {
    let row: Option<(i64, String)> = db
        .query_row(
            "SELECT coalesce(read_only, 0), coalesce(state, '')
             FROM sessions
             WHERE id = ?1 AND root = ?2",
            params![requirement, root],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(read_only, state)| (read_only == 0).then_some(state)))
}

fn resolve_recovery_window_bounds(
    db: &Connection,
    requirement: &str,
    rev: i64,
    candidate_sha: Option<&str>,
    pass_event_id: Option<i64>,
) -> Result<(i64, Option<i64>)> {
    let upper_bound = match pass_event_id {
        Some(id) => Some(id),
        None => {
            let latest: Option<(i64, Value)> = db
                .query_row(
                    "SELECT id, event FROM timeline
                     WHERE requirement = ?1
                       AND json_extract(event,'$.kind') = 'verification'
                     ORDER BY id DESC LIMIT 1",
                    [requirement],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            latest.and_then(|(id, ev)| {
                let is_passed = ev["status"].as_str() == Some("passed")
                    || (ev["status"].is_null() && ev["passed"].as_bool() == Some(true));
                let rev_matches = ev["rev"].as_i64().is_none_or(|ev_rev| ev_rev == rev);
                let sha_matches = candidate_sha
                    .is_none_or(|sha| ev["candidate"].as_str().is_none_or(|ev_sha| ev_sha == sha));
                (is_passed && rev_matches && sha_matches).then_some(id)
            })
        }
    };

    let prev_pass_id: i64 = match upper_bound {
        Some(upper) => db.query_row(
            &format!(
                "SELECT coalesce(max(id), 0) FROM timeline
                 WHERE requirement = ?1 AND id < ?2 AND {VERIFICATION_PASS_SQL}"
            ),
            params![requirement, upper],
            |r| r.get(0),
        )?,
        None => db.query_row(
            &format!(
                "SELECT coalesce(max(id), 0) FROM timeline
                 WHERE requirement = ?1 AND {VERIFICATION_PASS_SQL}"
            ),
            [requirement],
            |r| r.get(0),
        )?,
    };

    Ok((prev_pass_id, upper_bound))
}

fn load_recovery_events(
    db: &Connection,
    requirement: &str,
    rev: i64,
    prev_pass_id: i64,
    upper_bound: Option<i64>,
) -> Result<(Vec<TimelineRow>, Vec<TimelineRow>)> {
    let upper = upper_bound.unwrap_or(i64::MAX);
    let mut fail_stmt = db.prepare_cached(&format!(
        "SELECT task, event FROM timeline
         WHERE requirement = ?1
           AND id > ?2
           AND id < ?3
           AND coalesce(json_extract(event,'$.rev'), 0) <= ?4
           AND {VERIFICATION_FAIL_SQL}
         ORDER BY id ASC"
    ))?;
    let failures = fail_stmt
        .query_map(params![requirement, prev_pass_id, upper, rev], |r| {
            Ok(TimelineRow {
                task_id: r.get(0)?,
                event: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut repair_stmt = db.prepare_cached(
        "SELECT task, event FROM timeline
         WHERE requirement = ?1
           AND id > ?2
           AND id < ?3
           AND coalesce(json_extract(event,'$.rev'), 0) <= ?4
           AND json_extract(event,'$.kind') = 'verification_repair'
         ORDER BY id ASC",
    )?;
    let repairs = repair_stmt
        .query_map(params![requirement, prev_pass_id, upper, rev], |r| {
            Ok(TimelineRow {
                task_id: r.get(0)?,
                event: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok((failures, repairs))
}

fn clean_error_excerpt(raw: &str) -> String {
    let cleaned = strip_ansi_and_control(raw);
    let trimmed = cleaned.trim();
    let without_prefix = if let Some((_, after_exit)) = trimmed.split_once("退出码 ") {
        after_exit
            .split_once(": ")
            .map_or(trimmed, |(_, rest)| rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix("候选验证失败：") {
        rest.trim()
    } else {
        trimmed
    };
    let line = without_prefix
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "...")
        .unwrap_or(without_prefix);
    truncate_chars(&sanitize_single_line(line), 240)
}

fn push_unique(target: &mut Vec<String>, seen: &mut HashSet<String>, value: String, limit: usize) {
    if target.len() >= limit || value.is_empty() {
        return;
    }
    let key = value.to_lowercase();
    if seen.insert(key) {
        target.push(value);
    }
}

fn extract_repair_task_notes(
    db: &Connection,
    requirement: &str,
    task_id: &str,
) -> Result<(Option<String>, Option<String>, Vec<String>)> {
    let definition: Option<Value> = db
        .query_row(
            "SELECT definition FROM tasks WHERE id = ?1 AND requirement = ?2",
            params![task_id, requirement],
            |r| r.get(0),
        )
        .optional()?;
    let delivery = definition.as_ref().and_then(|def| {
        def["delivery"]
            .as_str()
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty())
    });
    let paths = definition
        .as_ref()
        .and_then(|def| def["paths"].as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(normalize_rel_path)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let handoff: Option<String> = db
        .query_row(
            "SELECT p.body FROM board_posts p
             WHERE p.requirement = ?1
               AND p.author_task_id = ?2
               AND p.kind = 'handoff'
               AND NOT EXISTS(
                   SELECT 1 FROM board_posts newer
                   WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
               )
             ORDER BY p.id DESC LIMIT 1",
            params![requirement, task_id],
            |r| r.get(0),
        )
        .optional()?
        .and_then(|body: String| {
            body.lines().map(str::trim).find_map(|line| {
                let cleaned = line
                    .trim_start_matches(['#', '-', '*', '>', ' ', '\t'])
                    .trim();
                (!cleaned.is_empty()).then(|| truncate_chars(&sanitize_single_line(cleaned), 180))
            })
        });
    Ok((delivery, handoff, paths))
}

fn load_session_fallback_paths(db: &Connection, requirement: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut stmt = db.prepare_cached(
        "SELECT definition FROM tasks
         WHERE requirement = ?1 AND enabled = 1
         ORDER BY ordinal ASC, rowid ASC",
    )?;
    let mut rows = stmt.query([requirement])?;
    while let Some(row) = rows.next()? {
        let def: Value = row.get(0)?;
        if let Some(arr) = def["paths"].as_array() {
            for item in arr {
                if let Some(path) = item.as_str().and_then(normalize_rel_path) {
                    out.push(path);
                }
            }
        }
    }
    Ok(out)
}

#[expect(
    clippy::too_many_arguments,
    reason = "fingerprint synthesis aggregates independent deterministic verification failure signals"
)]
fn verification_source_fingerprint(
    command: Option<&str>,
    error_fingerprints: &BTreeSet<String>,
    diagnostics: &[DistilledDiagnostic],
    failed_cases: &[String],
    key_tail: Option<&str>,
    repair_summaries: &[String],
    paths: &[String],
) -> String {
    let mut payload = String::from("pitfall:verification\0");
    if let Some(cmd) = command {
        payload.push_str(&normalize_text_for_fingerprint(cmd));
    }
    payload.push('\0');
    if !error_fingerprints.is_empty() {
        for (idx, fp) in error_fingerprints.iter().enumerate() {
            if idx > 0 {
                payload.push(',');
            }
            payload.push_str(fp);
        }
    } else if !diagnostics.is_empty() {
        let mut diag_keys: BTreeSet<String> = BTreeSet::new();
        for d in diagnostics.iter().take(3) {
            diag_keys.insert(format!(
                "{}|{}|{}",
                d.file.to_lowercase(),
                d.code.to_lowercase(),
                normalize_text_for_fingerprint(&d.message)
            ));
        }
        for (idx, key) in diag_keys.iter().enumerate() {
            if idx > 0 {
                payload.push('\n');
            }
            payload.push_str(key);
        }
    } else if !failed_cases.is_empty() {
        let mut case_keys: BTreeSet<String> = failed_cases
            .iter()
            .take(MAX_DISTILLED_CASES)
            .map(|c| normalize_text_for_fingerprint(c))
            .collect();
        for (idx, case) in std::mem::take(&mut case_keys).into_iter().enumerate() {
            if idx > 0 {
                payload.push(',');
            }
            payload.push_str(&case);
        }
    } else if let Some(tail) = key_tail {
        payload.push_str(&normalize_text_for_fingerprint(tail));
    } else {
        for summary in repair_summaries.iter().take(2) {
            payload.push_str(&normalize_text_for_fingerprint(summary));
            payload.push('\n');
        }
        for path in paths.iter().take(4) {
            payload.push_str(&path.to_lowercase());
            payload.push(',');
        }
    }
    sha256_short_hex(&payload)
}

fn build_verification_pitfall_title(
    command: Option<&str>,
    diagnostics: &[DistilledDiagnostic],
    failed_cases: &[String],
    repair_summaries: &[String],
    key_tail: Option<&str>,
    session_goal: &str,
) -> String {
    let raw = if let Some(diag) = diagnostics.first() {
        let short_msg = truncate_chars(&diag.message, 48);
        match (diag.file.is_empty(), diag.code.is_empty()) {
            (false, false) => format!("验证踩坑 ({} {}): {short_msg}", diag.file, diag.code),
            (false, true) => format!("验证踩坑 ({}): {short_msg}", diag.file),
            (true, false) => format!("验证踩坑 ({}): {short_msg}", diag.code),
            (true, true) => format!("验证踩坑: {short_msg}"),
        }
    } else if let Some(case) = failed_cases.first() {
        format!("验证踩坑: {}", truncate_chars(case, 72))
    } else if let Some(repair) = repair_summaries.first() {
        format!("验证返修踩坑: {}", truncate_chars(repair, 72))
    } else if let (Some(cmd), Some(tail)) = (command, key_tail) {
        format!(
            "验证踩坑 ({}): {}",
            truncate_chars(cmd, 32),
            truncate_chars(tail, 44)
        )
    } else if let Some(cmd) = command {
        format!("验证反复失败踩坑: {}", truncate_chars(cmd, 72))
    } else {
        let goal = sanitize_single_line(session_goal);
        if goal.is_empty() {
            "验证反复失败修通踩坑".to_owned()
        } else {
            format!("验证踩坑: {}", truncate_chars(&goal, 72))
        }
    };
    let bounded = truncate_chars(
        &sanitize_single_line(&raw),
        AUTO_TITLE_MAX_CHARS.min(MAX_TITLE_CHARS),
    );
    memory::validate_title(&bounded).unwrap_or_else(|_| "验证反复失败修通踩坑".to_owned())
}

/// Distills at most 1 [`RepoMemoryKind::Pitfall`] pending memory proposal when a candidate
/// verification passes after repeated failures (`>= 2`) or at least one `verification_repair`.
///
/// # Errors
/// Returns an error if SQLite queries or `memory::propose_memory` fail.
pub(crate) fn distill_verification_recovery(
    db: &Connection,
    root: &str,
    requirement: &str,
    rev: i64,
    candidate_sha: Option<&str>,
    changed_paths: &[String],
    pass_event_id: Option<i64>,
) -> Result<AutoDistillOutcome> {
    let mut outcome = AutoDistillOutcome::default();
    let Some(session_goal) = session_is_code_session(db, root, requirement)? else {
        outcome.skipped_threshold = true;
        return Ok(outcome);
    };

    if memory::pending_proposal_count(db, root)? >= AUTO_PROPOSAL_HIGH_WATER_MARK {
        outcome.skipped_high_water = true;
        return Ok(outcome);
    }

    let (prev_pass_id, upper_bound) =
        resolve_recovery_window_bounds(db, requirement, rev, candidate_sha, pass_event_id)?;
    let (failures, repairs) =
        load_recovery_events(db, requirement, rev, prev_pass_id, upper_bound)?;

    if failures.len() < MIN_VERIFICATION_FAILURES && repairs.len() < MIN_VERIFICATION_REPAIRS {
        outcome.skipped_threshold = true;
        return Ok(outcome);
    }

    let mut command: Option<String> = None;
    let mut failed_cases: Vec<String> = Vec::new();
    let mut seen_cases: HashSet<String> = HashSet::new();
    let mut diagnostics: Vec<DistilledDiagnostic> = Vec::new();
    let mut seen_diags: HashSet<String> = HashSet::new();
    let mut key_tail: Option<String> = None;
    let mut error_fingerprints: BTreeSet<String> = BTreeSet::new();
    let mut repair_summaries: Vec<String> = Vec::new();
    let mut seen_repairs: HashSet<String> = HashSet::new();
    let mut all_paths: Vec<String> = Vec::new();
    let mut seen_paths: HashSet<String> = HashSet::new();

    for path in changed_paths {
        if let Some(norm) = normalize_rel_path(path)
            && seen_paths.insert(norm.to_lowercase())
        {
            all_paths.push(norm);
        }
    }

    for row in failures.iter().chain(repairs.iter()) {
        let ev = &row.event;
        if let Some(cmd) = ev["failedCommand"]
            .as_str()
            .or_else(|| ev["command"].as_str())
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty())
        {
            command = Some(cmd);
        }
        if let Some(fp) = ev["errorFingerprint"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            error_fingerprints.insert(fp.to_ascii_lowercase());
        }
        if let Some(case) = ev["firstFailedCase"]
            .as_str()
            .map(sanitize_single_line)
            .filter(|s| !s.is_empty())
        {
            push_unique(
                &mut failed_cases,
                &mut seen_cases,
                case,
                MAX_DISTILLED_CASES,
            );
        }
        if let Some(arr) = ev["failedCases"].as_array() {
            for item in arr {
                if let Some(case) = item
                    .as_str()
                    .map(sanitize_single_line)
                    .filter(|s| !s.is_empty())
                {
                    push_unique(
                        &mut failed_cases,
                        &mut seen_cases,
                        case,
                        MAX_DISTILLED_CASES,
                    );
                }
            }
        }
        if let Some(arr) = ev["diagnostics"].as_array() {
            for diag in arr {
                let file = diag["file"]
                    .as_str()
                    .and_then(normalize_rel_path)
                    .unwrap_or_default();
                if !file.is_empty() && seen_paths.insert(file.to_lowercase()) {
                    all_paths.push(file.clone());
                }
                let code = diag["code"]
                    .as_str()
                    .map(sanitize_single_line)
                    .unwrap_or_default();
                let message = diag["message"]
                    .as_str()
                    .map(|m| truncate_chars(&sanitize_single_line(m), 180))
                    .unwrap_or_default();
                if message.is_empty() && code.is_empty() {
                    continue;
                }
                let is_error = diag["severity"]
                    .as_str()
                    .is_none_or(|sev| sev.eq_ignore_ascii_case("error"));
                let dedup_key = format!(
                    "{}|{}|{}",
                    file.to_lowercase(),
                    code.to_lowercase(),
                    message.to_lowercase()
                );
                if seen_diags.insert(dedup_key) {
                    diagnostics.push(DistilledDiagnostic {
                        file,
                        line: diag["line"].as_u64(),
                        code,
                        message,
                        is_error,
                    });
                }
            }
        }
        if let Some(raw_tail) = ev["keyTail"]
            .as_str()
            .or_else(|| ev["error"].as_str())
            .map(clean_error_excerpt)
            .filter(|s| !s.is_empty())
        {
            key_tail = Some(raw_tail);
        }
    }

    // Prioritize error-severity diagnostics deterministically while keeping chronological order within tier.
    diagnostics.sort_by_key(|d| !d.is_error);
    diagnostics.truncate(MAX_DISTILLED_DIAGNOSTICS);

    for repair in &repairs {
        if let Some(reason) = repair.event["reason"]
            .as_str()
            .map(|r| truncate_chars(&sanitize_single_line(r), 200))
            .filter(|s| !s.is_empty())
        {
            push_unique(
                &mut repair_summaries,
                &mut seen_repairs,
                reason,
                MAX_DISTILLED_REPAIR_SUMMARIES,
            );
        }
        if let Some(task_id) = repair.task_id.as_deref() {
            let (delivery, handoff, task_paths) =
                extract_repair_task_notes(db, requirement, task_id)?;
            if let Some(delivery) = delivery {
                push_unique(
                    &mut repair_summaries,
                    &mut seen_repairs,
                    truncate_chars(&delivery, 200),
                    MAX_DISTILLED_REPAIR_SUMMARIES,
                );
            }
            if let Some(handoff) = handoff {
                push_unique(
                    &mut repair_summaries,
                    &mut seen_repairs,
                    handoff,
                    MAX_DISTILLED_REPAIR_SUMMARIES,
                );
            }
            for path in task_paths {
                if seen_paths.insert(path.to_lowercase()) {
                    all_paths.push(path);
                }
            }
        }
    }

    if all_paths.is_empty() {
        for path in load_session_fallback_paths(db, requirement)? {
            if seen_paths.insert(path.to_lowercase()) {
                all_paths.push(path);
            }
        }
    }

    let title = build_verification_pitfall_title(
        command.as_deref(),
        &diagnostics,
        &failed_cases,
        &repair_summaries,
        key_tail.as_deref(),
        &session_goal,
    );

    let mut body = String::new();
    let _ = write!(
        body,
        "候选验证在经历 {} 次失败、{} 次返修后通过",
        failures.len(),
        repairs.len()
    );
    if let Some(cmd) = command.as_deref() {
        let _ = write!(body, "（命令：`{}`）", truncate_chars(cmd, 160));
    }
    body.push_str("。");

    if !failed_cases.is_empty() || !diagnostics.is_empty() || key_tail.is_some() {
        body.push_str("\n\n### 失败诊断");
        if !failed_cases.is_empty() {
            let _ = write!(body, "\n- 失败用例：`{}`", failed_cases.join("`, `"));
        }
        for diag in &diagnostics {
            let _ = write!(body, "\n- {}", diag.render());
        }
        if diagnostics.is_empty()
            && let Some(tail) = key_tail.as_deref()
        {
            let _ = write!(body, "\n- 关键错误：{tail}");
        }
    }

    if !repair_summaries.is_empty() {
        body.push_str("\n\n### 返修摘要");
        for summary in &repair_summaries {
            let _ = write!(body, "\n- {summary}");
        }
    }

    if !all_paths.is_empty() {
        body.push_str("\n\n### 改动路径");
        for path in all_paths.iter().take(MAX_DISTILLED_PATHS) {
            let _ = write!(body, "\n- `{path}`");
        }
        if all_paths.len() > MAX_DISTILLED_PATHS {
            let _ = write!(
                body,
                "\n- 其余 {} 个文件已省略",
                all_paths.len() - MAX_DISTILLED_PATHS
            );
        }
    }

    let body = truncate_chars(body.trim(), AUTO_BODY_MAX_CHARS.min(MAX_BODY_CHARS));
    let source_fp = verification_source_fingerprint(
        command.as_deref(),
        &error_fingerprints,
        &diagnostics,
        &failed_cases,
        key_tail.as_deref(),
        &repair_summaries,
        &all_paths,
    );
    let fp_tag = format!("{TAG_FP_PREFIX}{source_fp}");

    let dedup = DeduplicationIndex::load(db, root)?;
    if dedup.is_duplicate(RepoMemoryKind::Pitfall, &title, &body, None, &fp_tag) {
        outcome.skipped_duplicates += 1;
        return Ok(outcome);
    }

    let proposed = memory::propose_memory(
        db,
        root,
        &ProposeRepoMemoryInput {
            kind: RepoMemoryKind::Pitfall,
            title,
            body,
            tags: vec![
                TAG_AUTO_DISTILLED.to_owned(),
                TAG_VERIFICATION_RECOVERY.to_owned(),
                fp_tag,
            ],
            source_session_id: Some(requirement.to_owned()),
            source_post_id: None,
            supersedes_id: None,
            author_kind: BoardAuthorKind::System,
            author_key: board::SYSTEM_KEY.to_owned(),
        },
    )?;
    debug_assert!(outcome.proposed.len() < MAX_VERIFICATION_PROPOSALS);
    outcome.proposed.push(proposed);
    Ok(outcome)
}

fn derive_board_post_title(post: &PinnedBoardCandidate) -> String {
    let kind_label = match post.kind {
        BoardPostKind::Contract => "契约",
        BoardPostKind::Decision => "裁决",
        _ => "共识",
    };
    let fallback = format!("会话{kind_label} #{}", post.id);
    let clean = strip_ansi_and_control(&post.body);
    let candidate = clean
        .lines()
        .map(str::trim)
        .find_map(|line| {
            let stripped = line
                .trim_start_matches(['#', '-', '*', '>', ' ', '\t'])
                .trim_end_matches(['*', '#', ' ', '\t'])
                .trim();
            (!stripped.is_empty()).then_some(stripped)
        })
        .unwrap_or("");
    if candidate.is_empty() {
        return fallback;
    }
    let single = sanitize_single_line(candidate);
    let bounded = truncate_chars(&single, AUTO_TITLE_MAX_CHARS.min(MAX_TITLE_CHARS));
    memory::validate_title(&bounded).unwrap_or(fallback)
}

fn format_board_post_body(raw: &str) -> Option<String> {
    let cleaned = strip_ansi_and_control(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || !trimmed.chars().any(char::is_alphanumeric) {
        return None;
    }
    let bounded = truncate_chars(trimmed, AUTO_BODY_MAX_CHARS.min(MAX_BODY_CHARS));
    memory::validate_body(&bounded).ok()
}

fn existing_session_auto_delivery_count(
    db: &Connection,
    root: &str,
    requirement: &str,
) -> Result<usize> {
    let count: i64 = db.query_row(
        "SELECT count(*)
         FROM repo_memories
         WHERE root = ?1
           AND source_session_id = ?2
           AND status IN ('active', 'proposed', 'rejected')
           AND EXISTS(SELECT 1 FROM json_each(tags) t WHERE t.value = ?3)",
        params![root, requirement, TAG_AUTO_DELIVERY],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

fn load_pinned_delivery_candidates(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<PinnedBoardCandidate>> {
    let mut stmt = db.prepare_cached(
        "SELECT p.id, p.rev, p.author_kind, p.kind, p.body
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.pinned = 1
           AND p.kind IN ('contract', 'decision')
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
         ORDER BY p.id ASC",
    )?;
    let mut rows = stmt.query([requirement])?;
    let mut candidates = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let rev: i64 = row.get(1)?;
        let author_raw: String = row.get(2)?;
        let kind_raw: String = row.get(3)?;
        let body: String = row.get(4)?;
        let Ok(author_kind) = BoardAuthorKind::from_str(&author_raw) else {
            continue;
        };
        let Ok(kind) = BoardPostKind::from_str(&kind_raw) else {
            continue;
        };
        candidates.push(PinnedBoardCandidate {
            id,
            rev,
            author_kind,
            kind,
            body,
        });
    }
    candidates.sort_by_key(PinnedBoardCandidate::sort_key);
    Ok(candidates)
}

/// Distills at most [`MAX_DELIVERY_PROPOSALS`] (2) high-value pending memories from pinned,
/// non-superseded `contract` / `decision` session board posts after delivery succeeds.
///
/// # Errors
/// Returns an error if SQLite queries or `memory::propose_memory` fail.
pub(crate) fn distill_delivery_completion(
    db: &Connection,
    root: &str,
    requirement: &str,
) -> Result<AutoDistillOutcome> {
    let mut outcome = AutoDistillOutcome::default();
    if session_is_code_session(db, root, requirement)?.is_none() {
        outcome.skipped_threshold = true;
        return Ok(outcome);
    }

    let mut pending_count = memory::pending_proposal_count(db, root)?;
    if pending_count >= AUTO_PROPOSAL_HIGH_WATER_MARK {
        outcome.skipped_high_water = true;
        return Ok(outcome);
    }

    let existing_for_session = existing_session_auto_delivery_count(db, root, requirement)?;
    let remaining_budget = MAX_DELIVERY_PROPOSALS.saturating_sub(existing_for_session);
    if remaining_budget == 0 {
        outcome.skipped_threshold = true;
        return Ok(outcome);
    }

    let candidates = load_pinned_delivery_candidates(db, requirement)?;
    if candidates.is_empty() {
        outcome.skipped_threshold = true;
        return Ok(outcome);
    }

    let mut dedup = DeduplicationIndex::load(db, root)?;
    for post in candidates {
        if outcome.proposed.len() >= remaining_budget {
            break;
        }
        if pending_count >= AUTO_PROPOSAL_HIGH_WATER_MARK {
            outcome.skipped_high_water = true;
            break;
        }
        let Some(body) = format_board_post_body(&post.body) else {
            continue;
        };
        let kind = RepoMemoryKind::from_board_post_kind(post.kind);
        let title = derive_board_post_title(&post);
        let fp_tag = format!(
            "{TAG_FP_PREFIX}{}",
            board_post_source_fingerprint(kind, &body)
        );

        if dedup.is_duplicate(kind, &title, &body, Some(post.id), &fp_tag) {
            outcome.skipped_duplicates += 1;
            continue;
        }

        let created = memory::propose_memory(
            db,
            root,
            &ProposeRepoMemoryInput {
                kind,
                title,
                body,
                tags: vec![
                    TAG_AUTO_DISTILLED.to_owned(),
                    TAG_AUTO_DELIVERY.to_owned(),
                    fp_tag,
                ],
                source_session_id: Some(requirement.to_owned()),
                source_post_id: Some(post.id),
                supersedes_id: None,
                author_kind: BoardAuthorKind::System,
                author_key: board::SYSTEM_KEY.to_owned(),
            },
        )?;
        dedup.record(&created);
        pending_count = pending_count.saturating_add(1);
        outcome.proposed.push(created);
    }

    Ok(outcome)
}

fn collect_git_changed_paths(dir: &Path, base: &str, candidate_sha: Option<&str>) -> Vec<String> {
    let Some(sha) = candidate_sha.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let base = base.trim();
    if base.is_empty() || base.starts_with('-') || sha.starts_with('-') || !dir.is_dir() {
        return Vec::new();
    }
    let Ok(output) = git(
        dir,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "--ignore-submodules=none",
            "-z",
            base,
            sha,
            "--",
        ],
    ) else {
        return Vec::new();
    };
    output
        .split_terminator('\0')
        .filter_map(normalize_rel_path)
        .collect()
}

/// Best-effort hook invoked when candidate verification passes into `artifact_ready`.
/// Never blocks or fails the candidate verification flow; errors are logged and swallowed.
#[expect(
    clippy::too_many_arguments,
    reason = "verification recovery hook needs state, repo root, session, rev, worktree dir, base, candidate sha, and pass event id"
)]
pub(crate) fn on_verification_recovered(
    st: &State,
    root: &str,
    requirement: &str,
    rev: i64,
    dir: &Path,
    base: &str,
    candidate_sha: Option<&str>,
    pass_event_id: i64,
) {
    let should_run =
        match st.read_snapshot(|db| {
            if session_is_code_session(db, root, requirement)?.is_none() {
                return Ok(false);
            }
            if memory::pending_proposal_count(db, root)? >= AUTO_PROPOSAL_HIGH_WATER_MARK {
                return Ok(false);
            }
            let (prev_pass_id, upper_bound) = resolve_recovery_window_bounds(
                db,
                requirement,
                rev,
                candidate_sha,
                Some(pass_event_id),
            )?;
            let (failures, repairs) =
                load_recovery_events(db, requirement, rev, prev_pass_id, upper_bound)?;
            Ok(failures.len() >= MIN_VERIFICATION_FAILURES
                || repairs.len() >= MIN_VERIFICATION_REPAIRS)
        }) {
            Ok(flag) => flag,
            Err(err) => {
                log::warn!(
                    "自动记忆提炼预检失败 (verification, session={requirement}, rev={rev}): {err:#}"
                );
                return;
            }
        };
    if !should_run {
        return;
    }

    let changed_paths = collect_git_changed_paths(dir, base, candidate_sha);
    match st.write(root, |db| {
        distill_verification_recovery(
            db,
            root,
            requirement,
            rev,
            candidate_sha,
            &changed_paths,
            Some(pass_event_id),
        )
    }) {
        Ok(outcome) if !outcome.proposed.is_empty() => {
            log::info!(
                "验证修通自动生成 {} 条待审仓库记忆 (session={requirement}, rev={rev})",
                outcome.proposed.len()
            );
        }
        Ok(_) => {}
        Err(err) => {
            log::warn!("验证修通自动记忆提炼失败 (session={requirement}, rev={rev}): {err:#}");
        }
    }
}

/// Best-effort hook invoked when candidate delivery succeeds into `merged` or `applied`.
/// Never blocks or fails the delivery flow; errors are logged and swallowed.
pub(crate) fn on_delivery_completed(st: &State, root: &str, requirement: &str) {
    let should_run = match st.read_snapshot(|db| {
        if session_is_code_session(db, root, requirement)?.is_none() {
            return Ok(false);
        }
        if memory::pending_proposal_count(db, root)? >= AUTO_PROPOSAL_HIGH_WATER_MARK {
            return Ok(false);
        }
        if existing_session_auto_delivery_count(db, root, requirement)? >= MAX_DELIVERY_PROPOSALS {
            return Ok(false);
        }
        Ok(!load_pinned_delivery_candidates(db, requirement)?.is_empty())
    }) {
        Ok(flag) => flag,
        Err(err) => {
            log::warn!("自动记忆提炼预检失败 (delivery, session={requirement}): {err:#}");
            return;
        }
    };
    if !should_run {
        return;
    }

    match st.write(root, |db| {
        distill_delivery_completion(db, root, requirement)
    }) {
        Ok(outcome) if !outcome.proposed.is_empty() => {
            log::info!(
                "交付完成自动生成 {} 条待审仓库记忆 (session={requirement})",
                outcome.proposed.len()
            );
        }
        Ok(_) => {}
        Err(err) => {
            log::warn!("交付完成自动记忆提炼失败 (session={requirement}): {err:#}");
        }
    }
}

/// Best-effort delivery cleanup hook for `applied` / recovered `merged` transitions routed
/// through [`crate::repo::cleanup_delivery`]. Ignores non-delivered states such as `handed_off`.
pub(crate) fn on_delivery_cleanup(st: &State, root: &str, requirement: &str) {
    let delivered = match st.read_snapshot(|db| {
        Ok(matches!(
            session_state_if_code(db, root, requirement)?.as_deref(),
            Some("merged" | "applied")
        ))
    }) {
        Ok(flag) => flag,
        Err(err) => {
            log::warn!("交付清理阶段检查自动记忆提炼条件失败 (session={requirement}): {err:#}");
            return;
        }
    };
    if delivered {
        on_delivery_completed(st, root, requirement);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::{
        board::{BoardCircuitLimits, BoardPostInput},
        memory::{CreateRepoMemoryInput, RepoMemoryQuery, RepoMemoryStatus},
        timeline::log_returning_id,
    };
    use serde_json::json;
    use std::sync::Arc;

    fn setup_state() -> Result<(tempfile::TempDir, Arc<State>)> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo-a')", [])?;
            db.execute("INSERT INTO projects(root) VALUES('/repo-b')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s1', '/repo-a', '修复验证与交付流程', 'artifact_ready', 1, 'main', 'base1'),
                       ('s2', '/repo-a', '第二次迭代会话', 'merged', 1, 'main', 'base2'),
                       ('s_b', '/repo-b', '另一仓库会话', 'merged', 1, 'main', 'baseb')",
                [],
            )?;
            Ok(())
        })?;
        Ok((dir, st))
    }

    fn post_board(
        db: &Connection,
        requirement: &str,
        rev: i64,
        author_kind: BoardAuthorKind,
        author_task_id: Option<&str>,
        author_key: &str,
        kind: BoardPostKind,
        body: &str,
        pinned: bool,
        supersedes: Option<i64>,
    ) -> Result<board::BoardPost> {
        board::create_post(
            db,
            &BoardPostInput {
                requirement: requirement.to_owned(),
                rev: Some(rev),
                author_kind,
                author_task_id: author_task_id.map(str::to_owned),
                author_key: author_key.to_owned(),
                author_attempt: None,
                kind,
                body: body.to_owned(),
                mentions: Vec::new(),
                reply_to: None,
                supersedes,
                pinned,
            },
            &BoardCircuitLimits::default(),
        )
    }

    #[test]
    fn verification_recovery_skips_clean_single_failure_and_unverified() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // Clean pass (0 failures, 0 repairs) -> skipped.
            let pass0 = log_returning_id(
                db,
                "s1",
                None,
                Some("build:0"),
                &json!({"kind": "verification", "rev": 1, "candidate": "sha0", "status": "passed", "passed": true}),
            )?;
            let out0 = distill_verification_recovery(
                db,
                "/repo-a",
                "s1",
                1,
                Some("sha0"),
                &[],
                Some(pass0),
            )?;
            assert!(out0.proposed.is_empty());
            assert!(out0.skipped_threshold);

            // Unverified runs + 1 real failure (no repair) -> still below threshold.
            log_returning_id(
                db,
                "s1",
                None,
                Some("build:1"),
                &json!({"kind": "verification", "rev": 1, "candidate": "sha1", "status": "unverified", "passed": false}),
            )?;
            log_returning_id(
                db,
                "s1",
                None,
                Some("build:1"),
                &json!({"kind": "verification", "rev": 1, "candidate": "sha1", "status": "failed", "passed": false, "command": "cargo test"}),
            )?;
            let pass1 = log_returning_id(
                db,
                "s1",
                None,
                Some("build:1"),
                &json!({"kind": "verification", "rev": 1, "candidate": "sha1", "status": "passed", "passed": true}),
            )?;
            let out1 = distill_verification_recovery(
                db,
                "/repo-a",
                "s1",
                1,
                Some("sha1"),
                &["src/lib.rs".into()],
                Some(pass1),
            )?;
            assert!(out1.proposed.is_empty());
            assert!(out1.skipped_threshold);
            assert_eq!(memory::pending_proposal_count(db, "/repo-a")?, 0);
            Ok(())
        })
    }

    #[test]
    fn verification_recovery_distills_pitfall_after_repeated_failures() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            for idx in 0..2 {
                log_returning_id(
                    db,
                    "s1",
                    None,
                    Some("build:1"),
                    &json!({
                        "kind": "verification",
                        "rev": 1,
                        "candidate": "sha1",
                        "status": "failed",
                        "passed": false,
                        "command": "cargo test --manifest-path ext/workbench-native/Cargo.toml",
                        "firstFailedCase": "repo::memory::tests::pending_cap",
                        "errorFingerprint": "fp-repeat-err-001",
                        "diagnostics": [{
                            "file": "ext/workbench-native/src/repo/memory.rs",
                            "line": 1152,
                            "code": "E0308",
                            "severity": "error",
                            "message": "mismatched types: expected usize, found i64"
                        }],
                        "keyTail": format!("failure attempt {idx}: E0308 mismatched types"),
                    }),
                )?;
            }
            let pass_id = log_returning_id(
                db,
                "s1",
                None,
                Some("build:1"),
                &json!({
                    "kind": "verification",
                    "rev": 1,
                    "candidate": "sha1",
                    "status": "passed",
                    "passed": true,
                }),
            )?;

            let out = distill_verification_recovery(
                db,
                "/repo-a",
                "s1",
                1,
                Some("sha1"),
                &[
                    "ext/workbench-native/src/repo/memory.rs".into(),
                    "ext/workbench-native/src/repo/memory_auto.rs".into(),
                ],
                Some(pass_id),
            )?;
            assert_eq!(out.proposed.len(), 1);
            let mem = &out.proposed[0];
            assert_eq!(mem.kind, RepoMemoryKind::Pitfall);
            assert_eq!(mem.status, RepoMemoryStatus::Proposed);
            assert!(!mem.pinned);
            assert_eq!(mem.author_kind, BoardAuthorKind::System);
            assert_eq!(mem.author_key, "system");
            assert_eq!(mem.source_session_id.as_deref(), Some("s1"));
            assert!(mem.title.contains("E0308"), "title={}", mem.title);
            assert!(mem.body.contains("2 次失败"), "body={}", mem.body);
            assert!(
                mem.body.contains("repo::memory::tests::pending_cap"),
                "body={}",
                mem.body
            );
            assert!(
                mem.body.contains("ext/workbench-native/src/repo/memory_auto.rs"),
                "body={}",
                mem.body
            );
            assert!(mem.tags.iter().any(|t| t == TAG_AUTO_DISTILLED));
            assert!(mem.tags.iter().any(|t| t == TAG_VERIFICATION_RECOVERY));
            assert!(mem.tags.iter().any(|t| t.starts_with(TAG_FP_PREFIX)));

            // A subsequent clean re-verification does not emit anything.
            let pass2 = log_returning_id(
                db,
                "s1",
                None,
                Some("build:2"),
                &json!({"kind": "verification", "rev": 1, "candidate": "sha1", "status": "passed", "passed": true}),
            )?;
            let out2 = distill_verification_recovery(
                db,
                "/repo-a",
                "s1",
                1,
                Some("sha1"),
                &[],
                Some(pass2),
            )?;
            assert!(out2.proposed.is_empty());
            assert!(out2.skipped_threshold);
            Ok(())
        })
    }

    #[test]
    fn verification_recovery_distills_after_single_repair_across_rev_bump() -> Result<()> {
        let (_dir, st) = setup_state()?;
        let pass_id = st.write_silent(|db| {
            // rev 1 fails once, then dispatch_verification_repair bumps rev to 2 and logs repair.
            let fail_id = log_returning_id(
                db,
                "s1",
                None,
                Some("build:1"),
                &json!({
                    "kind": "verification",
                    "rev": 1,
                    "scope": "build:1",
                    "candidate": "sha1",
                    "status": "failed",
                    "passed": false,
                    "command": "npm --prefix desktop run typecheck",
                    "errorFingerprint": "fp-ts-repair-001",
                    "diagnostics": [{
                        "file": "desktop/store/repoTypes.ts",
                        "line": 42,
                        "code": "TS2322",
                        "severity": "error",
                        "message": "Type 'string | undefined' is not assignable to type 'string'"
                    }],
                }),
            )?;
            db.execute("UPDATE sessions SET rev = 2 WHERE id = 's1'", [])?;
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state)
                 VALUES('t-rep', 's1', 'repair-1', ?1, 1, 'artifact_ready')",
                [json!({
                    "key": "repair-1",
                    "title": "修复候选验证失败",
                    "delivery": "为可选字段补齐空值兜底以修复 TS2322 严格空检查错误",
                    "dependsOn": [],
                    "paths": ["desktop/store/repoTypes.ts"],
                    "reusePaths": [],
                    "reuseAttempt": null,
                })
                .to_string()],
            )?;
            post_board(
                db,
                "s1",
                2,
                BoardAuthorKind::Worker,
                Some("t-rep"),
                "repair-1",
                BoardPostKind::Handoff,
                "## 返修结果\n已为 repoTypes 可选字段补齐默认回退值并消除了 TS2322。",
                false,
                None,
            )?;
            log_returning_id(
                db,
                "s1",
                Some("t-rep"),
                None,
                &json!({
                    "kind": "verification_repair",
                    "rev": 2,
                    "scope": "build:1",
                    "sourceVerificationId": fail_id,
                    "command": "npm --prefix desktop run typecheck",
                    "errorFingerprint": "fp-ts-repair-001",
                }),
            )?;
            log_returning_id(
                db,
                "s1",
                None,
                Some("build:2"),
                &json!({
                    "kind": "verification",
                    "rev": 2,
                    "scope": "build:1",
                    "candidate": "sha2",
                    "status": "passed",
                    "passed": true,
                }),
            )
        })?;

        // Call the non-blocking wrapper with a non-existent dir (git fallback must not fail).
        on_verification_recovered(
            &st,
            "/repo-a",
            "s1",
            2,
            Path::new("/nonexistent/worktree"),
            "base1",
            Some("sha2"),
            pass_id,
        );

        st.read(|db| {
            let items = memory::list(
                db,
                "/repo-a",
                &RepoMemoryQuery {
                    statuses: vec![RepoMemoryStatus::Proposed],
                    ..Default::default()
                },
            )?;
            assert_eq!(items.len(), 1);
            let mem = &items[0];
            assert_eq!(mem.kind, RepoMemoryKind::Pitfall);
            assert!(mem.title.contains("TS2322"), "title={}", mem.title);
            assert!(mem.body.contains("1 次失败、1 次返修"), "body={}", mem.body);
            assert!(
                mem.body.contains("补齐空值兜底"),
                "body should include repair delivery reason: {}",
                mem.body
            );
            assert!(
                mem.body.contains("desktop/store/repoTypes.ts"),
                "body should include fallback task/diagnostic path: {}",
                mem.body
            );
            Ok(())
        })
    }

    #[test]
    fn delivery_completion_distills_at_most_two_pinned_contracts_and_decisions() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // Unpinned contract -> ignored.
            post_board(
                db,
                "s2",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## 未置顶契约\n不应当被自动提炼为长期记忆。",
                false,
                None,
            )?;
            // Pinned notice -> ignored (only contract/decision qualify).
            post_board(
                db,
                "s2",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Notice,
                "## 置顶通知\n仅临时进度播报，不应沉淀。",
                true,
                None,
            )?;
            // Superseded pinned contract -> ignored; replacement is eligible.
            let old_contract = post_board(
                db,
                "s2",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## 旧版协议契约\n已被替代的旧版约束说明内容。",
                true,
                None,
            )?;
            let active_contract = post_board(
                db,
                "s2",
                2,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## 保持 Schema 132 不变\n- 严禁修改 state.rs 的 SCHEMA 版本号\n- 全部能力复用既有表与 FTS5 索引",
                true,
                Some(old_contract.id),
            )?;
            let decision_a = post_board(
                db,
                "s2",
                2,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Decision,
                "## 记忆写入通过既有 propose_memory\n- 不破坏公开签名\n- 待审高水位达到 48 时静默跳过",
                true,
                None,
            )?;
            let _decision_b = post_board(
                db,
                "s2",
                2,
                BoardAuthorKind::System,
                None,
                "system",
                BoardPostKind::Decision,
                "系统自动附加的低优先级小决策说明",
                true,
                None,
            )?;
            // Insert a 3rd eligible pinned decision (older rev=1, lower priority than rev=2 posts).
            let _decision_c = post_board(
                db,
                "s2",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Decision,
                "## 早期临时裁决\n这是一个较早版本的裁决，排序应落后于 rev 2 的两条核心契约与裁决。",
                true,
                None,
            )?;

            let first = distill_delivery_completion(db, "/repo-a", "s2")?;
            assert_eq!(first.proposed.len(), 2);
            let post_ids: HashSet<i64> = first
                .proposed
                .iter()
                .filter_map(|m| m.source_post_id)
                .collect();
            assert!(post_ids.contains(&active_contract.id));
            assert!(post_ids.contains(&decision_a.id));
            assert!(!post_ids.contains(&old_contract.id));
            for mem in &first.proposed {
                assert_eq!(mem.status, RepoMemoryStatus::Proposed);
                assert!(!mem.pinned);
                assert_eq!(mem.author_kind, BoardAuthorKind::System);
                assert_eq!(mem.source_session_id.as_deref(), Some("s2"));
                assert!(mem.tags.iter().any(|t| t == TAG_AUTO_DELIVERY));
                assert!(mem.tags.iter().any(|t| t.starts_with(TAG_FP_PREFIX)));
            }

            // Re-running delivery distillation on the same session is strictly idempotent (never emits 3rd post).
            let repeat = distill_delivery_completion(db, "/repo-a", "s2")?;
            assert!(repeat.proposed.is_empty());
            assert!(repeat.skipped_threshold);
            assert_eq!(memory::pending_proposal_count(db, "/repo-a")?, 2);
            Ok(())
        })
    }

    #[test]
    fn dedup_blocks_active_proposed_and_rejected_across_sessions_and_isolates_repos() -> Result<()>
    {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // 1. Verification pitfall: propose in s1, user edits title and rejects -> s2 hitting same errorFingerprint is skipped.
            for _ in 0..2 {
                log_returning_id(
                    db,
                    "s1",
                    None,
                    Some("build:1"),
                    &json!({
                        "kind": "verification",
                        "rev": 1,
                        "status": "failed",
                        "passed": false,
                        "command": "cargo test --lib",
                        "errorFingerprint": "fp-same-pitfall",
                        "diagnostics": [{"file": "src/a.rs", "code": "E0502", "message": "cannot borrow as mutable"}],
                    }),
                )?;
            }
            let p1 = distill_verification_recovery(db, "/repo-a", "s1", 1, None, &[], None)?;
            assert_eq!(p1.proposed.len(), 1);
            let pitfall_id = p1.proposed[0].id.clone();
            memory::update(
                db,
                "/repo-a",
                &pitfall_id,
                &memory::UpdateRepoMemoryInput {
                    title: Some("用户改写后的标题".into()),
                    ..Default::default()
                },
            )?;
            memory::set_status(db, "/repo-a", &pitfall_id, RepoMemoryStatus::Rejected)?;

            // s2 hits the exact same errorFingerprint -> blocked by fp:<hex> tag on rejected memory!
            for _ in 0..2 {
                log_returning_id(
                    db,
                    "s2",
                    None,
                    Some("build:2"),
                    &json!({
                        "kind": "verification",
                        "rev": 1,
                        "status": "failed",
                        "passed": false,
                        "command": "cargo test --lib",
                        "errorFingerprint": "fp-same-pitfall",
                        "diagnostics": [{"file": "src/a.rs", "code": "E0502", "message": "cannot borrow as mutable"}],
                    }),
                )?;
            }
            let p2 = distill_verification_recovery(db, "/repo-a", "s2", 1, None, &[], None)?;
            assert!(p2.proposed.is_empty());
            assert_eq!(p2.skipped_duplicates, 1);

            // 2. Delivery contract rejected by normalized title -> new session with punctuation/case variation is blocked.
            memory::create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Contract,
                    title: "API 契约 - Schema 132".into(),
                    body: "旧描述内容".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Rejected),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            // Active memory with different title but identical normalized body -> blocked by content fingerprint.
            memory::create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Decision,
                    title: "人工自定义标题".into(),
                    body: "## 统一使用 snake_case 事件字段\n所有 watchdog 事件沿用 snake_case 枚举。".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            // Archived memory does NOT block re-proposal.
            memory::create(
                db,
                "/repo-a",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Decision,
                    title: "已归档但重新启用的约定".into(),
                    body: "重新启用时允许再次提议。".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Archived),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;

            post_board(
                db,
                "s2",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## API 契约：schema 132!\n即使正文微调，标题标准化命中已拒绝项也必须跳过。",
                true,
                None,
            )?;
            post_board(
                db,
                "s2",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Decision,
                "## 统一使用 snake_case 事件字段\r\n所有 watchdog 事件沿用 snake_case 枚举。  ",
                true,
                None,
            )?;
            let archived_revival = post_board(
                db,
                "s2",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Decision,
                "## 已归档但重新启用的约定\n重新启用时允许再次提议。",
                true,
                None,
            )?;

            let delivery_out = distill_delivery_completion(db, "/repo-a", "s2")?;
            assert_eq!(delivery_out.skipped_duplicates, 2);
            assert_eq!(delivery_out.proposed.len(), 1);
            assert_eq!(
                delivery_out.proposed[0].source_post_id,
                Some(archived_revival.id)
            );

            // 3. Repository isolation: rejected memory in /repo-a does not block /repo-b.
            post_board(
                db,
                "s_b",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## API 契约：schema 132!\n另一仓库应当独立允许提议。",
                true,
                None,
            )?;
            let repo_b_out = distill_delivery_completion(db, "/repo-b", "s_b")?;
            assert_eq!(repo_b_out.proposed.len(), 1);
            Ok(())
        })
    }

    #[test]
    fn high_water_mark_silently_skips_at_48_and_caps_partial_batch() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            // Seed 47 proposed memories in /repo-a (1 below high-water mark 48).
            for idx in 0..(AUTO_PROPOSAL_HIGH_WATER_MARK - 1) {
                memory::propose_memory(
                    db,
                    "/repo-a",
                    &ProposeRepoMemoryInput {
                        kind: RepoMemoryKind::Convention,
                        title: format!("待审占位记忆 #{idx}"),
                        body: format!("占位正文内容 #{idx}"),
                        tags: vec![],
                        source_session_id: None,
                        source_post_id: None,
                        supersedes_id: None,
                        author_kind: BoardAuthorKind::Coordinator,
                        author_key: "coordinator".into(),
                    },
                )?;
            }
            assert_eq!(
                memory::pending_proposal_count(db, "/repo-a")?,
                AUTO_PROPOSAL_HIGH_WATER_MARK - 1
            );

            // Session s2 has 2 pinned posts: only 1 should be proposed to hit 48, 2nd skipped silently.
            post_board(
                db,
                "s2",
                2,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## 核心契约一\n包含足够充实的契约说明用于通过高水位边界测试。",
                true,
                None,
            )?;
            post_board(
                db,
                "s2",
                2,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Decision,
                "## 核心裁决二\n包含足够充实的裁决说明，应在达到 48 条水位时被静默跳过。",
                true,
                None,
            )?;

            let partial = distill_delivery_completion(db, "/repo-a", "s2")?;
            assert_eq!(partial.proposed.len(), 1);
            assert!(partial.skipped_high_water);
            assert_eq!(
                memory::pending_proposal_count(db, "/repo-a")?,
                AUTO_PROPOSAL_HIGH_WATER_MARK
            );

            // At 48 pending proposals, verification recovery also silently skips.
            for _ in 0..2 {
                log_returning_id(
                    db,
                    "s1",
                    None,
                    Some("build:hwm"),
                    &json!({
                        "kind": "verification",
                        "rev": 1,
                        "status": "failed",
                        "passed": false,
                        "command": "cargo check",
                        "error": "compile failed",
                    }),
                )?;
            }
            let blocked_verify =
                distill_verification_recovery(db, "/repo-a", "s1", 1, None, &[], None)?;
            assert!(blocked_verify.proposed.is_empty());
            assert!(blocked_verify.skipped_high_water);
            assert_eq!(
                memory::pending_proposal_count(db, "/repo-a")?,
                AUTO_PROPOSAL_HIGH_WATER_MARK
            );

            // /repo-b is unaffected by /repo-a's high-water mark.
            post_board(
                db,
                "s_b",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## 独立仓库契约\n不受其他仓库待审高水位影响。",
                true,
                None,
            )?;
            let repo_b = distill_delivery_completion(db, "/repo-b", "s_b")?;
            assert_eq!(repo_b.proposed.len(), 1);
            assert!(!repo_b.skipped_high_water);
            Ok(())
        })
    }

    #[test]
    fn delivery_cleanup_hook_triggers_for_applied_only_and_swallows_errors() -> Result<()> {
        let (_dir, st) = setup_state()?;
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s_app', '/repo-a', '应用到工作区', 'applied', 1, 'main', 'base'),
                       ('s_ho', '/repo-a', '已迁移会话', 'handed_off', 1, 'main', 'base')",
                [],
            )?;
            post_board(
                db,
                "s_app",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## Applied 交付契约\n应用到工作区完成后也应触发低噪记忆自沉淀。",
                true,
                None,
            )?;
            post_board(
                db,
                "s_ho",
                1,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## HandedOff 会话契约\n迁移清理不应触发交付记忆沉淀。",
                true,
                None,
            )?;
            Ok(())
        })?;

        on_delivery_cleanup(&st, "/repo-a", "s_ho");
        on_delivery_cleanup(&st, "/missing-repo", "missing-session");
        on_delivery_cleanup(&st, "/repo-a", "s_app");

        st.read(|db| {
            let items = memory::list(
                db,
                "/repo-a",
                &RepoMemoryQuery {
                    statuses: vec![RepoMemoryStatus::Proposed],
                    ..Default::default()
                },
            )?;
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].source_session_id.as_deref(), Some("s_app"));
            assert_eq!(items[0].kind, RepoMemoryKind::Contract);
            Ok(())
        })
    }
}
