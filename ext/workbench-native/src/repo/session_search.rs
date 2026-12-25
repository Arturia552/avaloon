use crate::{
    remote_storage::DeviceGrant,
    repo::context_recall::{fts_escape_phrase, is_fts_trigram_phrase},
};
use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    ops::ControlFlow,
};
use workbench_protocol::search::{
    CandidateReviewState, MessageCursor, SearchMatchSource, SearchQuery, SessionRecord,
    SessionSearchSource, SessionVisitor, search_sessions,
};

fn parse_query(body: &Value, grant: Option<&DeviceGrant>) -> Result<SearchQuery> {
    if grant.is_some() {
        SearchQuery::from_remote_json(body)
    } else {
        Ok(SearchQuery::deserialize(body)?)
    }
}

enum MessageSearchStrategy {
    Empty,
    Fts {
        and_expr: String,
        or_expr: String,
        single_token: bool,
    },
    LinearFallback,
}

impl MessageSearchStrategy {
    fn from_tokens(raw_tokens: &[String]) -> Self {
        let mut seen = HashSet::new();
        let mut escaped = Vec::new();
        let mut all_fts_safe = true;
        let mut count = 0usize;

        for raw in raw_tokens {
            if raw.is_empty() {
                continue;
            }
            // Validate trigram safety on the original, un-lowercased token before case folding
            // so 1-to-many expansions ("İa") and Greek sigma ("ΛΟΓΟΣ") never slip into FTS5.
            let raw_safe = is_fts_trigram_phrase(raw);
            let lower = raw.to_lowercase();
            if lower.is_empty() || !seen.insert(lower) {
                if !raw_safe {
                    all_fts_safe = false;
                }
                continue;
            }
            count += 1;
            if raw_safe {
                escaped.push(fts_escape_phrase(raw));
            } else {
                all_fts_safe = false;
            }
        }

        if count == 0 {
            return Self::Empty;
        }
        if all_fts_safe {
            let and_expr = escaped.join(" ");
            let or_expr = escaped.join(" OR ");
            Self::Fts {
                and_expr,
                or_expr,
                single_token: count == 1,
            }
        } else {
            Self::LinearFallback
        }
    }
}

struct RootFtsIndex {
    newest_full: HashMap<String, i64>,
    any_match: HashSet<String>,
    board_newest_full: HashMap<String, i64>,
    board_any_match: HashSet<String>,
    tl_output_newest_full: HashMap<String, i64>,
    tl_output_any_match: HashSet<String>,
    tl_event_newest_full: HashMap<String, i64>,
    tl_event_any_match: HashSet<String>,
    mem_full_by_session: HashMap<String, String>,
    mem_full_repo_wide: Option<String>,
    mem_any_sessions: HashSet<String>,
    mem_any_repo_wide: bool,
}

fn query_session_fts_bucket(
    db: &Connection,
    full_sql: &str,
    or_sql: &str,
    root: &str,
    and_expr: &str,
    or_expr: &str,
    single_token: bool,
) -> Result<(HashMap<String, i64>, HashSet<String>)> {
    let mut newest_full = HashMap::new();
    {
        let mut stmt = db.prepare_cached(full_sql)?;
        let mut rows = stmt.query(params![root, and_expr])?;
        while let Some(row) = rows.next()? {
            newest_full.insert(row.get::<_, String>(0)?, row.get::<_, i64>(1)?);
        }
    }

    let any_match = if single_token {
        newest_full.keys().cloned().collect()
    } else {
        let mut matched = HashSet::new();
        let mut stmt = db.prepare_cached(or_sql)?;
        let mut rows = stmt.query(params![root, or_expr])?;
        while let Some(row) = rows.next()? {
            matched.insert(row.get::<_, String>(0)?);
        }
        matched
    };

    Ok((newest_full, any_match))
}

