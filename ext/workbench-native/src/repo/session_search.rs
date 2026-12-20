use crate::remote_storage::DeviceGrant;
use anyhow::Result;
use rusqlite::{CachedStatement, Connection};
use serde::Deserialize;
use serde_json::Value;
use std::ops::ControlFlow;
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

struct SqliteMessageCursor<'a, 'b> {
    messages: &'b mut CachedStatement<'a>,
    requirement: &'b str,
}

impl MessageCursor<anyhow::Error> for SqliteMessageCursor<'_, '_> {
    fn for_each_message(
        &mut self,
        visit: &mut dyn FnMut(&str) -> Result<ControlFlow<()>>,
    ) -> Result<()> {
        let mut history = self.messages.query([self.requirement])?;
        while let Some(msg) = history.next()? {
            let body = msg.get_ref(0)?.as_str()?;
            if visit(body)?.is_break() {
                break;
            }
        }
        Ok(())
    }
}

struct SqliteSearchSource<'a> {
    sessions: CachedStatement<'a>,
    messages: CachedStatement<'a>,
}

impl SessionSearchSource for SqliteSearchSource<'_> {
    type Error = anyhow::Error;

    fn for_each_session(
        &mut self,
        root: &str,
        visit: &mut SessionVisitor<'_, Self::Error>,
    ) -> Result<()> {
        let mut rows = self.sessions.query([root])?;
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
                messages: &mut self.messages,
                requirement: id,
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
    let sessions = db.prepare_cached(
        "SELECT s.id,s.goal,CASE WHEN s.state IN ('handed_off','handing_off') THEN s.state WHEN s.analyzing THEN 'planning'
           WHEN s.plan IS NOT NULL THEN 'ready' ELSE s.state END,cr.status IS 'running'
         FROM sessions s JOIN listed_projects p ON p.root=s.root
         LEFT JOIN candidate_reviews cr ON cr.requirement=s.id AND cr.rev=s.rev
           AND cr.base=s.base AND cr.candidate=s.candidate
         WHERE s.root=?1 ORDER BY s.rowid DESC",
    )?;
    let messages =
        db.prepare_cached("SELECT content FROM messages WHERE requirement=? ORDER BY id DESC")?;
    let mut source = SqliteSearchSource {
        sessions,
        messages,
    };
    let hits = search_sessions(&search, &mut source)?;
    Ok(serde_json::to_value(hits)?)
}
