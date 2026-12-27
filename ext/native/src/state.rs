use crate::process::{
    Cancellation, NativeTurnControl, NativeTurnControlSender, TaskControl, TaskControlSender,
    TaskInstruction, TaskReceipt,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, Params, TransactionBehavior, params, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, Weak},
    time::Duration,
};
use tokio::sync::broadcast;
use uuid::Uuid;

pub const SCHEMA: i64 = 135;

/// Default process-wide worker concurrency limit.
/// Stays at least single-session `MAX_CONCURRENCY` (6) so a single session is not
/// throttled while capping total cross-session worker load.
pub(crate) const DEFAULT_MAX_GLOBAL_WORKERS: usize = 8;

const MAX_GLOBAL_WORKERS_ENV: &str = "WORKBENCH_MAX_GLOBAL_WORKERS";

const _: () = assert!(DEFAULT_MAX_GLOBAL_WORKERS >= crate::repo::MAX_CONCURRENCY);

fn parse_max_global_workers(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&limit| limit > 0)
        .unwrap_or(DEFAULT_MAX_GLOBAL_WORKERS)
}

struct WorkerPool {
    max_workers: usize,
    active_workers: usize,
    waiting_sessions: VecDeque<(String, String)>,
}

impl WorkerPool {
    fn new(max_workers: usize) -> Self {
        Self {
            max_workers,
            active_workers: 0,
            waiting_sessions: VecDeque::new(),
        }
    }

    fn enqueue_waiting(&mut self, root: &str, session_id: &str) {
        if !self
            .waiting_sessions
            .iter()
            .any(|(r, s)| r == root && s == session_id)
        {
            self.waiting_sessions
                .push_back((root.to_owned(), session_id.to_owned()));
        }
    }
}

/// RAII permit representing one occupied process-wide worker concurrency slot.
pub(crate) struct WorkerSlot {
    state: Option<Arc<State>>,
}

impl WorkerSlot {
    /// Releases the slot immediately and returns whether any sessions are waiting.
    pub(crate) fn release(mut self) -> bool {
        self.state
            .take()
            .is_some_and(|state| state.release_worker_slot())
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            let _ = state.release_worker_slot();
        }
    }
}

/// A role's CLI configuration. Absent model and effort use that CLI's defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AgentConfig {
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            provider: "codex".into(),
            model: None,
            effort: None,
        }
    }
}

/// Both effective roles as stored, with inheritance already resolved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SessionAgents {
    pub lead: AgentConfig,
    pub worker: AgentConfig,
}

/// Identifies an existing repository session in the workbench database.
#[derive(Clone, Copy, Debug)]
pub enum SessionRef<'a> {
    Repository(&'a str),
}

impl SessionRef<'_> {
    /// Reads both configurations from the same session row.
    pub fn read_agents(self, db: &Connection) -> Result<SessionAgents> {
        let Self::Repository(id) = self;
        let (lead, worker): (String, String) = db.query_row(
            "SELECT lead_config,worker_config FROM sessions WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(SessionAgents {
            lead: serde_json::from_str(&lead)?,
            worker: serde_json::from_str(&worker)?,
        })
    }

    /// A missing worker selection saves a copy of the lead's effective configuration.
    pub fn write_agents(
        self,
        db: &Connection,
        lead: &AgentConfig,
        worker: Option<&AgentConfig>,
    ) -> Result<()> {
        let Self::Repository(id) = self;
        let changed = db.execute(
            "UPDATE sessions SET lead_config=?,worker_config=? WHERE id=?",
            params![
                serde_json::to_string(lead)?,
                serde_json::to_string(worker.unwrap_or(lead))?,
                id
            ],
        )?;
        ensure!(changed == 1, "会话不存在");
        Ok(())
    }

    /// Reads the explicit reviewer configuration, or `None` when inheriting the lead configuration.
    pub fn read_reviewer_config(self, db: &Connection) -> Result<Option<AgentConfig>> {
        let Self::Repository(id) = self;
        let raw: Option<String> = db.query_row(
            "SELECT reviewer_config FROM sessions WHERE id=?",
            [id],
            |r| r.get(0),
        )?;
        raw.as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(Into::into)
    }

    /// Returns the effective reviewer configuration, falling back to `lead_config` when unset.
    pub fn effective_reviewer(self, db: &Connection) -> Result<AgentConfig> {
        let Self::Repository(id) = self;
        let (lead, reviewer): (String, Option<String>) = db.query_row(
            "SELECT lead_config,reviewer_config FROM sessions WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        match reviewer {
            Some(raw) => Ok(serde_json::from_str(&raw)?),
            None => Ok(serde_json::from_str(&lead)?),
        }
    }

    /// Writes the explicit reviewer configuration, or clears it (`None`) to inherit the lead configuration.
    pub fn write_reviewer_config(
        self,
        db: &Connection,
        reviewer: Option<&AgentConfig>,
    ) -> Result<()> {
        let Self::Repository(id) = self;
        let raw = reviewer.map(serde_json::to_string).transpose()?;
        let changed = db.execute(
            "UPDATE sessions SET reviewer_config=? WHERE id=?",
            params![raw, id],
        )?;
        ensure!(changed == 1, "会话不存在");
        Ok(())
    }
}

pub fn id() -> String {
    Uuid::new_v4().to_string()
}
pub fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond().max(0)
}
pub fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().with_context(|| format!("缺少字段 {k}"))
}
pub fn json_hash(value: &impl Serialize) -> Result<String> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(serde_json::to_vec(value)?);
    Ok(hex::encode(&digest[..16]))
}

pub fn rows(db: &Connection, sql: &str, args: impl Params) -> Result<Vec<Value>> {
    let mut stmt = db.prepare_cached(sql)?;
    let names: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
    let mut query = stmt.query(args)?;
    let mut result = Vec::new();
    while let Some(row) = query.next()? {
        let mut item = Map::new();
        for (i, name) in names.iter().enumerate() {
            let value = match row.get_ref(i)? {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(n) => json!(n),
                ValueRef::Real(n) => json!(n),
                ValueRef::Text(s) if name.ends_with(":json") => serde_json::from_slice(s)?,
                ValueRef::Text(s) => json!(std::str::from_utf8(s)?),
                ValueRef::Blob(_) => anyhow::bail!("二进制数据不能用于快照"),
            };
            item.insert(name.trim_end_matches(":json").into(), value);
        }
        result.push(Value::Object(item));
    }
    Ok(result)
}
pub fn one(db: &Connection, sql: &str, args: impl Params) -> Result<Value> {
    rows(db, sql, args)?
        .into_iter()
        .next()
        .context("记录不存在或已删除")
}

/// Pending post-interrupt action for an active native direct analysis job.
#[derive(Clone, Debug)]
pub(crate) enum NativeInterruptTarget {
    /// Interrupt the current turn and immediately execute this newly submitted direct user input.
    Direct(crate::repo::native_queue::EnqueueInput),
    /// Interrupt the current turn and immediately promote and execute this queued item ID.
    Queued(i64),
    /// Gracefully stop the current turn, keep the hot thread valid, and do not auto-consume the queue.
    PureStop,
}

/// Result of attempting to signal an interrupt to an active native direct analysis job.
#[derive(Debug)]
pub(crate) enum NativeInterruptOutcome {
    /// Interrupt signal was accepted by the active native analysis loop.
    /// Any previously staged unstarted direct input that was overwritten is returned here
    /// so the caller can push it back to the head of `native_queued_messages`.
    Accepted {
        displaced_direct: Option<crate::repo::native_queue::EnqueueInput>,
    },
    /// No active native analysis handle is currently accepting interrupts.
    NotActive(NativeInterruptTarget),
}

#[derive(Debug)]
struct NativeAnalysisState {
    token: String,
    sender: NativeTurnControlSender,
    pending_target: Option<NativeInterruptTarget>,
    interrupting: bool,
    closed: bool,
}

#[derive(Clone, Debug)]
struct NativeAnalysisHandle {
    state: Arc<Mutex<NativeAnalysisState>>,
}

#[derive(Clone, Copy)]
pub(crate) enum VerificationScope {
    Module,
    Full,
}

struct CandidateRun {
    queue: Option<String>,
    root: String,
    token: String,
    verification: Option<(VerificationScope, Cancellation)>,
    stopping: bool,
    finishing: bool,
}

struct Job {
    candidate: Option<CandidateRun>,
    task: Option<(String, TaskControlSender)>,
    native_analysis: Option<NativeAnalysisHandle>,
    owner: String,
    key: String,
    cancel: Cancellation,
}

impl Job {
    fn new(owner: &str, key: &str) -> Self {
        Self {
            candidate: None,
            task: None,
            native_analysis: None,
            owner: owner.to_owned(),
            key: key.to_owned(),
            cancel: Cancellation::default(),
        }
    }

    fn task_id(&self) -> Option<&str> {
        self.task.as_ref().map(|(id, _)| id.as_str())
    }
}

pub struct RegisteredJob {
    state: Arc<State>,
    cancel: Cancellation,
}
impl RegisteredJob {
    pub(crate) fn cancellation(&self) -> Cancellation {
        self.cancel.clone()
    }

    pub(crate) fn start_async<F>(
        self,
        runtime: &tokio::runtime::Handle,
        work: impl FnOnce(Arc<State>, Cancellation) -> F + Send + 'static,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        runtime.spawn(async move {
            let cancel = self.cancellation();
            work(self.state.clone(), cancel).await;
            drop(self);
        });
    }

    pub fn start(self, work: impl FnOnce(Arc<State>, Cancellation) + Send + 'static) {
        std::thread::spawn(move || {
            let cancel = self.cancellation();
            work(self.state.clone(), cancel);
            drop(self);
        });
    }
}
impl Drop for RegisteredJob {
    fn drop(&mut self) {
        let mut jobs = self.state.jobs.lock().expect("job lock poisoned");
        for job in jobs
            .iter()
            .filter(|job| job.cancel.same_channel(&self.cancel))
        {
            if let Some(handle) = &job.native_analysis {
                let mut state = handle
                    .state
                    .lock()
                    .expect("native analysis handle lock poisoned");
                state.closed = true;
                state.interrupting = false;
            }
        }
        jobs.retain(|job| !job.cancel.same_channel(&self.cancel));
        self.state.finished.notify_all();
        drop(jobs);
        self.state.notify("activity");
    }
}

type GateRegistry<T> = Mutex<HashMap<(&'static str, String), Weak<T>>>;

fn shared_gate<T: Default>(registry: &GateRegistry<T>, scope: &'static str, key: &str) -> Arc<T> {
    let mut gates = registry.lock().expect("gate registry poisoned");
    let key = (scope, key.to_owned());
    if let Some(lock) = gates.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    gates.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::default();
    gates.insert(key, Arc::downgrade(&lock));
    lock
}

struct PredictSlot {
    root: String,
    request_id: Option<String>,
    cancel: Cancellation,
}

/// RAII handle for an active per-session composer prediction cancellation slot.
pub(crate) struct PredictSlotGuard {
    state: Arc<State>,
    session: String,
    cancel: Cancellation,
}

impl PredictSlotGuard {
    pub(crate) fn cancellation(&self) -> Cancellation {
        self.cancel.clone()
    }
}

impl Drop for PredictSlotGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        let mut slots = self
            .state
            .predict_slots
            .lock()
            .expect("predict slot lock poisoned");
        if slots
            .get(&self.session)
            .is_some_and(|slot| slot.cancel.same_channel(&self.cancel))
        {
            slots.remove(&self.session);
        }
    }
}

struct PetSlot {
    cancel: Cancellation,
}

/// RAII handle for an active pet AI inference lane outside `jobs`.
pub(crate) struct PetSlotGuard {
    state: Arc<State>,
    lane: String,
    cancel: Cancellation,
}

impl PetSlotGuard {
    pub(crate) fn cancellation(&self) -> Cancellation {
        self.cancel.clone()
    }
}

impl Drop for PetSlotGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        let mut slots = self.state.pet_slots.lock().expect("pet slot lock poisoned");
        if slots
            .get(&self.lane)
            .is_some_and(|slot| slot.cancel.same_channel(&self.cancel))
        {
            slots.remove(&self.lane);
        }
    }
}

pub struct State {
    pub(crate) apk: Mutex<crate::apk::Builds>,
    pub(crate) auth: crate::auth::Auth,
    pub(crate) repos: Mutex<std::collections::HashMap<String, Value>>,
    pub(crate) app_servers: Arc<crate::app_server::Manager>,
    pub(crate) acp_servers: Arc<crate::process::antigravity::Manager>,
    pub(crate) board_mcp: Arc<crate::board_mcp::BoardMcpServer>,
    pub(crate) watchdog: crate::repo::watchdog::Watchdog,
    pub(crate) agent: crate::process::Agent,
    pub(crate) antigravity_quota: Arc<crate::quota::AntigravityCache>,
    pub(crate) dir: PathBuf,
    nsh_data_dir: Mutex<Option<PathBuf>>,
    media_cache_dir: Mutex<Option<PathBuf>>,
    pub(crate) db: Mutex<Connection>,
    readers: Mutex<Vec<Connection>>,
    pub(crate) snapshot_views: crate::repo::viewmodel::SnapshotCache,
    pub(crate) events: broadcast::Sender<String>,
    pub(crate) terminal_events: broadcast::Sender<crate::terminal::TerminalEvent>,
    pub(crate) terminals: crate::terminal::TerminalManager,
    pub(crate) auth_cache: crate::remote_storage::RemoteAuthCache,
    jobs: Mutex<Vec<Job>>,
    predict_slots: Mutex<HashMap<String, PredictSlot>>,
    pet_slots: Mutex<HashMap<String, PetSlot>>,
    worker_pool: Mutex<WorkerPool>,
    finished: Condvar,
    gates: GateRegistry<Mutex<()>>,
    worktrees: GateRegistry<tokio::sync::Mutex<()>>,
    peer_transport: Mutex<Arc<dyn crate::handoff::PeerTransport>>,
    board_event_hook: Mutex<Arc<dyn crate::repo::board::BoardEventHook>>,
    board_limits: Mutex<crate::repo::board::BoardCircuitLimits>,
}

const PET_TABLES_133: &[&str] = &[
    "pet_config",
    "pet_profile",
    "pet_repo_impressions",
    "pet_gifts",
    "pet_diary",
];

const CANVAS_TABLES_133: &[&str] = &[
    "session_canvases",
    "session_canvas_versions",
    "session_canvas_render_cache",
    "session_canvases_fts",
];

const PET_SCHEMA_133_SQL: &str = r#"CREATE TABLE IF NOT EXISTS pet_config(
    id INTEGER PRIMARY KEY CHECK(id=1),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)),
    focus_mode TEXT NOT NULL DEFAULT 'active' CHECK(focus_mode IN ('active','edge','hidden')),
    sound_enabled INTEGER NOT NULL DEFAULT 0 CHECK(sound_enabled IN (0,1)),
    auto_escape_on_tray INTEGER NOT NULL DEFAULT 1 CHECK(auto_escape_on_tray IN (0,1)),
    model_config TEXT,
    cooldown_sec INTEGER NOT NULL DEFAULT 120 CHECK(cooldown_sec>=10),
    hourly_limit INTEGER NOT NULL DEFAULT 12 CHECK(hourly_limit>=0),
    daily_limit INTEGER NOT NULL DEFAULT 60 CHECK(daily_limit>=0),
    updated_at INTEGER NOT NULL DEFAULT 0
 ) STRICT;
 INSERT OR IGNORE INTO pet_config(id) VALUES(1);

 CREATE TABLE IF NOT EXISTS pet_profile(
    id INTEGER PRIMARY KEY CHECK(id=1),
    name TEXT NOT NULL DEFAULT '墨灵' CHECK(length(name)>0),
    mood TEXT NOT NULL DEFAULT 'curious' CHECK(length(mood)>0),
    bond INTEGER NOT NULL DEFAULT 0 CHECK(bond>=0),
    stage INTEGER NOT NULL DEFAULT 1 CHECK(stage>=1),
    traits TEXT NOT NULL DEFAULT '{"curiosity":0.55,"playfulness":0.50,"diligence":0.50,"affection":0.50}' CHECK(json_valid(traits)),
    quirks TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(quirks) AND json_type(quirks)='array'),
    accessories TEXT NOT NULL DEFAULT '["aurora-collar"]' CHECK(json_valid(accessories) AND json_type(accessories)='array'),
    active_accessory TEXT DEFAULT 'aurora-collar',
    last_ai_at INTEGER NOT NULL DEFAULT 0,
    hour_window_start INTEGER NOT NULL DEFAULT 0,
    hour_ai_count INTEGER NOT NULL DEFAULT 0 CHECK(hour_ai_count>=0),
    day_window_start INTEGER NOT NULL DEFAULT 0,
    day_ai_count INTEGER NOT NULL DEFAULT 0 CHECK(day_ai_count>=0),
    updated_at INTEGER NOT NULL DEFAULT 0
 ) STRICT;
 INSERT OR IGNORE INTO pet_profile(id) VALUES(1);

 CREATE TABLE IF NOT EXISTS pet_repo_impressions(
    root TEXT PRIMARY KEY REFERENCES projects(root) ON DELETE CASCADE,
    summary TEXT NOT NULL DEFAULT '',
    familiarity INTEGER NOT NULL DEFAULT 0 CHECK(familiarity>=0),
    language_hint TEXT NOT NULL DEFAULT '',
    forage_cursor INTEGER NOT NULL DEFAULT 0 CHECK(forage_cursor>=0),
    last_seen_at INTEGER NOT NULL DEFAULT 0,
    last_foraged_at INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL DEFAULT 0
 ) STRICT;

 CREATE TABLE IF NOT EXISTS pet_gifts(
    id TEXT PRIMARY KEY,
    root TEXT NOT NULL REFERENCES projects(root) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('todo','commit','hotspot','contract','memory','insight')),
    title TEXT NOT NULL CHECK(length(title)>0),
    note TEXT NOT NULL CHECK(length(note)>0),
    file_path TEXT,
    line INTEGER CHECK(line IS NULL OR line>=1),
    quote_text TEXT,
    fingerprint TEXT NOT NULL DEFAULT '',
    acked INTEGER NOT NULL DEFAULT 0 CHECK(acked IN (0,1)),
    created_at INTEGER NOT NULL
 ) STRICT;
 CREATE INDEX IF NOT EXISTS pet_gifts_root_created ON pet_gifts(root,created_at DESC,id DESC);
 CREATE INDEX IF NOT EXISTS pet_gifts_root_fp ON pet_gifts(root,fingerprint) WHERE length(fingerprint)>0;

 CREATE TABLE IF NOT EXISTS pet_diary(
    id TEXT PRIMARY KEY,
    root TEXT REFERENCES projects(root) ON DELETE SET NULL,
    mood TEXT NOT NULL DEFAULT 'curious' CHECK(length(mood)>0),
    entry TEXT NOT NULL CHECK(length(entry)>0),
    source TEXT NOT NULL DEFAULT 'ai' CHECK(source IN ('ai','system','interaction')),
    created_at INTEGER NOT NULL
 ) STRICT;
 CREATE INDEX IF NOT EXISTS pet_diary_created ON pet_diary(created_at DESC,id DESC);"#;

