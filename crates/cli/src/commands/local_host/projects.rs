//! Persistent local project metadata shared by owner HTTP and signed private operations.
use super::authz::store::open_private;
use anyhow::{Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use conversations_core::project_share::{
    claim_signed_message, ProjectClaim, ProjectClaimOp, PROJECT_CLAIM_TTL_SECS,
    PROJECT_CLAIM_VERSION,
};
use conversations_core::{Project, ProjectColor};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub(crate) struct Projects {
    pub(super) conn: Connection,
    dir: PathBuf,
}

/// Exclusive cross-process lock serializing `authz.db` + `projects.db`
/// membership mutations and crash-recovery outbox replay.
struct ProjectLock(std::fs::File);

impl Drop for ProjectLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `self.0` is an open file descriptor owned by `self`.
        let _ = unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn lock_projects(dir: &Path) -> Result<ProjectLock> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join(".projects.lock"))?;
    // SAFETY: `file` is a valid open descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error()).context("locking projects metadata");
    }
    Ok(ProjectLock(file))
}

impl Projects {
    /// Deadlock-free existence check usable from inside an `authz.db` write transaction
    /// (does not re-open `authz.db`).
    pub(crate) fn project_exists_raw(dir: &Path, id: &str) -> Result<bool> {
        if !dir.join("projects.db").is_file() {
            return Ok(false);
        }
        let conn = open_private(dir, "projects.db")?;
        let has_table: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='projects')",
            [],
            |r| r.get(0),
        )?;
        if !has_table {
            return Ok(false);
        }
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
            [id],
            |r| r.get(0),
        )?)
    }
    pub(crate) fn open_if_exists(dir: &Path) -> Result<Option<Self>> {
        if !dir.join("projects.db").is_file() {
            return Ok(None);
        }
        Ok(Some(Self::open(dir)?))
    }
    pub(crate) fn open(dir: &Path) -> Result<Self> {
        let mut conn = open_private(dir, "projects.db")?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        anyhow::ensure!(version <= 2, "project database was written by a newer host");
        if version < 2 {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
            anyhow::ensure!(version <= 2, "project database was written by a newer host");
            if version == 0 {
                tx.execute_batch("CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT,color TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
                    CREATE TABLE project_sessions(session_id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE);
                    CREATE INDEX project_members ON project_sessions(project_id,session_id);")?;
                tx.pragma_update(None, "user_version", 2)?;
            } else if version == 1 {
                tx.execute_batch("ALTER TABLE projects ADD COLUMN color TEXT;")?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            tx.commit()?;
        }
        let mut this = Self {
            conn,
            dir: dir.to_path_buf(),
        };
        if dir.join("authz.db").is_file() {
            let _lock = lock_projects(dir)?;
            this.replay_pending_locked()?;
        }
        Ok(this)
    }

    /// Replay any crash-interrupted outbox entries from `authz.project_sync_pending`
    /// into `projects.db` idempotently. Caller MUST hold `lock_projects(&self.dir)`.
    fn replay_pending_locked(&mut self) -> Result<()> {
        let mut authz = super::authz::store::Store::open(&self.dir)?;
        let pending: Vec<(i64, String, String, Option<String>)> = {
            let mut stmt = authz.connection().prepare(
                "SELECT seq, kind, target_id, project_id FROM project_sync_pending ORDER BY seq",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if pending.is_empty() {
            return Ok(());
        }
        let max_seq = pending.last().map(|r| r.0).unwrap_or(0);
        {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (_, kind, target_id, project_id) in &pending {
                match kind.as_str() {
                    "delete" => {
                        tx.execute("DELETE FROM projects WHERE id = ?1", [target_id])?;
                    }
                    "assign" => match project_id.as_deref() {
                        Some(pid) => {
                            // If a later delete already removed the project, ignore stale assign.
                            let exists: bool = tx.query_row(
                                "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1)",
                                [pid],
                                |r| r.get(0),
                            )?;
                            if exists {
                                tx.execute(
                                    "INSERT INTO project_sessions(session_id,project_id) VALUES(?1,?2)
                                     ON CONFLICT(session_id) DO UPDATE SET project_id=excluded.project_id",
                                    params![target_id, pid],
                                )?;
                            }
                        }
                        None => {
                            tx.execute(
                                "DELETE FROM project_sessions WHERE session_id = ?1",
                                [target_id],
                            )?;
                        }
                    },
                    _ => {}
                }
            }
            tx.commit()?;
        }
        let authz_tx = authz
            .connection_mut()
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        authz_tx.execute(
            "DELETE FROM project_sync_pending WHERE seq <= ?1",
            params![max_seq],
        )?;
        authz_tx.commit()?;
        Ok(())
    }
    pub(crate) fn get(&self, id: &str) -> Result<Option<Project>> {
        Ok(self.conn.query_row("SELECT id,name,description,color,created_at,updated_at,(SELECT COUNT(*) FROM project_sessions WHERE project_id=projects.id) FROM projects WHERE id=?1", [id], project_row).optional()?)
    }
    pub(crate) fn list(&self) -> Result<Vec<Project>> {
        Ok(self.conn.prepare("SELECT id,name,description,color,created_at,updated_at,(SELECT COUNT(*) FROM project_sessions WHERE project_id=projects.id) FROM projects ORDER BY updated_at DESC,id")?.query_map([],project_row)?.collect::<rusqlite::Result<_>>()?)
    }
    #[cfg(test)]
    pub(super) fn create(
        &mut self,
        name: &str,
        description: Option<&str>,
        color: Option<ProjectColor>,
    ) -> Result<Project> {
        self.create_with_id(None, name, description, color)
    }
    pub(super) fn create_with_id(
        &mut self,
        explicit_id: Option<&str>,
        name: &str,
        description: Option<&str>,
        color: Option<ProjectColor>,
    ) -> Result<Project> {
        let name =
            super::history::validate_title(name)?.context("project name must not be empty")?;
        let description = description.map(str::trim).filter(|value| !value.is_empty());
        let id = match explicit_id {
            Some(id) => {
                anyhow::ensure!(
                    super::authz::envelope::valid_session_id(id),
                    "project id must be a lowercase UUID"
                );
                id.to_owned()
            }
            None => uuid::Uuid::new_v4().to_string(),
        };
        let authz_path = self.dir.join("authz.db");
        let _lock = if authz_path.is_file() {
            let lock = lock_projects(&self.dir)?;
            self.replay_pending_locked()?;
            Some(lock)
        } else {
            None
        };
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute("INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",params![id,name,description,color.map(ProjectColor::as_str),now])?;
        if authz_path.is_file() {
            // Revoke any stray pre-existing grants for this UUID so a newly created
            // project always starts with zero colleague grants.
            let scope = super::authz::envelope::project_grant_scope(&id);
            let mut authz = super::authz::store::Store::open(&self.dir)?;
            let tx = authz
                .connection_mut()
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE grants SET revoked_at = ?2 WHERE session_id = ?1 AND revoked_at IS NULL",
                params![scope, super::authz::store::now_secs()],
            )?;
            tx.execute("DELETE FROM project_peers WHERE project_id = ?1", [&id])?;
            tx.commit()?;
        }
        self.get(&id)?.context("created project disappeared")
    }
    pub(super) fn update(
        &self,
        id: &str,
        name: &str,
        description: Option<&str>,
        color: Option<ProjectColor>,
    ) -> Result<Option<Project>> {
        let name =
            super::history::validate_title(name)?.context("project name must not be empty")?;
        let description = description.map(str::trim).filter(|value| !value.is_empty());
        let changed = self.conn.execute(
            "UPDATE projects SET name=?2,description=?3,color=?4,updated_at=?5 WHERE id=?1",
            params![
                id,
                name,
                description,
                color.map(ProjectColor::as_str),
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(Some(self.get(id)?.context("updated project disappeared")?))
    }
    pub(super) fn delete(&mut self, id: &str) -> Result<bool> {
        let authz_path = self.dir.join("authz.db");
        if authz_path.is_file() {
            let _lock = lock_projects(&self.dir)?;
            self.replay_pending_locked()?;
            let existed = self.get(id)?.is_some();
            let now = super::authz::store::now_secs();
            let scope = super::authz::envelope::project_grant_scope(id);
            // Step 1: Single crash-atomic WAL commit on authz.db records the
            // authoritative revocation + drain_pending + outbox entry for projects.db.
            {
                let mut authz = super::authz::store::Store::open(&self.dir)?;
                let tx = authz
                    .connection_mut()
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute(
                    "UPDATE session_interactions AS i SET drain_pending = 1
                     WHERE i.session_id IN (SELECT session_id FROM session_projects WHERE project_id = ?1)
                       AND EXISTS(
                         SELECT 1 FROM session_interaction_projects sip
                         WHERE sip.session_id = i.session_id AND sip.kid = i.kid
                           AND sip.dlg = IFNULL(i.dlg, '') AND sip.cap = i.cap
                           AND sip.epoch = IFNULL(i.epoch, -1)
                       )",
                    [id],
                )?;
                tx.execute(
                    "UPDATE grants SET revoked_at = ?2 WHERE session_id = ?1 AND revoked_at IS NULL",
                    params![scope, now],
                )?;
                tx.execute("DELETE FROM project_peers WHERE project_id = ?1", [id])?;
                tx.execute(
                    "UPDATE agent_inbox SET state = 'revoked', state_at = ?2
                     WHERE state IN ('queued','received')
                       AND session_id IN (SELECT session_id FROM session_projects WHERE project_id = ?1)
                       AND NOT EXISTS(
                         SELECT 1 FROM grants g JOIN credentials c USING(cred_id)
                         WHERE g.cred_id = agent_inbox.kid AND g.cap = 'session.write'
                           AND g.revoked_at IS NULL AND c.revoked_at IS NULL
                           AND ((c.kind <> 'agent' AND g.session_id = '*') OR g.session_id = agent_inbox.session_id)
                       )",
                    params![id, now],
                )?;
                tx.execute("DELETE FROM session_projects WHERE project_id = ?1", [id])?;
                tx.execute(
                    "INSERT INTO project_sync_pending(kind, target_id, project_id) VALUES('delete', ?1, NULL)",
                    [id],
                )?;
                tx.commit()?;
            }
            // Step 2: Replay outbox into projects.db and clear it.
            self.replay_pending_locked()?;
            return Ok(existed);
        }
        let changed = self
            .conn
            .execute("DELETE FROM projects WHERE id=?1", [id])?;
        Ok(changed > 0)
    }
    pub(crate) fn members(&self, id: &str) -> Result<Vec<String>> {
        Ok(self
            .conn
            .prepare(
                "SELECT session_id FROM project_sessions WHERE project_id=?1 ORDER BY session_id",
            )?
            .query_map([id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
    pub(crate) fn membership(&self, session: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT project_id FROM project_sessions WHERE session_id=?1",
                [session],
                |row| row.get(0),
            )
            .optional()?)
    }
    pub(crate) fn memberships(&self) -> Result<HashMap<String, String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT session_id, project_id FROM project_sessions")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut map = HashMap::new();
        for pair in rows {
            let (session_id, project_id) = pair?;
            map.insert(session_id, project_id);
        }
        Ok(map)
    }
    pub(crate) fn assign(&mut self, session: &str, project: Option<&str>) -> Result<()> {
        let authz_path = self.dir.join("authz.db");
        if authz_path.is_file() {
            let _lock = lock_projects(&self.dir)?;
            self.replay_pending_locked()?;
            if let Some(pid) = project {
                anyhow::ensure!(self.get(pid)?.is_some(), "unknown local project");
            }
            let now = super::authz::store::now_secs();
            // Step 1: Single crash-atomic WAL commit on authz.db updates
            // session_projects + drain_pending + agent_inbox + outbox entry.
            {
                let mut authz = super::authz::store::Store::open(&self.dir)?;
                let tx = authz
                    .connection_mut()
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                let previous: Option<String> = tx
                    .query_row(
                        "SELECT project_id FROM session_projects WHERE session_id = ?1",
                        [session],
                        |r| r.get(0),
                    )
                    .optional()?;
                if previous.as_deref() != project && previous.is_some() {
                    tx.execute(
                        "UPDATE session_interactions AS i SET drain_pending = 1
                         WHERE i.session_id = ?1
                           AND EXISTS(
                             SELECT 1 FROM session_interaction_projects sip
                             WHERE sip.session_id = i.session_id AND sip.kid = i.kid
                               AND sip.dlg = IFNULL(i.dlg, '') AND sip.cap = i.cap
                               AND sip.epoch = IFNULL(i.epoch, -1)
                           )",
                        [session],
                    )?;
                }
                tx.execute("INSERT INTO grant_epochs(at) VALUES(?1)", params![now])?;
                let epoch: i64 =
                    tx.query_row("SELECT MAX(epoch) FROM grant_epochs", [], |r| r.get(0))?;
                match project {
                    Some(pid) => {
                        tx.execute(
                            "INSERT INTO session_projects(session_id, project_id, membership_epoch)
                             VALUES(?1, ?2, ?3)
                             ON CONFLICT(session_id) DO UPDATE SET project_id = excluded.project_id, membership_epoch = excluded.membership_epoch",
                            params![session, pid, epoch],
                        )?;
                    }
                    None => {
                        tx.execute(
                            "DELETE FROM session_projects WHERE session_id = ?1",
                            [session],
                        )?;
                    }
                }
                tx.execute(
                    "UPDATE agent_inbox SET state = 'revoked', state_at = ?2
                     WHERE session_id = ?1 AND state IN ('queued','received')
                       AND NOT EXISTS(
                         SELECT 1 FROM grants g JOIN credentials c USING(cred_id)
                         WHERE g.cred_id = agent_inbox.kid AND g.cap = 'session.write'
                           AND g.revoked_at IS NULL AND c.revoked_at IS NULL
                           AND ((c.kind <> 'agent' AND g.session_id = '*')
                                OR g.session_id = ?1
                                OR g.session_id = ('project:' || (SELECT project_id FROM session_projects WHERE session_id = ?1)))
                       )",
                    params![session, now],
                )?;
                tx.execute(
                    "INSERT INTO project_sync_pending(kind, target_id, project_id) VALUES('assign', ?1, ?2)",
                    params![session, project],
                )?;
                tx.commit()?;
            }
            // Step 2: Replay outbox into projects.db and clear it.
            self.replay_pending_locked()?;
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // FK validation and assignment share a transaction; a deleted project cannot be revived.
        if let Some(project) = project {
            tx.execute("INSERT INTO project_sessions(session_id,project_id) VALUES(?1,?2) ON CONFLICT(session_id) DO UPDATE SET project_id=excluded.project_id", params![session,project])?;
        } else {
            tx.execute(
                "DELETE FROM project_sessions WHERE session_id=?1",
                [session],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
fn project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let time = |column| -> rusqlite::Result<chrono::DateTime<chrono::Utc>> {
        row.get::<_, String>(column)?.parse().map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                column,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
    };
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        color: row
            .get::<_, Option<String>>(3)?
            .as_deref()
            .and_then(ProjectColor::parse),
        owner_email: None,
        visibility: None,
        host_count: None,
        session_count: row.get::<_, i64>(6)? as usize,
        created_at: time(4)?,
        updated_at: time(5)?,
    })
}

/// The daemon's metadata effect, with the same current-authority recheck as rename.
pub(super) fn execute(dir: &Path, op: &super::authz::envelope::Verified) -> Result<String> {
    use super::authz::{dispatch, envelope::Operation};
    let mut projects = Projects::open(dir)?;
    dispatch::begin(dir, op)?;
    match &op.op {
        Operation::ProjectCreate {
            id,
            name,
            description,
            color,
        } => Ok(serde_json::to_string(&projects.create_with_id(
            id.as_deref(),
            name,
            description.as_deref(),
            *color,
        )?)?),
        Operation::ProjectUpdate {
            id,
            name,
            description,
            color,
        } => {
            let project = projects
                .update(id, name, description.as_deref(), *color)?
                .context("project not found")?;
            Ok(serde_json::to_string(&project)?)
        }
        Operation::ProjectDelete { id } => {
            anyhow::ensure!(projects.delete(id)?, "project not found");
            Ok(serde_json::json!({"deleted": id}).to_string())
        }
        Operation::ProjectShareClaim { project, owner } => {
            anyhow::ensure!(projects.get(project)?.is_some(), "project not found");
            let mut store = super::authz::store::Store::open(dir)?;
            let host_key = store.host_public_key()?;
            let now = super::authz::store::now_secs();
            let claim_op = ProjectClaimOp {
                v: PROJECT_CLAIM_VERSION,
                host: super::authz::envelope::key_id(&host_key),
                owner: owner.clone(),
                project: project.clone(),
                iat: now as u64,
                exp: now as u64 + PROJECT_CLAIM_TTL_SECS,
            };
            let op_bytes = serde_json::to_vec(&claim_op)?;
            let sig = store.host_sign(&claim_signed_message(&op_bytes))?;
            Ok(serde_json::to_string(&ProjectClaim {
                host_key: B64.encode(&host_key),
                op: B64.encode(&op_bytes),
                sig: B64.encode(sig),
            })?)
        }
        Operation::SessionProjectSet {
            session,
            project_id,
        } => {
            projects.assign(session, project_id.as_deref())?;
            Ok(serde_json::json!({"project_id":project_id}).to_string())
        }
        Operation::ProjectPeerAdd {
            project_id,
            host_id,
            host_key,
            label,
        } => {
            let _lock = lock_projects(dir)?;
            projects.replay_pending_locked()?;
            anyhow::ensure!(projects.get(project_id)?.is_some(), "project not found");
            let mut store = super::authz::store::Store::open(dir)?;
            anyhow::ensure!(
                store.host_id()? != *host_id,
                "cannot pin this host as a colleague project peer"
            );
            let now = super::authz::store::now_secs();
            store.project_peer_add(project_id, host_id, host_key, label, now)?;
            Ok(serde_json::json!({
                "project_id": project_id,
                "host_id": host_id,
                "label": label,
                "fingerprint": super::machines::fingerprint(host_id),
            })
            .to_string())
        }
        Operation::ProjectPeerRemove {
            project_id,
            host_id,
        } => {
            let store = super::authz::store::Store::open(dir)?;
            let removed = store.project_peer_remove(project_id, host_id)?;
            Ok(serde_json::json!({
                "project_id": project_id,
                "host_id": host_id,
                "removed": removed,
            })
            .to_string())
        }
        _ => anyhow::bail!("operation is not a project mutation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn migrates_v1_projects_db_to_v2_and_supports_color_update_delete_and_memberships() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let legacy_id = uuid::Uuid::new_v4().to_string();
        let session_id = uuid::Uuid::new_v4().to_string();
        {
            let conn = open_private(dir.path(), "projects.db").unwrap();
            conn.execute_batch(
                "CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
                 CREATE TABLE project_sessions(session_id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE);
                 CREATE INDEX project_members ON project_sessions(project_id,session_id);",
            )
            .unwrap();
            let now = chrono::Utc::now().to_rfc3339();
            conn.execute(
                "INSERT INTO projects(id,name,description,created_at,updated_at) VALUES(?1,'Legacy','old',?2,?2)",
                params![legacy_id, now],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO project_sessions(session_id,project_id) VALUES(?1,?2)",
                params![session_id, legacy_id],
            )
            .unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
        }

        let mut projects = Projects::open(dir.path()).unwrap();
        let version: i64 = projects
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 2);
        let legacy = projects.get(&legacy_id).unwrap().unwrap();
        assert_eq!(legacy.name, "Legacy");
        assert_eq!(legacy.color, None);
        assert_eq!(legacy.session_count, 1);

        let created = projects
            .create("Colored", Some("  desc  "), Some(ProjectColor::Emerald))
            .unwrap();
        assert_eq!(created.description.as_deref(), Some("desc"));
        assert_eq!(created.color, Some(ProjectColor::Emerald));

        let updated = projects
            .update(
                &created.id,
                "Renamed",
                Some("   "),
                Some(ProjectColor::Amber),
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.description, None);
        assert_eq!(updated.color, Some(ProjectColor::Amber));

        let cleared = projects
            .update(&created.id, "Renamed", None, None)
            .unwrap()
            .unwrap();
        assert_eq!(cleared.color, None);
        assert!(projects
            .update(&uuid::Uuid::new_v4().to_string(), "Nope", None, None)
            .unwrap()
            .is_none());

        let map = projects.memberships().unwrap();
        assert_eq!(map.get(&session_id), Some(&legacy_id));

        assert!(projects.delete(&legacy_id).unwrap());
        assert!(!projects.delete(&legacy_id).unwrap());
        assert!(projects.memberships().unwrap().is_empty());

        projects
            .conn
            .pragma_update(None, "user_version", 99)
            .unwrap();
        drop(projects);
        assert!(Projects::open(dir.path()).is_err());
    }

    #[test]
    fn delete_project_clears_pinned_project_peers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let authz = super::super::authz::store::Store::open(dir.path()).unwrap();
        let mut projects = Projects::open(dir.path()).unwrap();
        let project = projects.create("Team Alpha", None, None).unwrap();
        let peer_key = [9u8; 32];
        let peer_id = super::super::authz::envelope::key_id(&peer_key);
        authz
            .project_peer_add(&project.id, &peer_id, &peer_key, "Alice Laptop", 100)
            .unwrap();
        assert_eq!(authz.project_peers(&project.id).unwrap().len(), 1);

        assert!(projects.delete(&project.id).unwrap());
        assert!(authz.project_peers(&project.id).unwrap().is_empty());
    }
}
