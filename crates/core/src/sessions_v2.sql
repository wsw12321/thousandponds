-- v1 explicitly forbids a child task from belonging to a session. Rebuild
-- once, preserving FIFO rowids, all original foreign keys and tool-call links.
-- Older executables must reject v2 rather than execute unplanned tasks.
CREATE TABLE tasks_v2 (
    id TEXT PRIMARY KEY,
    root_id TEXT NOT NULL,
    assistant_id TEXT NOT NULL,
    initiator_id TEXT,
    parent_id TEXT,
    tree_id TEXT NOT NULL REFERENCES tasks,
    session_id TEXT,
    service_id TEXT,
    backend TEXT NOT NULL CHECK (backend IN ('responses','codex','claude','opencode')),
    phase TEXT NOT NULL DEFAULT 'standard' CHECK (phase IN ('standard','planning','leaf','summarizing')),
    prompt TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('queued','running','waiting','succeeded','failed','cancelled','interrupted')),
    result TEXT,
    token TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(id,assistant_id),
    UNIQUE(id,assistant_id,tree_id,service_id),
    FOREIGN KEY(root_id,assistant_id) REFERENCES assistants(root_id,id),
    FOREIGN KEY(root_id,service_id) REFERENCES services(root_id,id),
    FOREIGN KEY(session_id,assistant_id,service_id) REFERENCES sessions(id,assistant_id,service_id),
    FOREIGN KEY(parent_id,initiator_id,tree_id,service_id)
        REFERENCES tasks(id,assistant_id,tree_id,service_id),
    CHECK ((status='running')=(token IS NOT NULL)),
    CHECK ((parent_id IS NULL)=(initiator_id IS NULL)),
    CHECK ((parent_id IS NULL)=(tree_id=id)),
    CHECK ((backend='responses' AND service_id IS NOT NULL AND session_id IS NOT NULL)
        OR (backend<>'responses' AND service_id IS NULL AND session_id IS NULL AND parent_id IS NULL AND phase='standard'))
) STRICT;

-- Each historical assignment owns a separate conversation. Task IDs are
-- already unique UUIDs. A collision with an owner session aborts migration.
INSERT INTO sessions(id,assistant_id,service_id,created_at)
SELECT id,assistant_id,service_id,created_at FROM tasks WHERE parent_id IS NOT NULL ORDER BY rowid;

INSERT INTO tasks_v2(rowid,id,root_id,assistant_id,initiator_id,parent_id,tree_id,session_id,
    service_id,backend,prompt,status,result,token,created_at,updated_at)
SELECT rowid,id,root_id,assistant_id,initiator_id,parent_id,tree_id,
    CASE WHEN parent_id IS NULL THEN session_id ELSE id END,
    service_id,backend,prompt,status,result,token,created_at,updated_at FROM tasks;

DROP VIEW unfinished;
DROP TABLE tasks;
ALTER TABLE tasks_v2 RENAME TO tasks;
CREATE INDEX task_queue ON tasks(status,root_id);
CREATE INDEX task_owner ON tasks(assistant_id,status);
CREATE INDEX task_history ON tasks(session_id,status);
CREATE INDEX task_subtree ON tasks(parent_id);
CREATE INDEX task_budget ON tasks(tree_id);
CREATE VIEW unfinished AS SELECT * FROM tasks WHERE status IN ('queued','running','waiting','interrupted');

PRAGMA user_version=2;