impl RootFtsIndex {
    fn build(
        db: &Connection,
        root: &str,
        and_expr: &str,
        or_expr: &str,
        single_token: bool,
    ) -> Result<Self> {
        let (newest_full, any_match) = query_session_fts_bucket(
            db,
            "SELECT messages_fts.requirement, MAX(messages_fts.rowid)
             FROM messages_fts
             JOIN sessions s ON s.id = messages_fts.requirement
             WHERE s.root = ?1 AND messages_fts MATCH ?2
             GROUP BY messages_fts.requirement",
            "SELECT DISTINCT messages_fts.requirement
             FROM messages_fts
             JOIN sessions s ON s.id = messages_fts.requirement
             WHERE s.root = ?1 AND messages_fts MATCH ?2",
            root,
            and_expr,
            or_expr,
            single_token,
        )?;

        let (board_newest_full, board_any_match) = query_session_fts_bucket(
            db,
            "SELECT board_posts_fts.requirement, MAX(board_posts_fts.rowid)
             FROM board_posts_fts
             JOIN sessions s ON s.id = board_posts_fts.requirement
             WHERE s.root = ?1 AND board_posts_fts MATCH ?2
             GROUP BY board_posts_fts.requirement",
            "SELECT DISTINCT board_posts_fts.requirement
             FROM board_posts_fts
             JOIN sessions s ON s.id = board_posts_fts.requirement
             WHERE s.root = ?1 AND board_posts_fts MATCH ?2",
            root,
            and_expr,
            or_expr,
            single_token,
        )?;

        let (tl_output_newest_full, tl_output_any_match) = query_session_fts_bucket(
            db,
            "SELECT timeline_outputs_fts.requirement, MAX(timeline_outputs_fts.rowid)
             FROM timeline_outputs_fts
             JOIN sessions s ON s.id = timeline_outputs_fts.requirement
             WHERE s.root = ?1 AND timeline_outputs_fts MATCH ?2
             GROUP BY timeline_outputs_fts.requirement",
            "SELECT DISTINCT timeline_outputs_fts.requirement
             FROM timeline_outputs_fts
             JOIN sessions s ON s.id = timeline_outputs_fts.requirement
             WHERE s.root = ?1 AND timeline_outputs_fts MATCH ?2",
            root,
            and_expr,
            or_expr,
            single_token,
        )?;

        let (tl_event_newest_full, tl_event_any_match) = query_session_fts_bucket(
            db,
            "SELECT timeline_fts.requirement, MAX(timeline_fts.rowid)
             FROM timeline_fts
             JOIN sessions s ON s.id = timeline_fts.requirement
             WHERE s.root = ?1 AND timeline_fts MATCH ?2
             GROUP BY timeline_fts.requirement",
            "SELECT DISTINCT timeline_fts.requirement
             FROM timeline_fts
             JOIN sessions s ON s.id = timeline_fts.requirement
             WHERE s.root = ?1 AND timeline_fts MATCH ?2",
            root,
            and_expr,
            or_expr,
            single_token,
        )?;

        let mut mem_full_by_session = HashMap::new();
        let mut mem_full_repo_wide = None;
        {
            let mut stmt = db.prepare_cached(
                "SELECT m.id, m.source_session_id
                 FROM repo_memories_fts
                 JOIN repo_memories m ON m.id = repo_memories_fts.memory_id
                 WHERE repo_memories_fts.root = ?1
                   AND m.root = ?1
                   AND m.status = 'active'
                   AND repo_memories_fts MATCH ?2
                 ORDER BY m.pinned DESC, m.updated_at DESC",
            )?;
            let mut rows = stmt.query(params![root, and_expr])?;
            while let Some(row) = rows.next()? {
                let mem_id: String = row.get(0)?;
                let source_session: Option<String> = row.get(1)?;
                match source_session {
                    Some(sid) => {
                        mem_full_by_session.entry(sid).or_insert(mem_id);
                    }
                    None => {
                        mem_full_repo_wide.get_or_insert(mem_id);
                    }
                }
            }
        }

        let (mem_any_sessions, mem_any_repo_wide) = if single_token {
            (
                mem_full_by_session.keys().cloned().collect(),
                mem_full_repo_wide.is_some(),
            )
        } else {
            let mut sessions = HashSet::new();
            let mut repo_wide = false;
            let mut stmt = db.prepare_cached(
                "SELECT DISTINCT m.source_session_id
                 FROM repo_memories_fts
                 JOIN repo_memories m ON m.id = repo_memories_fts.memory_id
                 WHERE repo_memories_fts.root = ?1
                   AND m.root = ?1
                   AND m.status = 'active'
                   AND repo_memories_fts MATCH ?2",
            )?;
            let mut rows = stmt.query(params![root, or_expr])?;
            while let Some(row) = rows.next()? {
                match row.get::<_, Option<String>>(0)? {
                    Some(sid) => {
                        sessions.insert(sid);
                    }
                    None => {
                        repo_wide = true;
                    }
                }
            }
            (sessions, repo_wide)
        };

        Ok(Self {
            newest_full,
            any_match,
            board_newest_full,
            board_any_match,
            tl_output_newest_full,
            tl_output_any_match,
            tl_event_newest_full,
            tl_event_any_match,
            mem_full_by_session,
            mem_full_repo_wide,
            mem_any_sessions,
            mem_any_repo_wide,
        })
    }
}

fn format_memory_entry(title: &str, body: &str, tags_raw: &str) -> String {
    let tags: Vec<String> = serde_json::from_str(tags_raw).unwrap_or_default();
    let title = title.trim();
    let body = body.trim();
    let mut out = String::new();
    if !title.is_empty() {
        out.push_str(title);
    }
    if !tags.is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push('[');
        out.push_str(&tags.join(", "));
        out.push(']');
    }
    if !body.is_empty() {
        if !out.is_empty() {
            out.push_str(" - ");
        }
        out.push_str(body);
    }
    out
}

struct SqliteMessageCursor<'a> {
    db: &'a Connection,
    root: &'a str,
    requirement: &'a str,
    is_newest_session: bool,
    strategy: &'a MessageSearchStrategy,
    root_fts: Option<&'a RootFtsIndex>,
}

