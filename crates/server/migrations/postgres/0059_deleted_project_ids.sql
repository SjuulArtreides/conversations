-- Ids of deleted projects. A project id is never reused: a private project may
-- keep its host-local id when it becomes shared, so an id that once existed here
-- must not come back under a different owner.
CREATE TABLE IF NOT EXISTS deleted_project_ids (
    id         TEXT PRIMARY KEY,
    deleted_at TIMESTAMPTZ NOT NULL
);
