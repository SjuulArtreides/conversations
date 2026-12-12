-- Shared workspace projects: invite-only/organization visibility, project
-- members with owner/member roles, and public contributor host pointers
-- (Postgres dialect). Kept in MEANING-sync with
-- migrations/sqlite/0049_shared_project_members_hosts.sql.

ALTER TABLE projects
    ADD COLUMN IF NOT EXISTS visibility TEXT NOT NULL DEFAULT 'organization'
    CHECK (visibility IN ('organization', 'restricted'));

CREATE TABLE IF NOT EXISTS project_members (
    project_id TEXT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    email      TEXT NOT NULL,
    role       TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    added_at   TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (project_id, email)
);

CREATE INDEX IF NOT EXISTS idx_project_members_email
    ON project_members (email, project_id);

-- Backfill existing project creators as owners so owner checks work uniformly.
INSERT INTO project_members (project_id, email, role, added_at)
SELECT id, LOWER(TRIM(owner_email)), 'owner', created_at
FROM projects
WHERE owner_email IS NOT NULL AND TRIM(owner_email) <> ''
ON CONFLICT (project_id, email) DO NOTHING;

-- Public routing pointers (`chd1.<pubkey>`) for hosts contributing private
-- sessions to a shared project. Holds no session content and grants no
-- authority; each host enforces its own local project grants independently.
CREATE TABLE IF NOT EXISTS project_hosts (
    project_id      TEXT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    host_id         TEXT NOT NULL,
    owner_email     TEXT NOT NULL,
    host_descriptor TEXT NOT NULL,
    label           TEXT NOT NULL,
    linked_at       TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (project_id, host_id)
);

CREATE INDEX IF NOT EXISTS idx_project_hosts_project
    ON project_hosts (project_id, linked_at);
