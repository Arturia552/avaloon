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
    CandidateReviewState, MessageCursor, SearchQuery, SessionRecord, SessionSearchSource,
    SessionVisitor, search_sessions,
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
}

impl RootFtsIndex {
    fn build(
        db: &Connection,
        root: &str,
        and_expr: &str,
        or_expr: &str,
        single_token: bool,
    ) -> Result<Self> {
        let mut newest_full = HashMap::new();
        {
            let mut stmt = db.prepare_cached(
                "SELECT messages_fts.requirement, MAX(messages_fts.rowid)
                 FROM messages_fts
                 JOIN sessions s ON s.id = messages_fts.requirement
                 WHERE s.root = ?1 AND messages_fts MATCH ?2
                 GROUP BY messages_fts.requirement",
            )?;
            let mut rows = stmt.query(params![root, and_expr])?;
            while let Some(row) = rows.next()? {
                newest_full.insert(row.get::<_, String>(0)?, row.get::<_, i64>(1)?);
            }
        }

        let any_match = if single_token {
            newest_full.keys().cloned().collect()
        } else {
            let mut matched = HashSet::new();
            let mut stmt = db.prepare_cached(
                "SELECT DISTINCT messages_fts.requirement
                 FROM messages_fts
                 JOIN sessions s ON s.id = messages_fts.requirement
                 WHERE s.root = ?1 AND messages_fts MATCH ?2",
            )?;
            let mut rows = stmt.query(params![root, or_expr])?;
            while let Some(row) = rows.next()? {
                matched.insert(row.get::<_, String>(0)?);
            }
            matched
        };

        Ok(Self {
            newest_full,
            any_match,
        })
    }
}

struct SqliteMessageCursor<'a> {
    db: &'a Connection,
    requirement: &'a str,
    strategy: &'a MessageSearchStrategy,
    root_fts: Option<&'a RootFtsIndex>,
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
            let mut cursor = SqliteMessageCursor {
                db: self.db,
                requirement: id,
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
                requirement: "s-cursor",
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
}
