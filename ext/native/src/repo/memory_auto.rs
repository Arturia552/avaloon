//! Deterministic, non-blocking, low-noise automatic repository memory proposal distillation.
//!
//! Generates pending (`proposed`) repository memories via [`memory::propose_memory`] on two
//! high-signal lifecycle milestones without ever blocking or failing the main workflow:
//! 1. Verification recovery (`artifact_ready` after `>= 2` failures or `>= 1` `verification_repair`):
//!    distills at most 1 [`RepoMemoryKind::Pitfall`] proposal.
//! 2. Delivery completion (`merged` / `applied`):
//!    distills at most 2 concise, reusable repository memory proposals from optional
//!    `### 长期记忆提炼` blocks embedded in pinned `contract` / `decision` posts,
//!    non-superseded worker `handoff` posts, or completed task summaries, skipping
//!    ephemeral task assignments and raw un-distilled board post dumps.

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
    collections::{BTreeSet, HashMap, HashSet},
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
/// Maximum proposals emitted per delivered session (`merged` / `applied`).
pub(crate) const MAX_DELIVERY_PROPOSALS: usize = 2;

const AUTO_TITLE_MAX_CHARS: usize = 96;
const AUTO_BODY_MAX_CHARS: usize = 2_400;
const AUTO_DELIVERY_BODY_MAX_CHARS: usize = 460;
const AUTO_DELIVERY_BODY_MIN_NON_WS_CHARS: usize = 30;
const AUTO_DELIVERY_FIELD_MIN_ALNUM_CHARS: usize = 6;
const AUTO_DELIVERY_WHEN_MAX_CHARS: usize = 130;
const AUTO_DELIVERY_ACTION_MAX_CHARS: usize = 180;
const AUTO_DELIVERY_REASON_MAX_CHARS: usize = 130;
const MAX_DISTILLED_CASES: usize = 4;
const MAX_DISTILLED_DIAGNOSTICS: usize = 4;
const MAX_DISTILLED_REPAIR_SUMMARIES: usize = 3;
const MAX_DISTILLED_PATHS: usize = 12;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeliveryCandidateSource {
    PinnedBoardPost {
        post_id: i64,
        rev: i64,
        author_kind: BoardAuthorKind,
        kind: BoardPostKind,
    },
    WorkerHandoffPost {
        post_id: i64,
        rev: i64,
    },
    TaskSummary {
        timeline_id: i64,
    },
}

#[derive(Debug, Clone)]
struct DeliveryCandidate {
    source: DeliveryCandidateSource,
    raw_text: String,
}

impl DeliveryCandidate {
    fn sort_key(&self) -> (u8, u8, std::cmp::Reverse<i64>, std::cmp::Reverse<i64>) {
        match self.source {
            DeliveryCandidateSource::PinnedBoardPost {
                post_id,
                rev,
                author_kind,
                ..
            } => {
                let author_rank = match author_kind {
                    BoardAuthorKind::Coordinator | BoardAuthorKind::User => 0,
                    BoardAuthorKind::Worker => 1,
                    BoardAuthorKind::System => 2,
                };
                (
                    0,
                    author_rank,
                    std::cmp::Reverse(rev),
                    std::cmp::Reverse(post_id),
                )
            }
            DeliveryCandidateSource::WorkerHandoffPost { post_id, rev } => {
                (1, 0, std::cmp::Reverse(rev), std::cmp::Reverse(post_id))
            }
            DeliveryCandidateSource::TaskSummary { timeline_id } => {
                (2, 0, std::cmp::Reverse(0), std::cmp::Reverse(timeline_id))
            }
        }
    }

    fn source_post_id(&self) -> Option<i64> {
        match self.source {
            DeliveryCandidateSource::PinnedBoardPost { post_id, .. }
            | DeliveryCandidateSource::WorkerHandoffPost { post_id, .. } => Some(post_id),
            DeliveryCandidateSource::TaskSummary { .. } => None,
        }
    }