impl SqliteMessageCursor<'_> {
    fn visit_memory_by_id(
        &self,
        mem_id: &str,
        visit: &mut dyn FnMut(SearchMatchSource, &str) -> Result<ControlFlow<()>>,
    ) -> Result<ControlFlow<()>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT title, body, tags FROM repo_memories WHERE id = ?1 AND root = ?2 AND status = 'active'",
        )?;
        let mut rows = stmt.query(params![mem_id, self.root])?;
        if let Some(row) = rows.next()? {
            let formatted = format_memory_entry(
                row.get_ref(0)?.as_str()?,
                row.get_ref(1)?.as_str()?,
                row.get_ref(2)?.as_str()?,
            );
            if !formatted.is_empty() {
                return visit(SearchMatchSource::Memory, &formatted);
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn visit_fts_entries(
        &self,
        or_expr: &str,
        index: &RootFtsIndex,
        visit: &mut dyn FnMut(SearchMatchSource, &str) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        // 1. Fast path: single-entry full matches (`and_expr`) in bucket priority order.
        if let Some(&msg_id) = index.newest_full.get(self.requirement) {
            let mut stmt = self
                .db
                .prepare_cached("SELECT content FROM messages WHERE id = ?1")?;
            let mut rows = stmt.query([msg_id])?;
            if let Some(row) = rows.next()?
                && visit(SearchMatchSource::Message, row.get_ref(0)?.as_str()?)?.is_break()
            {
                return Ok(());
            }
        }
        if let Some(&post_id) = index.board_newest_full.get(self.requirement) {
            let mut stmt = self
                .db
                .prepare_cached("SELECT body FROM board_posts WHERE id = ?1")?;
            let mut rows = stmt.query([post_id])?;
            if let Some(row) = rows.next()?
                && visit(SearchMatchSource::Board, row.get_ref(0)?.as_str()?)?.is_break()
            {
                return Ok(());
            }
        }
        if let Some(&tl_id) = index.tl_output_newest_full.get(self.requirement) {
            let mut stmt = self
                .db
                .prepare_cached("SELECT content FROM timeline_outputs WHERE timeline_id = ?1")?;
            let mut rows = stmt.query([tl_id])?;
            if let Some(row) = rows.next()?
                && visit(SearchMatchSource::Timeline, row.get_ref(0)?.as_str()?)?.is_break()
            {
                return Ok(());
            }
        }
        if let Some(&tl_id) = index.tl_event_newest_full.get(self.requirement) {
            let mut stmt = self
                .db
                .prepare_cached("SELECT text FROM timeline_fts WHERE rowid = ?1")?;
            let mut rows = stmt.query([tl_id])?;
            if let Some(row) = rows.next()?
                && visit(SearchMatchSource::Timeline, row.get_ref(0)?.as_str()?)?.is_break()
            {
                return Ok(());
            }
        }
        if let Some(mem_id) = index.mem_full_by_session.get(self.requirement)
            && self.visit_memory_by_id(mem_id, visit)?.is_break()
        {
            return Ok(());
        }
        if self.is_newest_session
            && let Some(ref mem_id) = index.mem_full_repo_wide
            && self.visit_memory_by_id(mem_id, visit)?.is_break()
        {
            return Ok(());
        }

        // 2. Multi-word / cross-bucket AND path (`or_expr`) across buckets with any match.
        if index.any_match.contains(self.requirement) {
            let mut stmt = self.db.prepare_cached(
                "SELECT m.content
                 FROM messages_fts
                 JOIN messages m ON m.id = messages_fts.rowid
                 WHERE messages_fts MATCH ?1
                   AND messages_fts.requirement = ?2
                   AND m.requirement = ?2
                 ORDER BY m.id DESC",
            )?;
            let mut rows = stmt.query(params![or_expr, self.requirement])?;
            while let Some(row) = rows.next()? {
                if visit(SearchMatchSource::Message, row.get_ref(0)?.as_str()?)?.is_break() {
                    return Ok(());
                }
            }
        }
        if index.board_any_match.contains(self.requirement) {
            let mut stmt = self.db.prepare_cached(
                "SELECT p.body
                 FROM board_posts_fts
                 JOIN board_posts p ON p.id = board_posts_fts.rowid
                 WHERE board_posts_fts MATCH ?1
                   AND board_posts_fts.requirement = ?2
                   AND p.requirement = ?2
                 ORDER BY p.id DESC",
            )?;
            let mut rows = stmt.query(params![or_expr, self.requirement])?;
            while let Some(row) = rows.next()? {
                if visit(SearchMatchSource::Board, row.get_ref(0)?.as_str()?)?.is_break() {
                    return Ok(());
                }
            }
        }
        if index.tl_output_any_match.contains(self.requirement) {
            let mut stmt = self.db.prepare_cached(
                "SELECT o.content
                 FROM timeline_outputs_fts
                 JOIN timeline_outputs o ON o.timeline_id = timeline_outputs_fts.rowid
                 WHERE timeline_outputs_fts MATCH ?1
                   AND timeline_outputs_fts.requirement = ?2
                   AND o.requirement = ?2
                 ORDER BY o.timeline_id DESC",
            )?;
            let mut rows = stmt.query(params![or_expr, self.requirement])?;
            while let Some(row) = rows.next()? {
                if visit(SearchMatchSource::Timeline, row.get_ref(0)?.as_str()?)?.is_break() {
                    return Ok(());
                }
            }
        }
        if index.tl_event_any_match.contains(self.requirement) {
            let mut stmt = self.db.prepare_cached(
                "SELECT timeline_fts.text
                 FROM timeline_fts
                 JOIN timeline t ON t.id = timeline_fts.rowid
                 WHERE timeline_fts MATCH ?1
                   AND timeline_fts.requirement = ?2
                   AND t.requirement = ?2
                 ORDER BY t.id DESC",
            )?;
            let mut rows = stmt.query(params![or_expr, self.requirement])?;
            while let Some(row) = rows.next()? {
                if visit(SearchMatchSource::Timeline, row.get_ref(0)?.as_str()?)?.is_break() {
                    return Ok(());
                }
            }
        }
        if index.mem_any_sessions.contains(self.requirement)
            || (self.is_newest_session && index.mem_any_repo_wide)
        {
            let sql = if self.is_newest_session {
                "SELECT m.title, m.body, m.tags
                 FROM repo_memories_fts
                 JOIN repo_memories m ON m.id = repo_memories_fts.memory_id
                 WHERE repo_memories_fts MATCH ?1
                   AND repo_memories_fts.root = ?2
                   AND m.root = ?2
                   AND m.status = 'active'
                   AND (m.source_session_id = ?3 OR m.source_session_id IS NULL)
                 ORDER BY CASE WHEN m.source_session_id = ?3 THEN 1 ELSE 0 END DESC,
                          m.pinned DESC, m.updated_at DESC"
            } else {
                "SELECT m.title, m.body, m.tags
                 FROM repo_memories_fts
                 JOIN repo_memories m ON m.id = repo_memories_fts.memory_id
                 WHERE repo_memories_fts MATCH ?1
                   AND repo_memories_fts.root = ?2
                   AND m.root = ?2
                   AND m.status = 'active'
                   AND m.source_session_id = ?3
                 ORDER BY m.pinned DESC, m.updated_at DESC"
            };
            let mut stmt = self.db.prepare_cached(sql)?;
            let mut rows = stmt.query(params![or_expr, self.root, self.requirement])?;
            while let Some(row) = rows.next()? {
                let formatted = format_memory_entry(
                    row.get_ref(0)?.as_str()?,
                    row.get_ref(1)?.as_str()?,
                    row.get_ref(2)?.as_str()?,
                );
                if !formatted.is_empty()
                    && visit(SearchMatchSource::Memory, &formatted)?.is_break()
                {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn visit_linear_entries(
        &self,
        visit: &mut dyn FnMut(SearchMatchSource, &str) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        {
            let mut stmt = self.db.prepare_cached(
                "SELECT content FROM messages WHERE requirement = ?1 ORDER BY id DESC",
            )?;
            let mut rows = stmt.query([self.requirement])?;
            while let Some(row) = rows.next()? {
                if visit(SearchMatchSource::Message, row.get_ref(0)?.as_str()?)?.is_break() {
                    return Ok(());
                }
            }
        }
        {
            let mut stmt = self.db.prepare_cached(
                "SELECT body FROM board_posts WHERE requirement = ?1 ORDER BY id DESC",
            )?;
            let mut rows = stmt.query([self.requirement])?;
            while let Some(row) = rows.next()? {
                if visit(SearchMatchSource::Board, row.get_ref(0)?.as_str()?)?.is_break() {
                    return Ok(());
                }
            }
        }
        {
            let mut stmt = self.db.prepare_cached(
                "SELECT content FROM timeline_outputs WHERE requirement = ?1 ORDER BY timeline_id DESC",
            )?;
            let mut rows = stmt.query([self.requirement])?;
            while let Some(row) = rows.next()? {
                if visit(SearchMatchSource::Timeline, row.get_ref(0)?.as_str()?)?.is_break() {
                    return Ok(());
                }
            }
        }
        {
            let mut stmt = self.db.prepare_cached(
                "SELECT timeline_fts.text
                 FROM timeline t
                 CROSS JOIN timeline_fts ON timeline_fts.rowid = t.id
                 WHERE t.requirement = ?1
                 ORDER BY t.id DESC",
            )?;
            let mut rows = stmt.query([self.requirement])?;
            while let Some(row) = rows.next()? {
                if visit(SearchMatchSource::Timeline, row.get_ref(0)?.as_str()?)?.is_break() {
                    return Ok(());
                }
            }
        }
        {
            let sql = if self.is_newest_session {
                "SELECT title, body, tags
                 FROM repo_memories
                 WHERE root = ?1 AND status = 'active'
                   AND (source_session_id = ?2 OR source_session_id IS NULL)
                 ORDER BY CASE WHEN source_session_id = ?2 THEN 1 ELSE 0 END DESC,
                          pinned DESC, updated_at DESC"
            } else {
                "SELECT title, body, tags
                 FROM repo_memories
                 WHERE root = ?1 AND status = 'active' AND source_session_id = ?2
                 ORDER BY pinned DESC, updated_at DESC"
            };
            let mut stmt = self.db.prepare_cached(sql)?;
            let mut rows = stmt.query(params![self.root, self.requirement])?;
            while let Some(row) = rows.next()? {
                let formatted = format_memory_entry(
                    row.get_ref(0)?.as_str()?,
                    row.get_ref(1)?.as_str()?,
                    row.get_ref(2)?.as_str()?,
                );
                if !formatted.is_empty()
                    && visit(SearchMatchSource::Memory, &formatted)?.is_break()
                {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

impl MessageCursor<anyhow::Error> for SqliteMessageCursor<'_> {
    fn for_each_message(
        &mut self,
        visit: &mut dyn FnMut(&str) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        match (self.strategy, self.root_fts) {
            (MessageSearchStrategy::Empty, _) => {
                let mut stmt = self.db.prepare_cached(
                    "SELECT content FROM messages WHERE requirement = ?1 ORDER BY id DESC LIMIT 1",
                )?;
                let mut rows = stmt.query([self.requirement])?;
                if let Some(msg) = rows.next()? {
                    let _ = visit(msg.get_ref(0)?.as_str()?)?;
                }
                Ok(())
            }
            (MessageSearchStrategy::Fts { or_expr, .. }, Some(index)) => {
                if let Some(&msg_id) = index.newest_full.get(self.requirement) {
                    let mut stmt = self
                        .db
                        .prepare_cached("SELECT content FROM messages WHERE id = ?1")?;
                    let mut rows = stmt.query([msg_id])?;
                    if let Some(msg) = rows.next()?
                        && visit(msg.get_ref(0)?.as_str()?)?.is_break()
                    {
                        return Ok(());
                    }
                    // If the newest FTS5 match returned Continue(()) (e.g. Unicode folding
                    // disagreement), continue scanning remaining session messages.
                    let mut rest = self.db.prepare_cached(
                        "SELECT content FROM messages
                         WHERE requirement = ?1 AND id != ?2
                         ORDER BY id DESC",
                    )?;
                    let mut rest_rows = rest.query(params![self.requirement, msg_id])?;
                    while let Some(msg) = rest_rows.next()? {
                        if visit(msg.get_ref(0)?.as_str()?)?.is_break() {
                            break;
                        }
                    }
                    return Ok(());
                }

                // Yield newest message first so metadata-matched or partial-match subtitles stay exact.
                {
                    let mut latest = self.db.prepare_cached(
                        "SELECT content FROM messages WHERE requirement = ?1 ORDER BY id DESC LIMIT 1",
                    )?;
                    let mut rows = latest.query([self.requirement])?;
                    if let Some(msg) = rows.next()?
                        && visit(msg.get_ref(0)?.as_str()?)?.is_break()
                    {
                        return Ok(());
                    }
                }

                if index.any_match.contains(self.requirement) {
                    let mut stmt = self.db.prepare_cached(
                        "SELECT m.content
                         FROM messages_fts
                         JOIN messages m ON m.id = messages_fts.rowid
                         WHERE messages_fts MATCH ?1
                           AND messages_fts.requirement = ?2
                           AND m.requirement = ?2
                         ORDER BY m.id DESC",
                    )?;
                    let mut rows = stmt.query(params![or_expr, self.requirement])?;
                    while let Some(msg) = rows.next()? {
                        if visit(msg.get_ref(0)?.as_str()?)?.is_break() {
                            break;
                        }
                    }
                }
                Ok(())
            }
            _ => {
                let mut stmt = self.db.prepare_cached(
                    "SELECT content FROM messages WHERE requirement = ?1 ORDER BY id DESC",
                )?;
                let mut history = stmt.query([self.requirement])?;
                while let Some(msg) = history.next()? {
                    let body = msg.get_ref(0)?.as_str()?;
                    if visit(body)?.is_break() {
                        break;
                    }
                }
                Ok(())
            }
        }
    }

    fn for_each_entry(
        &mut self,
        visit: &mut dyn FnMut(SearchMatchSource, &str) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        match (self.strategy, self.root_fts) {
            (MessageSearchStrategy::Empty, _) => {
                self.for_each_message(&mut |body| visit(SearchMatchSource::Message, body))
            }
            (MessageSearchStrategy::Fts { or_expr, .. }, Some(index)) => {
                self.visit_fts_entries(or_expr, index, visit)
            }
            _ => self.visit_linear_entries(visit),
        }
    }
}

struct SqliteSearchSource<'a> {
    db: &'a Connection,
    strategy: MessageSearchStrategy,
}

impl SessionSearchSource for SqliteSearchSource<'_> {
    type Error = anyhow::Error;

    fn for_each_session(
        &mut self,
        root: &str,
        visit: &mut SessionVisitor<'_, Self::Error>,
    ) -> Result<()> {
        let root_fts = match &self.strategy {
            MessageSearchStrategy::Fts {
                and_expr,
                or_expr,
                single_token,
            } => Some(RootFtsIndex::build(
                self.db,
                root,
                and_expr,
                or_expr,
                *single_token,
            )?),
            MessageSearchStrategy::Empty | MessageSearchStrategy::LinearFallback => None,
        };

        let mut sessions = self.db.prepare_cached(
            "SELECT s.id,s.goal,CASE WHEN s.state IN ('handed_off','handing_off') THEN s.state WHEN s.analyzing THEN 'planning'
               WHEN s.plan IS NOT NULL THEN 'ready' ELSE s.state END,cr.status IS 'running'
             FROM sessions s JOIN listed_projects p ON p.root=s.root
             LEFT JOIN candidate_reviews cr ON cr.requirement=s.id AND cr.rev=s.rev
               AND cr.base=s.base AND cr.candidate=s.candidate
             WHERE s.root=?1 ORDER BY s.rowid DESC",
        )?;
        let mut rows = sessions.query([root])?;
        let mut first_session = true;
        while let Some(row) = rows.next()? {
            let id = row.get_ref(0)?.as_str()?;
            let goal = row.get_ref(1)?.as_str()?;
            let state = row.get_ref(2)?.as_str()?;
            let reviewing: bool = row.get(3)?;
            let review = if reviewing {
                CandidateReviewState::Running
            } else {
                CandidateReviewState::Idle
            };
            let is_newest_session = std::mem::replace(&mut first_session, false);
            let mut cursor = SqliteMessageCursor {
                db: self.db,
                root,
                requirement: id,
                is_newest_session,
                strategy: &self.strategy,
                root_fts: root_fts.as_ref(),
            };
            let mut record = SessionRecord::default();
            record.id = id;
            record.goal = goal;
            record.state = state;
            record.review = review;
            visit(record, &mut cursor)?;
        }
        Ok(())
    }
}

pub(crate) fn query(db: &Connection, body: &Value, grant: Option<&DeviceGrant>) -> Result<Value> {
    let search = parse_query(body, grant)?;
    let strategy = MessageSearchStrategy::from_tokens(&search.tokens);
    let mut source = SqliteSearchSource { db, strategy };
    let hits = search_sessions(&search, &mut source)?;
    Ok(serde_json::to_value(hits)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::State;
    use serde_json::json;

    #[test]
    fn session_search_uses_fts5_for_trigram_tokens_and_falls_back_for_short_tokens() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute("INSERT INTO listed_projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
                   ('s1', '/repo', '重构回查引擎', 'running', 1, 'main', 'base1'),
                   ('s2', '/repo', '跨消息多词匹配', 'draft', 1, 'main', 'base1'),
                   ('s3', '/repo', '无关会话', 'draft', 1, 'main', 'base1')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content) VALUES
                   ('s1', 'user', '排查 std::sync::Arc 与 \"quoted\" 符号问题'),
                   ('s1', 'assistant', '已完成 trigram 索引与缓存优化'),
                   ('s2', 'user', '第一条包含 alpha_token'),
                   ('s2', 'assistant', '第二条包含 beta_token 和 42'),
                   ('s3', 'user', '普通消息')",
                [],
            )?;

            // Single >= 3 char symbol token via FTS5.
            let sym = query(
                db,
                &json!({
                    "roots": [{"root": "/repo", "branch": "main"}],
                    "tokens": ["std::sync::Arc"],
                    "limit": 10
                }),
                None,
            )?;
            let sym_hits = sym.as_array().unwrap();
            assert_eq!(sym_hits.len(), 1);
            assert_eq!(sym_hits[0]["id"], "s1");

            // Multi-word AND across different messages via FTS5 OR fallback path.
            let split = query(
                db,
                &json!({
                    "roots": [{"root": "/repo", "branch": "main"}],
                    "tokens": ["alpha_token", "beta_token"],
                    "limit": 10
                }),
                None,
            )?;
            let split_hits = split.as_array().unwrap();
            assert_eq!(split_hits.len(), 1);
            assert_eq!(split_hits[0]["id"], "s2");
            assert!(split_hits[0]["subtitle"].as_str().unwrap().contains("beta_token"));

            // Short < 3 char Chinese & ASCII tokens automatically fall back to linear scan.
            let short_zh = query(
                db,
                &json!({
                    "roots": [{"root": "/repo", "branch": "main"}],
                    "tokens": ["缓存"],
                    "limit": 10
                }),
                None,
            )?;
            assert_eq!(short_zh.as_array().unwrap().len(), 1);
            assert_eq!(short_zh[0]["id"], "s1");

            let mixed_short = query(
                db,
                &json!({
                    "roots": [{"root": "/repo", "branch": "main"}],
                    "tokens": ["beta_token", "42"],
                    "limit": 10
                }),
                None,
            )?;
            assert_eq!(mixed_short.as_array().unwrap().len(), 1);
            assert_eq!(mixed_short[0]["id"], "s2");
            Ok(())
        })
    }

    #[test]
    fn from_tokens_checks_raw_unicode_and_newest_full_respects_continue_control_flow() -> Result<()>
    {
        // Original un-lowercased tokens with 1-to-many lowercase expansion or Greek sigma fall back.
        assert!(matches!(
            MessageSearchStrategy::from_tokens(&["İa".into()]),
            MessageSearchStrategy::LinearFallback
        ));
        assert!(matches!(
            MessageSearchStrategy::from_tokens(&["ΛΟΓΟΣ".into()]),
            MessageSearchStrategy::LinearFallback
        ));
        assert!(matches!(
            MessageSearchStrategy::from_tokens(&["λογοσ".into()]),
            MessageSearchStrategy::LinearFallback
        ));
        assert!(matches!(
            MessageSearchStrategy::from_tokens(&["std::sync::Arc".into(), "STD::SYNC::ARC".into()]),
            MessageSearchStrategy::Fts {
                single_token: true,
                ..
            }
        ));

        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute("INSERT INTO listed_projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
                   ('s-unicode', '/repo', 'Unicode 搜索回退', 'draft', 1, 'main', 'base1'),
                   ('s-cursor', '/repo', '快速路径回退', 'draft', 1, 'main', 'base1')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content) VALUES
                   ('s-unicode', 'user', '包含 İa 短词与旧消息 λογοσ'),
                   ('s-unicode', 'assistant', '最新消息包含 ΛΟΓΟΣ'),
                   ('s-cursor', 'user', 'older candidate alpha_match'),
                   ('s-cursor', 'assistant', 'newest candidate alpha_match')",
                [],
            )?;

            for token in ["İa", "ΛΟΓΟΣ", "λογοσ", "λογος"] {
                let res = query(
                    db,
                    &json!({
                        "roots": [{"root": "/repo", "branch": "main"}],
                        "tokens": [token],
                        "limit": 10
                    }),
                    None,
                )?;
                let hits = res.as_array().unwrap();
                assert_eq!(hits.len(), 1, "expected 1 hit for {token:?}");
                assert_eq!(hits[0]["id"], "s-unicode");
            }

            // Exercise newest_full fast path directly when visit returns Continue(()) on the newest hit.
            let strategy = MessageSearchStrategy::from_tokens(&["alpha_match".into()]);
            let MessageSearchStrategy::Fts {
                ref and_expr,
                ref or_expr,
                single_token,
            } = strategy
            else {
                panic!("expected Fts strategy for alpha_match");
            };
            let root_fts = RootFtsIndex::build(db, "/repo", and_expr, or_expr, single_token)?;
            assert!(root_fts.newest_full.contains_key("s-cursor"));

            let mut cursor = SqliteMessageCursor {
                db,
                root: "/repo",
                requirement: "s-cursor",
                is_newest_session: true,
                strategy: &strategy,
                root_fts: Some(&root_fts),
            };
            let mut visited = Vec::new();
            cursor.for_each_message(&mut |body| {
                visited.push(body.to_owned());
                if body.contains("older") {
                    Ok(ControlFlow::Break(()))
                } else {
                    Ok(ControlFlow::Continue(()))
                }
            })?;
            assert_eq!(
                visited,
                vec![
                    "newest candidate alpha_match".to_owned(),
                    "older candidate alpha_match".to_owned(),
                ]
            );
            Ok(())
        })
    }

    #[test]
    fn session_search_unifies_board_timeline_outputs_and_active_memories_with_match_source()
    -> Result<()> {
        use crate::repo::{
            board::{self, BoardAuthorKind, BoardCircuitLimits, BoardPostInput, BoardPostKind},
            memory::{self, CreateRepoMemoryInput, RepoMemoryKind, RepoMemoryStatus},
        };

        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo'), ('/other')", [])?;
            db.execute("INSERT INTO listed_projects(root) VALUES('/repo'), ('/other')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
                   ('s-board', '/repo', '重构协作契约', 'draft', 1, 'main', 'base1'),
                   ('s-tl', '/repo', '验证流水线修复', 'failed', 1, 'main', 'base1'),
                   ('s-mem', '/repo', '架构规范沉淀', 'merged', 1, 'main', 'base1'),
                   ('s-newest', '/repo', '最新会话标题', 'running', 1, 'main', 'base1'),
                   ('s-other', '/other', '外部仓库会话', 'draft', 1, 'main', 'base1')",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content) VALUES
                   ('s-board', 'user', '跨桶前半词 cross_msg_half'),
                   ('s-tl', 'user', '普通触发日志'),
                   ('s-newest', 'user', '最新普通消息')",
                [],
            )?;
            let _post = board::create_post(
                db,
                &BoardPostInput {
                    requirement: "s-board".into(),
                    rev: Some(1),
                    author_kind: BoardAuthorKind::Coordinator,
                    author_task_id: None,
                    author_key: "coordinator".into(),
                    author_attempt: None,
                    kind: BoardPostKind::Contract,
                    body: "公告板唯一线索 BoardNeedle::Contract7 与 cross_board_half 短词锁死".into(),
                    mentions: vec![],
                    reply_to: None,
                    supersedes: None,
                    pinned: true,
                },
                &BoardCircuitLimits::default(),
            )?;
            let _tl_id = crate::repo::log_with_output(
                db,
                "s-tl",
                None,
                Some("verify-1"),
                &json!({"kind": "verification", "status": "failed", "command": "cargo test"}),
                Some("完整验证堆栈 TimelineNeedle::Panic88 含短词熔断"),
            )?;
            let _mem_session = memory::create(
                db,
                "/repo",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Architecture,
                    title: "MemoryNeedle::SessionBound".into(),
                    body: "绑定至 s-mem 的生效仓库记忆，含短词孤岛".into(),
                    tags: vec!["schema132".into()],
                    pinned: true,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: Some("s-mem".into()),
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            let _mem_repo_wide = memory::create(
                db,
                "/repo",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Convention,
                    title: "MemoryNeedle::RepoWideOnly".into(),
                    body: "无来源会话的仓库级记忆仅归属最新会话，不刷屏".into(),
                    tags: vec!["global-rule".into()],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Active),
                    source_session_id: None,
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;
            let _mem_proposed = memory::create(
                db,
                "/repo",
                &CreateRepoMemoryInput {
                    kind: RepoMemoryKind::Pitfall,
                    title: "MemoryNeedle::InactiveProposed".into(),
                    body: "未生效待审记忆不应被联合检索命中".into(),
                    tags: vec![],
                    pinned: false,
                    status: Some(RepoMemoryStatus::Proposed),
                    source_session_id: Some("s-mem".into()),
                    source_post_id: None,
                    supersedes_id: None,
                    author_kind: None,
                    author_key: None,
                },
            )?;

            let run = |tokens: &[&str]| -> Result<Vec<Value>> {
                let res = query(
                    db,
                    &json!({
                        "roots": [{"root": "/repo", "branch": "main"}],
                        "tokens": tokens,
                        "limit": 10
                    }),
                    None,
                )?;
                Ok(res.as_array().cloned().unwrap_or_default())
            };

            // 1. Metadata match sets matchSource = "metadata" (score 0).
            let meta_hits = run(&["最新会话标题"])?;
            assert_eq!(meta_hits.len(), 1);
            assert_eq!(meta_hits[0]["id"], "s-newest");
            assert_eq!(meta_hits[0]["matchSource"], "metadata");

            // 2. Board FTS5 match sets matchSource = "board".
            let board_hits = run(&["BoardNeedle::Contract7"])?;
            assert_eq!(board_hits.len(), 1);
            assert_eq!(board_hits[0]["id"], "s-board");
            assert_eq!(board_hits[0]["matchSource"], "board");
            assert!(board_hits[0]["subtitle"].as_str().unwrap().contains("BoardNeedle::Contract7"));

            // 3. Timeline output FTS5 match sets matchSource = "timeline".
            let tl_hits = run(&["TimelineNeedle::Panic88"])?;
            assert_eq!(tl_hits.len(), 1);
            assert_eq!(tl_hits[0]["id"], "s-tl");
            assert_eq!(tl_hits[0]["matchSource"], "timeline");
            assert!(tl_hits[0]["subtitle"].as_str().unwrap().contains("TimelineNeedle::Panic88"));

            // 4. Session-bound active repo memory matches only its source session with matchSource = "memory".
            let mem_hits = run(&["MemoryNeedle::SessionBound"])?;
            assert_eq!(mem_hits.len(), 1);
            assert_eq!(mem_hits[0]["id"], "s-mem");
            assert_eq!(mem_hits[0]["matchSource"], "memory");
            assert!(mem_hits[0]["subtitle"].as_str().unwrap().contains("schema132"));

            // 5. Repo-wide active memory (source_session_id IS NULL) attributes only to newest session.
            let wide_hits = run(&["MemoryNeedle::RepoWideOnly"])?;
            assert_eq!(wide_hits.len(), 1);
            assert_eq!(wide_hits[0]["id"], "s-newest");
            assert_eq!(wide_hits[0]["matchSource"], "memory");

            // 6. Proposed / non-active memory is excluded.
            let proposed_hits = run(&["MemoryNeedle::InactiveProposed"])?;
            assert!(proposed_hits.is_empty());

            // 7. Cross-bucket multi-word AND (message + board) succeeds via FTS5 OR scan.
            let cross_hits = run(&["cross_msg_half", "cross_board_half"])?;
            assert_eq!(cross_hits.len(), 1);
            assert_eq!(cross_hits[0]["id"], "s-board");
            assert_eq!(cross_hits[0]["matchSource"], "message");

            // 8. Metadata + board multi-word AND selects the board snippet & source.
            let meta_board = run(&["协作契约", "BoardNeedle::Contract7"])?;
            assert_eq!(meta_board.len(), 1);
            assert_eq!(meta_board[0]["id"], "s-board");
            assert_eq!(meta_board[0]["matchSource"], "board");

            // 9. Short (< 3 char) linear fallback works across board, timeline_outputs, and repo_memories.
            let short_board = run(&["锁死"])?;
            assert_eq!(short_board.len(), 1);
            assert_eq!(short_board[0]["id"], "s-board");
            assert_eq!(short_board[0]["matchSource"], "board");

            let short_tl = run(&["熔断"])?;
            assert_eq!(short_tl.len(), 1);
            assert_eq!(short_tl[0]["id"], "s-tl");
            assert_eq!(short_tl[0]["matchSource"], "timeline");

            let short_mem = run(&["孤岛"])?;
            assert_eq!(short_mem.len(), 1);
            assert_eq!(short_mem[0]["id"], "s-mem");
            assert_eq!(short_mem[0]["matchSource"], "memory");

            // 10. Empty query omits matchSource completely for backward compatibility.
            let empty_hits = run(&[])?;
            assert_eq!(empty_hits.len(), 4);
            assert!(empty_hits.iter().all(|h| h.get("matchSource").is_none()));
            Ok(())
        })
    }
}
