CREATE TABLE candidate_reviews(
    version TEXT PRIMARY KEY,
    requirement TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    rev INTEGER NOT NULL,
    base TEXT NOT NULL,
    candidate TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('running','succeeded','failed')),
    error TEXT,
    summary TEXT,
    findings TEXT NOT NULL DEFAULT '[]',
    step TEXT,
    started_at INTEGER,
    finished_at INTEGER,
    submission TEXT,
    handoff_source INTEGER,
    UNIQUE(requirement,rev,base,candidate)
) STRICT;
