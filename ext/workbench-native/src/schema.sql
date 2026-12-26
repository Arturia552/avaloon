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
    created_at INTEGER, analysis_duration_ms INTEGER, analysis_steps TEXT, correction TEXT,
    interrupted INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX messages_session ON messages(requirement,id);
CREATE INDEX messages_target ON messages(requirement,target_task_id,delivery_status) WHERE target_task_id IS NOT NULL;
CREATE INDEX messages_delivery_seq ON messages(requirement,delivery_seq) WHERE delivery_seq IS NOT NULL;
CREATE INDEX messages_pending_analysis ON messages(requirement,id) WHERE analysis_state IS NOT NULL;

CREATE TABLE native_queued_messages(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    content TEXT NOT NULL,
    attachments TEXT NOT NULL DEFAULT '[]',
    author_device TEXT,
    author_name TEXT,
    created_at INTEGER NOT NULL,
    target_task_id TEXT
) STRICT;
CREATE INDEX native_queued_messages_session ON native_queued_messages(requirement,id);

CREATE TABLE native_queued_files(
    id TEXT PRIMARY KEY,
    queue_id INTEGER NOT NULL REFERENCES native_queued_messages(id) ON DELETE CASCADE,
    requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    mime TEXT NOT NULL,
    content TEXT NOT NULL
) STRICT;
CREATE INDEX native_queued_files_queue ON native_queued_files(queue_id);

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
CREATE TABLE timeline_outputs(
    timeline_id INTEGER PRIMARY KEY REFERENCES timeline(id) ON DELETE CASCADE,
    requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    content TEXT NOT NULL CHECK(length(content)>0),
    created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX timeline_outputs_session ON timeline_outputs(requirement,timeline_id);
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

CREATE TABLE session_capsules(
    requirement TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    version INTEGER NOT NULL DEFAULT 1,
    watermark_message_id INTEGER NOT NULL DEFAULT 0,
    watermark_post_id INTEGER NOT NULL DEFAULT 0,
    watermark_timeline_id INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL CHECK(source IN ('deterministic','prefixed_handoff','reflector')),
    capsule TEXT NOT NULL CHECK(json_valid(capsule)),
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE session_observations(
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
CREATE INDEX session_observations_active ON session_observations(requirement,id) WHERE superseded_by_capsule_version IS NULL;
CREATE INDEX session_observations_source ON session_observations(requirement,source_type,source_ref) WHERE source_ref IS NOT NULL;

CREATE VIRTUAL TABLE messages_fts USING fts5(
    message_id UNINDEXED,
    requirement UNINDEXED,
    content,
    tokenize='trigram'
);
CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages WHEN length(NEW.content) > 0 BEGIN
    INSERT INTO messages_fts(rowid,message_id,requirement,content)
    VALUES(NEW.id,NEW.id,NEW.requirement,NEW.content);
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
    DELETE FROM messages_fts WHERE rowid=OLD.id;
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE OF requirement,content ON messages BEGIN
    DELETE FROM messages_fts WHERE rowid=OLD.id;
    INSERT INTO messages_fts(rowid,message_id,requirement,content)
    SELECT NEW.id,NEW.id,NEW.requirement,NEW.content WHERE length(NEW.content) > 0;
END;

CREATE VIRTUAL TABLE board_posts_fts USING fts5(
    post_id UNINDEXED,
    requirement UNINDEXED,
    body,
    tokenize='trigram'
);
CREATE TRIGGER board_posts_fts_ai AFTER INSERT ON board_posts BEGIN
    INSERT INTO board_posts_fts(rowid,post_id,requirement,body)
    VALUES(NEW.id,NEW.id,NEW.requirement,NEW.body);
END;
CREATE TRIGGER board_posts_fts_ad AFTER DELETE ON board_posts BEGIN
    DELETE FROM board_posts_fts WHERE rowid=OLD.id;
END;
CREATE TRIGGER board_posts_fts_au AFTER UPDATE OF requirement,body ON board_posts BEGIN
    DELETE FROM board_posts_fts WHERE rowid=OLD.id;
    INSERT INTO board_posts_fts(rowid,post_id,requirement,body)
    VALUES(NEW.id,NEW.id,NEW.requirement,NEW.body);
END;

CREATE VIRTUAL TABLE timeline_fts USING fts5(
    timeline_id UNINDEXED,
    requirement UNINDEXED,
    kind UNINDEXED,
    text,
    tokenize='trigram'
);
CREATE TRIGGER timeline_fts_ai AFTER INSERT ON timeline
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
CREATE TRIGGER timeline_fts_ad AFTER DELETE ON timeline BEGIN
    DELETE FROM timeline_fts WHERE rowid=OLD.id;
    DELETE FROM timeline_outputs_fts WHERE rowid=OLD.id;
END;
CREATE TRIGGER timeline_fts_au AFTER UPDATE OF requirement,event ON timeline BEGIN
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

CREATE VIRTUAL TABLE timeline_outputs_fts USING fts5(
    timeline_id UNINDEXED,
    requirement UNINDEXED,
    kind UNINDEXED,
    content,
    tokenize='trigram'
);
CREATE TRIGGER timeline_outputs_fts_ai AFTER INSERT ON timeline_outputs BEGIN
    INSERT INTO timeline_outputs_fts(rowid,timeline_id,requirement,kind,content)
    VALUES(NEW.timeline_id,NEW.timeline_id,NEW.requirement,NEW.kind,NEW.content);
END;
CREATE TRIGGER timeline_outputs_fts_ad AFTER DELETE ON timeline_outputs BEGIN
    DELETE FROM timeline_outputs_fts WHERE rowid=OLD.timeline_id;
END;
CREATE TRIGGER timeline_outputs_fts_au AFTER UPDATE OF requirement,kind,content ON timeline_outputs BEGIN
    DELETE FROM timeline_outputs_fts WHERE rowid=OLD.timeline_id;
    INSERT INTO timeline_outputs_fts(rowid,timeline_id,requirement,kind,content)
    VALUES(NEW.timeline_id,NEW.timeline_id,NEW.requirement,NEW.kind,NEW.content);
END;

CREATE VIRTUAL TABLE repo_memories_fts USING fts5(
    memory_id UNINDEXED,
    root UNINDEXED,
    title,
    body,
    tags,
    tokenize='trigram'
);
CREATE TRIGGER repo_memories_fts_ai AFTER INSERT ON repo_memories BEGIN
    INSERT INTO repo_memories_fts(memory_id,root,title,body,tags)
    VALUES(
        NEW.id,NEW.root,NEW.title,NEW.body,
        coalesce((SELECT group_concat(value, char(10)) FROM json_each(NEW.tags)), '')
    );
END;
CREATE TRIGGER repo_memories_fts_ad AFTER DELETE ON repo_memories BEGIN
    DELETE FROM repo_memories_fts WHERE memory_id=OLD.id;
END;
CREATE TRIGGER repo_memories_fts_au AFTER UPDATE OF root,title,body,tags ON repo_memories BEGIN
    DELETE FROM repo_memories_fts WHERE memory_id=OLD.id;
    INSERT INTO repo_memories_fts(memory_id,root,title,body,tags)
    VALUES(
        NEW.id,NEW.root,NEW.title,NEW.body,
        coalesce((SELECT group_concat(value, char(10)) FROM json_each(NEW.tags)), '')
    );
END;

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

CREATE VIRTUAL TABLE session_canvases_fts USING fts5(
    canvas_id UNINDEXED,
    requirement UNINDEXED,
    title,
    slug,
    body,
    tokenize='trigram'
);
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

CREATE TRIGGER sessions_fts_bd BEFORE DELETE ON sessions BEGIN
    DELETE FROM messages_fts WHERE requirement=OLD.id;
    DELETE FROM board_posts_fts WHERE requirement=OLD.id;
    DELETE FROM timeline_fts WHERE requirement=OLD.id;
    DELETE FROM timeline_outputs_fts WHERE requirement=OLD.id;
    DELETE FROM session_canvases_fts WHERE requirement=OLD.id;
END;

CREATE TRIGGER projects_fts_bd BEFORE DELETE ON projects BEGIN
    DELETE FROM repo_memories_fts WHERE root=OLD.root;
    DELETE FROM messages_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
    DELETE FROM board_posts_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
    DELETE FROM timeline_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
    DELETE FROM timeline_outputs_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
    DELETE FROM session_canvases_fts WHERE requirement IN (SELECT id FROM sessions WHERE root=OLD.root);
END;

CREATE TABLE pet_config(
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
INSERT INTO pet_config(id) VALUES(1);

CREATE TABLE pet_profile(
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
INSERT INTO pet_profile(id) VALUES(1);

CREATE TABLE pet_repo_impressions(
    root TEXT PRIMARY KEY REFERENCES projects(root) ON DELETE CASCADE,
    summary TEXT NOT NULL DEFAULT '',
    familiarity INTEGER NOT NULL DEFAULT 0 CHECK(familiarity>=0),
    language_hint TEXT NOT NULL DEFAULT '',
    forage_cursor INTEGER NOT NULL DEFAULT 0 CHECK(forage_cursor>=0),
    last_seen_at INTEGER NOT NULL DEFAULT 0,
    last_foraged_at INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE pet_gifts(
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
CREATE INDEX pet_gifts_root_created ON pet_gifts(root,created_at DESC,id DESC);
CREATE INDEX pet_gifts_root_fp ON pet_gifts(root,fingerprint) WHERE length(fingerprint)>0;

CREATE TABLE pet_diary(
    id TEXT PRIMARY KEY,
    root TEXT REFERENCES projects(root) ON DELETE SET NULL,
    mood TEXT NOT NULL DEFAULT 'curious' CHECK(length(mood)>0),
    entry TEXT NOT NULL CHECK(length(entry)>0),
    source TEXT NOT NULL DEFAULT 'ai' CHECK(source IN ('ai','system','interaction')),
    created_at INTEGER NOT NULL
) STRICT;
CREATE INDEX pet_diary_created ON pet_diary(created_at DESC,id DESC);
