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
    created_at INTEGER NOT NULL,
    attachments TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(attachments) AND json_type(attachments)='array')
) STRICT;
CREATE INDEX board_posts_session ON board_posts(requirement,id);
CREATE INDEX board_posts_kind ON board_posts(requirement,kind,id);
CREATE INDEX board_posts_author_task ON board_posts(requirement,author_task_id,id) WHERE author_task_id IS NOT NULL;
CREATE INDEX board_posts_pinned ON board_posts(requirement,id) WHERE pinned=1;
CREATE INDEX board_posts_supersedes ON board_posts(requirement,supersedes) WHERE supersedes IS NOT NULL;
CREATE INDEX board_posts_reply_to ON board_posts(requirement,reply_to) WHERE reply_to IS NOT NULL;

CREATE TABLE board_post_files(
    id TEXT PRIMARY KEY,
    post_id INTEGER NOT NULL REFERENCES board_posts(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK(length(name)>0),
    mime TEXT NOT NULL CHECK(length(mime)>0),
    bytes INTEGER NOT NULL DEFAULT 0 CHECK(bytes>=0),
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX board_post_files_post ON board_post_files(post_id);

CREATE TABLE board_cursors(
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
    last_delivered_post_id INTEGER NOT NULL DEFAULT 0 CHECK(last_delivered_post_id>=0),
    PRIMARY KEY(requirement,task_id)
) STRICT;
CREATE INDEX board_cursors_sleeping ON board_cursors(requirement,task_id) WHERE sleep_after_post_id IS NOT NULL;

CREATE TABLE repo_memories(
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
CREATE INDEX repo_memories_root_status ON repo_memories(root,status,pinned DESC,updated_at DESC);
CREATE INDEX repo_memories_root_kind ON repo_memories(root,kind,updated_at DESC);
CREATE INDEX repo_memories_supersedes ON repo_memories(root,supersedes_id) WHERE supersedes_id IS NOT NULL;
CREATE INDEX repo_memories_source_post ON repo_memories(source_post_id) WHERE source_post_id IS NOT NULL;
