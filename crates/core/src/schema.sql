-- All identity and ownership links are immutable. Archival keeps historical links intact.
CREATE TABLE assistants (
    id TEXT PRIMARY KEY,
    root_id TEXT NOT NULL REFERENCES assistants,
    parent_id TEXT,
    creator_id TEXT,
    name TEXT NOT NULL,
    deletable INTEGER NOT NULL CHECK (deletable IN (0,1)),
    service_id TEXT,
    depth INTEGER NOT NULL CHECK (depth BETWEEN 1 AND 8),
    last_turn INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    deleted_at INTEGER,
    UNIQUE(root_id,id),
    FOREIGN KEY(root_id,parent_id) REFERENCES assistants(root_id,id),
    FOREIGN KEY(root_id,service_id) REFERENCES services(root_id,id),
    CHECK ((parent_id IS NULL AND root_id=id AND depth=1)
        OR (parent_id IS NOT NULL AND parent_id<>id AND root_id<>id AND depth>1)),
    CHECK (creator_id IS NULL OR (creator_id IS parent_id AND deletable=1)),
    CHECK (deleted_at IS NULL OR service_id IS NULL)
) STRICT;
CREATE INDEX children ON assistants(parent_id) WHERE deleted_at IS NULL;
CREATE INDEX bindings ON assistants(service_id) WHERE service_id IS NOT NULL;

CREATE TABLE services (
    id TEXT PRIMARY KEY,
    root_id TEXT NOT NULL REFERENCES assistants,
    url TEXT NOT NULL,
    model TEXT NOT NULL,
    allow_delegation INTEGER NOT NULL CHECK (allow_delegation IN (0,1)),
    credential_ref TEXT UNIQUE,
    created_at INTEGER NOT NULL,
    UNIQUE(root_id,id)
) STRICT;
CREATE VIEW bound_services AS
    SELECT * FROM services s WHERE EXISTS (SELECT 1 FROM assistants WHERE service_id=s.id);

CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    assistant_id TEXT NOT NULL REFERENCES assistants,
    service_id TEXT NOT NULL REFERENCES services,
    created_at INTEGER NOT NULL,
    UNIQUE(id,assistant_id,service_id)
) STRICT;

CREATE TABLE tasks (
    id TEXT PRIMARY KEY,
    root_id TEXT NOT NULL,
    assistant_id TEXT NOT NULL,
    initiator_id TEXT,
    parent_id TEXT,
    tree_id TEXT NOT NULL REFERENCES tasks,
    session_id TEXT,
    service_id TEXT,
    backend TEXT NOT NULL CHECK (backend IN ('responses','codex','claude','opencode')),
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
    CHECK ((backend='responses' AND service_id IS NOT NULL AND (session_id IS NULL)=(parent_id IS NOT NULL))
        OR (backend<>'responses' AND service_id IS NULL AND session_id IS NULL AND parent_id IS NULL))
) STRICT;
CREATE INDEX task_queue ON tasks(status,root_id);
CREATE INDEX task_owner ON tasks(assistant_id,status);
CREATE INDEX task_history ON tasks(session_id,status);
CREATE INDEX task_subtree ON tasks(parent_id);
CREATE INDEX task_budget ON tasks(tree_id);
CREATE VIEW unfinished AS SELECT * FROM tasks WHERE status IN ('queued','running','waiting','interrupted');

CREATE TABLE events (
    seq INTEGER PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks,
    kind TEXT NOT NULL,
    detail TEXT NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE tool_calls (
    task_id TEXT NOT NULL REFERENCES tasks,
    call_id TEXT NOT NULL,
    output TEXT NOT NULL,
    -- Exactly one variant. Child and memory results are resolved on replay.
    response TEXT,
    child_id TEXT UNIQUE REFERENCES tasks,
    memory_ids TEXT,
    PRIMARY KEY(task_id,call_id),
    CHECK ((response IS NOT NULL)+(child_id IS NOT NULL)+(memory_ids IS NOT NULL)=1)
) STRICT;

CREATE TABLE memories (
    id TEXT PRIMARY KEY,
    assistant_id TEXT NOT NULL REFERENCES assistants,
    task_id TEXT,
    body TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending','retained','retired')),
    created_at INTEGER NOT NULL,
    confirmed_at INTEGER,
    FOREIGN KEY(task_id,assistant_id) REFERENCES tasks(id,assistant_id),
    CHECK (state<>'retained' OR confirmed_at IS NOT NULL),
    CHECK (state<>'pending' OR task_id IS NOT NULL)
) STRICT;
CREATE INDEX recall ON memories(assistant_id,state);
PRAGMA user_version=1;