    fn default_memory_kind(&self) -> RepoMemoryKind {
        match self.source {
            DeliveryCandidateSource::PinnedBoardPost { kind, .. } => {
                RepoMemoryKind::from_board_post_kind(kind)
            }
            DeliveryCandidateSource::WorkerHandoffPost { .. } => {
                RepoMemoryKind::from_board_post_kind(BoardPostKind::Handoff)
            }
            DeliveryCandidateSource::TaskSummary { .. } => RepoMemoryKind::Convention,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DistilledDeliveryMemory {
    kind: RepoMemoryKind,
    title: String,
    body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DistillField {
    Title,
    Kind,
    AppliesWhen,
    Action,
    Reason,
}

struct DeduplicationIndex {
    source_post_ids: HashSet<i64>,
    normalized_titles: HashSet<String>,
    fingerprint_tags: HashSet<String>,
    raw_bodies_by_kind: HashMap<RepoMemoryKind, Vec<String>>,
    content_fingerprints_by_kind: HashMap<RepoMemoryKind, HashSet<String>>,
}

impl DeduplicationIndex {
    fn load(db: &Connection, root: &str) -> Result<Self> {
        let mut index = Self {
            source_post_ids: HashSet::new(),
            normalized_titles: HashSet::new(),
            fingerprint_tags: HashSet::new(),
            raw_bodies_by_kind: HashMap::new(),
            content_fingerprints_by_kind: HashMap::new(),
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
            index.insert_parts(kind, &title, body, &tags, source_post_id);
        }
        Ok(index)
    }

    fn insert_parts(
        &mut self,
        kind: Option<RepoMemoryKind>,
        title: &str,
        body: String,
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
            if let Some(fps) = self.content_fingerprints_by_kind.get_mut(&kind) {
                fps.insert(content_fingerprint(kind, &body));
            } else {
                self.raw_bodies_by_kind.entry(kind).or_default().push(body);
            }
        }
    }

    fn record(&mut self, memory: &RepoMemory) {
        self.insert_parts(
            Some(memory.kind),
            &memory.title,
            memory.body.clone(),
            &memory.tags,
            memory.source_post_id,
        );
    }

    fn is_duplicate(
        &mut self,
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
        let fps = self
            .content_fingerprints_by_kind
            .entry(kind)
            .or_insert_with(|| {
                self.raw_bodies_by_kind
                    .remove(&kind)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|raw| content_fingerprint(kind, &raw))
                    .collect()
            });
        fps.contains(&content_fingerprint(kind, body))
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
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    memory::truncate_chars(text, max_chars).0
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

fn load_code_session(
    db: &Connection,
    root: &str,
    requirement: &str,
) -> Result<Option<(String, String)>> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT coalesce(goal, ''), coalesce(state, '')
             FROM sessions
             WHERE id = ?1 AND root = ?2",
            params![requirement, root],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row)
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
        let case_keys: BTreeSet<String> = failed_cases
            .iter()
            .take(MAX_DISTILLED_CASES)
            .map(|c| normalize_text_for_fingerprint(c))
            .collect();
        for (idx, case) in case_keys.into_iter().enumerate() {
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
    let Some((session_goal, _)) = load_code_session(db, root, requirement)? else {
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

    let mut dedup = DeduplicationIndex::load(db, root)?;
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
    outcome.proposed.push(proposed);
    Ok(outcome)
}

fn is_markdown_heading(line: &str) -> bool {
    let trimmed = line.trim_start();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    (1..=6).contains(&hashes)
        && trimmed[hashes..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
}

fn is_section_separator(line: &str) -> bool {
    let trimmed = line.trim();
    matches!(trimmed, "---" | "***" | "___" | "---COMMIT---" | "---CORRECTIONS---")
        || (trimmed.len() >= 3 && trimmed.chars().all(|c| c == '-'))
        || (trimmed.len() >= 3 && trimmed.chars().all(|c| c == '*'))
}

fn is_distill_heading(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let body = if is_markdown_heading(trimmed) {
        trimmed.trim_start_matches('#').trim()
    } else if let Some(inner) = trimmed
        .strip_prefix("**")
        .and_then(|s| s.strip_suffix("**"))
    {
        inner.trim()
    } else if let Some(inner) = trimmed
        .strip_prefix('【')
        .and_then(|s| s.strip_suffix('】'))
    {
        inner.trim()
    } else {
        return false;
    };
    let cleaned = body
        .trim_end_matches(['#', '*', ':', '：', ' '])
        .trim()
        .trim_end_matches("（可选）")
        .trim_end_matches("(可选)")
        .trim();
    matches!(cleaned, "长期记忆提炼" | "长期记忆摘要")
}

fn is_fence_delimiter(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

/// Extracts the first non-empty optional `### 长期记忆提炼` section verbatim (outside code fences).
pub(super) fn extract_distill_section(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut in_fence = false;
    let mut idx = 0usize;

    while idx < lines.len() {
        let line = lines[idx];
        if is_fence_delimiter(line) {
            in_fence = !in_fence;
            idx += 1;
            continue;
        }
        if !in_fence && is_distill_heading(line) {
            let start = idx;
            idx += 1;
            let mut block_in_fence = false;
            let mut has_body = false;
            while idx < lines.len() {
                let current = lines[idx];
                if is_fence_delimiter(current) {
                    block_in_fence = !block_in_fence;
                    has_body = true;
                    idx += 1;
                    continue;
                }
                if !block_in_fence && (is_markdown_heading(current) || is_section_separator(current))
                {
                    break;
                }
                if !current.trim().is_empty() {
                    has_body = true;
                }
                idx += 1;
            }
            if has_body {
                let section = lines[start..idx].join("\n").trim().to_owned();
                if !section.is_empty() {
                    return Some(section);
                }
            }
            continue;
        }
        idx += 1;
    }
    None
}

fn strip_list_prefix(line: &str) -> &str {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))
    {
        return rest.trim_start();
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let after = &trimmed[digits..];
        if let Some(rest) = after
            .strip_prefix(". ")
            .or_else(|| after.strip_prefix(") "))
            .or_else(|| after.strip_prefix("、"))
        {
            return rest.trim_start();
        }
    }
    trimmed
}

fn parse_distill_field_line(line: &str) -> Option<(DistillField, &str)> {
    let stripped = strip_list_prefix(line);
    let colon_pos = stripped.find(['：', ':'])?;
    let raw_key = stripped[..colon_pos].trim();
    if raw_key.is_empty() || raw_key.chars().count() > 16 {
        return None;
    }
    let key = raw_key
        .trim_matches(['*', '`', '【', '】', '[', ']'])
        .trim()
        .to_ascii_lowercase();
    let field = match key.as_str() {
        "标题" | "主题" | "title" => DistillField::Title,
        "类别" | "类型" | "kind" => DistillField::Kind,
        "适用场景" | "适用条件" | "适用范围" | "场景" | "触发条件" | "何时适用" | "when" => {
            DistillField::AppliesWhen
        }
        "做法" | "建议做法" | "应该怎么做" | "处理方式" | "规范" | "约束" | "解法"
        | "解决方案" | "action" | "how" => DistillField::Action,
        "原因" | "理由" | "为什么" | "为什么这么做" | "依据" | "why" | "reason" => {
            DistillField::Reason
        }
        _ => return None,
    };
    let rest = stripped[colon_pos..].trim_start_matches(['：', ':']);
    let value = rest.trim_start_matches('*').trim();
    Some((field, value))
}

fn parse_memory_kind_hint(raw: &str) -> Option<RepoMemoryKind> {
    let cleaned = sanitize_single_line(raw);
    let token = cleaned
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | '（' | '/' | '|' | ',' | '，'))
        .next()
        .unwrap_or("")
        .trim_matches(['`', '*', '"', '\''])
        .to_ascii_lowercase();
    match token.as_str() {
        "architecture" | "架构" => Some(RepoMemoryKind::Architecture),
        "contract" | "契约" => Some(RepoMemoryKind::Contract),
        "decision" | "裁决" => Some(RepoMemoryKind::Decision),
        "convention" | "约定" => Some(RepoMemoryKind::Convention),
        "pitfall" | "踩坑" => Some(RepoMemoryKind::Pitfall),
        "workflow" | "流程" => Some(RepoMemoryKind::Workflow),
        _ => None,
    }
}

fn is_substantive_field(value: &str) -> bool {
    let trimmed = value
        .trim()
        .trim_matches(['。', '.', '；', ';', '，', ',', '（', '）', '(', ')'])
        .trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "无" | "暂无"
            | "略"
            | "同上"
            | "见上文"
            | "见正文"
            | "待补充"
            | "未知"
            | "不适用"
            | "none"
            | "null"
            | "n/a"
            | "na"
            | "tbd"
            | "todo"
    ) {
        return false;
    }
    trimmed.chars().filter(|c| c.is_alphanumeric()).count() >= AUTO_DELIVERY_FIELD_MIN_ALNUM_CHARS
}

fn has_board_task_mentions(text: &str) -> bool {
    let mut keys = HashSet::new();
    for (at_idx, _) in text.match_indices('@') {
        let prev = text[..at_idx].chars().next_back();
        if prev.is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | '/')) {
            continue;
        }
        let rest = &text[at_idx + 1..];
        let key_len = rest
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            .count();
        if !(2..=32).contains(&key_len) {
            continue;
        }
        let next = rest[key_len..].chars().next();
        // Skip scoped packages like `@vueuse/core` or domain tokens like `@foo.bar`.
        if next.is_some_and(|ch| matches!(ch, '/' | '.')) {
            continue;
        }
        let key = rest[..key_len].to_ascii_lowercase();
        if matches!(key.as_str(), "coordinator" | "all" | "lead") {
            return true;
        }
        keys.insert(key);
        if keys.len() >= 2 {
            return true;
        }
    }
    false
}