const CANVAS_SCHEMA_133_SQL: &str = r#"CREATE TABLE IF NOT EXISTS session_canvases(
    id TEXT PRIMARY KEY,
    root TEXT NOT NULL REFERENCES projects(root) ON DELETE CASCADE,
    requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    slug TEXT NOT NULL CHECK(length(slug)>0),
    title TEXT NOT NULL CHECK(length(title)>0),
    kind TEXT NOT NULL CHECK(kind IN ('markdown','code','svg','chart','mermaid','html','react','vue')),
    language TEXT,
    current_version INTEGER NOT NULL DEFAULT 1 CHECK(current_version>=1),
    pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
    created_by_kind TEXT NOT NULL CHECK(created_by_kind IN ('coordinator','native','worker','user')),
    created_by_key TEXT NOT NULL CHECK(length(created_by_key)>0),
    source_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(requirement,slug)
 ) STRICT;
 CREATE INDEX IF NOT EXISTS session_canvases_session ON session_canvases(requirement,archived,pinned DESC,updated_at DESC);
 CREATE INDEX IF NOT EXISTS session_canvases_root ON session_canvases(root,requirement,updated_at DESC);

 CREATE TABLE IF NOT EXISTS session_canvas_versions(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    canvas_id TEXT NOT NULL REFERENCES session_canvases(id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK(version>=1),
    content TEXT NOT NULL,
    content_encoding TEXT NOT NULL DEFAULT 'plain' CHECK(content_encoding IN ('plain','deflate_base64')),
    content_sha256 TEXT NOT NULL CHECK(length(content_sha256)>0),
    change_note TEXT,
    author_kind TEXT NOT NULL CHECK(author_kind IN ('coordinator','native','worker','user')),
    author_key TEXT NOT NULL CHECK(length(author_key)>0),
    author_attempt TEXT,
    created_at INTEGER NOT NULL,
    UNIQUE(canvas_id,version)
 ) STRICT;
 CREATE INDEX IF NOT EXISTS session_canvas_versions_canvas ON session_canvas_versions(canvas_id,version DESC);

 CREATE TABLE IF NOT EXISTS session_canvas_render_cache(
    cache_key TEXT PRIMARY KEY,
    canvas_id TEXT NOT NULL REFERENCES session_canvases(id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK(version>=1),
    theme TEXT NOT NULL CHECK(theme IN ('light','dark')),
    svg TEXT NOT NULL CHECK(length(svg)>0),
    updated_at INTEGER NOT NULL
 ) STRICT;
 CREATE INDEX IF NOT EXISTS session_canvas_render_cache_canvas ON session_canvas_render_cache(canvas_id,version,theme);

 CREATE VIRTUAL TABLE IF NOT EXISTS session_canvases_fts USING fts5(
    canvas_id UNINDEXED,
    requirement UNINDEXED,
    title,
    slug,
    body,
    tokenize='trigram'
 );
 DROP TRIGGER IF EXISTS session_canvases_fts_ai;
 CREATE TRIGGER session_canvases_fts_ai AFTER INSERT ON session_canvases BEGIN
    INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
    VALUES(NEW.id,NEW.requirement,NEW.title,NEW.slug,'');
 END;
 DROP TRIGGER IF EXISTS session_canvases_fts_ad;
 CREATE TRIGGER session_canvases_fts_ad AFTER DELETE ON session_canvases BEGIN
    DELETE FROM session_canvases_fts WHERE canvas_id=OLD.id;
 END;
 DROP TRIGGER IF EXISTS session_canvases_fts_au;
 CREATE TRIGGER session_canvases_fts_au AFTER UPDATE OF requirement,title,slug,current_version ON session_canvases BEGIN
    DELETE FROM session_canvases_fts WHERE canvas_id=OLD.id;
    INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
    VALUES(
        NEW.id,NEW.requirement,NEW.title,NEW.slug,
        coalesce((SELECT content FROM session_canvas_versions WHERE canvas_id=NEW.id AND version=NEW.current_version AND content_encoding='plain'), '')
    );
 END;
 DROP TRIGGER IF EXISTS session_canvases_fts_vi;
 CREATE TRIGGER session_canvases_fts_vi AFTER INSERT ON session_canvas_versions BEGIN
    DELETE FROM session_canvases_fts
    WHERE canvas_id=NEW.canvas_id
      AND EXISTS(SELECT 1 FROM session_canvases WHERE id=NEW.canvas_id AND current_version=NEW.version);
    INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
    SELECT c.id,c.requirement,c.title,c.slug,
        CASE WHEN NEW.content_encoding='plain' THEN NEW.content ELSE '' END
    FROM session_canvases c
    WHERE c.id=NEW.canvas_id AND c.current_version=NEW.version;
 END;

 DROP TRIGGER IF EXISTS sessions_fts_bd;
 CREATE TRIGGER sessions_fts_bd BEFORE DELETE ON sessions BEGIN
    DELETE FROM messages_fts WHERE requirement=OLD.id;
    DELETE FROM board_posts_fts WHERE requirement=OLD.id;
    DELETE FROM timeline_fts WHERE requirement=OLD.id;
    DELETE FROM timeline_outputs_fts WHERE requirement=OLD.id;
    DELETE FROM session_canvases_fts WHERE requirement=OLD.id;
 END;
 DROP TRIGGER IF EXISTS projects_fts_bd;
 CREATE TRIGGER projects_fts_bd BEFORE DELETE ON projects BEGIN
    DELETE FROM repo_memories_fts WHERE root=OLD.root;
    DELETE FROM messages_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
    DELETE FROM board_posts_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
    DELETE FROM timeline_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
    DELETE FROM timeline_outputs_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
    DELETE FROM session_canvases_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
 END;

 DELETE FROM session_canvases_fts;
 INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
 SELECT c.id,c.requirement,c.title,c.slug,
    coalesce((SELECT v.content FROM session_canvas_versions v WHERE v.canvas_id=c.id AND v.version=c.current_version AND v.content_encoding='plain'), '')
 FROM session_canvases c;"#;

const CANVAS_MIGRATE_135_SQL: &str = r#"DROP TRIGGER IF EXISTS session_canvases_fts_vi;
CREATE TABLE session_canvases_new(
    id TEXT PRIMARY KEY,
    root TEXT NOT NULL REFERENCES projects(root) ON DELETE CASCADE,
    requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    slug TEXT NOT NULL CHECK(length(slug)>0),
    title TEXT NOT NULL CHECK(length(title)>0),
    kind TEXT NOT NULL CHECK(kind IN ('markdown','code','svg','chart','mermaid','html','react','vue')),
    language TEXT,
    current_version INTEGER NOT NULL DEFAULT 1 CHECK(current_version>=1),
    pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
    created_by_kind TEXT NOT NULL CHECK(created_by_kind IN ('coordinator','native','worker','user')),
    created_by_key TEXT NOT NULL CHECK(length(created_by_key)>0),
    source_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(requirement,slug)
) STRICT;
INSERT INTO session_canvases_new(
    id,root,requirement,slug,title,kind,language,current_version,pinned,archived,
    created_by_kind,created_by_key,source_message_id,created_at,updated_at
)
SELECT
    id,root,requirement,slug,title,kind,language,current_version,pinned,archived,
    created_by_kind,created_by_key,source_message_id,created_at,updated_at
FROM session_canvases;
DROP TABLE session_canvases;
ALTER TABLE session_canvases_new RENAME TO session_canvases;
CREATE INDEX session_canvases_session ON session_canvases(requirement,archived,pinned DESC,updated_at DESC);
CREATE INDEX session_canvases_root ON session_canvases(root,requirement,updated_at DESC);
CREATE TRIGGER session_canvases_fts_ai AFTER INSERT ON session_canvases BEGIN
    INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
    VALUES(NEW.id,NEW.requirement,NEW.title,NEW.slug,'');
END;
CREATE TRIGGER session_canvases_fts_ad AFTER DELETE ON session_canvases BEGIN
    DELETE FROM session_canvases_fts WHERE canvas_id=OLD.id;
END;
CREATE TRIGGER session_canvases_fts_au AFTER UPDATE OF requirement,title,slug,current_version ON session_canvases BEGIN
    DELETE FROM session_canvases_fts WHERE canvas_id=OLD.id;
    INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
    VALUES(
        NEW.id,NEW.requirement,NEW.title,NEW.slug,
        coalesce((SELECT content FROM session_canvas_versions WHERE canvas_id=NEW.id AND version=NEW.current_version AND content_encoding='plain'), '')
    );
END;
CREATE TRIGGER session_canvases_fts_vi AFTER INSERT ON session_canvas_versions BEGIN
    DELETE FROM session_canvases_fts
    WHERE canvas_id=NEW.canvas_id
      AND EXISTS(SELECT 1 FROM session_canvases WHERE id=NEW.canvas_id AND current_version=NEW.version);
    INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
    SELECT c.id,c.requirement,c.title,c.slug,
        CASE WHEN NEW.content_encoding='plain' THEN NEW.content ELSE '' END
    FROM session_canvases c
    WHERE c.id=NEW.canvas_id AND c.current_version=NEW.version;
END;"#;

fn missing_any_table(db: &Connection, tables: &[&str]) -> Result<bool> {
    let mut stmt = db.prepare("SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1")?;
    for &table in tables {
        if !stmt.exists([table])? {
            return Ok(true);
        }
    }
    Ok(false)
}

impl State {
    /// Accepts grouped account quota from ACP /usage.
    pub fn update_antigravity_usage(&self, data: &Value) -> Result<()> {
        self.antigravity_quota.update(data)
    }

    pub fn open(dir: &Path) -> Result<Arc<Self>> {
        fs::create_dir_all(dir)?;
        let path = dir.join("workbench.sqlite");
        let mut db = Connection::open(&path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        let pre_version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let disable_fk_for_migration = pre_version != 0 && pre_version != SCHEMA;
        db.pragma_update(None, "foreign_keys", !disable_fk_for_migration)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version != SCHEMA {
            if version == 0 && !tx.prepare("SELECT 1 FROM sqlite_schema")?.exists([])? {
                tx.execute_batch(include_str!("schema.sql"))?;
                tx.execute_batch(include_str!("remote_schema.sql"))?;
                tx.execute_batch(include_str!("candidate_review.sql"))?;
                tx.execute_batch(include_str!("coordinator_schema.sql"))?;
            } else {
                ensure!(
                    matches!(version, 120..=134)
                        && tx.column_exists(None, "sessions", "analysis_started_at")?
                        && tx.column_exists(None, "messages", "analysis_duration_ms")?,
                    "数据库版本不兼容，当前版本 {version}，需要版本 {SCHEMA}，请使用匹配的应用或空数据目录"
                );
                if !tx.column_exists(None, "messages", "analysis_steps")? {
                    tx.execute_batch("ALTER TABLE messages ADD COLUMN analysis_steps TEXT")?;
                }
                if !tx.column_exists(None, "messages", "correction")? {
                    tx.execute_batch("ALTER TABLE messages ADD COLUMN correction TEXT")?;
                }
                if !tx.column_exists(None, "remote_config", "tunnel_domain")? {
                    tx.execute_batch(
                        "ALTER TABLE remote_config ADD COLUMN tunnel_domain TEXT NOT NULL DEFAULT ''",
                    )?;
                }
                if !tx.column_exists(None, "remote_config", "tunnel_token")? {
                    tx.execute_batch(
                        "ALTER TABLE remote_config ADD COLUMN tunnel_token TEXT NOT NULL DEFAULT ''",
                    )?;
                }
                if !tx.column_exists(None, "remote_config", "tunnel_port")? {
                    tx.execute_batch(
                        "ALTER TABLE remote_config ADD COLUMN tunnel_port INTEGER NOT NULL DEFAULT 8787",
                    )?;
                }
                if !tx.column_exists(None, "remote_config", "cloudflared_path")? {
                    tx.execute_batch(
                        "ALTER TABLE remote_config ADD COLUMN cloudflared_path TEXT NOT NULL DEFAULT ''",
                    )?;
                }
                if version < 121 {
                    tx.execute_batch(include_str!("coordinator_schema.sql"))?;
                }

                if version < 126 {
                    tx.execute_batch(
                        "DROP TABLE IF EXISTS peer_reviews;
                         UPDATE sessions SET state='artifact_ready' WHERE state='awaiting_review_findings';",
                    )?;
                    if tx.column_exists(None, "sessions", "execution_state")? {
                        tx.execute(
                            "UPDATE sessions SET execution_state='artifact_ready' WHERE execution_state='awaiting_review_findings'",
                            [],
                        )?;
                    }
                    for col in ["compute_policy", "verify_policy", "require_peer_approval"] {
                        if tx.column_exists(None, "sessions", col)? {
                            tx.execute_batch(&format!("ALTER TABLE sessions DROP COLUMN {col};"))?;
                        }
                    }
                    if tx.column_exists(None, "tasks", "executed_on_pc")? {
                        tx.execute_batch("ALTER TABLE tasks DROP COLUMN executed_on_pc;")?;
                    }
                    if tx.column_exists(None, "remote_config", "relay_secret")? {
                        tx.execute_batch("ALTER TABLE remote_config DROP COLUMN relay_secret;")?;
                    }

                    tx.execute_batch(
                        "DELETE FROM uploads WHERE device IN (
                           SELECT id FROM remote_devices WHERE kind NOT IN ('mobile','owner_pc')
                         );
                         DELETE FROM remote_devices WHERE kind NOT IN ('mobile','owner_pc');
                         CREATE TABLE remote_devices_new(
                           id TEXT PRIMARY KEY, name TEXT NOT NULL, public_key TEXT NOT NULL UNIQUE,
                           created_at INTEGER NOT NULL, last_seen_at INTEGER NOT NULL,
                           kind TEXT NOT NULL DEFAULT 'mobile' CHECK(kind IN ('mobile','owner_pc'))
                         ) STRICT;
                         INSERT INTO remote_devices_new(id, name, public_key, created_at, last_seen_at, kind)
                           SELECT id, name, public_key, created_at, last_seen_at, kind FROM remote_devices;
                         DROP TABLE remote_devices;
                         ALTER TABLE remote_devices_new RENAME TO remote_devices;

                         DELETE FROM peer_repo_overrides WHERE peer_pc_id IN (
                           SELECT pc_id FROM remote_peers WHERE role != 'owner'
                         );
                         DELETE FROM remote_peer_cache WHERE peer_pc_id IN (
                           SELECT pc_id FROM remote_peers WHERE role != 'owner'
                         );
                         DELETE FROM remote_peers WHERE role != 'owner';
                         CREATE TABLE remote_peers_new(
                           pc_id TEXT PRIMARY KEY,
                           name TEXT NOT NULL,
                           host_public_key TEXT NOT NULL UNIQUE,
                           relay_url TEXT NOT NULL DEFAULT '',
                           client_ticket TEXT NOT NULL DEFAULT '',
                           direct_endpoints TEXT NOT NULL DEFAULT '[]',
                           role TEXT NOT NULL DEFAULT 'owner' CHECK(role IN ('owner')),
                           created_at INTEGER NOT NULL,
                           last_seen_at INTEGER NOT NULL
                         ) STRICT;
                         INSERT INTO remote_peers_new(
                           pc_id, name, host_public_key, relay_url, client_ticket,
                           direct_endpoints, role, created_at, last_seen_at
                         ) SELECT pc_id, name, host_public_key, relay_url, client_ticket,
                                  direct_endpoints, 'owner', created_at, last_seen_at
                           FROM remote_peers;
                         DROP TABLE remote_peers;
                         ALTER TABLE remote_peers_new RENAME TO remote_peers;",
                    )?;
                }
                if !tx.column_exists(None, "sessions", "reviewer_config")? {
                    tx.execute_batch("ALTER TABLE sessions ADD COLUMN reviewer_config TEXT")?;
                }
                if !tx.column_exists(None, "sessions", "skip_module_verification")? {
                    tx.execute_batch(
                        "ALTER TABLE sessions ADD COLUMN skip_module_verification INTEGER NOT NULL DEFAULT 0",
                    )?;
                }
                if !tx.column_exists(None, "sessions", "skip_full_verification")? {
                    tx.execute_batch(
                        "ALTER TABLE sessions ADD COLUMN skip_full_verification INTEGER NOT NULL DEFAULT 0",
                    )?;
                }
                if tx.column_exists(None, "sessions", "skip_verification")? {
                    tx.execute_batch(
                        "UPDATE sessions
                         SET skip_module_verification=1, skip_full_verification=1
                         WHERE skip_verification=1;
                         ALTER TABLE sessions DROP COLUMN skip_verification;",
                    )?;
                }
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS composer_predict_config(
                        id INTEGER PRIMARY KEY CHECK(id=1),
                        enabled INTEGER NOT NULL DEFAULT 1,
                        model_config TEXT
                     ) STRICT;
                     INSERT OR IGNORE INTO composer_predict_config(id) VALUES(1);",
                )?;
                if version < 129 {
                    tx.execute_batch(
                        "CREATE TABLE IF NOT EXISTS board_posts(
                            id INTEGER PRIMARY KEY,
                            requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                            rev INTEGER NOT NULL DEFAULT 0 CHECK(rev>=0),
                            author_kind TEXT NOT NULL CHECK(author_kind IN ('coordinator','worker','user','system')),
                            author_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
                            author_key TEXT NOT NULL CHECK(length(author_key)>0),
                            author_attempt TEXT,
                            kind TEXT NOT NULL CHECK(kind IN ('contract','decision','question','answer','request','handoff','blocker','status','notice')),
                            body TEXT NOT NULL CHECK(length(body)>0),
                            mentions TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(mentions) AND json_type(mentions)='array'),
                            reply_to INTEGER REFERENCES board_posts(id) ON DELETE SET NULL,
                            supersedes INTEGER REFERENCES board_posts(id) ON DELETE SET NULL,
                            pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
                            created_at INTEGER NOT NULL
                         ) STRICT;
                         CREATE INDEX IF NOT EXISTS board_posts_session ON board_posts(requirement,id);
                         CREATE INDEX IF NOT EXISTS board_posts_kind ON board_posts(requirement,kind,id);
                         CREATE INDEX IF NOT EXISTS board_posts_author_task ON board_posts(requirement,author_task_id,id) WHERE author_task_id IS NOT NULL;
                         CREATE INDEX IF NOT EXISTS board_posts_pinned ON board_posts(requirement,id) WHERE pinned=1;
                         CREATE INDEX IF NOT EXISTS board_posts_supersedes ON board_posts(requirement,supersedes) WHERE supersedes IS NOT NULL;
                         CREATE INDEX IF NOT EXISTS board_posts_reply_to ON board_posts(requirement,reply_to) WHERE reply_to IS NOT NULL;
                         CREATE TABLE IF NOT EXISTS board_cursors(
                            requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                            task_id TEXT NOT NULL CHECK(length(task_id)>0),
                            last_read_post_id INTEGER NOT NULL DEFAULT 0 CHECK(last_read_post_id>=0),
                            sleep_after_post_id INTEGER CHECK(sleep_after_post_id IS NULL OR sleep_after_post_id>=0),
                            sleep_reason TEXT,
                            sleep_wait_for TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(sleep_wait_for) AND json_type(sleep_wait_for)='array'),
                            wake_count INTEGER NOT NULL DEFAULT 0 CHECK(wake_count>=0),
                            rework_wake_count INTEGER NOT NULL DEFAULT 0 CHECK(rework_wake_count>=0),
                            last_waker_key TEXT,
                            ping_pong_count INTEGER NOT NULL DEFAULT 0 CHECK(ping_pong_count>=0),
                            updated_at INTEGER NOT NULL DEFAULT 0,
                            PRIMARY KEY(requirement,task_id)
                         ) STRICT;
                         CREATE INDEX IF NOT EXISTS board_cursors_sleeping ON board_cursors(requirement,task_id) WHERE sleep_after_post_id IS NOT NULL;
                         UPDATE tasks SET definition=json_remove(definition,'$.handoff') WHERE json_valid(definition);
                         UPDATE sessions SET plan=NULL WHERE plan IS NOT NULL;",
                    )?;
                }
                if version < 130 {
                    if !tx.column_exists(None, "board_posts", "attachments")? {
                        tx.execute_batch(
                            "ALTER TABLE board_posts ADD COLUMN attachments TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(attachments) AND json_type(attachments)='array');",
                        )?;
                    }
                    tx.execute_batch(
                        "CREATE TABLE IF NOT EXISTS board_post_files(
                            id TEXT PRIMARY KEY,
                            post_id INTEGER NOT NULL REFERENCES board_posts(id) ON DELETE CASCADE,
                            name TEXT NOT NULL CHECK(length(name)>0),
                            mime TEXT NOT NULL CHECK(length(mime)>0),
                            bytes INTEGER NOT NULL DEFAULT 0 CHECK(bytes>=0),
                            content TEXT NOT NULL,
                            created_at INTEGER NOT NULL DEFAULT 0
                         ) STRICT;
                         CREATE INDEX IF NOT EXISTS board_post_files_post ON board_post_files(post_id);
                         CREATE TABLE IF NOT EXISTS repo_memories(
                            id TEXT PRIMARY KEY,
                            root TEXT NOT NULL REFERENCES projects(root) ON DELETE CASCADE,
                            kind TEXT NOT NULL CHECK(kind IN ('architecture','contract','decision','convention','pitfall','workflow')),
                            status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('proposed','active','superseded','archived','rejected')),
                            title TEXT NOT NULL CHECK(length(title)>0),
                            body TEXT NOT NULL CHECK(length(body)>0),
                            tags TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(tags) AND json_type(tags)='array'),
                            pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
                            source_session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
                            source_post_id INTEGER REFERENCES board_posts(id) ON DELETE SET NULL,
                            supersedes_id TEXT REFERENCES repo_memories(id) ON DELETE SET NULL,
                            author_kind TEXT NOT NULL DEFAULT 'user' CHECK(author_kind IN ('coordinator','worker','user','system')),
                            author_key TEXT NOT NULL DEFAULT 'user' CHECK(length(author_key)>0),
                            created_at INTEGER NOT NULL,
                            updated_at INTEGER NOT NULL
                         ) STRICT;
                         CREATE INDEX IF NOT EXISTS repo_memories_root_status ON repo_memories(root,status,pinned DESC,updated_at DESC);
                         CREATE INDEX IF NOT EXISTS repo_memories_root_kind ON repo_memories(root,kind,updated_at DESC);
                         CREATE INDEX IF NOT EXISTS repo_memories_supersedes ON repo_memories(root,supersedes_id) WHERE supersedes_id IS NOT NULL;
                         CREATE INDEX IF NOT EXISTS repo_memories_source_post ON repo_memories(source_post_id) WHERE source_post_id IS NOT NULL;",
                    )?;
                }
                if version < 131 {
                    tx.execute_batch(
                        r#"CREATE TABLE IF NOT EXISTS session_capsules(
                            requirement TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
                            version INTEGER NOT NULL DEFAULT 1,
                            watermark_message_id INTEGER NOT NULL DEFAULT 0,
                            watermark_post_id INTEGER NOT NULL DEFAULT 0,
                            watermark_timeline_id INTEGER NOT NULL DEFAULT 0,
                            source TEXT NOT NULL CHECK(source IN ('deterministic','prefixed_handoff','reflector')),
                            capsule TEXT NOT NULL CHECK(json_valid(capsule)),
                            updated_at INTEGER NOT NULL
                         ) STRICT;
                         CREATE TABLE IF NOT EXISTS session_observations(
                            id INTEGER PRIMARY KEY,
                            requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                            kind TEXT NOT NULL CHECK(kind IN ('decision','constraint','fact','pitfall','progress','open_item')),
                            priority TEXT NOT NULL DEFAULT 'normal' CHECK(priority IN ('high','normal','low')),
                            source_type TEXT NOT NULL CHECK(source_type IN ('message','board_post','task','verification','capsule','manual')),
                            source_ref TEXT,
                            content TEXT NOT NULL CHECK(length(content)>0),
                            superseded_by_capsule_version INTEGER,
                            created_at INTEGER NOT NULL
                         ) STRICT;
                         CREATE INDEX IF NOT EXISTS session_observations_active ON session_observations(requirement,id) WHERE superseded_by_capsule_version IS NULL;
                         CREATE INDEX IF NOT EXISTS session_observations_source ON session_observations(requirement,source_type,source_ref) WHERE source_ref IS NOT NULL;

                         CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                            message_id UNINDEXED,
                            requirement UNINDEXED,
                            content,
                            tokenize='trigram'
                         );
                         CREATE TRIGGER IF NOT EXISTS messages_fts_ai AFTER INSERT ON messages WHEN length(NEW.content) > 0 BEGIN
                            INSERT INTO messages_fts(rowid,message_id,requirement,content)
                            VALUES(NEW.id,NEW.id,NEW.requirement,NEW.content);
                         END;
                         CREATE TRIGGER IF NOT EXISTS messages_fts_ad AFTER DELETE ON messages BEGIN
                            DELETE FROM messages_fts WHERE rowid=OLD.id;
                         END;
                         CREATE TRIGGER IF NOT EXISTS messages_fts_au AFTER UPDATE OF requirement,content ON messages BEGIN
                            DELETE FROM messages_fts WHERE rowid=OLD.id;
                            INSERT INTO messages_fts(rowid,message_id,requirement,content)
                            SELECT NEW.id,NEW.id,NEW.requirement,NEW.content WHERE length(NEW.content) > 0;
                         END;

                         CREATE VIRTUAL TABLE IF NOT EXISTS board_posts_fts USING fts5(
                            post_id UNINDEXED,
                            requirement UNINDEXED,
                            body,
                            tokenize='trigram'
                         );
                         CREATE TRIGGER IF NOT EXISTS board_posts_fts_ai AFTER INSERT ON board_posts BEGIN
                            INSERT INTO board_posts_fts(rowid,post_id,requirement,body)
                            VALUES(NEW.id,NEW.id,NEW.requirement,NEW.body);
                         END;
                         CREATE TRIGGER IF NOT EXISTS board_posts_fts_ad AFTER DELETE ON board_posts BEGIN
                            DELETE FROM board_posts_fts WHERE rowid=OLD.id;
                         END;
                         CREATE TRIGGER IF NOT EXISTS board_posts_fts_au AFTER UPDATE OF requirement,body ON board_posts BEGIN
                            DELETE FROM board_posts_fts WHERE rowid=OLD.id;
                            INSERT INTO board_posts_fts(rowid,post_id,requirement,body)
                            VALUES(NEW.id,NEW.id,NEW.requirement,NEW.body);
                         END;

                         CREATE VIRTUAL TABLE IF NOT EXISTS timeline_fts USING fts5(
                            timeline_id UNINDEXED,
                            requirement UNINDEXED,
                            kind UNINDEXED,
                            text,
                            tokenize='trigram'
                         );
                         CREATE TRIGGER IF NOT EXISTS timeline_fts_ai AFTER INSERT ON timeline
                         WHEN json_valid(NEW.event)
                          AND json_extract(NEW.event,'$.kind') IN ('verification','verification_decision','verification_repair','integration_conflict','conflict_resolved','summary','command','error','delivery_reason')
                         BEGIN
                            INSERT INTO timeline_fts(rowid,timeline_id,requirement,kind,text)
                            SELECT NEW.id,NEW.id,NEW.requirement,json_extract(NEW.event,'$.kind'),
                                concat_ws(char(10),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.text'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.error'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.reason'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.message'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.summary'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.firstFailedCase'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.lastObservedState'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.failedCommand'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.command'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.output'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.paths'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.status'),'')),'')
                                )
                            WHERE length(concat_ws(char(10),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.text'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.error'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.reason'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.message'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.summary'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.firstFailedCase'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.lastObservedState'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.failedCommand'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.command'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.output'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.paths'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.status'),'')),'')
                                )) > 0;
                         END;
                         CREATE TRIGGER IF NOT EXISTS timeline_fts_ad AFTER DELETE ON timeline BEGIN
                            DELETE FROM timeline_fts WHERE rowid=OLD.id;
                         END;
                         CREATE TRIGGER IF NOT EXISTS timeline_fts_au AFTER UPDATE OF requirement,event ON timeline BEGIN
                            DELETE FROM timeline_fts WHERE rowid=OLD.id;
                            INSERT INTO timeline_fts(rowid,timeline_id,requirement,kind,text)
                            SELECT NEW.id,NEW.id,NEW.requirement,json_extract(NEW.event,'$.kind'),
                                concat_ws(char(10),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.text'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.error'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.reason'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.message'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.summary'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.firstFailedCase'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.lastObservedState'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.failedCommand'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.command'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.output'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.paths'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.status'),'')),'')
                                )
                            WHERE json_valid(NEW.event)
                              AND json_extract(NEW.event,'$.kind') IN ('verification','verification_decision','verification_repair','integration_conflict','conflict_resolved','summary','command','error','delivery_reason')
                              AND length(concat_ws(char(10),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.text'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.error'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.reason'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.message'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.summary'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.firstFailedCase'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.lastObservedState'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.failedCommand'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.command'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.output'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.paths'),'')),''),
                                    nullif(trim(coalesce(json_extract(NEW.event,'$.status'),'')),'')
                                )) > 0;
                         END;

                         CREATE VIRTUAL TABLE IF NOT EXISTS repo_memories_fts USING fts5(
                            memory_id UNINDEXED,
                            root UNINDEXED,
                            title,
                            body,
                            tags,
                            tokenize='trigram'
                         );
                         DROP TRIGGER IF EXISTS repo_memories_fts_ai;
                         CREATE TRIGGER repo_memories_fts_ai AFTER INSERT ON repo_memories BEGIN
                            INSERT INTO repo_memories_fts(memory_id,root,title,body,tags)
                            VALUES(
                                NEW.id,NEW.root,NEW.title,NEW.body,
                                coalesce((SELECT group_concat(value, char(10)) FROM json_each(NEW.tags)), '')
                            );
                         END;
                         DROP TRIGGER IF EXISTS repo_memories_fts_ad;
                         CREATE TRIGGER repo_memories_fts_ad AFTER DELETE ON repo_memories BEGIN
                            DELETE FROM repo_memories_fts WHERE memory_id=OLD.id;
                         END;
                         DROP TRIGGER IF EXISTS repo_memories_fts_au;
                         CREATE TRIGGER repo_memories_fts_au AFTER UPDATE OF root,title,body,tags ON repo_memories BEGIN
                            DELETE FROM repo_memories_fts WHERE memory_id=OLD.id;
                            INSERT INTO repo_memories_fts(memory_id,root,title,body,tags)
                            VALUES(
                                NEW.id,NEW.root,NEW.title,NEW.body,
                                coalesce((SELECT group_concat(value, char(10)) FROM json_each(NEW.tags)), '')
                            );
                         END;

                         CREATE TRIGGER IF NOT EXISTS sessions_fts_bd BEFORE DELETE ON sessions BEGIN
                            DELETE FROM messages_fts WHERE requirement=OLD.id;
                            DELETE FROM board_posts_fts WHERE requirement=OLD.id;
                            DELETE FROM timeline_fts WHERE requirement=OLD.id;
                         END;
                         CREATE TRIGGER IF NOT EXISTS projects_fts_bd BEFORE DELETE ON projects BEGIN
                            DELETE FROM repo_memories_fts WHERE root=OLD.root;
                            DELETE FROM messages_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
                            DELETE FROM board_posts_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
                            DELETE FROM timeline_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
                         END;

                         DELETE FROM messages_fts;
                         INSERT INTO messages_fts(rowid,message_id,requirement,content)
                         SELECT id,id,requirement,content FROM messages WHERE length(content) > 0;

                         DELETE FROM board_posts_fts;
                         INSERT INTO board_posts_fts(rowid,post_id,requirement,body)
                         SELECT id,id,requirement,body FROM board_posts;

                         DELETE FROM timeline_fts;
                         INSERT INTO timeline_fts(rowid,timeline_id,requirement,kind,text)
                         SELECT id,id,requirement,json_extract(event,'$.kind'),
                            concat_ws(char(10),
                                nullif(trim(coalesce(json_extract(event,'$.text'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.error'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.reason'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.message'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.summary'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.firstFailedCase'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.lastObservedState'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.failedCommand'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.command'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.output'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.paths'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.status'),'')),'')
                            )
                         FROM timeline
                         WHERE json_valid(event)
                           AND json_extract(event,'$.kind') IN ('verification','verification_decision','verification_repair','integration_conflict','conflict_resolved','summary','command','error','delivery_reason')
                           AND length(concat_ws(char(10),
                                nullif(trim(coalesce(json_extract(event,'$.text'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.error'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.reason'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.message'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.summary'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.firstFailedCase'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.lastObservedState'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.failedCommand'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.command'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.output'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.paths'),'')),''),
                                nullif(trim(coalesce(json_extract(event,'$.status'),'')),'')
                            )) > 0;

                         DELETE FROM repo_memories_fts;
                         INSERT INTO repo_memories_fts(memory_id,root,title,body,tags)
                         SELECT id,root,title,body,
                            coalesce((SELECT group_concat(value, char(10)) FROM json_each(repo_memories.tags)), '')
                         FROM repo_memories;"#,
                    )?;
                }
                if version < 132 {
                    tx.execute_batch(
                        r#"CREATE TABLE IF NOT EXISTS timeline_outputs(
                            timeline_id INTEGER PRIMARY KEY REFERENCES timeline(id) ON DELETE CASCADE,
                            requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                            kind TEXT NOT NULL,
                            content TEXT NOT NULL CHECK(length(content)>0),
                            created_at INTEGER NOT NULL
                         ) STRICT;
                         CREATE INDEX IF NOT EXISTS timeline_outputs_session ON timeline_outputs(requirement,timeline_id);

                         CREATE VIRTUAL TABLE IF NOT EXISTS timeline_outputs_fts USING fts5(
                            timeline_id UNINDEXED,
                            requirement UNINDEXED,
                            kind UNINDEXED,
                            content,
                            tokenize='trigram'
                         );
                         DROP TRIGGER IF EXISTS timeline_outputs_fts_ai;
                         CREATE TRIGGER timeline_outputs_fts_ai AFTER INSERT ON timeline_outputs BEGIN
                            INSERT INTO timeline_outputs_fts(rowid,timeline_id,requirement,kind,content)
                            VALUES(NEW.timeline_id,NEW.timeline_id,NEW.requirement,NEW.kind,NEW.content);
                         END;
                         DROP TRIGGER IF EXISTS timeline_outputs_fts_ad;
                         CREATE TRIGGER timeline_outputs_fts_ad AFTER DELETE ON timeline_outputs BEGIN
                            DELETE FROM timeline_outputs_fts WHERE rowid=OLD.timeline_id;
                         END;
                         DROP TRIGGER IF EXISTS timeline_outputs_fts_au;
                         CREATE TRIGGER timeline_outputs_fts_au AFTER UPDATE OF requirement,kind,content ON timeline_outputs BEGIN
                            DELETE FROM timeline_outputs_fts WHERE rowid=OLD.timeline_id;
                            INSERT INTO timeline_outputs_fts(rowid,timeline_id,requirement,kind,content)
                            VALUES(NEW.timeline_id,NEW.timeline_id,NEW.requirement,NEW.kind,NEW.content);
                         END;

                         DROP TRIGGER IF EXISTS timeline_fts_ad;
                         CREATE TRIGGER timeline_fts_ad AFTER DELETE ON timeline BEGIN
                            DELETE FROM timeline_fts WHERE rowid=OLD.id;
                            DELETE FROM timeline_outputs_fts WHERE rowid=OLD.id;
                         END;

                         DROP TRIGGER IF EXISTS sessions_fts_bd;
                         CREATE TRIGGER sessions_fts_bd BEFORE DELETE ON sessions BEGIN
                            DELETE FROM messages_fts WHERE requirement=OLD.id;
                            DELETE FROM board_posts_fts WHERE requirement=OLD.id;
                            DELETE FROM timeline_fts WHERE requirement=OLD.id;
                            DELETE FROM timeline_outputs_fts WHERE requirement=OLD.id;
                         END;
                         DROP TRIGGER IF EXISTS projects_fts_bd;
                         CREATE TRIGGER projects_fts_bd BEFORE DELETE ON projects BEGIN
                            DELETE FROM repo_memories_fts WHERE root=OLD.root;
                            DELETE FROM messages_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
                            DELETE FROM board_posts_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
                            DELETE FROM timeline_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
                            DELETE FROM timeline_outputs_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
                         END;

                         DELETE FROM timeline_outputs_fts;
                         INSERT INTO timeline_outputs_fts(rowid,timeline_id,requirement,kind,content)
                         SELECT timeline_id,timeline_id,requirement,kind,content FROM timeline_outputs;"#,
                    )?;
                }
                if version < 133 {
                    tx.execute_batch(PET_SCHEMA_133_SQL)?;
                    tx.execute_batch(CANVAS_SCHEMA_133_SQL)?;
                }
                if version < 134 && tx.column_exists(None, "sessions", "read_only")? {
                    tx.execute_batch("ALTER TABLE sessions DROP COLUMN read_only;")?;
                }
                if (133..135).contains(&version) {
                    if missing_any_table(&tx, &["session_canvases"])? {
                        tx.execute_batch(CANVAS_SCHEMA_133_SQL)?;
                    } else {
                        if missing_any_table(&tx, CANVAS_TABLES_133)? {
                            tx.execute_batch(CANVAS_SCHEMA_133_SQL)?;
                        }
                        tx.execute_batch(CANVAS_MIGRATE_135_SQL)?;
                    }
                }
                ensure!(
                    !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
                    "数据库迁移外键完整性校验失败"
                );
            }
            tx.pragma_update(None, "user_version", SCHEMA)?;
        } else {
            if missing_any_table(&tx, PET_TABLES_133)? {
                tx.execute_batch(PET_SCHEMA_133_SQL)?;
            }
            if missing_any_table(&tx, CANVAS_TABLES_133)? {
                tx.execute_batch(CANVAS_SCHEMA_133_SQL)?;
            }
        }
        if !tx.column_exists(None, "board_cursors", "last_delivered_post_id")? {
            tx.execute_batch(
                "ALTER TABLE board_cursors ADD COLUMN last_delivered_post_id INTEGER NOT NULL DEFAULT 0 CHECK(last_delivered_post_id>=0)",
            )?;
        }
        if !tx.column_exists(None, "messages", "interrupted")? {
            tx.execute_batch(
                "ALTER TABLE messages ADD COLUMN interrupted INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        tx.execute_batch(
            "DROP TABLE IF EXISTS design_assets; DROP TABLE IF EXISTS design_projects; DROP TABLE IF EXISTS retrospectives;",
        )?;
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS timeline_session_attempt
               ON timeline(requirement,attempt,id) WHERE task IS NULL;
          CREATE INDEX IF NOT EXISTS timeline_conflict_resolved
               ON timeline(requirement,id DESC)
               WHERE task IS NULL AND json_extract(event,'$.kind')='conflict_resolved';
          CREATE INDEX IF NOT EXISTS timeline_stream_op
               ON timeline(requirement,task,attempt,json_extract(event,'$.op'),id)
               WHERE json_extract(event,'$.kind') IN ('reasoning','commentary','partial_answer','plan');
          DROP INDEX IF EXISTS timeline_reasoning_op;
          CREATE TABLE IF NOT EXISTS task_stop_targets(
            task TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
            attempt TEXT NOT NULL, provider TEXT NOT NULL, target TEXT NOT NULL,
            confirmed INTEGER NOT NULL DEFAULT 0
          ) STRICT;
          CREATE TABLE IF NOT EXISTS native_queued_messages(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            content TEXT NOT NULL,
            attachments TEXT NOT NULL DEFAULT '[]',
            author_device TEXT,
            author_name TEXT,
            created_at INTEGER NOT NULL,
            target_task_id TEXT
          ) STRICT;
          CREATE INDEX IF NOT EXISTS native_queued_messages_session ON native_queued_messages(requirement,id);
          CREATE TABLE IF NOT EXISTS native_queued_files(
            id TEXT PRIMARY KEY,
            queue_id INTEGER NOT NULL REFERENCES native_queued_messages(id) ON DELETE CASCADE,
            requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            mime TEXT NOT NULL,
            content TEXT NOT NULL
          ) STRICT;
          CREATE INDEX IF NOT EXISTS native_queued_files_queue ON native_queued_files(queue_id);
          DELETE FROM integration_results WHERE worktree IS NULL;
          UPDATE coordinator_threads SET valid=0 WHERE session_id IN (SELECT id FROM sessions WHERE analyzing=1);
          UPDATE messages SET analysis_state='queued' WHERE analysis_state='running';
          UPDATE candidate_reviews SET submission=json_set(submission,'$.status','failed') WHERE json_extract(submission,'$.status')='pending';
          UPDATE candidate_reviews SET status='failed',finished_at=unixepoch('subsec')*1000,error='应用退出，候选审查中断' WHERE status='running';
          UPDATE tasks SET stage='自动核验执行者停止' WHERE enabled=1 AND state='running'
            AND stage='等待执行者停止' AND requirement IN (SELECT id FROM sessions WHERE state='running');
          UPDATE tasks SET state='resume_failed',stage='停止核验暂停',error='缺少原任务轮次，无法核验执行者是否已停止。请核对工作区后重试。'
            WHERE enabled=1 AND state='running' AND stage='自动核验执行者停止' AND current_attempt IS NULL
            AND requirement IN (SELECT id FROM sessions WHERE state='running');
          CREATE TEMP TABLE recovering_sessions AS
            SELECT DISTINCT requirement FROM tasks WHERE enabled=1
            AND ((state='running' AND stage='自动核验执行者停止')
              OR (state='resume_failed' AND stage='停止核验暂停')
              OR (state='waiting' AND current_attempt IS NOT NULL AND stage IN ('等待修正续跑','等待公告板新帖续跑')))
            AND requirement IN (SELECT id FROM sessions WHERE state='running')
            UNION
            SELECT s.id AS requirement FROM sessions s
            WHERE s.state='running' AND s.plan IS NULL AND s.candidate IS NULL
              AND EXISTS(SELECT 1 FROM tasks t WHERE t.requirement=s.id AND t.enabled=1 AND t.state='sleeping')
              AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.requirement=s.id AND t.enabled=1 AND t.state NOT IN ('sleeping','artifact_ready'));
          UPDATE tasks SET state='stopped',stage='已停止' WHERE
            (state='running' AND NOT (stage='自动核验执行者停止' AND enabled=1 AND requirement IN (SELECT requirement FROM recovering_sessions)))
            OR (state='waiting' AND requirement NOT IN (SELECT requirement FROM recovering_sessions)
                AND requirement NOT IN (SELECT requirement FROM tasks WHERE state='resume_failed' AND enabled=1));
          UPDATE sessions SET state='delivery_interrupted',error='交付期间应用已退出，请核对目标分支和工作区后再处理' WHERE state='delivering';
          UPDATE sessions SET state=CASE WHEN handoff_to_pc IS NOT NULL THEN 'handed_off' WHEN candidate IS NOT NULL THEN 'artifact_ready' ELSE 'stopped' END WHERE state='handing_off';
          UPDATE sessions SET state='artifact_ready' WHERE state='awaiting_review_findings';
          UPDATE sessions SET state='artifact_ready' WHERE state='building' AND EXISTS(
            SELECT 1 FROM candidate_reviews cr WHERE cr.requirement=sessions.id AND cr.rev=sessions.rev
            AND cr.base=sessions.base AND cr.candidate=sessions.candidate AND cr.handoff_source IS NOT NULL);
          UPDATE candidate_reviews SET handoff_source=NULL WHERE handoff_source IS NOT NULL;
          UPDATE sessions SET state='integration_conflict' WHERE state IN ('building','stopped','paused') AND EXISTS(
            SELECT 1 FROM timeline e WHERE e.requirement=sessions.id AND json_extract(e.event,'$.kind')='integration_conflict'
            AND json_extract(e.event,'$.candidate')=sessions.candidate AND json_extract(e.event,'$.dir')=sessions.dir);
          UPDATE sessions SET analyzing=0,analysis=NULL,analysis_started_at=NULL,state=CASE WHEN state='handed_off' THEN 'handed_off' WHEN state='running' AND id IN (SELECT requirement FROM recovering_sessions) THEN 'running' WHEN state IN ('running','building') THEN 'stopped' ELSE state END;
          DROP TABLE recovering_sessions;")
            .context("数据库结构不兼容或启动恢复失败")?;
        if !tx.column_exists(None, "native_queued_messages", "target_task_id")? {
            tx.execute_batch(
                "ALTER TABLE native_queued_messages ADD COLUMN target_task_id TEXT",
            )?;
        }
        tx.commit()?;
        if disable_fk_for_migration {
            db.pragma_update(None, "foreign_keys", true)?;
        }
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        crate::uploads::sweep(&db, dir)?;
        let (terminal_events, _) = broadcast::channel(512);
        let terminals = crate::terminal::TerminalManager::new(terminal_events.clone());
        let dir = std::path::absolute(dir)?;
        let app_servers = Arc::new(crate::app_server::Manager::default());
        let acp_servers = Arc::new(crate::process::antigravity::Manager::default());
        let events = broadcast::channel(128).0;
        let antigravity_quota = Arc::new(crate::quota::AntigravityCache::new(events.clone()));
        let max_global_workers =
            parse_max_global_workers(std::env::var(MAX_GLOBAL_WORKERS_ENV).ok().as_deref());
        let state = Arc::new(Self {
            apk: Mutex::default(),
            auth: crate::auth::Auth::default(),
            repos: Mutex::default(),
            agent: crate::process::Agent::new(
                app_servers.clone(),
                acp_servers.clone(),
                dir.clone(),
                antigravity_quota.clone(),
            ),
            app_servers,
            acp_servers,
            board_mcp: Arc::new(crate::board_mcp::BoardMcpServer::new()),
            watchdog: crate::repo::watchdog::Watchdog::new(),
            antigravity_quota,
            dir,
            nsh_data_dir: Mutex::new(None),
            media_cache_dir: Mutex::new(None),
            db: Mutex::new(db),
            readers: Mutex::default(),
            snapshot_views: Default::default(),
            events,
            terminal_events,
            terminals,
            auth_cache: crate::remote_storage::RemoteAuthCache::new(),
            jobs: Mutex::default(),
            predict_slots: Mutex::default(),
            pet_slots: Mutex::default(),
            worker_pool: Mutex::new(WorkerPool::new(max_global_workers)),
            finished: Condvar::new(),
            gates: Mutex::default(),
            worktrees: Mutex::default(),
            peer_transport: Mutex::new(Arc::new(crate::handoff::OfflinePeerTransport)),
            board_event_hook: Mutex::new(Arc::new(crate::repo::board::RuntimeBoardRouter)),
            board_limits: Mutex::new(crate::repo::board::BoardCircuitLimits::default()),
        });
        crate::repo::recover_task_sessions(&state)?;
        Ok(state)
    }
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        f(&self.db.lock().expect("database lock poisoned"))
    }
    pub fn read_snapshot<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        struct PooledReader<'a>(&'a State, Option<Connection>);
        impl Drop for PooledReader<'_> {
            fn drop(&mut self) {
                if let Some(db) = self.1.take() {
                    let mut pool = self.0.readers.lock().expect("reader pool poisoned");
                    if pool.len() < 4 {
                        pool.push(db);
                    }
                }
            }
        }
        let db = match self.readers.lock().expect("reader pool poisoned").pop() {
            Some(db) => db,
            None => {
                let db = Connection::open_with_flags(
                    self.dir.join("workbench.sqlite"),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                db.busy_timeout(Duration::from_secs(5))?;
                db
            }
        };
        let mut reader = PooledReader(self, Some(db));
        let tx = reader.1.as_mut().expect("pooled reader").transaction()?;
        let result = f(&tx)?;
        tx.commit()?;
        Ok(result)
    }
    pub fn write<T>(&self, topic: &str, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.db.lock().expect("database lock poisoned");
        let tx = db.transaction()?;
        let value = f(&tx)?;
        tx.prepare_cached("UPDATE sequence SET n=n+1")?
            .execute([])?;
        tx.commit()?;
        drop(db);
        self.notify(topic);
        Ok(value)
    }
    pub fn write_silent<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut db = self.db.lock().expect("database lock poisoned");
        let tx = db.transaction()?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }
    pub fn notify(&self, topic: &str) {
        let _ = self.events.send(topic.to_owned());
    }
    /// Records host NSH directories captured on the JS engine thread for media read/cache routing.
    pub(crate) fn configure_nsh_dirs(
        &self,
        data_dir: Option<PathBuf>,
        cache_dir: Option<PathBuf>,
    ) {
        if let Some(dir) = data_dir {
            let mut slot = self
                .nsh_data_dir
                .lock()
                .expect("nsh data dir lock poisoned");
            if slot.is_none() {
                *slot = Some(dir);
            }
        }
        if let Some(dir) = cache_dir {
            let mut slot = self
                .media_cache_dir
                .lock()
                .expect("media cache dir lock poisoned");
            if slot.is_none() {
                *slot = Some(dir.join("media-preview"));
            }
        }
    }
    /// Returns the host NSH `${dataDir}` captured on the JS thread, when available.
    pub(crate) fn nsh_data_dir(&self) -> Option<PathBuf> {
        self.nsh_data_dir
            .lock()
            .expect("nsh data dir lock poisoned")
            .clone()
    }
    /// Returns the bounded `${cacheDir}/media-preview` directory (or `<state.dir>/media-preview` in headless tests).
    pub(crate) fn media_preview_cache_dir(&self) -> PathBuf {
        self.media_cache_dir
            .lock()
            .expect("media cache dir lock poisoned")
            .clone()
            .unwrap_or_else(|| self.dir.join("media-preview"))
    }
    /// Returns the active peer-to-peer RPC transport configured on this state.
    pub fn peer_transport(&self) -> Arc<dyn crate::handoff::PeerTransport> {
        self.peer_transport
            .lock()
            .expect("peer transport lock poisoned")
            .clone()
    }
    /// Replaces the peer-to-peer RPC transport (used by gateway wiring and multi-state tests).
    pub fn set_peer_transport(&self, transport: Arc<dyn crate::handoff::PeerTransport>) {
        *self
            .peer_transport
            .lock()
            .expect("peer transport lock poisoned") = transport;
    }
    /// Returns the active runtime board event hook configured on this state.
    pub(crate) fn board_event_hook(&self) -> Arc<dyn crate::repo::board::BoardEventHook> {
        self.board_event_hook
            .lock()
            .expect("board event hook lock poisoned")
            .clone()
    }
    /// Replaces the runtime board event hook (used by sleep/routing/watchdog wiring and tests).
    #[cfg(test)]
    pub(crate) fn set_board_event_hook(&self, hook: Arc<dyn crate::repo::board::BoardEventHook>) {
        *self
            .board_event_hook
            .lock()
            .expect("board event hook lock poisoned") = hook;
    }
    /// Returns the active board circuit-breaker limits configured on this state.
    pub(crate) fn board_limits(&self) -> crate::repo::board::BoardCircuitLimits {
        *self
            .board_limits
            .lock()
            .expect("board limits lock poisoned")
    }
    /// Overrides board circuit-breaker limits in tests.
    #[cfg(test)]
    pub(crate) fn set_board_limits(&self, limits: crate::repo::board::BoardCircuitLimits) {
        *self
            .board_limits
            .lock()
            .expect("board limits lock poisoned") = limits;
    }
    /// Dispatches a board lifecycle event to the registered hook after releasing internal locks.
    pub(crate) fn emit_board_event(self: &Arc<Self>, event: crate::repo::board::BoardEvent) {
        let hook = self.board_event_hook();
        hook.on_board_event(self, event);
    }
    /// Starts the process-local board MCP server on demand and issues a scoped RAII Bearer token.
    pub(crate) fn register_board_token(
        self: &Arc<Self>,
        spec: crate::board_mcp::BoardTokenSpec,
    ) -> Result<(
        crate::board_mcp::BoardMcpEndpoint,
        crate::board_mcp::BoardTokenGuard,
    )> {
        self.board_mcp.register_token(self, spec)
    }
    /// Returns the active loopback socket address of the board MCP server, if started.
    #[cfg(test)]
    pub(crate) fn board_mcp_addr(&self) -> Option<std::net::SocketAddr> {
        self.board_mcp.local_addr()
    }
    pub(crate) fn ensure_local_identity_in(
        db: &Connection,
    ) -> Result<(String, String, workbench_protocol::SigningKey)> {
        let initialized = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM remote_config WHERE id=1)",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        if !initialized {
            let key =
                workbench_protocol::SigningKey::from_bytes(&workbench_protocol::random_bytes()?);
            let name = std::env::var("COMPUTERNAME")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "PC".into());
            db.execute(
                "INSERT OR IGNORE INTO remote_config(id,pc_id,pc_name,secret_key,public_key) VALUES(1,?,?,?,?)",
                params![
                    id(),
                    name,
                    hex::encode(key.to_bytes()),
                    hex::encode(key.verifying_key().as_bytes())
                ],
            )?;
        }
        let (pc, name, secret_hex, public_hex): (String, String, String, String) = db.query_row(
            "SELECT pc_id, pc_name, secret_key, public_key FROM remote_config WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let identity = workbench_protocol::SigningKey::from_bytes(
            &workbench_protocol::decode_lower_hex::<32>(&secret_hex)?,
        );
        let public = workbench_protocol::decode_lower_hex::<32>(&public_hex)?;
        ensure!(
            workbench_protocol::valid_id(&pc) && identity.verifying_key().as_bytes() == &public,
            "PC 身份无效"
        );
        Ok((pc, name, identity))
    }
    pub(crate) fn ensure_local_identity(
        &self,
    ) -> Result<(String, String, workbench_protocol::SigningKey)> {
        self.write_silent(Self::ensure_local_identity_in)
    }
    pub fn gate(&self, scope: &'static str, key: &str) -> Arc<Mutex<()>> {
        shared_gate(&self.gates, scope, key)
    }
    pub(crate) fn worktree_gate(&self, dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
        shared_gate(&self.worktrees, "task-worktree", &dir.to_string_lossy())
    }
    pub fn candidate_stopping(&self, owner: &str, token: &str) -> bool {
        self.jobs
            .lock()
            .expect("job lock poisoned")
            .iter()
            .any(|j| {
                j.owner == owner
                    && j.candidate
                        .as_ref()
                        .is_some_and(|run| run.token == token && run.stopping)
            })
    }
    pub(crate) fn set_candidate_verification(
        &self,
        owner: &str,
        token: &str,
        verification: Option<(VerificationScope, Cancellation)>,
    ) {
        let mut jobs = self.jobs.lock().expect("job lock poisoned");
        if let Some(run) = jobs
            .iter_mut()
            .filter(|job| job.owner == owner)
            .filter_map(|job| job.candidate.as_mut())
            .find(|run| run.token == token)
        {
            run.verification = verification;
        }
    }

    pub(crate) fn candidate_verification(
        &self,
        owner: &str,
        token: &str,
    ) -> Option<(VerificationScope, Cancellation)> {
        let jobs = self.jobs.lock().expect("job lock poisoned");
        let run = jobs
            .iter()
            .filter(|job| job.owner == owner && !job.cancel.is_cancelled())
            .filter_map(|job| job.candidate.as_ref())
            .find(|run| run.token == token && !run.finishing)?;
        run.verification
            .clone()
            .filter(|(_, cancel)| !cancel.is_cancelled())
    }

    pub fn stop_candidate(&self, root: &str, owner: &str, token: &str) -> Result<Value> {
        let mut jobs = self.jobs.lock().expect("job lock poisoned");
        let job = jobs
            .iter_mut()
            .rev()
            .find(|j| j.owner == owner && j.candidate.is_some())
            .context("候选运行已结束")?;
        let run = job.candidate.as_mut().expect("candidate run");
        ensure!(run.root == root && run.token == token, "候选运行已更新");
        ensure!(!run.finishing || run.stopping, "候选正在提交结果");
        run.stopping = true;
        job.cancel.cancel();
        self.finished.notify_all();
        self.notify(root);
        Ok(json!({"accepted":true,"run":token}))
    }
    pub fn finish_candidate(&self, owner: &str, flag: &Cancellation) -> Option<bool> {
        let mut jobs = self.jobs.lock().expect("job lock poisoned");
        let job = jobs
            .iter_mut()
            .rev()
            .find(|j| j.owner == owner && j.candidate.is_some())?;
        if !job.cancel.same_channel(flag) {
            return None;
        }
        let run = job.candidate.as_mut()?;
        if run.finishing {
            return None;
        }
        run.finishing = true;
        Some(run.stopping)
    }
    pub fn active(&self) -> usize {
        self.jobs.lock().expect("job lock poisoned").len()
    }
    /// Returns the configured process-wide worker concurrency limit.
    pub fn max_global_workers(&self) -> usize {
        self.worker_pool
            .lock()
            .expect("worker pool lock poisoned")
            .max_workers
    }
    /// Overrides the process-wide worker concurrency limit in tests, falling back to default on `0`.
    #[cfg(test)]
    pub(crate) fn set_max_global_workers(&self, limit: usize) {
        let mut pool = self.worker_pool.lock().expect("worker pool lock poisoned");
        pool.max_workers = if limit == 0 {
            DEFAULT_MAX_GLOBAL_WORKERS
        } else {
            limit
        };
    }
    /// Returns the number of currently occupied process-wide worker slots.
    pub fn active_worker_slots(&self) -> usize {
        self.worker_pool
            .lock()
            .expect("worker pool lock poisoned")
            .active_workers
    }
    /// Atomically reserves a global worker slot, or enqueues `(root, session_id)` once in FIFO
    /// order if all global slots are currently occupied.
    pub(crate) fn try_acquire_worker_slot_or_enqueue(
        self: &Arc<Self>,
        root: &str,
        session_id: &str,
    ) -> Option<WorkerSlot> {
        let mut pool = self.worker_pool.lock().expect("worker pool lock poisoned");
        if pool.active_workers < pool.max_workers {
            pool.active_workers += 1;
            return Some(WorkerSlot {
                state: Some(Arc::clone(self)),
            });
        }
        pool.enqueue_waiting(root, session_id);
        None
    }
    /// Removes `(root, session_id)` from the waiting queue if present.
    pub(crate) fn remove_waiting_session(&self, root: &str, session_id: &str) {
        self.worker_pool
            .lock()
            .expect("worker pool lock poisoned")
            .waiting_sessions
            .retain(|(r, s)| !(r == root && s == session_id));
    }
    /// Pops the oldest waiting session `(root, session_id)` if at least one global slot is free.
    pub(crate) fn take_waiting_session_if_available(&self) -> Option<(String, String)> {
        let mut pool = self.worker_pool.lock().expect("worker pool lock poisoned");
        if pool.active_workers >= pool.max_workers {
            return None;
        }
        pool.waiting_sessions.pop_front()
    }
    fn release_worker_slot(&self) -> bool {
        let mut pool = self.worker_pool.lock().expect("worker pool lock poisoned");
        pool.active_workers = pool.active_workers.saturating_sub(1);
        !pool.waiting_sessions.is_empty()
    }
    pub fn active_terminals(&self) -> usize {
        self.terminals.active_count()
    }
    pub fn interacted_active_terminals(&self) -> usize {
        self.terminals.interacted_active_count()
    }
    pub fn has_other_candidate(&self, owner: &str, finished: Option<&str>) -> bool {
        self.jobs
            .lock()
            .expect("job lock poisoned")
            .iter()
            .any(|j| {
                j.owner == owner
                    && j.candidate
                        .as_ref()
                        .is_some_and(|run| Some(run.token.as_str()) != finished)
            })
    }
    pub(crate) fn rechecking_stop(&self, owner: &str, attempt: &str) -> bool {
        self.jobs
            .lock()
            .expect("job lock poisoned")
            .iter()
            .any(|job| job.owner == owner && job.key == attempt && job.task.is_none())
    }
    pub fn is_busy(&self, owner: &str, key: &str) -> bool {
        self.jobs
            .lock()
            .expect("job lock poisoned")
            .iter()
            .any(|job| job.owner == owner && job.key == key)
    }
    pub fn cancel(&self, owner: &str, key: Option<&str>) {
        for job in self.jobs.lock().expect("job lock poisoned").iter() {
            if job.owner == owner && key.is_none_or(|wanted| wanted == job.key) {
                job.cancel.cancel()
            }
        }
        if key.is_none() {
            self.cancel_predict_session(owner);
        }
        self.finished.notify_all();
    }
    /// Registers a per-session composer prediction slot outside `jobs`, cancelling any prior slot for the same session.
    pub(crate) fn begin_predict(
        self: &Arc<Self>,
        root: &str,
        session: &str,
        request_id: Option<String>,
    ) -> PredictSlotGuard {
        let cancel = Cancellation::default();
        let next = PredictSlot {
            root: root.to_owned(),
            request_id,
            cancel: cancel.clone(),
        };
        let previous = self
            .predict_slots
            .lock()
            .expect("predict slot lock poisoned")
            .insert(session.to_owned(), next);
        if let Some(prev) = previous {
            prev.cancel.cancel();
        }
        PredictSlotGuard {
            state: Arc::clone(self),
            session: session.to_owned(),
            cancel,
        }
    }
    /// Explicitly cancels an active composer prediction matching `root`, `session`, and optional `request_id`.
    pub(crate) fn cancel_predict(
        &self,
        root: &str,
        session: &str,
        request_id: Option<&str>,
    ) -> bool {
        let removed = {
            let mut slots = self
                .predict_slots
                .lock()
                .expect("predict slot lock poisoned");
            let matches = slots.get(session).is_some_and(|slot| {
                slot.root == root
                    && request_id.is_none_or(|wanted| slot.request_id.as_deref() == Some(wanted))
            });
            if matches {
                slots.remove(session)
            } else {
                None
            }
        };
        if let Some(slot) = removed {
            slot.cancel.cancel();
            true
        } else {
            false
        }
    }
    /// Cancels any active composer prediction for `session`, regardless of `request_id`.
    pub(crate) fn cancel_predict_session(&self, session: &str) -> bool {
        let removed = self
            .predict_slots
            .lock()
            .expect("predict slot lock poisoned")
            .remove(session);
        if let Some(slot) = removed {
            slot.cancel.cancel();
            true
        } else {
            false
        }
    }
    /// Cancels all active composer predictions across all sessions.
    pub(crate) fn cancel_all_predicts(&self) {
        let drained: Vec<PredictSlot> = self
            .predict_slots
            .lock()
            .expect("predict slot lock poisoned")
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        for slot in drained {
            slot.cancel.cancel();
        }
    }
    /// Registers an independent pet AI inference cancellation slot for `lane`, superseding any prior run on that lane.
    pub(crate) fn begin_pet_slot(self: &Arc<Self>, lane: &str) -> PetSlotGuard {
        let cancel = Cancellation::default();
        let next = PetSlot {
            cancel: cancel.clone(),
        };
        let previous = self
            .pet_slots
            .lock()
            .expect("pet slot lock poisoned")
            .insert(lane.to_owned(), next);
        if let Some(prev) = previous {
            prev.cancel.cancel();
        }
        PetSlotGuard {
            state: Arc::clone(self),
            lane: lane.to_owned(),
            cancel,
        }
    }
    /// Cancels any active pet AI inference on `lane`.
    pub(crate) fn cancel_pet_slot(&self, lane: &str) -> bool {
        let removed = self
            .pet_slots
            .lock()
            .expect("pet slot lock poisoned")
            .remove(lane);
        if let Some(slot) = removed {
            slot.cancel.cancel();
            true
        } else {
            false
        }
    }
    /// Cancels all active pet AI inferences across all lanes.
    pub(crate) fn cancel_all_pets(&self) -> bool {
        let drained: Vec<PetSlot> = self
            .pet_slots
            .lock()
            .expect("pet slot lock poisoned")
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        let had_any = !drained.is_empty();
        for slot in drained {
            slot.cancel.cancel();
        }
        had_any
    }
    pub fn drain(&self, owner: &str) {
        let jobs = self.jobs.lock().expect("job lock poisoned");
        drop(
            self.finished
                .wait_while(jobs, |j| j.iter().any(|job| job.owner == owner))
                .expect("job lock poisoned"),
        );
    }
    pub(crate) fn drain_key(&self, owner: &str, key: &str) {
        let jobs = self.jobs.lock().expect("job lock poisoned");
        drop(
            self.finished
                .wait_while(jobs, |j| {
                    j.iter().any(|job| job.owner == owner && job.key == key)
                })
                .expect("job lock poisoned"),
        );
    }
    #[cfg(test)]
    pub(crate) fn drain_timeout(&self, owner: &str, timeout: std::time::Duration) -> bool {
        let jobs = self.jobs.lock().expect("job lock poisoned");
        let (_jobs, result) = self
            .finished
            .wait_timeout_while(jobs, timeout, |jobs| jobs.iter().any(|j| j.owner == owner))
            .expect("job lock poisoned");
        !result.timed_out()
    }
    pub fn launch(
        self: &Arc<Self>,
        owner: &str,
        key: &str,
        work: impl FnOnce(Arc<Self>, Cancellation) + Send + 'static,
    ) {
        self.register_job(owner, key).start(work)
    }
    pub(crate) fn register_job(self: &Arc<Self>, owner: &str, key: &str) -> RegisteredJob {
        self.register(Job::new(owner, key))
    }
    pub(crate) fn activate_native_analysis(
        &self,
        owner: &str,
        cancel: &Cancellation,
        token: &str,
    ) -> Option<NativeTurnControl> {
        let mut jobs = self.jobs.lock().expect("job lock poisoned");
        let job = jobs.iter_mut().rev().find(|job| {
            job.owner == owner
                && job.key == "analysis"
                && job.cancel.same_channel(cancel)
        })?;
        if job.cancel.is_cancelled() {
            return None;
        }
        let (sender, control) = NativeTurnControl::channel();
        job.native_analysis = Some(NativeAnalysisHandle {
            state: Arc::new(Mutex::new(NativeAnalysisState {
                token: token.to_owned(),
                sender,
                pending_target: None,
                interrupting: false,
                closed: false,
            })),
        });
        Some(control)
    }
    pub(crate) fn is_native_analysis_live(&self, owner: &str, token: Option<&str>) -> bool {
        let Some(handle) = self.find_latest_native_analysis(owner) else {
            return false;
        };
        let state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        !state.closed && token.is_none_or(|expected| state.token == expected)
    }
    fn find_latest_native_analysis(&self, owner: &str) -> Option<NativeAnalysisHandle> {
        let jobs = self.jobs.lock().expect("job lock poisoned");
        jobs.iter()
            .rev()
            .find(|job| job.owner == owner && job.key == "analysis" && !job.cancel.is_cancelled())
            .and_then(|job| job.native_analysis.clone())
    }
    fn find_native_analysis_by_cancel(
        &self,
        owner: &str,
        cancel: &Cancellation,
    ) -> Option<NativeAnalysisHandle> {
        let jobs = self.jobs.lock().expect("job lock poisoned");
        jobs.iter()
            .rev()
            .find(|job| {
                job.owner == owner
                    && job.key == "analysis"
                    && job.cancel.same_channel(cancel)
            })
            .and_then(|job| job.native_analysis.clone())
    }
    pub(crate) fn is_analysis_interrupting(&self, owner: &str) -> bool {
        let Some(handle) = self.find_latest_native_analysis(owner) else {
            return false;
        };
        let state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        !state.closed && state.interrupting
    }
    pub(crate) fn notify_native_interrupt(
        &self,
        owner: &str,
        target: NativeInterruptTarget,
    ) -> NativeInterruptOutcome {
        let Some(handle) = self.find_latest_native_analysis(owner) else {
            return NativeInterruptOutcome::NotActive(target);
        };
        let mut state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        if state.closed {
            return NativeInterruptOutcome::NotActive(target);
        }
        let _ = state.sender.interrupt();
        state.interrupting = true;
        let displaced_direct = match state.pending_target.replace(target) {
            Some(NativeInterruptTarget::Direct(input)) => Some(input),
            _ => None,
        };
        NativeInterruptOutcome::Accepted { displaced_direct }
    }
    pub(crate) fn pure_stop(&self, owner: &str) -> NativeInterruptOutcome {
        self.notify_native_interrupt(owner, NativeInterruptTarget::PureStop)
    }
    pub(crate) fn remap_native_interrupt_queued_id(&self, owner: &str, old_id: i64, new_id: i64) {
        let Some(handle) = self.find_latest_native_analysis(owner) else {
            return;
        };
        let mut state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        if !state.closed
            && matches!(state.pending_target, Some(NativeInterruptTarget::Queued(id)) if id == old_id)
        {
            state.pending_target = Some(NativeInterruptTarget::Queued(new_id));
        }
    }
    pub(crate) fn clear_native_interrupt_if_queued(&self, owner: &str, queue_id: i64) {
        let Some(handle) = self.find_latest_native_analysis(owner) else {
            return;
        };
        let mut state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        if !state.closed
            && matches!(state.pending_target, Some(NativeInterruptTarget::Queued(id)) if id == queue_id)
        {
            state.pending_target = Some(NativeInterruptTarget::PureStop);
        }
    }
    pub(crate) fn consume_native_interrupt_target(
        &self,
        owner: &str,
        cancel: &Cancellation,
    ) -> Option<NativeInterruptTarget> {
        let handle = self.find_native_analysis_by_cancel(owner, cancel)?;
        let mut state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        state.interrupting = false;
        state.sender.clear_pending();
        state.pending_target.take()
    }
    pub(crate) fn set_native_analysis_token(&self, owner: &str, cancel: &Cancellation, token: &str) {
        let Some(handle) = self.find_native_analysis_by_cancel(owner, cancel) else {
            return;
        };
        let mut state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        if !state.closed {
            state.token = token.to_owned();
        }
    }
    pub(crate) fn rebind_native_analysis_control(
        &self,
        owner: &str,
        cancel: &Cancellation,
    ) -> Option<NativeTurnControl> {
        let handle = self.find_native_analysis_by_cancel(owner, cancel)?;
        let mut state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        if state.closed || cancel.is_cancelled() {
            return None;
        }
        let (sender, control) = NativeTurnControl::channel();
        if state.interrupting || state.pending_target.is_some() {
            let _ = sender.interrupt();
        }
        state.sender = sender;
        Some(control)
    }
    pub(crate) fn close_native_analysis(
        &self,
        owner: &str,
        cancel: &Cancellation,
    ) -> Option<NativeInterruptTarget> {
        let handle = self.find_native_analysis_by_cancel(owner, cancel)?;
        let mut state = handle
            .state
            .lock()
            .expect("native analysis handle lock poisoned");
        state.closed = true;
        state.interrupting = false;
        state.pending_target.take()
    }
    pub(crate) fn register_task(
        self: &Arc<Self>,
        owner: &str,
        task: &str,
        attempt: &str,
    ) -> (RegisteredJob, TaskControl) {
        let mut job = Job::new(owner, attempt);
        let (sender, control) = TaskControl::channel(&job.cancel);
        job.task = Some((task.to_owned(), sender));
        (self.register(job), control)
    }
    pub(crate) fn notify_task(
        &self,
        owner: &str,
        task: &str,
        attempt: &str,
        instruction: TaskInstruction,
    ) -> Option<TaskReceipt> {
        let jobs = self.jobs.lock().expect("job lock poisoned");
        let job = jobs
            .iter()
            .rev()
            .find(|job| job.owner == owner && job.task_id() == Some(task))?;
        if job.key != attempt {
            return None;
        }
        let (_, sender) = job.task.as_ref()?;
        sender.notify(instruction, &job.cancel)
    }
    pub(crate) fn rebind_task_control(
        &self,
        owner: &str,
        task: &str,
        attempt: &str,
    ) -> Option<TaskControl> {
        let mut jobs = self.jobs.lock().expect("job lock poisoned");
        let job = jobs
            .iter_mut()
            .rev()
            .find(|job| job.owner == owner && job.task_id() == Some(task))?;
        if job.key != attempt || job.cancel.is_cancelled() {
            return None;
        }
        let (sender, control) = TaskControl::channel(&job.cancel);
        job.task = Some((task.to_owned(), sender));
        Some(control)
    }
    pub fn register_candidate(
        self: &Arc<Self>,
        root: &str,
        owner: &str,
        token: &str,
    ) -> RegisteredJob {
        self.register_delivery(root, owner, token, None)
    }

    pub fn register_delivery(
        self: &Arc<Self>,
        root: &str,
        owner: &str,
        token: &str,
        queue: Option<String>,
    ) -> RegisteredJob {
        let run = CandidateRun {
            queue,
            root: root.to_owned(),
            token: token.to_owned(),
            verification: None,
            stopping: false,
            finishing: false,
        };
        let mut job = Job::new(owner, "candidate");
        job.candidate = Some(run);
        self.register(job)
    }
    pub fn wait_delivery_turn(
        &self,
        queue: &str,
        token: &str,
        cancel: &Cancellation,
    ) -> Result<()> {
        let jobs = self.jobs.lock().expect("job lock poisoned");
        drop(
            self.finished
                .wait_while(jobs, |jobs| {
                    !cancel.is_cancelled()
                        && jobs
                            .iter()
                            .filter_map(|job| job.candidate.as_ref())
                            .find(|run| run.queue.as_deref() == Some(queue))
                            .is_some_and(|first| first.token != token)
                })
                .expect("job lock poisoned"),
        );
        ensure!(!cancel.is_cancelled(), "候选已停止");
        Ok(())
    }

    fn register(self: &Arc<Self>, next: Job) -> RegisteredJob {
        let flag = next.cancel.clone();
        let mut jobs = self.jobs.lock().expect("job lock poisoned");
        for job in jobs.iter().filter(|job| {
            job.owner == next.owner
                && match next.task_id() {
                    Some(task) => job.task_id() == Some(task),
                    None => job.task.is_none() && job.key == next.key,
                }
        }) {
            job.cancel.cancel();
        }
        self.finished.notify_all();
        jobs.push(next);
        drop(jobs);
        self.notify("activity");
        RegisteredJob {
            state: self.clone(),
            cancel: flag,
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel_all_predicts();
        self.cancel_all_pets();
        self.watchdog.shutdown();
        self.board_mcp.shutdown();
        self.acp_servers.close_all();
        self.app_servers.close_all();
        self.terminals.close_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_upgrades_124_and_125_to_126_preserving_personal_data_and_cleaning_legacy_columns() -> Result<()> {
        for initial_version in [124_i64, 125_i64] {
            let dir = tempfile::tempdir()?;
            let db_path = dir.path().join("workbench.sqlite");
            let db = Connection::open(&db_path)?;
            db.execute_batch(
                "CREATE TABLE sequence(n INTEGER NOT NULL) STRICT;
                 INSERT INTO sequence VALUES(0);
                 CREATE TABLE projects(root TEXT PRIMARY KEY) STRICT;
                 CREATE TABLE sessions(
                   id TEXT PRIMARY KEY, root TEXT NOT NULL REFERENCES projects(root), goal TEXT NOT NULL,
                   state TEXT NOT NULL DEFAULT 'draft', rev INTEGER NOT NULL DEFAULT 0,
                   analyzing INTEGER NOT NULL DEFAULT 0, analysis TEXT, plan TEXT, question TEXT, error TEXT,
                   branch TEXT NOT NULL, base TEXT NOT NULL, candidate TEXT, dir TEXT,
                   skip_verification INTEGER NOT NULL DEFAULT 0,
                   lead_config TEXT NOT NULL DEFAULT '{\"provider\":\"codex\",\"model\":null,\"effort\":null}',
                   worker_config TEXT NOT NULL DEFAULT '{\"provider\":\"codex\",\"model\":null,\"effort\":null}',
                   candidate_run TEXT, reviewer_enabled INTEGER NOT NULL DEFAULT 0,
                   handoff_to_pc TEXT, handoff_from_pc TEXT,
                   compute_policy TEXT NOT NULL DEFAULT 'auto', verify_policy TEXT NOT NULL DEFAULT 'auto',
                   require_peer_approval INTEGER NOT NULL DEFAULT 0, analysis_started_at INTEGER,
                   read_only INTEGER NOT NULL DEFAULT 0
                 ) STRICT;
                 CREATE INDEX sessions_root ON sessions(root);
                 CREATE TABLE messages(
                   id INTEGER PRIMARY KEY, requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                   role TEXT NOT NULL, content TEXT NOT NULL, attachments TEXT NOT NULL DEFAULT '[]',
                   discussion TEXT, author_device TEXT, author_name TEXT, target_task_id TEXT, delivery_status TEXT,
                   delivery_attempt TEXT, task_instruction TEXT, delivery_seq INTEGER, analysis_state TEXT,
                   created_at INTEGER, analysis_duration_ms INTEGER, analysis_steps TEXT, correction TEXT
                 ) STRICT;
                 CREATE TABLE tasks(
                   id TEXT PRIMARY KEY, requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                   source INTEGER REFERENCES messages(id), plan_key TEXT NOT NULL, definition TEXT NOT NULL,
                   ordinal INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'waiting', enabled INTEGER NOT NULL DEFAULT 1,
                   stage TEXT NOT NULL DEFAULT '等待依赖', current_attempt TEXT, artifact TEXT, dir TEXT, error TEXT,
                   created_at INTEGER NOT NULL DEFAULT 0, fresh_session INTEGER NOT NULL DEFAULT 0, executed_on_pc TEXT
                 ) STRICT;
                 CREATE TABLE task_runs(
                   attempt TEXT PRIMARY KEY, task TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                   thread TEXT NOT NULL, untracked TEXT NOT NULL, inputs TEXT NOT NULL, expected_head TEXT,
                   usage TEXT, provider TEXT NOT NULL DEFAULT 'codex', model_override INTEGER NOT NULL DEFAULT 0,
                   effort_override INTEGER NOT NULL DEFAULT 0, session_model TEXT
                 ) STRICT;
                 CREATE TABLE worktrees(id TEXT PRIMARY KEY,requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,dir TEXT NOT NULL,base TEXT NOT NULL,task TEXT,artifact TEXT) STRICT;
                 CREATE TABLE integration_results(
                   fingerprint TEXT NOT NULL, resolution TEXT NOT NULL, head TEXT NOT NULL, checksum TEXT NOT NULL,
                   worktree TEXT REFERENCES worktrees(id) ON UPDATE CASCADE ON DELETE CASCADE,
                   expires_at INTEGER, PRIMARY KEY(fingerprint,resolution)
                 ) STRICT;
                 CREATE TABLE timeline(id INTEGER PRIMARY KEY,requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,task TEXT,attempt TEXT,at INTEGER NOT NULL,event TEXT NOT NULL) STRICT;
                 CREATE TABLE receipts(id TEXT PRIMARY KEY,request TEXT NOT NULL,owner TEXT NOT NULL) STRICT;
                 CREATE TABLE retrospectives(kind TEXT NOT NULL,session_id TEXT NOT NULL,updated_at INTEGER NOT NULL,report TEXT NOT NULL,PRIMARY KEY(kind,session_id)) STRICT;",
            )?;
            db.execute_batch(include_str!("candidate_review.sql"))?;
            db.execute_batch(include_str!("coordinator_schema.sql"))?;
            if initial_version == 124 {
                db.execute_batch(
                    "CREATE TABLE remote_config(
                       id INTEGER PRIMARY KEY CHECK(id=1), enabled INTEGER NOT NULL DEFAULT 0,
                       pc_id TEXT NOT NULL, pc_name TEXT NOT NULL, secret_key TEXT NOT NULL, public_key TEXT NOT NULL,
                       relay_url TEXT NOT NULL DEFAULT '', relay_secret TEXT NOT NULL DEFAULT '',
                       prevent_sleep INTEGER NOT NULL DEFAULT 0
                     ) STRICT;",
                )?;
            } else {
                db.execute_batch(
                    "CREATE TABLE remote_config(
                       id INTEGER PRIMARY KEY CHECK(id=1), enabled INTEGER NOT NULL DEFAULT 0,
                       pc_id TEXT NOT NULL, pc_name TEXT NOT NULL, secret_key TEXT NOT NULL, public_key TEXT NOT NULL,
                       relay_url TEXT NOT NULL DEFAULT '', relay_secret TEXT NOT NULL DEFAULT '',
                       prevent_sleep INTEGER NOT NULL DEFAULT 0,
                       tunnel_domain TEXT NOT NULL DEFAULT '', tunnel_token TEXT NOT NULL DEFAULT '',
                       tunnel_port INTEGER NOT NULL DEFAULT 8787, cloudflared_path TEXT NOT NULL DEFAULT ''
                     ) STRICT;",
                )?;
            }
            db.execute_batch(
                "CREATE TABLE remote_devices(
                   id TEXT PRIMARY KEY, name TEXT NOT NULL, public_key TEXT NOT NULL UNIQUE,
                   created_at INTEGER NOT NULL, last_seen_at INTEGER NOT NULL,
                   kind TEXT NOT NULL DEFAULT 'mobile', allowed_roots TEXT NOT NULL DEFAULT '*',
                   allowed_session TEXT, expires_at INTEGER
                 ) STRICT;
                 CREATE TABLE listed_projects(root TEXT PRIMARY KEY REFERENCES projects(root) ON DELETE CASCADE) STRICT;
                 CREATE TABLE project_list_import(id INTEGER PRIMARY KEY CHECK(id=1)) STRICT;
                 CREATE TABLE uploads(
                   handle TEXT PRIMARY KEY, device TEXT NOT NULL REFERENCES remote_devices(id) ON DELETE CASCADE,
                   name TEXT NOT NULL, mime TEXT NOT NULL, bytes INTEGER NOT NULL, created_at INTEGER NOT NULL
                 ) STRICT;
                 CREATE TABLE message_files(
                   id TEXT PRIMARY KEY, message INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
                   name TEXT NOT NULL, mime TEXT NOT NULL, content TEXT NOT NULL
                 ) STRICT;
                 CREATE TABLE remote_peers(
                   pc_id TEXT PRIMARY KEY,
                   name TEXT NOT NULL,
                   host_public_key TEXT NOT NULL UNIQUE,
                   relay_url TEXT NOT NULL DEFAULT '',
                   client_ticket TEXT NOT NULL DEFAULT '',
                   direct_endpoints TEXT NOT NULL DEFAULT '[]',
                   role TEXT NOT NULL CHECK(role IN ('owner','collaborator','reviewer')),
                   share_compute INTEGER NOT NULL DEFAULT 1,
                   preferred_verifier INTEGER NOT NULL DEFAULT 0,
                   created_at INTEGER NOT NULL,
                   last_seen_at INTEGER NOT NULL
                 ) STRICT;
                 CREATE TABLE repo_identities(
                   root TEXT PRIMARY KEY REFERENCES projects(root) ON DELETE CASCADE,
                   fingerprint TEXT NOT NULL,
                   origin_url TEXT NOT NULL DEFAULT '',
                   root_commit TEXT NOT NULL DEFAULT ''
                 ) STRICT;
                 CREATE TABLE peer_repo_overrides(
                   peer_pc_id TEXT NOT NULL REFERENCES remote_peers(pc_id) ON DELETE CASCADE,
                   local_root TEXT NOT NULL REFERENCES projects(root) ON DELETE CASCADE,
                   remote_root TEXT NOT NULL,
                   PRIMARY KEY(peer_pc_id, local_root)
                 ) STRICT;
                 CREATE TABLE peer_reviews(
                   id TEXT PRIMARY KEY,
                   requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                   rev INTEGER NOT NULL,
                   base TEXT NOT NULL,
                   candidate TEXT NOT NULL,
                   device_id TEXT NOT NULL,
                   author_name TEXT NOT NULL,
                   verdict TEXT NOT NULL CHECK(verdict IN ('approve','request_changes','comment')),
                   summary TEXT NOT NULL DEFAULT '',
                   comments TEXT NOT NULL DEFAULT '[]',
                   created_at INTEGER NOT NULL
                 ) STRICT;
                 CREATE TABLE remote_peer_cache(
                   peer_pc_id TEXT NOT NULL REFERENCES remote_peers(pc_id) ON DELETE CASCADE,
                   cache_key TEXT NOT NULL,
                   payload BLOB NOT NULL,
                   updated_at INTEGER NOT NULL,
                   PRIMARY KEY(peer_pc_id, cache_key)
                 ) STRICT;",
            )?;

            let key = workbench_protocol::SigningKey::from_bytes(&[0x42u8; 32]);
            let sk_hex = hex::encode(key.to_bytes());
            let pk_hex = hex::encode(key.verifying_key().as_bytes());
            db.execute(
                "INSERT INTO remote_config(id, enabled, pc_id, pc_name, secret_key, public_key, relay_url, relay_secret, prevent_sleep)
                 VALUES(1, 1, 'pc-legacy', 'LegacyDesk', ?, ?, 'wss://old.example/ws', 'old-secret', 1)",
                params![sk_hex, pk_hex],
            )?;
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, branch, base, candidate, compute_policy, verify_policy, require_peer_approval)
                 VALUES('s-await', '/repo', 'awaiting goal', 'awaiting_review_findings', 'main', 'base1', 'cand1', 'pin:peer', 'local', 1)",
                [],
            )?;
            db.execute(
                "INSERT INTO messages(requirement, role, content) VALUES('s-await', 'user', 'hello')",
                [],
            )?;
            db.execute(
                "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, executed_on_pc)
                 VALUES('t-1', 's-await', 'k1', '{}', 0, 'artifact_ready', 'pc-worker')",
                [],
            )?;
            db.execute(
                "INSERT INTO peer_reviews(id, requirement, rev, base, candidate, device_id, author_name, verdict, summary, comments, created_at)
                 VALUES('pr-1', 's-await', 0, 'base1', 'cand1', 'dev-rev', 'Alice', 'request_changes', 'fix', '[]', 1)",
                [],
            )?;
            db.execute_batch(
                "INSERT INTO remote_devices(id, name, public_key, created_at, last_seen_at, kind, allowed_roots, allowed_session, expires_at) VALUES
                   ('dev-mobile', 'MyPhone', 'pk-m', 10, 20, 'mobile', '*', NULL, NULL),
                   ('dev-owner', 'MyLaptop', 'pk-o', 11, 21, 'owner_pc', '*', NULL, NULL),
                   ('dev-collab', 'BobCollab', 'pk-c', 12, 22, 'collaborator', '[\"/repo\"]', 's-await', 99999),
                   ('dev-rev', 'AliceRev', 'pk-r', 13, 23, 'reviewer', '*', NULL, NULL);
                 INSERT INTO uploads(handle, device, name, mime, bytes, created_at) VALUES
                   ('up-keep', 'dev-mobile', 'a.png', 'image/png', 10, 1),
                   ('up-drop', 'dev-collab', 'b.png', 'image/png', 10, 1);
                 INSERT INTO remote_peers(pc_id, name, host_public_key, relay_url, client_ticket, direct_endpoints, role, share_compute, preferred_verifier, created_at, last_seen_at) VALUES
                   ('peer-owner', 'HomePC', 'hpk-o', 'wss://home.example/ws', 'tk', '[]', 'owner', 1, 1, 100, 200),
                   ('peer-collab', 'TeamPC', 'hpk-c', '', '', '[]', 'collaborator', 0, 0, 101, 201),
                   ('peer-rev', 'RevPC', 'hpk-r', '', '', '[]', 'reviewer', 0, 0, 102, 202);
                 INSERT INTO peer_repo_overrides(peer_pc_id, local_root, remote_root) VALUES
                   ('peer-owner', '/repo', 'D:/repo'),
                   ('peer-collab', '/repo', 'D:/collab');",
            )?;
            db.pragma_update(None, "user_version", initial_version)?;
            drop(db);

            let fresh_dir = tempfile::tempdir()?;
            let fresh_st = State::open(fresh_dir.path())?;
            let st = State::open(dir.path())?;

            let table_columns = |conn: &Connection, table: &str| -> Result<Vec<String>> {
                let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
                let cols = stmt
                    .query_map([], |r| r.get::<_, String>(1))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(cols)
            };

            st.read(|db| {
                let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
                assert_eq!(ver, SCHEMA);
                assert_eq!(SCHEMA, 135);

                let pr_exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='peer_reviews')",
                    [],
                    |r| r.get(0),
                )?;
                assert!(!pr_exists);

                let retro_exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='retrospectives')",
                    [],
                    |r| r.get(0),
                )?;
                assert!(!retro_exists);

                let sess_state: String = db.query_row(
                    "SELECT state FROM sessions WHERE id='s-await'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(sess_state, "artifact_ready");

                let devices: Vec<(String, String)> = db
                    .prepare("SELECT id, kind FROM remote_devices ORDER BY id")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(
                    devices,
                    vec![
                        ("dev-mobile".into(), "mobile".into()),
                        ("dev-owner".into(), "owner_pc".into()),
                    ]
                );

                let peers: Vec<(String, String, String)> = db
                    .prepare("SELECT pc_id, role, relay_url FROM remote_peers ORDER BY pc_id")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(
                    peers,
                    vec![(
                        "peer-owner".into(),
                        "owner".into(),
                        "wss://home.example/ws".into(),
                    )]
                );

                let override_peers: Vec<String> = db
                    .prepare("SELECT peer_pc_id FROM peer_repo_overrides")?
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                assert_eq!(override_peers, vec!["peer-owner".to_owned()]);

                fresh_st.read(|fresh_db| {
                    for table in [
                        "sessions",
                        "tasks",
                        "remote_config",
                        "remote_devices",
                        "remote_peers",
                        "board_posts",
                        "board_post_files",
                        "board_cursors",
                        "repo_memories",
                        "session_capsules",
                        "session_observations",
                        "timeline_outputs",
                    ] {
                        assert_eq!(
                            table_columns(db, table)?,
                            table_columns(fresh_db, table)?,
                            "column mismatch on {table} after upgrading from {initial_version}"
                        );
                    }
                    Ok(())
                })
            })?;
            drop(st);
            drop(fresh_st);

            // Reopening an already-migrated schema-127 database is idempotent.
            let reopened = State::open(dir.path())?;
            reopened.read(|db| {
                let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
                assert_eq!(ver, SCHEMA);
                Ok(())
            })?;
        }
        Ok(())
    }

    const LEGACY_BUILD_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS build_settings(
    id INTEGER PRIMARY KEY CHECK(id=1),
    concurrency INTEGER NOT NULL CHECK(concurrency>0)
) STRICT;
INSERT INTO build_settings(id,concurrency) VALUES(1,2) ON CONFLICT(id) DO NOTHING;

