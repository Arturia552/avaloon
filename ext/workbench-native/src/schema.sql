CREATE TABLE sequence(n INTEGER NOT NULL) STRICT;
INSERT INTO sequence VALUES(0);
CREATE TABLE projects(root TEXT PRIMARY KEY) STRICT;

CREATE TABLE sessions(
    id TEXT PRIMARY KEY, root TEXT NOT NULL REFERENCES projects(root), goal TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'draft', rev INTEGER NOT NULL DEFAULT 0,
    analyzing INTEGER NOT NULL DEFAULT 0, analysis TEXT, plan TEXT, question TEXT, error TEXT,
    branch TEXT NOT NULL, base TEXT NOT NULL, candidate TEXT, dir TEXT,
    lead_config TEXT NOT NULL DEFAULT '{"provider":"codex","model":null,"effort":null}',
    worker_config TEXT NOT NULL DEFAULT '{"provider":"codex","model":null,"effort":null}',
    candidate_run TEXT, reviewer_enabled INTEGER NOT NULL DEFAULT 0,
    handoff_to_pc TEXT, handoff_from_pc TEXT,
    analysis_started_at INTEGER,
    read_only INTEGER NOT NULL DEFAULT 0,
    reviewer_config TEXT,
    skip_module_verification INTEGER NOT NULL DEFAULT 0,
    skip_full_verification INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX sessions_root ON sessions(root);

CREATE TABLE messages(
    id INTEGER PRIMARY KEY, requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    role TEXT NOT NULL, content TEXT NOT NULL, attachments TEXT NOT NULL DEFAULT '[]',
    discussion TEXT, author_device TEXT, author_name TEXT, target_task_id TEXT, delivery_status TEXT,
    delivery_attempt TEXT, task_instruction TEXT, delivery_seq INTEGER, analysis_state TEXT,
    created_at INTEGER, analysis_duration_ms INTEGER, analysis_steps TEXT, correction TEXT
) STRICT;
CREATE INDEX messages_session ON messages(requirement,id);
CREATE INDEX messages_target ON messages(requirement,target_task_id,delivery_status) WHERE target_task_id IS NOT NULL;
CREATE INDEX messages_delivery_seq ON messages(requirement,delivery_seq) WHERE delivery_seq IS NOT NULL;
CREATE INDEX messages_pending_analysis ON messages(requirement,id) WHERE analysis_state IS NOT NULL;

CREATE TABLE tasks(
    id TEXT PRIMARY KEY, requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    source INTEGER REFERENCES messages(id), plan_key TEXT NOT NULL, definition TEXT NOT NULL,
    ordinal INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'waiting', enabled INTEGER NOT NULL DEFAULT 1,
    stage TEXT NOT NULL DEFAULT '等待依赖', current_attempt TEXT, artifact TEXT, dir TEXT, error TEXT,
    created_at INTEGER NOT NULL DEFAULT 0, fresh_session INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX active_key ON tasks(requirement,plan_key) WHERE enabled=1;

CREATE TABLE task_runs(
    attempt TEXT PRIMARY KEY, task TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    thread TEXT NOT NULL, untracked TEXT NOT NULL, inputs TEXT NOT NULL, expected_head TEXT,
    usage TEXT, provider TEXT NOT NULL DEFAULT 'codex', model_override INTEGER NOT NULL DEFAULT 0,
    effort_override INTEGER NOT NULL DEFAULT 0, session_model TEXT
) STRICT;
CREATE INDEX task_runs_thread ON task_runs(provider,thread);

CREATE TABLE worktrees(id TEXT PRIMARY KEY,requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,dir TEXT NOT NULL,base TEXT NOT NULL,task TEXT,artifact TEXT) STRICT;
CREATE TABLE integration_results(
    fingerprint TEXT NOT NULL, resolution TEXT NOT NULL, head TEXT NOT NULL, checksum TEXT NOT NULL,
    worktree TEXT REFERENCES worktrees(id) ON UPDATE CASCADE ON DELETE CASCADE,
    expires_at INTEGER, PRIMARY KEY(fingerprint,resolution)
) STRICT;
CREATE INDEX integration_worktree ON integration_results(worktree);

CREATE TABLE timeline(id INTEGER PRIMARY KEY,requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,task TEXT,attempt TEXT,at INTEGER NOT NULL,event TEXT NOT NULL) STRICT;
CREATE INDEX timeline_session ON timeline(requirement,id);
CREATE INDEX timeline_verification ON timeline(requirement,id DESC)
    WHERE json_extract(event,'$.kind')='verification';
CREATE INDEX timeline_conflict_resolved ON timeline(requirement,id DESC)
    WHERE task IS NULL AND json_extract(event,'$.kind')='conflict_resolved';
CREATE TABLE receipts(id TEXT PRIMARY KEY,request TEXT NOT NULL,owner TEXT NOT NULL) STRICT;
CREATE TABLE composer_predict_config(
    id INTEGER PRIMARY KEY CHECK(id=1),
    enabled INTEGER NOT NULL DEFAULT 1,
    model_config TEXT
) STRICT;
INSERT INTO composer_predict_config(id,enabled,model_config) VALUES(1,1,NULL);