fn is_path_list_dump(text: &str) -> bool {
    static REL_PATH: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?:[a-zA-Z0-9_.-]+/)+[a-zA-Z0-9_.-]+\.[a-zA-Z0-9]{1,8}")
            .expect("valid relative path regex")
    });
    let mut count = 0usize;
    let mut path_chars = 0usize;
    for m in REL_PATH.find_iter(text) {
        count += 1;
        path_chars += m.as_str().chars().count();
    }
    if count >= 5 {
        return true;
    }
    let total_non_ws = text.chars().filter(|c| !c.is_whitespace()).count();
    count >= 3 && total_non_ws > 0 && path_chars * 100 / total_non_ws > 40
}

fn is_ephemeral_or_noisy(text: &str) -> bool {
    const EPHEMERAL_PHRASES: &[&str] = &[
        "任务分工",
        "分工边界",
        "任务拆分",
        "并行子任务",
        "共享文件归属",
        "函数归属",
        "主责任务",
        "待确认计划",
        "本轮任务",
        "本轮派工",
        "本轮改动",
        "本次会话",
        "仅当前会话",
        "仅对当前会话有效",
        "当前会话有效",
        "临时路径清单",
        "任务编号",
        "进展汇报",
        "进度汇报",
        "阶段进展",
        "已完成本轮",
        "已完成全部",
        "交接给下游",
        "下一步由",
        "请下游",
    ];
    static TASK_SLOT_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)(?:^|[\s(（,，:：/、])(?:wave\s*\d+(?:$|[^a-zA-Z0-9_])|任务\s*(?:[a-z](?:$|[^a-zA-Z0-9_])|#?\d+)|task\s*#?\d+(?:$|[^a-zA-Z0-9_])|分片\s*\d+)",
        )
        .expect("valid task slot regex")
    });

    if has_board_task_mentions(text) || is_path_list_dump(text) {
        return true;
    }
    let lower = text.to_lowercase();
    if EPHEMERAL_PHRASES.iter().any(|phrase| lower.contains(phrase)) {
        return true;
    }
    TASK_SLOT_RE.is_match(text)
}

