-- An owner message starts a new tree, including in existing sessions. Only
-- its delegated tasks inherit the marker. No path or filesystem capability
-- survives restart. Earlier versions must reject these tasks at open().
ALTER TABLE tasks ADD COLUMN project INTEGER NOT NULL DEFAULT 0
    CHECK(project IN (0,1) AND (project=0 OR backend='responses'));

CREATE TABLE project_grants (
    tree_id TEXT PRIMARY KEY,
    assistant_id TEXT NOT NULL,
    service_id TEXT NOT NULL REFERENCES services,
    grant_id TEXT NOT NULL UNIQUE,
    FOREIGN KEY(tree_id,assistant_id) REFERENCES tasks(id,assistant_id)
) STRICT;

PRAGMA user_version=3;