CREATE TABLE IF NOT EXISTS build_repo_configs(
    root TEXT PRIMARY KEY,
    revision TEXT NOT NULL,
    config TEXT NOT NULL CHECK(json_valid(config) AND json_type(config,'$.projects') IS 'array'),
    selected_project_ids TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(selected_project_ids) AND json_type(selected_project_ids)='array')
) STRICT;

CREATE TABLE IF NOT EXISTS build_items(
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    batch_id TEXT NOT NULL,
    root TEXT NOT NULL,
    project_key TEXT NOT NULL,
    target TEXT NOT NULL,
    retry_of TEXT UNIQUE REFERENCES build_items(id),
    status TEXT NOT NULL DEFAULT 'queued' CHECK(status IN
        ('queued','running','cancelling','succeeded','failed','cancelled','interrupted')),
    queued_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    exit_code INTEGER,
    error TEXT,
    artifacts TEXT NOT NULL DEFAULT '[]'
) STRICT;
CREATE INDEX IF NOT EXISTS build_queue ON build_items(status,seq);
CREATE UNIQUE INDEX IF NOT EXISTS build_active_project ON build_items(project_key)
    WHERE status IN ('running','cancelling');

CREATE TABLE IF NOT EXISTS build_item_versions(
    item_id TEXT PRIMARY KEY REFERENCES build_items(id) ON DELETE CASCADE,
    config TEXT NOT NULL CHECK(json_valid(config)),
    current_values TEXT NOT NULL CHECK(json_valid(current_values)),
    next_values TEXT NOT NULL CHECK(json_valid(next_values)),
    retry_blocked_reason TEXT
) STRICT;

