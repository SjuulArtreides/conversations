//! Public metadata of keys already enrolled on this host, never key material.
use super::authz::store::open_private;
use anyhow::Result;
use conversations_core::private_channel::{AccessCredential, AccessGrant, BrowserVouchSource};
use std::path::Path;

pub(super) fn list(dir: &Path) -> Result<Vec<AccessCredential>> {
    list_with_lineage(dir, true)
}

pub(super) fn list_with_lineage(dir: &Path, lineage: bool) -> Result<Vec<AccessCredential>> {
    let conn = open_private(dir, "authz.db")?;
    let mut stmt = conn.prepare("SELECT cred_id,label,alg,kind,revoked_at, COALESCE(approver, 'local') FROM credentials ORDER BY approved_at DESC,cred_id")?;
    let mut credentials = Vec::new();
    for row in stmt.query_map([], |row| {
        Ok(AccessCredential {
            kid: row.get(0)?,
            label: row.get(1)?,
            alg: row.get(2)?,
            kind: row.get(3)?,
            revoked: row.get::<_, Option<i64>>(4)?.is_some(),
            approver: if lineage { Some(row.get(5)?) } else { None },
            grants: Vec::new(),
            vouched_by: Vec::new(),
            vouch_refused: false,
        })
    })? {
        let mut credential = row?;
        credential.grants = conn.prepare("SELECT cap,session_id FROM grants WHERE cred_id=?1 AND revoked_at IS NULL ORDER BY cap,session_id")?
            .query_map([&credential.kid], |row| Ok(AccessGrant {cap:row.get(0)?,session:row.get(1)?}))?
            .collect::<rusqlite::Result<_>>()?;
        if lineage {
            credential.vouched_by = conn
                .prepare(
                    "SELECT p.host_id,p.label FROM vouched_browser_keys v JOIN paired_machines p
                   ON p.host_id=v.source_host_id AND p.unpaired_at IS NULL
                 WHERE v.cred_id=?1 AND v.withdrawn_at IS NULL ORDER BY p.label,p.host_id",
                )?
                .query_map([&credential.kid], |row| {
                    Ok(BrowserVouchSource {
                        host_id: row.get(0)?,
                        label: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            credential.vouch_refused = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM refused_browser_keys r
                 JOIN vouched_browser_keys v ON v.cred_id=r.kid WHERE r.kid=?1)",
                [&credential.kid],
                |row| row.get(0),
            )?;
        }
        credentials.push(credential);
    }
    Ok(credentials)
}
