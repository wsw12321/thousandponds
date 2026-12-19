-- An owner turn selects a guidance mode for its own tree only. Previous
-- tasks and independent follow-ups retain the owner-answer default.
ALTER TABLE tasks ADD COLUMN autonomous INTEGER NOT NULL DEFAULT 0
    CHECK(autonomous IN (0,1) AND (autonomous=0 OR backend='responses'));

-- The host owns the live request. Never store its arguments, answer, project
-- contents or a reusable capability. Pending rows expire with the lease.
CREATE TABLE reviews (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks,
    call_digest BLOB NOT NULL CHECK(length(call_digest)=32),
    kind TEXT NOT NULL CHECK(kind IN ('question','project')),
    created_at INTEGER NOT NULL,
    closed_at INTEGER,
    outcome TEXT,
    UNIQUE(task_id,call_digest),
    CHECK((closed_at IS NULL)=(outcome IS NULL))
) STRICT;
CREATE UNIQUE INDEX one_pending_review ON reviews(task_id) WHERE closed_at IS NULL;

PRAGMA user_version=4;