CREATE TABLE IF NOT EXISTS build_version_fields(
    item_id TEXT NOT NULL REFERENCES build_item_versions(item_id) ON DELETE CASCADE,
    file_key TEXT NOT NULL,
    field TEXT NOT NULL,
    is_number INTEGER NOT NULL,
    expected TEXT NOT NULL,
    reserved TEXT NOT NULL,
    written INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(item_id,file_key,field)
) STRICT;
CREATE INDEX IF NOT EXISTS build_field_queue ON build_version_fields(file_key,field);

CREATE VIEW IF NOT EXISTS build_reservation_origins AS
SELECT i.id, CASE WHEN i.retry_of IS NULL THEN i.batch_id ELSE (
    WITH RECURSIVE lineage(batch_id,retry_of) AS (
        SELECT i.batch_id,i.retry_of
        UNION ALL
        SELECT p.batch_id,p.retry_of FROM build_items p JOIN lineage l ON p.id=l.retry_of
    )
    SELECT batch_id FROM lineage WHERE retry_of IS NULL
) END AS batch_id FROM build_items i;

CREATE TRIGGER IF NOT EXISTS build_retry_blocked
BEFORE INSERT ON build_items
WHEN NEW.retry_of IS NOT NULL AND EXISTS(
    SELECT 1 FROM build_item_versions
    WHERE item_id=NEW.retry_of AND retry_blocked_reason IS NOT NULL
)
BEGIN
    SELECT RAISE(ABORT,'版本文件需要手动修复，请重新发起构建');
