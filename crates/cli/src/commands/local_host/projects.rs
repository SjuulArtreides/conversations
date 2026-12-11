//! Persistent local project metadata shared by owner HTTP and signed private operations.
use super::authz::store::open_private;
use anyhow::{Context, Result};
use conversations_core::{Project, ProjectColor};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::HashMap;
use std::path::Path;

pub(crate) struct Projects {
    pub(super) conn: Connection,
}
impl Projects {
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
        Ok(Self { conn })
    }
    pub(crate) fn get(&self, id: &str) -> Result<Option<Project>> {
        Ok(self.conn.query_row("SELECT id,name,description,color,created_at,updated_at,(SELECT COUNT(*) FROM project_sessions WHERE project_id=projects.id) FROM projects WHERE id=?1", [id], project_row).optional()?)
    }
    pub(crate) fn list(&self) -> Result<Vec<Project>> {
        Ok(self.conn.prepare("SELECT id,name,description,color,created_at,updated_at,(SELECT COUNT(*) FROM project_sessions WHERE project_id=projects.id) FROM projects ORDER BY updated_at DESC,id")?.query_map([],project_row)?.collect::<rusqlite::Result<_>>()?)
    }
    pub(super) fn create(
        &self,
        name: &str,
        description: Option<&str>,
        color: Option<ProjectColor>,
    ) -> Result<Project> {
        let name =
            super::history::validate_title(name)?.context("project name must not be empty")?;
        let description = description.map(str::trim).filter(|value| !value.is_empty());
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        self.conn.execute("INSERT INTO projects(id,name,description,color,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",params![id,name,description,color.map(ProjectColor::as_str),now])?;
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
    pub(super) fn delete(&self, id: &str) -> Result<bool> {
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
            name,
            description,
            color,
        } => Ok(serde_json::to_string(&projects.create(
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
        Operation::SessionProjectSet {
            session,
            project_id,
        } => {
            projects.assign(session, project_id.as_deref())?;
            Ok(serde_json::json!({"project_id":project_id}).to_string())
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

        let projects = Projects::open(dir.path()).unwrap();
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
}