fn derive_fallback_title(raw_text: &str, action: &str, source: DeliveryCandidateSource) -> String {
    let clean = strip_ansi_and_control(raw_text);
    let heading = clean
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !is_distill_heading(line))
        .map(|line| {
            line.trim_start_matches(['#', '-', '*', '>', ' ', '\t'])
                .trim_end_matches(['*', '#', ' ', '\t'])
                .trim()
        })
        .filter(|s| !s.is_empty() && !is_ephemeral_or_noisy(s));
    if let Some(candidate) = heading {
        let bounded = truncate_chars(
            &sanitize_single_line(candidate),
            AUTO_TITLE_MAX_CHARS.min(MAX_TITLE_CHARS),
        );
        if let Ok(valid) = memory::validate_title(&bounded) {
            return valid;
        }
    }
    let from_action = truncate_chars(&sanitize_single_line(action), 60);
    if let Ok(valid) = memory::validate_title(&from_action) {
        return valid;
    }
    match source {
        DeliveryCandidateSource::PinnedBoardPost { post_id, kind, .. } => {
            let label = match kind {
                BoardPostKind::Contract => "契约",
                BoardPostKind::Decision => "裁决",
                _ => "共识",
            };
            format!("会话{label} #{post_id}")
        }
        DeliveryCandidateSource::WorkerHandoffPost { post_id, .. } => {
            format!("任务交接经验 #{post_id}")
        }
        DeliveryCandidateSource::TaskSummary { .. } => "交付提炼记忆".to_owned(),
    }
}