END;

CREATE TABLE IF NOT EXISTS build_logs(
    seq INTEGER PRIMARY KEY,
    item_id TEXT NOT NULL REFERENCES build_items(id) ON DELETE CASCADE,
    content TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS build_log_item ON build_logs(item_id,seq);
"#;

    const LEGACY_BUILD_TABLES: [&str; 6] = [
        "build_settings",
        "build_repo_configs",
        "build_items",
        "build_item_versions",
        "build_version_fields",
        "build_logs",
    ];

    fn seed_legacy_build_tables(db: &Connection) -> Result<()> {
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(LEGACY_BUILD_SCHEMA)?;
        db.execute_batch(
            r#"INSERT INTO build_repo_configs(root, revision, config, selected_project_ids)
               VALUES('/repo', 'rev-1', '{"projects":[]}', '[]');
               INSERT INTO build_items(id, batch_id, root, project_key, target, retry_of, status, queued_at)
               VALUES
                 ('item-failed', 'batch-1', '/repo', '/repo', '{}', NULL, 'failed', 1000),
                 ('item-running', 'batch-2', '/repo', '/repo', '{}', 'item-failed', 'running', 1001);
               INSERT INTO build_item_versions(item_id, config, current_values, next_values)
               VALUES('item-running', '{}', '{}', '{}');
               INSERT INTO build_version_fields(item_id, file_key, field, is_number, expected, reserved, written)
               VALUES('item-running', 'package.json', 'version', 0, '1.0.0', '1.0.1', 0);
               INSERT INTO build_logs(item_id, content)
               VALUES('item-running', 'legacy build log');"#,
        )?;
        Ok(())
    }

    fn assert_fk_clean(db: &Connection) -> Result<()> {
        let fk_enabled: i64 = db.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
        assert_eq!(fk_enabled, 1, "foreign_keys pragma should be enabled");
        assert!(
            !db.prepare("PRAGMA foreign_key_check")?.exists([])?,
            "foreign_key_check reported violations"
        );
        Ok(())
    }

    #[test]
    fn fresh_database_opens_at_schema_127_without_build_tables_and_passes_fk_check() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.read(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_eq!(SCHEMA, 135);
            assert_fk_clean(db)?;

            for table in [
                "board_posts",
                "board_post_files",
                "board_cursors",
                "repo_memories",
                "session_capsules",
                "session_observations",
                "timeline_outputs",
                "messages_fts",
                "board_posts_fts",
                "timeline_fts",
                "timeline_outputs_fts",
                "repo_memories_fts",
            ] {
                let exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
                    [table],
                    |r| r.get(0),
                )?;
                assert!(exists, "fresh db should create {table}");
            }

            let build_objects: i64 = db.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name LIKE 'build_%'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                build_objects, 0,
                "fresh db should not create build_* objects"
            );
            Ok(())
        })
    }

    #[test]
    fn legacy_database_with_build_tables_opens_and_preserves_history_with_valid_fks() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        drop(State::open(dir.path())?);

        let db_path = dir.path().join("workbench.sqlite");
        let db = Connection::open(&db_path)?;
        seed_legacy_build_tables(&db)?;
        assert_fk_clean(&db)?;
        drop(db);

        let st = State::open(dir.path())?;
        st.read(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_fk_clean(db)?;
            for table in LEGACY_BUILD_TABLES {
                let exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
                    [table],
                    |r| r.get(0),
                )?;
                assert!(exists, "historical table {table} should remain intact");
            }
            let status: String = db.query_row(
                "SELECT status FROM build_items WHERE id='item-running'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(
                status, "running",
                "startup must not mutate legacy build_items"
            );
            let log_count: i64 =
                db.query_row("SELECT count(*) FROM build_logs", [], |r| r.get(0))?;
            assert_eq!(log_count, 1);
            Ok(())
        })?;
        drop(st);

        // Also verify migrating a schema-126 database with historical build_* tables to 127.
        let db = Connection::open(&db_path)?;
        db.execute_batch(
            "ALTER TABLE sessions DROP COLUMN reviewer_config;
             ALTER TABLE sessions DROP COLUMN skip_module_verification;
             ALTER TABLE sessions DROP COLUMN skip_full_verification;
             ALTER TABLE sessions ADD COLUMN skip_verification INTEGER NOT NULL DEFAULT 0;",
        )?;
        db.pragma_update(None, "user_version", 126)?;
        drop(db);

        let migrated = State::open(dir.path())?;
        migrated.read(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_fk_clean(db)?;
            for table in LEGACY_BUILD_TABLES {
                let exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
                    [table],
                    |r| r.get(0),
                )?;
                assert!(
                    exists,
                    "historical table {table} should survive 126->127 migration"
                );
            }
            Ok(())
        })
    }

    #[test]
    fn parse_max_global_workers_handles_valid_and_invalid_values() {
        assert_eq!(parse_max_global_workers(None), DEFAULT_MAX_GLOBAL_WORKERS);
        assert_eq!(
            parse_max_global_workers(Some("")),
            DEFAULT_MAX_GLOBAL_WORKERS
        );
        assert_eq!(
            parse_max_global_workers(Some("   ")),
            DEFAULT_MAX_GLOBAL_WORKERS
        );
        assert_eq!(
            parse_max_global_workers(Some("0")),
            DEFAULT_MAX_GLOBAL_WORKERS
        );
        assert_eq!(
            parse_max_global_workers(Some("-4")),
            DEFAULT_MAX_GLOBAL_WORKERS
        );
        assert_eq!(
            parse_max_global_workers(Some("abc")),
            DEFAULT_MAX_GLOBAL_WORKERS
        );
        assert_eq!(parse_max_global_workers(Some("3")), 3);
        assert_eq!(parse_max_global_workers(Some(" 12 ")), 12);
    }

    #[test]
    fn worker_pool_tracks_slots_and_deduplicates_waiting_sessions_fifo() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.set_max_global_workers(0);
        assert_eq!(st.max_global_workers(), DEFAULT_MAX_GLOBAL_WORKERS);
        st.set_max_global_workers(2);
        assert_eq!(st.max_global_workers(), 2);
        assert_eq!(st.active_worker_slots(), 0);

        let slot1 = st
            .try_acquire_worker_slot_or_enqueue("r1", "s1")
            .expect("first slot");
        let slot2 = st
            .try_acquire_worker_slot_or_enqueue("r1", "s2")
            .expect("second slot");
        assert_eq!(st.active_worker_slots(), 2);

        assert!(st.try_acquire_worker_slot_or_enqueue("r1", "s3").is_none());
        assert!(st.try_acquire_worker_slot_or_enqueue("r2", "s4").is_none());
        // Re-enqueuing an existing session keeps its original FIFO position without duplicates.
        assert!(st.try_acquire_worker_slot_or_enqueue("r1", "s3").is_none());
        assert_eq!(st.take_waiting_session_if_available(), None);

        assert!(slot1.release());
        assert_eq!(st.active_worker_slots(), 1);
        assert_eq!(
            st.take_waiting_session_if_available(),
            Some(("r1".into(), "s3".into()))
        );
        st.remove_waiting_session("r2", "s4");
        assert_eq!(st.take_waiting_session_if_available(), None);

        let slot3 = st
            .try_acquire_worker_slot_or_enqueue("r1", "s3")
            .expect("reacquired slot");
        assert!(st.try_acquire_worker_slot_or_enqueue("r3", "s5").is_none());
        drop(slot2);
        assert_eq!(st.active_worker_slots(), 1);
        assert_eq!(
            st.take_waiting_session_if_available(),
            Some(("r3".into(), "s5".into()))
        );
        drop(slot3);
        assert_eq!(st.active_worker_slots(), 0);
        Ok(())
    }

    #[test]
    fn schema_upgrades_128_to_129_cleans_handoff_and_pending_plan_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let fresh_dir = tempfile::tempdir()?;
        let fresh_st = State::open(fresh_dir.path())?;

        // Build a faithful schema-128 database (without board tables) containing legacy handoff and pending plan.
        drop(State::open(dir.path())?);
        let db_path = dir.path().join("workbench.sqlite");
        let db = Connection::open(&db_path)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(
            "DROP TRIGGER IF EXISTS projects_fts_bd;
             DROP TRIGGER IF EXISTS sessions_fts_bd;
             DROP TRIGGER IF EXISTS messages_fts_ai;
             DROP TRIGGER IF EXISTS messages_fts_ad;
             DROP TRIGGER IF EXISTS messages_fts_au;
             DROP TRIGGER IF EXISTS timeline_fts_ai;
             DROP TRIGGER IF EXISTS timeline_fts_ad;
             DROP TRIGGER IF EXISTS timeline_fts_au;
             DROP TRIGGER IF EXISTS timeline_outputs_fts_ai;
             DROP TRIGGER IF EXISTS timeline_outputs_fts_ad;
             DROP TRIGGER IF EXISTS timeline_outputs_fts_au;
             DROP TABLE IF EXISTS messages_fts;
             DROP TABLE IF EXISTS board_posts_fts;
             DROP TABLE IF EXISTS timeline_fts;
             DROP TABLE IF EXISTS timeline_outputs_fts;
             DROP TABLE IF EXISTS repo_memories_fts;
             DROP TABLE IF EXISTS timeline_outputs;
             DROP TABLE IF EXISTS session_observations;
             DROP TABLE IF EXISTS session_capsules;
             DROP TABLE repo_memories;
             DROP TABLE board_post_files;
             DROP TABLE board_cursors;
             DROP TABLE board_posts;
             INSERT INTO projects(root) VALUES('/repo');
             INSERT INTO sessions(id, root, goal, state, rev, plan, branch, base) VALUES
               ('s-plan', '/repo', 'legacy plan', 'draft', 0, '{\"intent\":\"plan\",\"tasks\":[{\"key\":\"k1\",\"handoff\":\"old\"}]}', 'main', 'base1'),
               ('s-tasks', '/repo', 'legacy tasks', 'artifact_ready', 1, NULL, 'main', 'base1');
             INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state) VALUES
               ('t1', 's-tasks', 'k1', '{\"key\":\"k1\",\"title\":\"A\",\"delivery\":\"d1\",\"dependsOn\":[],\"paths\":[\"a.rs\"],\"handoff\":\"old handoff\",\"workspace\":\"worktree\"}', 0, 'artifact_ready'),
               ('t2', 's-tasks', 'k2', '{\"key\":\"k2\",\"title\":\"B\",\"delivery\":\"d2\",\"dependsOn\":[\"k1\"],\"paths\":[],\"handoff\":\"\"}', 1, 'artifact_ready'),
               ('t3', 's-tasks', 'k3', '{\"key\":\"k3\",\"title\":\"C\",\"delivery\":\"d3\",\"dependsOn\":[],\"paths\":[],\"handoff\":null}', 2, 'artifact_ready'),
               ('t4', 's-tasks', 'k4', '{\"key\":\"k4\",\"title\":\"D\",\"delivery\":\"d4\",\"dependsOn\":[],\"paths\":[]}', 3, 'artifact_ready');",
        )?;
        db.pragma_update(None, "user_version", 128)?;
        drop(db);

        let st = State::open(dir.path())?;
        let table_columns = |conn: &Connection, table: &str| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let cols = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(cols)
        };
        let board_indexes = |conn: &Connection| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type='index' AND tbl_name IN ('board_posts','board_post_files','board_cursors','repo_memories') AND sql IS NOT NULL
                 ORDER BY name",
            )?;
            let names = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(names)
        };

        st.read(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_fk_clean(db)?;

            let pending_plan: Option<String> = db.query_row(
                "SELECT plan FROM sessions WHERE id='s-plan'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(pending_plan, None, "old unconfirmed plan must be cleared");

            for (id, expected_key, expected_title) in [
                ("t1", "k1", "A"),
                ("t2", "k2", "B"),
                ("t3", "k3", "C"),
                ("t4", "k4", "D"),
            ] {
                let raw: String = db.query_row(
                    "SELECT definition FROM tasks WHERE id=?",
                    [id],
                    |r| r.get(0),
                )?;
                let def: Value = serde_json::from_str(&raw)?;
                assert!(
                    def.get("handoff").is_none(),
                    "task {id} still has $.handoff: {raw}"
                );
                assert_eq!(def["key"], expected_key);
                assert_eq!(def["title"], expected_title);
            }

            fresh_st.read(|fresh_db| {
                for table in [
                    "board_posts",
                    "board_post_files",
                    "board_cursors",
                    "repo_memories",
                ] {
                    assert_eq!(
                        table_columns(db, table)?,
                        table_columns(fresh_db, table)?,
                        "column mismatch on {table} after 128->130 upgrade"
                    );
                }
                assert_eq!(board_indexes(db)?, board_indexes(fresh_db)?);
                Ok(())
            })
        })?;

        // Reopening at schema 129 must be idempotent and NOT clear a newly stored v129 plan.
        st.write_silent(|db| {
            db.execute(
                "UPDATE sessions SET plan='{\"intent\":\"plan\",\"tasks\":[]}' WHERE id='s-plan'",
                [],
            )?;
            Ok(())
        })?;
        drop(st);
        drop(fresh_st);

        let reopened = State::open(dir.path())?;
        reopened.read(|db| {
            assert_fk_clean(db)?;
            let plan: Option<String> = db.query_row(
                "SELECT plan FROM sessions WHERE id='s-plan'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(plan.as_deref(), Some("{\"intent\":\"plan\",\"tasks\":[]}"));
            Ok(())
        })
    }

    #[test]
    fn startup_recovery_preserves_sleeping_tasks_and_board_cursors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s-sleep', '/repo', 'sleep recovery', 'running', 1, 'main', 'base1')",
                [],
            )?;
            for (id, key, state, stage, ordinal) in [
                ("t-run", "k-run", "running", "执行中", 0),
                ("t-wait", "k-wait", "waiting", "等待依赖", 1),
                ("t-sleep", "k-sleep", "sleeping", "等待公告板回复", 2),
                ("t-done", "k-done", "artifact_ready", "已完成", 3),
            ] {
                db.execute(
                    "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, stage)
                     VALUES(?1, 's-sleep', ?2, '{}', ?3, ?4, ?5)",
                    params![id, key, ordinal, state, stage],
                )?;
            }
            let outcome = crate::repo::board::record_sleep_intent(
                db,
                &crate::repo::board::BoardSleepInput {
                    requirement: "s-sleep".into(),
                    task_id: "t-sleep".into(),
                    after_post_id: Some(0),
                    reason: "等待协调员确认契约".into(),
                    wait_for: vec!["coordinator".into()],
                },
            )?;
            assert!(matches!(
                outcome,
                crate::repo::board::BoardSleepOutcome::Sleeping { .. }
            ));
            Ok(())
        })?;
        drop(st);

        let restarted = State::open(dir.path())?;
        restarted.read(|db| {
            assert_fk_clean(db)?;
            let states: Vec<(String, String, String)> = db
                .prepare("SELECT id, state, stage FROM tasks WHERE requirement='s-sleep' ORDER BY ordinal")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(
                states,
                vec![
                    ("t-run".into(), "stopped".into(), "已停止".into()),
                    ("t-wait".into(), "stopped".into(), "已停止".into()),
                    ("t-sleep".into(), "sleeping".into(), "等待公告板回复".into()),
                    ("t-done".into(), "artifact_ready".into(), "已完成".into()),
                ]
            );
            let cur = crate::repo::board::cursor(db, "s-sleep", "t-sleep")?
                .expect("sleeping task cursor preserved across restart");
            assert!(cur.is_sleeping());
            assert_eq!(cur.sleep_after_post_id, Some(0));
            assert_eq!(cur.sleep_reason.as_deref(), Some("等待协调员确认契约"));
            assert_eq!(cur.sleep_wait_for, vec!["coordinator"]);
            Ok(())
        })
    }

    #[test]
    fn startup_recovery_keeps_pure_sleeping_session_running_and_starts_watchdog() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            db.execute("INSERT INTO projects(root) VALUES('/repo')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
                 ('s-pure-sleep', '/repo', 'pure sleeping recovery', 'running', 1, 'main', 'base1'),
                 ('s-mixed', '/repo', 'mixed interrupted recovery', 'running', 1, 'main', 'base1')",
                [],
            )?;
            for (id, req, key, state, stage, ordinal) in [
                ("t-pure-sleep", "s-pure-sleep", "k-sleep", "sleeping", "等待用户确认", 0),
                ("t-pure-done", "s-pure-sleep", "k-done", "artifact_ready", "已完成", 1),
                ("t-mix-run", "s-mixed", "k-run", "running", "执行中", 0),
                ("t-mix-sleep", "s-mixed", "k-msleep", "sleeping", "等待协调员", 1),
            ] {
                db.execute(
                    "INSERT INTO tasks(id, requirement, plan_key, definition, ordinal, state, stage)
                     VALUES(?1, ?2, ?3, '{}', ?4, ?5, ?6)",
                    params![id, req, key, ordinal, state, stage],
                )?;
            }
            crate::repo::board::record_sleep_intent(
                db,
                &crate::repo::board::BoardSleepInput {
                    requirement: "s-pure-sleep".into(),
                    task_id: "t-pure-sleep".into(),
                    after_post_id: Some(0),
                    reason: "等待用户补充验收要求".into(),
                    wait_for: vec!["user".into()],
                },
            )?;
            crate::repo::board::record_sleep_intent(
                db,
                &crate::repo::board::BoardSleepInput {
                    requirement: "s-mixed".into(),
                    task_id: "t-mix-sleep".into(),
                    after_post_id: Some(0),
                    reason: "等待协调员确认".into(),
                    wait_for: vec!["coordinator".into()],
                },
            )?;
            Ok(())
        })?;
        drop(st);

        let restarted = State::open(dir.path())?;
        restarted.drain("s-pure-sleep");
        assert!(
            restarted.watchdog.is_background_running(),
            "pure sleeping session recovery must arm Watchdog background takeover"
        );
        restarted.read(|db| {
            assert_fk_clean(db)?;
            let pure_state: String = db.query_row(
                "SELECT state FROM sessions WHERE id='s-pure-sleep'",
                [],
                |r| r.get(0),
            )?;
            let mixed_state: String = db.query_row(
                "SELECT state FROM sessions WHERE id='s-mixed'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(pure_state, "running");
            assert_eq!(mixed_state, "stopped");

            let pure_tasks: Vec<(String, String)> = db
                .prepare("SELECT id, state FROM tasks WHERE requirement='s-pure-sleep' ORDER BY ordinal")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(
                pure_tasks,
                vec![
                    ("t-pure-sleep".into(), "sleeping".into()),
                    ("t-pure-done".into(), "artifact_ready".into()),
                ]
            );
            let cur = crate::repo::board::cursor(db, "s-pure-sleep", "t-pure-sleep")?
                .expect("pure sleeping cursor preserved");
            assert!(cur.is_sleeping());

            let mixed_tasks: Vec<(String, String)> = db
                .prepare("SELECT id, state FROM tasks WHERE requirement='s-mixed' ORDER BY ordinal")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(
                mixed_tasks,
                vec![
                    ("t-mix-run".into(), "stopped".into()),
                    ("t-mix-sleep".into(), "sleeping".into()),
                ]
            );
            Ok(())
        })
    }

    #[test]
    fn schema_upgrades_129_to_130_is_idempotent_and_matches_fresh_schema() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let fresh_dir = tempfile::tempdir()?;
        let fresh_st = State::open(fresh_dir.path())?;

        // Build a faithful schema-129 database (board_posts without attachments, no board_post_files or repo_memories).
        drop(State::open(dir.path())?);
        let db_path = dir.path().join("workbench.sqlite");
        let db = Connection::open(&db_path)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(
            "DROP TRIGGER IF EXISTS projects_fts_bd;
             DROP TRIGGER IF EXISTS sessions_fts_bd;
             DROP TRIGGER IF EXISTS messages_fts_ai;
             DROP TRIGGER IF EXISTS messages_fts_ad;
             DROP TRIGGER IF EXISTS messages_fts_au;
             DROP TRIGGER IF EXISTS timeline_fts_ai;
             DROP TRIGGER IF EXISTS timeline_fts_ad;
             DROP TRIGGER IF EXISTS timeline_fts_au;
             DROP TRIGGER IF EXISTS timeline_outputs_fts_ai;
             DROP TRIGGER IF EXISTS timeline_outputs_fts_ad;
             DROP TRIGGER IF EXISTS timeline_outputs_fts_au;
             DROP TABLE IF EXISTS messages_fts;
             DROP TABLE IF EXISTS board_posts_fts;
             DROP TABLE IF EXISTS timeline_fts;
             DROP TABLE IF EXISTS timeline_outputs_fts;
             DROP TABLE IF EXISTS repo_memories_fts;
             DROP TABLE IF EXISTS timeline_outputs;
             DROP TABLE IF EXISTS session_observations;
             DROP TABLE IF EXISTS session_capsules;
             ALTER TABLE board_cursors DROP COLUMN last_delivered_post_id;
             DROP TABLE repo_memories;
             DROP TABLE board_post_files;
             DROP TABLE board_posts;
             CREATE TABLE board_posts(
               id INTEGER PRIMARY KEY,
               requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
               rev INTEGER NOT NULL DEFAULT 0 CHECK(rev>=0),
               author_kind TEXT NOT NULL CHECK(author_kind IN ('coordinator','worker','user','system')),
               author_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
               author_key TEXT NOT NULL CHECK(length(author_key)>0),
               author_attempt TEXT,
               kind TEXT NOT NULL CHECK(kind IN ('contract','decision','question','answer','request','handoff','blocker','status','notice')),
               body TEXT NOT NULL CHECK(length(body)>0),
               mentions TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(mentions) AND json_type(mentions)='array'),
               reply_to INTEGER REFERENCES board_posts(id) ON DELETE SET NULL,
               supersedes INTEGER REFERENCES board_posts(id) ON DELETE SET NULL,
               pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
               created_at INTEGER NOT NULL
             ) STRICT;
             CREATE INDEX board_posts_session ON board_posts(requirement,id);
             CREATE INDEX board_posts_kind ON board_posts(requirement,kind,id);
             CREATE INDEX board_posts_author_task ON board_posts(requirement,author_task_id,id) WHERE author_task_id IS NOT NULL;
             CREATE INDEX board_posts_pinned ON board_posts(requirement,id) WHERE pinned=1;
             CREATE INDEX board_posts_supersedes ON board_posts(requirement,supersedes) WHERE supersedes IS NOT NULL;
             CREATE INDEX board_posts_reply_to ON board_posts(requirement,reply_to) WHERE reply_to IS NOT NULL;
             INSERT INTO projects(root) VALUES('/repo');
             INSERT INTO sessions(id, root, goal, state, rev, plan, branch, base)
               VALUES('s129', '/repo', 'schema 129 session', 'running', 1, '{\"intent\":\"plan\",\"tasks\":[]}', 'main', 'base1');
             INSERT INTO board_posts(
               requirement, rev, author_kind, author_task_id, author_key, author_attempt,
               kind, body, mentions, reply_to, supersedes, pinned, created_at
             ) VALUES('s129', 1, 'coordinator', NULL, 'coordinator', NULL, 'contract', 'legacy v129 post', '[]', NULL, NULL, 1, 1000);",
        )?;
        db.pragma_update(None, "user_version", 129)?;
        drop(db);

        let table_columns = |conn: &Connection, table: &str| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let cols = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(cols)
        };
        let schema130_indexes = |conn: &Connection| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type='index'
                   AND tbl_name IN ('board_posts','board_post_files','board_cursors','repo_memories')
                   AND sql IS NOT NULL
                 ORDER BY name",
            )?;
            let names = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(names)
        };

        let st = State::open(dir.path())?;
        st.read(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_fk_clean(db)?;

            // Schema 129 pending plan and board posts must be preserved intact.
            let plan: Option<String> = db.query_row(
                "SELECT plan FROM sessions WHERE id='s129'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(plan.as_deref(), Some("{\"intent\":\"plan\",\"tasks\":[]}"));

            let (body, attachments): (String, String) = db.query_row(
                "SELECT body, attachments FROM board_posts WHERE requirement='s129'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(body, "legacy v129 post");
            assert_eq!(attachments, "[]");

            fresh_st.read(|fresh_db| {
                for table in [
                    "board_posts",
                    "board_post_files",
                    "board_cursors",
                    "repo_memories",
                ] {
                    assert_eq!(
                        table_columns(db, table)?,
                        table_columns(fresh_db, table)?,
                        "column mismatch on {table} after 129->130 upgrade"
                    );
                }
                assert_eq!(schema130_indexes(db)?, schema130_indexes(fresh_db)?);
                Ok(())
            })
        })?;
        drop(st);
        drop(fresh_st);

        // Simulate a repeated 129->130 migration run to prove idempotency.
        let db = Connection::open(&db_path)?;
        db.pragma_update(None, "user_version", 129)?;
        drop(db);

        let reopened = State::open(dir.path())?;
        reopened.read(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_fk_clean(db)?;
            let count: i64 = db.query_row(
                "SELECT count(*) FROM board_posts WHERE requirement='s129'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1);
            Ok(())
        })
    }

    #[test]
    fn schema_upgrades_130_to_131_is_idempotent_backfills_fts_and_matches_fresh_schema() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let fresh_dir = tempfile::tempdir()?;
        let fresh_st = State::open(fresh_dir.path())?;

        // Build a faithful schema-130 database without capsule/observation tables or FTS5 tables/triggers.
        drop(State::open(dir.path())?);
        let db_path = dir.path().join("workbench.sqlite");
        let db = Connection::open(&db_path)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(
            r#"DROP TRIGGER projects_fts_bd;
             DROP TRIGGER sessions_fts_bd;
             DROP TRIGGER messages_fts_ai;
             DROP TRIGGER messages_fts_ad;
             DROP TRIGGER messages_fts_au;
             DROP TRIGGER board_posts_fts_ai;
             DROP TRIGGER board_posts_fts_ad;
             DROP TRIGGER board_posts_fts_au;
             DROP TRIGGER timeline_fts_ai;
             DROP TRIGGER timeline_fts_ad;
             DROP TRIGGER timeline_fts_au;
             DROP TRIGGER timeline_outputs_fts_ai;
             DROP TRIGGER timeline_outputs_fts_ad;
             DROP TRIGGER timeline_outputs_fts_au;
             DROP TRIGGER repo_memories_fts_ai;
             DROP TRIGGER repo_memories_fts_ad;
             DROP TRIGGER repo_memories_fts_au;
             DROP TRIGGER session_canvases_fts_ai;
             DROP TRIGGER session_canvases_fts_ad;
             DROP TRIGGER session_canvases_fts_au;
             DROP TRIGGER session_canvases_fts_vi;
             DROP TABLE messages_fts;
             DROP TABLE board_posts_fts;
             DROP TABLE timeline_fts;
             DROP TABLE timeline_outputs_fts;
             DROP TABLE repo_memories_fts;
             DROP TABLE session_canvases_fts;
             DROP TABLE session_canvas_render_cache;
             DROP TABLE session_canvas_versions;
             DROP TABLE session_canvases;
             DROP TABLE timeline_outputs;
             DROP TABLE session_observations;
             DROP TABLE session_capsules;
             INSERT INTO projects(root) VALUES('/repo130'), ('/repo-del');
             INSERT INTO sessions(id, root, goal, state, rev, branch, base) VALUES
               ('s130', '/repo130', 'schema 130 migration test', 'running', 1, 'main', 'base1'),
               ('s-del', '/repo-del', 'session to cascade delete', 'running', 1, 'main', 'base1');
             INSERT INTO messages(requirement, role, content) VALUES
               ('s130', 'user', '排查 SQLite FTS5 trigram 中文索引问题'),
               ('s130', 'assistant', ''),
               ('s-del', 'user', '即将级联清理的会话消息');
             INSERT INTO board_posts(
               requirement, rev, author_kind, author_task_id, author_key, author_attempt,
               kind, body, mentions, reply_to, supersedes, pinned, created_at
             ) VALUES
               ('s130', 1, 'coordinator', NULL, 'coordinator', NULL, 'contract', '共享契约：启用 trigram 检索', '[]', NULL, NULL, 1, 1000),
               ('s-del', 1, 'coordinator', NULL, 'coordinator', NULL, 'notice', '即将删除的公告板帖子', '[]', NULL, NULL, 0, 1001);
             INSERT INTO timeline(requirement, task, attempt, at, event) VALUES
               ('s130', NULL, NULL, 2000, '{"kind":"verification","status":"failed","command":"cargo test","error":"assertion failed in recall_test"}'),
               ('s130', 't1', 'a1', 2001, '{"kind":"summary","text":"完成了胶囊底座初版"}'),
               ('s130', NULL, NULL, 2002, '{"kind":"usage","inputTokens":100}'),
               ('s130', NULL, NULL, 2003, '{"kind":"acp","text":"ignored acp payload"}'),
               ('s-del', NULL, NULL, 2004, '{"kind":"error","error":"待级联清理的错误日志"}');
             INSERT INTO repo_memories(
               id, root, kind, status, title, body, tags, pinned, author_kind, author_key, created_at, updated_at
             ) VALUES
               ('mem-130', '/repo130', 'architecture', 'active', 'FTS5 回查架构', '独立 FTS5 虚表配合触发器同步', '["fts5","sqlite","arr[0]","c:\\work","a,b","say\"hi"]', 1, 'user', 'user', 3000, 3000),
               ('mem-del', '/repo-del', 'pitfall', 'active', '待删仓库记忆', '删除项目时应级联清理 FTS', '["cleanup"]', 0, 'user', 'user', 3001, 3001);"#,
        )?;
        db.pragma_update(None, "user_version", 130)?;
        drop(db);

        let table_columns = |conn: &Connection, table: &str| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let cols = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(cols)
        };
        let schema131_objects = |conn: &Connection, kind: &str| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type = ?1
                   AND (name LIKE 'session_%' OR name LIKE '%_fts' OR name LIKE '%_fts_%')
                   AND sql IS NOT NULL
                 ORDER BY name",
            )?;
            let names = stmt
                .query_map([kind], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(names)
        };

        let schema131_triggers_sql = |conn: &Connection| -> Result<Vec<(String, String)>> {
            let mut stmt = conn.prepare(
                "SELECT name, sql FROM sqlite_schema
                 WHERE type = 'trigger'
                   AND (name LIKE 'session_%' OR name LIKE '%_fts' OR name LIKE '%_fts_%')
                   AND sql IS NOT NULL
                 ORDER BY name",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let name: String = r.get(0)?;
                    let sql: String = r.get(1)?;
                    let normalized = sql
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .replacen("CREATE TRIGGER IF NOT EXISTS ", "CREATE TRIGGER ", 1);
                    Ok((name, normalized))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        };

        let st = State::open(dir.path())?;
        st.read(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_eq!(SCHEMA, 135);
            assert_fk_clean(db)?;

            fresh_st.read(|fresh_db| {
                for table in [
                    "session_capsules",
                    "session_observations",
                    "timeline_outputs",
                    "messages_fts",
                    "board_posts_fts",
                    "timeline_fts",
                    "timeline_outputs_fts",
                    "repo_memories_fts",
                ] {
                    assert_eq!(
                        table_columns(db, table)?,
                        table_columns(fresh_db, table)?,
                        "column mismatch on {table} after 130->131 upgrade"
                    );
                }
                for obj_type in ["table", "index", "trigger"] {
                    assert_eq!(
                        schema131_objects(db, obj_type)?,
                        schema131_objects(fresh_db, obj_type)?,
                        "sqlite_schema {obj_type} mismatch after 130->131 upgrade"
                    );
                }
                assert_eq!(
                    schema131_triggers_sql(db)?,
                    schema131_triggers_sql(fresh_db)?,
                    "trigger SQL mismatch between fresh schema and 130->131 upgraded schema"
                );
                Ok(())
            })?;

            // Verify backfill counts (empty message and non-text timeline kinds excluded).
            let msg_fts: i64 = db.query_row("SELECT count(*) FROM messages_fts", [], |r| r.get(0))?;
            assert_eq!(msg_fts, 2);
            let post_fts: i64 =
                db.query_row("SELECT count(*) FROM board_posts_fts", [], |r| r.get(0))?;
            assert_eq!(post_fts, 2);
            let tl_fts: i64 = db.query_row("SELECT count(*) FROM timeline_fts", [], |r| r.get(0))?;
            assert_eq!(tl_fts, 3);
            let mem_fts: i64 =
                db.query_row("SELECT count(*) FROM repo_memories_fts", [], |r| r.get(0))?;
            assert_eq!(mem_fts, 2);

            // Verify FTS5 MATCH works immediately after backfill, including special-character tags.
            let matched_msg: i64 = db.query_row(
                "SELECT count(*) FROM messages_fts WHERE requirement='s130' AND messages_fts MATCH '\"中文索引\"'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(matched_msg, 1);
            let matched_tl: i64 = db.query_row(
                "SELECT count(*) FROM timeline_fts WHERE requirement='s130' AND timeline_fts MATCH '\"recall_test\"'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(matched_tl, 1);
            for expr in [
                "\"sqlite\"",
                "\"arr[0]\"",
                r#""c:\work""#,
                "\"a,b\"",
                "\"say\"\"hi\"",
            ] {
                let matched_mem: i64 = db.query_row(
                    "SELECT count(*) FROM repo_memories_fts WHERE root='/repo130' AND repo_memories_fts MATCH ?1",
                    [expr],
                    |r| r.get(0),
                )?;
                assert_eq!(matched_mem, 1, "expected backfilled tag match for {expr}");
            }
            Ok(())
        })?;

        // Insert capsule + observation rows, then re-run 130->131 migration to prove idempotency.
        st.write_silent(|db| {
            db.execute(
                "INSERT INTO session_capsules(requirement,version,watermark_message_id,watermark_post_id,watermark_timeline_id,source,capsule,updated_at)
                 VALUES('s130',1,1,1,2,'deterministic','{\"goal\":\"ok\"}',5000)",
                [],
            )?;
            db.execute(
                "INSERT INTO session_observations(requirement,kind,priority,source_type,source_ref,content,created_at)
                 VALUES('s130','decision','high','manual','m1','保留既有观察',5001)",
                [],
            )?;
            Ok(())
        })?;
        drop(st);
        drop(fresh_st);

        let db = Connection::open(&db_path)?;
        db.pragma_update(None, "user_version", 130)?;
        drop(db);

        let reopened = State::open(dir.path())?;
        reopened.write_silent(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_fk_clean(db)?;

            // Counts remain identical after repeated migration (no duplicates).
            let msg_fts: i64 = db.query_row("SELECT count(*) FROM messages_fts", [], |r| r.get(0))?;
            assert_eq!(msg_fts, 2);
            let post_fts: i64 =
                db.query_row("SELECT count(*) FROM board_posts_fts", [], |r| r.get(0))?;
            assert_eq!(post_fts, 2);
            let tl_fts: i64 = db.query_row("SELECT count(*) FROM timeline_fts", [], |r| r.get(0))?;
            assert_eq!(tl_fts, 3);
            let mem_fts: i64 =
                db.query_row("SELECT count(*) FROM repo_memories_fts", [], |r| r.get(0))?;
            assert_eq!(mem_fts, 2);

            let caps: i64 =
                db.query_row("SELECT count(*) FROM session_capsules WHERE requirement='s130'", [], |r| r.get(0))?;
            assert_eq!(caps, 1);
            let obs: i64 = db.query_row(
                "SELECT count(*) FROM session_observations WHERE requirement='s130'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(obs, 1);

            // Verify repo_memories_fts triggers (insert + update) preserve special-character tags.
            db.execute(
                r#"INSERT INTO repo_memories(
                     id, root, kind, status, title, body, tags, pinned, author_kind, author_key, created_at, updated_at
                   ) VALUES('mem-trig', '/repo130', 'convention', 'active', '触发器标签测试', '正文', '["vec[1]","d:\\tmp"]', 0, 'user', 'user', 4000, 4000)"#,
                [],
            )?;
            let matched_ins: i64 = db.query_row(
                r#"SELECT count(*) FROM repo_memories_fts WHERE root='/repo130' AND repo_memories_fts MATCH '"d:\tmp"'"#,
                [],
                |r| r.get(0),
            )?;
            assert_eq!(matched_ins, 1);

            db.execute(
                r#"UPDATE repo_memories SET tags = '["x,y","q\"r"]' WHERE id = 'mem-trig'"#,
                [],
            )?;
            let old_tag: i64 = db.query_row(
                r#"SELECT count(*) FROM repo_memories_fts WHERE root='/repo130' AND repo_memories_fts MATCH '"d:\tmp"'"#,
                [],
                |r| r.get(0),
            )?;
            let new_tag: i64 = db.query_row(
                r#"SELECT count(*) FROM repo_memories_fts WHERE root='/repo130' AND repo_memories_fts MATCH '"x,y"'"#,
                [],
                |r| r.get(0),
            )?;
            assert_eq!((old_tag, new_tag), (0, 1));
            db.execute("DELETE FROM repo_memories WHERE id = 'mem-trig'", [])?;

            // Cascade delete of session cleans messages_fts / board_posts_fts / timeline_fts,
            // and project delete cleans repo_memories_fts.
            db.execute("DELETE FROM sessions WHERE id='s-del'", [])?;
            db.execute("DELETE FROM projects WHERE root='/repo-del'", [])?;
            assert_fk_clean(db)?;

            let rem_msg: i64 = db.query_row(
                "SELECT count(*) FROM messages_fts WHERE requirement='s-del'",
                [],
                |r| r.get(0),
            )?;
            let rem_post: i64 = db.query_row(
                "SELECT count(*) FROM board_posts_fts WHERE requirement='s-del'",
                [],
                |r| r.get(0),
            )?;
            let rem_tl: i64 = db.query_row(
                "SELECT count(*) FROM timeline_fts WHERE requirement='s-del'",
                [],
                |r| r.get(0),
            )?;
            let rem_mem: i64 = db.query_row(
                "SELECT count(*) FROM repo_memories_fts WHERE root='/repo-del'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!((rem_msg, rem_post, rem_tl, rem_mem), (0, 0, 0, 0));
            Ok(())
        })
    }

    #[test]
    fn startup_initializes_native_queue_tables_and_messages_interrupted_idempotently() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let fresh_dir = tempfile::tempdir()?;
        let fresh_st = State::open(fresh_dir.path())?;

        // Build a pre-migration schema-132 database lacking messages.interrupted and native_queued_* tables.
        drop(State::open(dir.path())?);
        let db_path = dir.path().join("workbench.sqlite");
        let db = Connection::open(&db_path)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(
            "DROP TABLE native_queued_files;
             DROP TABLE native_queued_messages;
             ALTER TABLE messages DROP COLUMN interrupted;
             INSERT INTO projects(root) VALUES('/repo-nq');
             INSERT INTO sessions(id, root, goal, state, rev, branch, base)
               VALUES('s-nq', '/repo-nq', 'native session', 'draft', 0, 'main', 'base1');
             INSERT INTO messages(requirement, role, content)
               VALUES('s-nq', 'user', 'legacy message');",
        )?;
        drop(db);

        let table_columns = |conn: &Connection, table: &str| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let cols = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(cols)
        };
        let queue_indexes = |conn: &Connection| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type='index'
                   AND tbl_name IN ('native_queued_messages','native_queued_files')
                   AND sql IS NOT NULL
                 ORDER BY name",
            )?;
            let names = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(names)
        };

        let st = State::open(dir.path())?;
        st.write_silent(|db| {
            assert_fk_clean(db)?;
            let interrupted: i64 = db.query_row(
                "SELECT interrupted FROM messages WHERE requirement='s-nq'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(interrupted, 0, "legacy message must default interrupted=0");

            fresh_st.read(|fresh_db| {
                for table in ["messages", "native_queued_messages", "native_queued_files"] {
                    assert_eq!(
                        table_columns(db, table)?,
                        table_columns(fresh_db, table)?,
                        "column mismatch on {table}"
                    );
                }
                assert_eq!(queue_indexes(db)?, queue_indexes(fresh_db)?);
                Ok(())
            })?;

            // Verify FK cascade deletes from native_queued_messages and sessions.
            db.execute(
                "INSERT INTO native_queued_messages(requirement, content, attachments, created_at)
                 VALUES('s-nq', 'q1', '[]', 100), ('s-nq', 'q2', '[]', 101)",
                [],
            )?;
            let (q1, q2): (i64, i64) = (
                db.query_row(
                    "SELECT id FROM native_queued_messages WHERE content='q1'",
                    [],
                    |r| r.get(0),
                )?,
                db.query_row(
                    "SELECT id FROM native_queued_messages WHERE content='q2'",
                    [],
                    |r| r.get(0),
                )?,
            );
            db.execute(
                "INSERT INTO native_queued_files(id, queue_id, requirement, name, mime, content)
                 VALUES('f1', ?1, 's-nq', 'a.txt', 'text/plain', 'aaa'),
                       ('f2', ?2, 's-nq', 'b.txt', 'text/plain', 'bbb')",
                params![q1, q2],
            )?;
            db.execute("DELETE FROM native_queued_messages WHERE id=?1", [q1])?;
            let f1_rem: i64 = db.query_row(
                "SELECT count(*) FROM native_queued_files WHERE id='f1'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(f1_rem, 0, "deleting queued message must cascade queued files");

            db.execute("DELETE FROM sessions WHERE id='s-nq'", [])?;
            let q_rem: i64 = db.query_row(
                "SELECT count(*) FROM native_queued_messages WHERE requirement='s-nq'",
                [],
                |r| r.get(0),
            )?;
            let f_rem: i64 = db.query_row(
                "SELECT count(*) FROM native_queued_files WHERE requirement='s-nq'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!((q_rem, f_rem), (0, 0), "deleting session must cascade queue");
            assert_fk_clean(db)?;
            Ok(())
        })?;
        drop(st);
        drop(fresh_st);

        let reopened = State::open(dir.path())?;
        reopened.read(assert_fk_clean)
    }

    #[test]
    fn schema_upgrades_133_and_134_to_135_preserves_canvases_and_fts_triggers() -> Result<()> {
        let fresh_dir = tempfile::tempdir()?;
        let fresh_st = State::open(fresh_dir.path())?;

        let canvas_objects = |conn: &Connection, kind: &str| -> Result<Vec<String>> {
            let mut stmt = conn.prepare(
                "SELECT name FROM sqlite_schema
                 WHERE type = ?1
                   AND name LIKE 'session_canvas%'
                   AND sql IS NOT NULL
                 ORDER BY name",
            )?;
            let names = stmt
                .query_map([kind], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(names)
        };
        let canvas_triggers_sql = |conn: &Connection| -> Result<Vec<(String, String)>> {
            let mut stmt = conn.prepare(
                "SELECT name, sql FROM sqlite_schema
                 WHERE type = 'trigger'
                   AND name LIKE 'session_canvases_fts_%'
                   AND sql IS NOT NULL
                 ORDER BY name",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let name: String = r.get(0)?;
                    let sql: String = r.get(1)?;
                    Ok((name, sql.split_whitespace().collect::<Vec<_>>().join(" ")))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        };

        for initial_version in [133_i64, 134_i64] {
            let dir = tempfile::tempdir()?;
            drop(State::open(dir.path())?);
            let db_path = dir.path().join("workbench.sqlite");
            let db = Connection::open(&db_path)?;
            db.pragma_update(None, "foreign_keys", true)?;
            db.execute_batch(
                r#"DROP TRIGGER session_canvases_fts_vi;
                 DROP TABLE session_canvas_render_cache;
                 DROP TABLE session_canvas_versions;
                 DROP TABLE session_canvases;
                 DELETE FROM session_canvases_fts;
                 CREATE TABLE session_canvases(
                     id TEXT PRIMARY KEY,
                     root TEXT NOT NULL REFERENCES projects(root) ON DELETE CASCADE,
                     requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                     slug TEXT NOT NULL CHECK(length(slug)>0),
                     title TEXT NOT NULL CHECK(length(title)>0),
                     kind TEXT NOT NULL CHECK(kind IN ('markdown','code','svg','chart','mermaid','html')),
                     language TEXT,
                     current_version INTEGER NOT NULL DEFAULT 1 CHECK(current_version>=1),
                     pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
                     archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
                     created_by_kind TEXT NOT NULL CHECK(created_by_kind IN ('coordinator','native','worker','user')),
                     created_by_key TEXT NOT NULL CHECK(length(created_by_key)>0),
                     source_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
                     created_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL,
                     UNIQUE(requirement,slug)
                 ) STRICT;
                 CREATE INDEX session_canvases_session ON session_canvases(requirement,archived,pinned DESC,updated_at DESC);
                 CREATE INDEX session_canvases_root ON session_canvases(root,requirement,updated_at DESC);
                 CREATE TABLE session_canvas_versions(
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     canvas_id TEXT NOT NULL REFERENCES session_canvases(id) ON DELETE CASCADE,
                     version INTEGER NOT NULL CHECK(version>=1),
                     content TEXT NOT NULL,
                     content_encoding TEXT NOT NULL DEFAULT 'plain' CHECK(content_encoding IN ('plain','deflate_base64')),
                     content_sha256 TEXT NOT NULL CHECK(length(content_sha256)>0),
                     change_note TEXT,
                     author_kind TEXT NOT NULL CHECK(author_kind IN ('coordinator','native','worker','user')),
                     author_key TEXT NOT NULL CHECK(length(author_key)>0),
                     author_attempt TEXT,
                     created_at INTEGER NOT NULL,
                     UNIQUE(canvas_id,version)
                 ) STRICT;
                 CREATE INDEX session_canvas_versions_canvas ON session_canvas_versions(canvas_id,version DESC);
                 CREATE TABLE session_canvas_render_cache(
                     cache_key TEXT PRIMARY KEY,
                     canvas_id TEXT NOT NULL REFERENCES session_canvases(id) ON DELETE CASCADE,
                     version INTEGER NOT NULL CHECK(version>=1),
                     theme TEXT NOT NULL CHECK(theme IN ('light','dark')),
                     svg TEXT NOT NULL CHECK(length(svg)>0),
                     updated_at INTEGER NOT NULL
                 ) STRICT;
                 CREATE INDEX session_canvas_render_cache_canvas ON session_canvas_render_cache(canvas_id,version,theme);
                 CREATE TRIGGER session_canvases_fts_ai AFTER INSERT ON session_canvases BEGIN
                     INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
                     VALUES(NEW.id,NEW.requirement,NEW.title,NEW.slug,'');
                 END;
                 CREATE TRIGGER session_canvases_fts_ad AFTER DELETE ON session_canvases BEGIN
                     DELETE FROM session_canvases_fts WHERE canvas_id=OLD.id;
                 END;
                 CREATE TRIGGER session_canvases_fts_au AFTER UPDATE OF requirement,title,slug,current_version ON session_canvases BEGIN
                     DELETE FROM session_canvases_fts WHERE canvas_id=OLD.id;
                     INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
                     VALUES(
                         NEW.id,NEW.requirement,NEW.title,NEW.slug,
                         coalesce((SELECT content FROM session_canvas_versions WHERE canvas_id=NEW.id AND version=NEW.current_version AND content_encoding='plain'), '')
                     );
                 END;
                 CREATE TRIGGER session_canvases_fts_vi AFTER INSERT ON session_canvas_versions BEGIN
                     DELETE FROM session_canvases_fts
                     WHERE canvas_id=NEW.canvas_id
                       AND EXISTS(SELECT 1 FROM session_canvases WHERE id=NEW.canvas_id AND current_version=NEW.version);
                     INSERT INTO session_canvases_fts(canvas_id,requirement,title,slug,body)
                     SELECT c.id,c.requirement,c.title,c.slug,
                         CASE WHEN NEW.content_encoding='plain' THEN NEW.content ELSE '' END
                     FROM session_canvases c
                     WHERE c.id=NEW.canvas_id AND c.current_version=NEW.version;
                 END;
                 INSERT INTO projects(root) VALUES('/repo135');
                 INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                   VALUES('s135', '/repo135', 'canvas 135 migration', 'draft', 0, 'main', 'base1');
                 INSERT INTO session_canvases(
                     id, root, requirement, slug, title, kind, language, current_version,
                     pinned, archived, created_by_kind, created_by_key, source_message_id, created_at, updated_at
                 ) VALUES(
                     'c-legacy', '/repo135', 's135', 'legacy-doc', '旧版画布', 'markdown', NULL, 1,
                     0, 0, 'user', 'user', NULL, 1000, 1000
                 );
                 INSERT INTO session_canvas_versions(
                     canvas_id, version, content, content_encoding, content_sha256,
                     change_note, author_kind, author_key, author_attempt, created_at
                 ) VALUES(
                     'c-legacy', 1, 'CanvasMigrateLegacyToken135', 'plain', 'sha-legacy',
                     NULL, 'user', 'user', NULL, 1000
                 );
                 INSERT INTO session_canvas_render_cache(cache_key, canvas_id, version, theme, svg, updated_at)
                   VALUES('ck-legacy', 'c-legacy', 1, 'light', '<svg/>', 1000);"#,
            )?;
            if initial_version == 133 {
                db.execute_batch(
                    "ALTER TABLE sessions ADD COLUMN read_only INTEGER NOT NULL DEFAULT 0;",
                )?;
            }
            db.pragma_update(None, "user_version", initial_version)?;
            drop(db);

            let st = State::open(dir.path())?;
            st.write_silent(|db| {
                let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
                assert_eq!(ver, SCHEMA);
                assert_fk_clean(db)?;

                fresh_st.read(|fresh_db| {
                    for obj_type in ["table", "index", "trigger"] {
                        assert_eq!(
                            canvas_objects(db, obj_type)?,
                            canvas_objects(fresh_db, obj_type)?,
                            "canvas {obj_type} mismatch after {initial_version}->135"
                        );
                    }
                    assert_eq!(
                        canvas_triggers_sql(db)?,
                        canvas_triggers_sql(fresh_db)?,
                        "canvas trigger SQL mismatch after {initial_version}->135"
                    );
                    Ok(())
                })?;

                // Existing canvas, version, render cache, and FTS entry survived rebuild.
                let cache_cnt: i64 = db.query_row(
                    "SELECT count(*) FROM session_canvas_render_cache WHERE cache_key='ck-legacy'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(cache_cnt, 1);
                let legacy_fts: i64 = db.query_row(
                    "SELECT count(*) FROM session_canvases_fts WHERE canvas_id='c-legacy' AND session_canvases_fts MATCH '\"CanvasMigrateLegacyToken135\"'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(legacy_fts, 1);

                // New react and vue kinds are accepted and session_canvases_fts_vi indexes their versions.
                for (id, slug, kind, token) in [
                    ("c-react", "demo-react", "react", "ReactCanvasToken135"),
                    ("c-vue", "demo-vue", "vue", "VueCanvasToken135"),
                ] {
                    db.execute(
                        "INSERT INTO session_canvases(
                            id, root, requirement, slug, title, kind, language, current_version,
                            pinned, archived, created_by_kind, created_by_key, source_message_id, created_at, updated_at
                         ) VALUES(?1, '/repo135', 's135', ?2, ?2, ?3, NULL, 1, 0, 0, 'user', 'user', NULL, 2000, 2000)",
                        params![id, slug, kind],
                    )?;
                    db.execute(
                        "INSERT INTO session_canvas_versions(
                            canvas_id, version, content, content_encoding, content_sha256,
                            change_note, author_kind, author_key, author_attempt, created_at
                         ) VALUES(?1, 1, ?2, 'plain', 'sha-new', NULL, 'user', 'user', NULL, 2000)",
                        params![id, token],
                    )?;
                    let hits: i64 = db.query_row(
                        "SELECT count(*) FROM session_canvases_fts WHERE canvas_id=?1 AND session_canvases_fts MATCH ?2",
                        params![id, format!("\"{token}\"")],
                        |r| r.get(0),
                    )?;
                    assert_eq!(hits, 1, "expected FTS trigger indexing for {kind} canvas");
                }
                assert_fk_clean(db)?;
                Ok(())
            })?;
            drop(st);

            // Idempotency check: repeating the upgrade from initial_version preserves all rows without duplicating FTS.
            let db = Connection::open(&db_path)?;
            db.pragma_update(None, "user_version", initial_version)?;
            drop(db);

            let reopened = State::open(dir.path())?;
            reopened.read(|db| {
                let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
                assert_eq!(ver, SCHEMA);
                assert_fk_clean(db)?;
                let total_canvases: i64 =
                    db.query_row("SELECT count(*) FROM session_canvases", [], |r| r.get(0))?;
                let total_fts: i64 = db.query_row(
                    "SELECT count(*) FROM session_canvases_fts",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!((total_canvases, total_fts), (3, 3));
                Ok(())
            })?;
        }

        // Partial schema-134 DB with legacy session_canvases but missing sibling canvas tables.
        let partial_dir = tempfile::tempdir()?;
        drop(State::open(partial_dir.path())?);
        let partial_path = partial_dir.path().join("workbench.sqlite");
        let db = Connection::open(&partial_path)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(
            r#"DROP TRIGGER session_canvases_fts_vi;
             DROP TABLE session_canvas_render_cache;
             DROP TABLE session_canvas_versions;
             DROP TABLE session_canvases_fts;
             DROP TABLE session_canvases;
             CREATE TABLE session_canvases(
                 id TEXT PRIMARY KEY,
                 root TEXT NOT NULL REFERENCES projects(root) ON DELETE CASCADE,
                 requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                 slug TEXT NOT NULL CHECK(length(slug)>0),
                 title TEXT NOT NULL CHECK(length(title)>0),
                 kind TEXT NOT NULL CHECK(kind IN ('markdown','code','svg','chart','mermaid','html')),
                 language TEXT,
                 current_version INTEGER NOT NULL DEFAULT 1 CHECK(current_version>=1),
                 pinned INTEGER NOT NULL DEFAULT 0 CHECK(pinned IN (0,1)),
                 archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
                 created_by_kind TEXT NOT NULL CHECK(created_by_kind IN ('coordinator','native','worker','user')),
                 created_by_key TEXT NOT NULL CHECK(length(created_by_key)>0),
                 source_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
                 created_at INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL,
                 UNIQUE(requirement,slug)
             ) STRICT;"#,
        )?;
        db.pragma_update(None, "user_version", 134)?;
        drop(db);

        let partial_st = State::open(partial_dir.path())?;
        partial_st.write_silent(|db| {
            let ver: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
            assert_eq!(ver, SCHEMA);
            assert_fk_clean(db)?;
            fresh_st.read(|fresh_db| {
                for obj_type in ["table", "index", "trigger"] {
                    assert_eq!(
                        canvas_objects(db, obj_type)?,
                        canvas_objects(fresh_db, obj_type)?,
                        "partial 134->135 canvas {obj_type} mismatch"
                    );
                }
                assert_eq!(canvas_triggers_sql(db)?, canvas_triggers_sql(fresh_db)?);
                Ok(())
            })?;
            db.execute("INSERT INTO projects(root) VALUES('/repo-partial')", [])?;
            db.execute(
                "INSERT INTO sessions(id, root, goal, state, rev, branch, base)
                 VALUES('s-partial', '/repo-partial', 'partial 134', 'draft', 0, 'main', 'base1')",
                [],
            )?;
            db.execute(
                "INSERT INTO session_canvases(
                    id, root, requirement, slug, title, kind, language, current_version,
                    pinned, archived, created_by_kind, created_by_key, source_message_id, created_at, updated_at
                 ) VALUES('c-partial', '/repo-partial', 's-partial', 'p-react', 'p', 'react', NULL, 1, 0, 0, 'user', 'user', NULL, 1, 1)",
                [],
            )?;
            Ok(())
        })
    }
}
