CREATE TABLE coordinator_threads(
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    provider TEXT NOT NULL, model TEXT, thread TEXT NOT NULL CHECK(length(thread)>0),
    protocol_version INTEGER NOT NULL,
    last_message_id INTEGER NOT NULL CHECK(last_message_id>=0),
    context_snapshot TEXT NOT NULL CHECK(json_valid(context_snapshot)),
    valid INTEGER NOT NULL CHECK(valid IN (0,1)),
    UNIQUE(provider,thread)
) STRICT;

CREATE TABLE coordinator_usage(
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    provider TEXT NOT NULL, thread TEXT NOT NULL,
    usage TEXT NOT NULL CHECK(json_valid(usage)),
    PRIMARY KEY(session_id,provider,thread)
) STRICT;