fn format_distilled_body(when: &str, action: &str, reason: &str) -> Option<String> {
    let raw = format!("适用场景：{when}\n建议做法：{action}\n原因：{reason}");
    let bounded = if raw.chars().count() <= AUTO_DELIVERY_BODY_MAX_CHARS {
        raw
    } else {
        let w = truncate_chars(when, AUTO_DELIVERY_WHEN_MAX_CHARS);
        let a = truncate_chars(action, AUTO_DELIVERY_ACTION_MAX_CHARS);
        let r = truncate_chars(reason, AUTO_DELIVERY_REASON_MAX_CHARS);
        let fitted = format!("适用场景：{w}\n建议做法：{a}\n原因：{r}");
        truncate_chars(&fitted, AUTO_DELIVERY_BODY_MAX_CHARS.min(MAX_BODY_CHARS))
    };
    let non_ws = bounded.chars().filter(|c| !c.is_whitespace()).count();
    if non_ws < AUTO_DELIVERY_BODY_MIN_NON_WS_CHARS {
        return None;
    }
    memory::validate_body(&bounded).ok()
}

fn distill_delivery_candidate(candidate: &DeliveryCandidate) -> Option<DistilledDeliveryMemory> {
    let section = extract_distill_section(&candidate.raw_text)?;
    let mut title = String::new();
    let mut kind_hint = String::new();
    let mut when = String::new();
    let mut action = String::new();
    let mut reason = String::new();
    let mut current_field: Option<DistillField> = None;
    let mut in_fence = false;

    for line in section.lines().skip(1) {
        if is_fence_delimiter(line) {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((field, value)) = parse_distill_field_line(trimmed) {
            current_field = Some(field);
            let slot = match field {
                DistillField::Title => &mut title,
                DistillField::Kind => &mut kind_hint,
                DistillField::AppliesWhen => &mut when,
                DistillField::Action => &mut action,
                DistillField::Reason => &mut reason,
            };
            if !value.is_empty() {
                if !slot.is_empty() {
                    slot.push(' ');
                }
                slot.push_str(value);
            }
        } else if let Some(field) = current_field {
            let continuation = strip_list_prefix(trimmed);
            if !continuation.is_empty() {
                let slot = match field {
                    DistillField::Title => &mut title,
                    DistillField::Kind => &mut kind_hint,
                    DistillField::AppliesWhen => &mut when,
                    DistillField::Action => &mut action,
                    DistillField::Reason => &mut reason,
                };
                if !slot.is_empty() {
                    slot.push(' ');
                }
                slot.push_str(continuation);
            }
        }
    }

    let when = sanitize_single_line(&when);
    let action = sanitize_single_line(&action);
    let reason = sanitize_single_line(&reason);
    if !is_substantive_field(&when)
        || !is_substantive_field(&action)
        || !is_substantive_field(&reason)
    {
        return None;
    }

    let title_clean = sanitize_single_line(&title);
    let resolved_title = if !title_clean.is_empty() {
        let bounded = truncate_chars(&title_clean, AUTO_TITLE_MAX_CHARS.min(MAX_TITLE_CHARS));
        memory::validate_title(&bounded).ok()?
    } else {
        derive_fallback_title(&candidate.raw_text, &action, candidate.source)
    };

    let combined = format!("{resolved_title}\n{when}\n{action}\n{reason}");
    if is_ephemeral_or_noisy(&combined) {
        return None;
    }

    let body = format_distilled_body(&when, &action, &reason)?;
    let kind = parse_memory_kind_hint(&kind_hint).unwrap_or_else(|| candidate.default_memory_kind());

    Some(DistilledDeliveryMemory {
        kind,
        title: resolved_title,
        body,
    })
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

fn load_delivery_candidates(
    db: &Connection,
    requirement: &str,
) -> Result<Vec<DeliveryCandidate>> {
    let mut candidates = Vec::new();

    let mut pinned_stmt = db.prepare_cached(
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
    let mut rows = pinned_stmt.query([requirement])?;
    while let Some(row) = rows.next()? {
        let post_id: i64 = row.get(0)?;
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
        candidates.push(DeliveryCandidate {
            source: DeliveryCandidateSource::PinnedBoardPost {
                post_id,
                rev,
                author_kind,
                kind,
            },
            raw_text: body,
        });
    }

    let mut handoff_stmt = db.prepare_cached(
        "SELECT p.id, p.rev, p.body
         FROM board_posts p
         WHERE p.requirement = ?1
           AND p.kind = 'handoff'
           AND NOT EXISTS(
               SELECT 1 FROM board_posts newer
               WHERE newer.requirement = p.requirement AND newer.supersedes = p.id
           )
           AND (
               p.author_task_id IS NULL
               OR EXISTS(
                   SELECT 1 FROM tasks t
                   WHERE t.id = p.author_task_id
                     AND t.requirement = p.requirement
                     AND t.enabled = 1
               )
           )
         ORDER BY p.id ASC",
    )?;
    let mut handoff_rows = handoff_stmt.query([requirement])?;
    while let Some(row) = handoff_rows.next()? {
        let post_id: i64 = row.get(0)?;
        let rev: i64 = row.get(1)?;
        let body: String = row.get(2)?;
        candidates.push(DeliveryCandidate {
            source: DeliveryCandidateSource::WorkerHandoffPost { post_id, rev },
            raw_text: body,
        });
    }

    let mut summary_stmt = db.prepare_cached(
        "SELECT e.id, json_extract(e.event, '$.text')
         FROM tasks t
         JOIN timeline e ON e.id = (
             SELECT latest.id
             FROM timeline latest
             WHERE latest.requirement = t.requirement
               AND latest.task = t.id
               AND json_valid(latest.event)
               AND json_extract(latest.event, '$.kind') = 'summary'
             ORDER BY latest.id DESC
             LIMIT 1
         )
         WHERE t.requirement = ?1
           AND t.enabled = 1
           AND t.state IN ('artifact_ready', 'merged', 'applied')
           AND json_type(e.event, '$.text') = 'text'
         ORDER BY e.id DESC",
    )?;
    let mut summary_rows = summary_stmt.query([requirement])?;
    while let Some(row) = summary_rows.next()? {
        let timeline_id: i64 = row.get(0)?;
        let summary: String = row.get(1)?;
        if summary.trim().is_empty() {
            continue;
        }
        candidates.push(DeliveryCandidate {
            source: DeliveryCandidateSource::TaskSummary { timeline_id },
            raw_text: summary,
        });
    }

    candidates.sort_by_key(DeliveryCandidate::sort_key);
    Ok(candidates)
}

/// Distills at most [`MAX_DELIVERY_PROPOSALS`] (2) concise, reusable pending memories from
/// optional `### 长期记忆提炼` blocks embedded in pinned `contract` / `decision` posts,
/// non-superseded worker `handoff` posts, or completed task summaries after delivery succeeds.
///
/// Conservatively skips candidates lacking a reliable semantic summary or containing ephemeral
/// task-assignment / progress noise without ever copying raw long board post bodies.
///
/// # Errors
/// Returns an error if SQLite queries or `memory::propose_memory` fail.
pub(crate) fn distill_delivery_completion(
    db: &Connection,
    root: &str,
    requirement: &str,
) -> Result<AutoDistillOutcome> {
    let mut outcome = AutoDistillOutcome::default();
    if load_code_session(db, root, requirement)?.is_none() {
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

    let candidates = load_delivery_candidates(db, requirement)?;
    let mut distilled = Vec::new();
    for candidate in &candidates {
        if let Some(parsed) = distill_delivery_candidate(candidate) {
            distilled.push((candidate.source_post_id(), parsed));
        }
    }
    if distilled.is_empty() {
        outcome.skipped_threshold = true;
        return Ok(outcome);
    }

    let mut dedup = DeduplicationIndex::load(db, root)?;
    for (source_post_id, item) in distilled {
        if outcome.proposed.len() >= remaining_budget {
            break;
        }
        if pending_count >= AUTO_PROPOSAL_HIGH_WATER_MARK {
            outcome.skipped_high_water = true;
            break;
        }
        let fp_tag = format!(
            "{TAG_FP_PREFIX}{}",
            board_post_source_fingerprint(item.kind, &item.body)
        );

        if dedup.is_duplicate(item.kind, &item.title, &item.body, source_post_id, &fp_tag) {
            outcome.skipped_duplicates += 1;
            continue;
        }

        let created = memory::propose_memory(
            db,
            root,
            &ProposeRepoMemoryInput {
                kind: item.kind,
                title: item.title,
                body: item.body,
                tags: vec![
                    TAG_AUTO_DISTILLED.to_owned(),
                    TAG_AUTO_DELIVERY.to_owned(),
                    fp_tag,
                ],
                source_session_id: Some(requirement.to_owned()),
                source_post_id,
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
            if load_code_session(db, root, requirement)?.is_none() {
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

fn run_delivery_auto_distill(
    st: &State,
    root: &str,
    requirement: &str,
    require_delivered_state: bool,
) {
    let should_run = match st.read_snapshot(|db| {
        let Some((_, state)) = load_code_session(db, root, requirement)? else {
            return Ok(false);
        };
        if require_delivered_state && !matches!(state.as_str(), "merged" | "applied") {
            return Ok(false);
        }
        if memory::pending_proposal_count(db, root)? >= AUTO_PROPOSAL_HIGH_WATER_MARK {
            return Ok(false);
        }
        if existing_session_auto_delivery_count(db, root, requirement)? >= MAX_DELIVERY_PROPOSALS {
            return Ok(false);
        }
        Ok(load_delivery_candidates(db, requirement)?
            .iter()
            .any(|candidate| distill_delivery_candidate(candidate).is_some()))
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

/// Best-effort hook invoked when candidate delivery succeeds into `merged` or `applied`.
/// Never blocks or fails the delivery flow; errors are logged and swallowed.
pub(crate) fn on_delivery_completed(st: &State, root: &str, requirement: &str) {
    run_delivery_auto_distill(st, root, requirement, false);
}

/// Best-effort delivery cleanup hook for `applied` / recovered `merged` transitions routed
/// through [`crate::repo::cleanup_delivery`]. Ignores non-delivered states such as `handed_off`.
pub(crate) fn on_delivery_cleanup(st: &State, root: &str, requirement: &str) {
    run_delivery_auto_distill(st, root, requirement, true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::{
        board::{BoardCircuitLimits, BoardPostInput},
        memory::RepoMemoryStatus,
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
            // Raw pinned contract without an explicit semantic distillation block -> conservatively skipped.
            let raw_only_contract = post_board(
                db,
                "s2",
                2,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## 纯正文未提炼契约\n- 本轮长篇背景说明，未提供结构化长期记忆提炼块，应当保守跳过避免复制大段正文。",
                true,
                None,
            )?;
            // One-off task split even with a distill heading -> filtered as ephemeral noise.
            let task_split_contract = post_board(
                db,
                "s2",
                2,
                BoardAuthorKind::Coordinator,
                None,
                "coordinator",
                BoardPostKind::Contract,
                "## Wave 1 任务分工边界 (@task-a @task-b)\n### 长期记忆提炼\n- 标题：Wave 1 任务分工边界\n- 适用场景：本轮并行子任务拆分与共享文件归属\n- 做法：任务 A 修改 memory.rs，任务 B 修改 capsule.rs\n- 原因：避免本轮并行开发产生合并冲突",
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
                "## 旧版协议契约\n### 长期记忆提炼\n- 标题：旧版协议契约\n- 适用场景：旧版协议迭代时\n- 做法：使用旧版字段格式\n- 原因：历史兼容需要",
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
                "## 保持 Schema 版本与既有表复用\n大段会话内讨论细节不直接入库。\n\n### 长期记忆提炼\n- 标题：自动记忆提炼复用既有表与索引\n- 类别：contract\n- 适用场景：改造仓库记忆或上下文压缩链路时\n- 做法：复用现有 repo_memories 与 FTS5 索引表，不新增数据库表且不修改 schema 版本号\n- 原因：避免跨版本迁移风险和额外存储维护成本，保证既有快照与回查接口零破坏兼容",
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
                "## 记忆写入通过既有 propose_memory\n\n### 长期记忆提炼\n- 标题：自动提炼必须走 propose_memory 与待审高水位控制\n- 类别：decision\n- 适用场景：在生命周期钩子中自动沉淀仓库记忆提议时\n- 做法：统一通过 memory::propose_memory 写入 proposed 状态，并在待审高水位达到 48 时静默跳过\n- 原因：保证人工审核把关与来源校验一致，同时避免自动化流程刷屏占满仓库待审配额",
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
                "## 早期稳定决策\n### 长期记忆提炼\n- 标题：早期稳定工程约定\n- 适用场景：编写异步任务钩子时\n- 做法：错误仅记录日志不中断主流程\n- 原因：排序应落后于 rev 2 的两条核心契约与裁决",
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
            assert!(!post_ids.contains(&raw_only_contract.id));
            assert!(!post_ids.contains(&task_split_contract.id));
            for mem in &first.proposed {
                assert_eq!(mem.status, RepoMemoryStatus::Proposed);
                assert!(!mem.pinned);
                assert_eq!(mem.author_kind, BoardAuthorKind::System);
                assert_eq!(mem.source_session_id.as_deref(), Some("s2"));
                assert!(mem.body.contains("适用场景："), "body={}", mem.body);
                assert!(mem.body.contains("建议做法："), "body={}", mem.body);
                assert!(mem.body.contains("原因："), "body={}", mem.body);
                assert!(
                    !mem.body.contains("大段会话内讨论细节不直接入库"),
                    "body={}",
                    mem.body
                );
                assert!(
                    mem.body.chars().count() <= AUTO_DELIVERY_BODY_MAX_CHARS,
                    "body len={}",
                    mem.body.chars().count()
                );
                assert!(mem.tags.iter().any(|t| t == TAG_AUTO_DISTILLED));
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
}
