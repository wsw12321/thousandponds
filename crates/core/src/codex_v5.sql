-- These are submission snapshots, not preferences. Never infer consent for
-- queued, suspended or retried tasks from newer application defaults.
ALTER TABLE tasks ADD COLUMN codex_mode TEXT NOT NULL DEFAULT 'legacy'
    CHECK(codex_mode IN ('legacy','auto_review','manual','full_access')
        AND (codex_mode='legacy' OR backend='responses')
        AND (codex_mode<>'full_access' OR project=1));
ALTER TABLE tasks ADD COLUMN assistant_interaction INTEGER NOT NULL DEFAULT 0
    CHECK(assistant_interaction IN (0,1)
        AND (codex_mode<>'legacy' OR assistant_interaction=0));

CREATE TRIGGER fixed_codex_options BEFORE UPDATE OF codex_mode,assistant_interaction ON tasks
WHEN NEW.codex_mode<>OLD.codex_mode OR NEW.assistant_interaction<>OLD.assistant_interaction
BEGIN
    SELECT RAISE(ABORT,'immutable task options');
END;

CREATE TRIGGER inherit_codex_options BEFORE INSERT ON tasks
WHEN NEW.parent_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM tasks p WHERE p.id=NEW.parent_id
        AND p.codex_mode=NEW.codex_mode AND p.assistant_interaction=NEW.assistant_interaction
        AND p.project=NEW.project AND p.autonomous=NEW.autonomous
)
BEGIN
    SELECT RAISE(ABORT,'inconsistent task options');
END;

PRAGMA user_version=5;
