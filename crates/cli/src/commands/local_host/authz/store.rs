//! The host's local authority database (`authz.db` in the private runtime
//! directory): host identity, locally enrolled credentials, grants, and the
//! durable replay/idempotency journal. Credentials and grants are written only
//! by local callers (`credential …`); no code path accepts them from a
//! remote frame.

use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use ring::signature::{Ed25519KeyPair, KeyPair};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::envelope::{key_id, Alg, Cap, Operation, Verified};
use crate::commands::local_host::protocol::PairedEnd;

pub type PrPollCandidate = (String, String, i64, Option<String>);

/// One session_pr_targets row dropped by `record_pr_target` / `discover_pr_target`
/// to make room for a new one. Returned so callers can emit one log line that
/// names where the limit was felt and what went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrTargetEviction {
    /// Which limit forced the eviction.
    pub limit: PrTargetLimit,
    /// Session whose row was dropped.
    pub session: String,
    pub owner: String,
    pub repo: String,
    pub number: i64,
    /// True if the evicted row carried a signed authority (kid IS NOT NULL).
    /// A discovered victim is dropped before a signed one by `evict_one_pr_target`.
    pub was_signed: bool,
    /// True if the evicted row's session currently holds a wrapper lock. A
    /// non-live session is dropped before a live one (brief: "targets of
    /// sessions that are not live before targets of live sessions").
    pub was_live: bool,
    /// Original `added_at` of the evicted row.
    pub added_at: i64,
}

/// Summary of one `reconcile_discovered_pr_targets` call. Empty on a stable
/// pass so the caller can keep quiet; a non-empty one carries enough detail
/// for one log line each.
#[derive(Debug, Clone, Default)]
pub struct PrTargetsReconciled {
    /// Rows the asker's discovered set gained (owner, repo, number). Inserts
    /// start with the default polling schedule.
    pub added: Vec<(String, String, i64)>,
    /// Rows the asker's discovered set lost (owner, repo, number). The
    /// transcript stopped mentioning them, or they fell outside the newest
    /// `budget` window.
    pub removed: Vec<(String, String, i64)>,
    /// Rows dropped from other sessions' discovered sets to make room for
    /// the asker under the per-host cap. One eviction per element.
    pub drained: Vec<PrTargetEviction>,
    /// Count of additions the per-host cap refused. The caller surfaces a
    /// single "cap reached" line per pass.
    pub host_cap_skipped: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrTargetLimit {
    /// `PER_SESSION` (20) tracked targets for the asking session.
    PerSession,
    /// `PER_HOST` (200) tracked targets across the whole host.
    PerHost,
}

#[derive(Debug, Clone, Copy)]
enum EvictionScope {
    /// Per-session limit hit: only evict within the asking session.
    WithinAsking,
    /// Per-host limit hit: only evict from a session other than the asker.
    OtherSessions,
}

/// Pick and drop one row from `session_pr_targets` per the asker rules
/// (brief, §2). Returns `None` when every candidate is protected: the caller
/// turns that into a user-visible refusal naming the actual limit.
///
/// Rules:
///   * `scope` restricts candidates to (`session_id = asking`) or
///     (`session_id != asking`).
///   * When `new_is_signed` is false, discovered-target-inserted-in-place-of-
///     a-signed-one is refused; signed rows are excluded from candidates.
///   * Among candidates, order: non-live before live, discovered before
///     signed, oldest `added_at` first.
fn evict_one_pr_target(
    tx: &rusqlite::Transaction<'_>,
    asking_session: &str,
    scope: EvictionScope,
    new_is_signed: bool,
    live_sessions: &std::collections::HashSet<String>,
) -> Result<Option<PrTargetEviction>> {
    let (filter, limit) = match scope {
        EvictionScope::WithinAsking => ("session_id = ?1", PrTargetLimit::PerSession),
        EvictionScope::OtherSessions => ("session_id <> ?1", PrTargetLimit::PerHost),
    };
    // A discovered insert may never push out a signed target.
    let signed_filter = if new_is_signed {
        ""
    } else {
        " AND kid IS NULL"
    };
    let query = format!(
        "SELECT rowid, session_id, owner, repo, number, kid, added_at
         FROM session_pr_targets WHERE {filter}{signed_filter}"
    );
    let mut stmt = tx.prepare(&query)?;
    type Candidate = (i64, String, String, String, i64, Option<String>, i64);
    let rows: Vec<Candidate> = stmt
        .query_map(params![asking_session], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?
        .collect::<std::result::Result<_, _>>()?;
    let victim = rows.into_iter().min_by(|a, b| {
        let a_live = u8::from(live_sessions.contains(&a.1));
        let b_live = u8::from(live_sessions.contains(&b.1));
        let a_signed = u8::from(a.5.is_some());
        let b_signed = u8::from(b.5.is_some());
        (a_live, a_signed, a.6, &a.2, &a.3, a.4).cmp(&(b_live, b_signed, b.6, &b.2, &b.3, b.4))
    });
    let Some((rowid, session, owner, repo, number, kid, added_at)) = victim else {
        return Ok(None);
    };
    tx.execute(
        "DELETE FROM session_pr_targets WHERE rowid = ?1",
        params![rowid],
    )?;
    Ok(Some(PrTargetEviction {
        limit,
        was_signed: kid.is_some(),
        was_live: live_sessions.contains(&session),
        session,
        owner,
        repo,
        number,
        added_at,
    }))
}

// Both signed admission and the authenticated local owner use these exact
// transaction rules. The caller owns authorization and signed replay journaling.
fn change_session_grants(
    tx: &rusqlite::Transaction<'_>,
    session: &str,
    recipient: &str,
    caps: &[Cap],
    remove: bool,
    now: i64,
    approver: Option<&str>,
) -> Result<Option<&'static str>> {
    if remove {
        // Exactly the named recipient's rows for THIS session: a host-wide
        // grant, another session and the credential itself are untouched.
        let known: i64 = tx.query_row(
            "SELECT COUNT(*) FROM credentials WHERE cred_id = ?1",
            params![recipient],
            |r| r.get(0),
        )?;
        if known == 0 {
            return Ok(Some("unknown recipient credential"));
        }
        // A live host-wide grant (or, for a session removal, a live project grant
        // covering that session) would still authorize access after the row is
        // removed. Never report that as removed: refuse the whole removal,
        // changing nothing (agents never use host-wide rows, so theirs do not count).
        let project_scope = super::envelope::parse_project_grant_scope(session);
        for cap in caps {
            let host_wide: i64 = tx.query_row(
                "SELECT COUNT(*) FROM grants g JOIN credentials c ON c.cred_id = g.cred_id
                     WHERE g.cred_id = ?1 AND g.session_id = ?2 AND g.cap = ?3
                       AND g.revoked_at IS NULL AND c.kind <> 'agent'",
                params![recipient, ANY_SESSION, cap.as_str()],
                |r| r.get(0),
            )?;
            if host_wide > 0 {
                return Ok(Some(
                        "the recipient holds a host-wide grant of this capability, which still authorizes the session; nothing was removed",
                    ));
            }
            if project_scope.is_none() && super::envelope::project_grantable_cap(*cap) {
                let via_project: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM grants g
                     WHERE g.cred_id = ?1 AND g.cap = ?3 AND g.revoked_at IS NULL
                       AND g.session_id = ('project:' || (SELECT project_id FROM session_projects WHERE session_id = ?2))",
                    params![recipient, session, cap.as_str()],
                    |r| r.get(0),
                )?;
                if via_project > 0 {
                    return Ok(Some(
                        "the recipient holds a project grant covering this session; remove access on the project or move the session out of the project",
                    ));
                }
            }
        }
        for cap in caps {
            tx.execute(
                "UPDATE grants SET revoked_at = ?4
                     WHERE cred_id = ?1 AND session_id = ?2 AND cap = ?3 AND revoked_at IS NULL",
                params![recipient, session, cap.as_str(), now],
            )?;
            if let Some(project_id) = project_scope {
                tx.execute(
                    "UPDATE session_interactions AS i SET drain_pending = 1
                     WHERE i.cap = ?3
                       AND COALESCE((SELECT parent_cred FROM delegations WHERE dlg_id = i.dlg), i.kid) = ?1
                       AND i.session_id IN (SELECT session_id FROM session_projects WHERE project_id = ?2)
                       AND EXISTS(
                         SELECT 1 FROM session_interaction_projects sip
                         WHERE sip.session_id = i.session_id AND sip.kid = i.kid
                           AND sip.dlg = IFNULL(i.dlg, '') AND sip.cap = i.cap
                           AND sip.epoch = IFNULL(i.epoch, -1)
                       )",
                    params![recipient, project_id, cap.as_str()],
                )?;
            } else {
                tx.execute(
                    "UPDATE session_interactions AS i SET drain_pending = 1
                     WHERE i.session_id = ?2 AND i.cap = ?3
                       AND COALESCE((SELECT parent_cred FROM delegations WHERE dlg_id = i.dlg), i.kid) = ?1",
                    params![recipient, session, cap.as_str()],
                )?;
            }
        }
        if caps.contains(&Cap::SessionWrite) {
            if let Some(project_id) = project_scope {
                tx.execute(
                    "UPDATE agent_inbox SET state = 'revoked', state_at = ?3
                     WHERE kid = ?1 AND state IN ('queued','received')
                       AND session_id IN (SELECT session_id FROM session_projects WHERE project_id = ?2)
                       AND NOT EXISTS(
                         SELECT 1 FROM grants g
                         WHERE g.cred_id = ?1 AND g.session_id = agent_inbox.session_id
                           AND g.cap = 'session.write' AND g.revoked_at IS NULL
                       )",
                    params![recipient, project_id, now],
                )?;
            } else {
                tx.execute(
                    "UPDATE agent_inbox SET state = 'revoked', state_at = ?3
                     WHERE kid = ?1 AND session_id = ?2 AND state IN ('queued','received')",
                    params![recipient, session, now],
                )?;
            }
        }
    } else {
        // Approval only permits capabilities already in this recipient's ceiling.
        let row: Option<(String, Option<i64>)> = tx
            .query_row(
                "SELECT ceiling, revoked_at FROM credentials WHERE cred_id = ?1",
                params![recipient],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((ceiling, revoked)) = row else {
            return Ok(Some("unknown recipient credential"));
        };
        if revoked.is_some() {
            return Ok(Some("recipient credential revoked"));
        }
        if caps
            .iter()
            .any(|cap| !ceiling.split(',').any(|c| c == cap.as_str()))
        {
            return Ok(Some("capability outside the recipient's approved ceiling"));
        }
        for cap in caps {
            // Preserve the approval that activated an existing row before adding
            // another. Epochs keep earlier removals separate from reapproval.
            tx.execute(
                "INSERT INTO grant_approvals(cred_id,session_id,cap,epoch,approver)
                SELECT cred_id,session_id,cap,COALESCE(epoch,0),approver FROM grants g
                WHERE cred_id=?1 AND session_id=?2 AND cap=?3 AND revoked_at IS NULL
                AND NOT EXISTS(SELECT 1 FROM grant_approvals a WHERE a.cred_id=g.cred_id
                    AND a.session_id=g.session_id AND a.cap=g.cap AND a.epoch=COALESCE(g.epoch,0))",
                params![recipient, session, cap.as_str()],
            )?;
            tx.execute(
                    "INSERT INTO grants(cred_id, session_id, cap, granted_at, approver) VALUES(?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(cred_id, session_id, cap) DO UPDATE SET revoked_at = NULL, granted_at = ?4, approver = excluded.approver WHERE grants.revoked_at IS NOT NULL",
                    params![recipient, session, cap.as_str(), now, approver],
                )?;
            tx.execute(
                "INSERT INTO grant_approvals(cred_id,session_id,cap,epoch,approver)
                SELECT cred_id,session_id,cap,COALESCE(epoch,0),?4 FROM grants
                WHERE cred_id=?1 AND session_id=?2 AND cap=?3 AND revoked_at IS NULL",
                params![recipient, session, cap.as_str(), approver],
            )?;
        }
    }
    Ok(None)
}

pub(super) const SCHEMA_VERSION: i64 = 29;
const PAIRED_START_SCHEMA_VERSION: i64 = 24;

/// The per-sender watermark, approval history, and durable outbound delivery
/// for browser vouches. Local refusals use the existing refused_browser_keys table.
const PAIRED_VOUCH_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS vouch_rx_seq(
  source_host_id TEXT PRIMARY KEY, last_seq INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS vouched_browser_keys(
  cred_id TEXT NOT NULL, source_host_id TEXT NOT NULL,
  label TEXT NOT NULL, seq INTEGER NOT NULL, applied_at INTEGER NOT NULL,
  withdrawn_at INTEGER,
  PRIMARY KEY(cred_id, source_host_id));
-- An explicit local undo permits a fresh vouch after an independent
-- approval of this key was revoked. It never restores former grants.
CREATE TABLE IF NOT EXISTS vouch_reapproval(cred_id TEXT PRIMARY KEY);
-- The counter survives unpairing and re-pairing with the same host key.
CREATE TABLE IF NOT EXISTS vouch_tx_seq(
  target_host_id TEXT PRIMARY KEY, last_seq INTEGER NOT NULL);
-- Acknowledged grants stay here so a future revocation can withdraw them.
-- A pending withdrawal replaces a grant and stays until the peer acknowledges.
CREATE TABLE IF NOT EXISTS vouch_outbox(
  target_host_id TEXT NOT NULL, cred_id TEXT NOT NULL, op TEXT NOT NULL CHECK(op IN ('grant','withdraw')),
  seq INTEGER NOT NULL, statement BLOB NOT NULL, signature BLOB NOT NULL,
  queued_at INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
  last_attempt_at INTEGER, last_error TEXT, delivered_at INTEGER,
  PRIMARY KEY(target_host_id, cred_id));
"#;

/// Minimum interval between automatic refreshes of one recorded PR target.
/// A manual signed `pr.sync`, a newly recorded target, or an observed change
/// in meaningful PR metadata resets the per-target delay to this floor.
pub const PR_POLL_MIN_DELAY_SECS: i64 = 60;

/// Upper bound the per-target delay doubles toward on unchanged results
/// and repeated transient failures. Fifteen minutes is enough to keep an
/// idle host near-silent without starving a legitimately quiet PR.
pub const PR_POLL_MAX_DELAY_SECS: i64 = 15 * 60;
const BROWSER_REFUSALS_SCHEMA: &str = r#"
-- Browser keys the owner refused at the startup approval prompt. Bound to the
-- exact credential id (SHA-256 of the public key), so a new key under the same
-- label is a new candidate and is offered again. Approving a refused key from
-- the local page or any other path clears its row.
CREATE TABLE IF NOT EXISTS refused_browser_keys(
  kid TEXT PRIMARY KEY, label TEXT NOT NULL, refused_at INTEGER NOT NULL);
"#;

const PAIRED_MESSAGING_SCHEMA: &str = r#"CREATE TABLE IF NOT EXISTS agent_message_audit(
  message_id TEXT PRIMARY KEY REFERENCES agent_inbox(message_id),
  source_machine TEXT NOT NULL, source_session TEXT NOT NULL, admitted_at INTEGER NOT NULL,
  target_session TEXT NOT NULL, agent TEXT NOT NULL, cwd TEXT NOT NULL, paired INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS paired_session_routes(
  source TEXT NOT NULL, target TEXT NOT NULL, host_id TEXT NOT NULL,
  PRIMARY KEY(source, target, host_id));"#;
/// Target-side durable record of every paired-machine start admitted here.
/// The row is created `pending` by the reservation, becomes `started` when
/// the local launch has been recorded (and, for OpenCode with a model,
/// confirmed by the plugin), and becomes `failed` on a definite launch
/// failure. End authority and the origin APIs accept only `started`, so a
/// bare reservation does not misattribute a child nor authorize ending one.
///
/// `(source_host, source_session, idem)` returns the same child session id
/// on every retry; the child session UUID is unique so no two records name
/// the same local session.
const PAIRED_START_SCHEMA: &str = r#"CREATE TABLE IF NOT EXISTS paired_session_starts(
  source_host TEXT NOT NULL, source_session TEXT NOT NULL, idem TEXT NOT NULL,
  child_session_id TEXT NOT NULL, agent TEXT NOT NULL, cwd TEXT NOT NULL,
  admitted_at INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','started','failed')),
  confirmed_at INTEGER, failed_detail TEXT,
  PRIMARY KEY(source_host, source_session, idem));
CREATE UNIQUE INDEX IF NOT EXISTS paired_session_starts_by_child
  ON paired_session_starts(child_session_id);
-- Source side of paired-machine starts: one row per logical request
-- (source_session, idem) — reserved atomically against its target so the
-- same source session cannot start two children under the same key on
-- different paired targets. The FIRST signed envelope is stored before it
-- is sent and reused byte-for-byte on retry; `request_sha256` binds the
-- semantic request so a different agent, cwd, brief, target or child uuid
-- under the same key is refused.
CREATE TABLE IF NOT EXISTS paired_start_sends(
  source_session TEXT NOT NULL, idem TEXT NOT NULL,
  host_id TEXT NOT NULL,
  request_sha256 BLOB NOT NULL, child_session_id TEXT NOT NULL,
  payload BLOB NOT NULL, sig BLOB NOT NULL, kid TEXT NOT NULL,
  exp INTEGER NOT NULL, state TEXT NOT NULL, detail TEXT,
  PRIMARY KEY(source_session, idem));
CREATE UNIQUE INDEX IF NOT EXISTS paired_start_sends_by_child
  ON paired_start_sends(child_session_id);"#;
const PAIRED_START_ADMISSIONS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS paired_start_admissions(
  kid TEXT NOT NULL, jti TEXT NOT NULL, kind TEXT NOT NULL,
  source_host TEXT NOT NULL, source_session TEXT NOT NULL, idem TEXT NOT NULL,
  launch_token TEXT NOT NULL UNIQUE,
  PRIMARY KEY(kid, jti),
  FOREIGN KEY(kid, jti) REFERENCES op_journal(kid, jti) ON DELETE CASCADE)";
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS host_identity(
  id INTEGER PRIMARY KEY CHECK(id = 1), pkcs8 BLOB NOT NULL, public_key BLOB NOT NULL, created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS credentials(
  cred_id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('owner','agent')),
  alg TEXT NOT NULL CHECK(alg IN ('es256','ed25519')), public_key BLOB NOT NULL,
  label TEXT NOT NULL, ceiling TEXT NOT NULL, approved_at INTEGER NOT NULL, revoked_at INTEGER,
  vouch_host_id TEXT, vouch_host_key TEXT);
CREATE TABLE IF NOT EXISTS grants(
  cred_id TEXT NOT NULL REFERENCES credentials(cred_id), session_id TEXT NOT NULL,
  cap TEXT NOT NULL, granted_at INTEGER NOT NULL, revoked_at INTEGER,
  PRIMARY KEY(cred_id, session_id, cap));
CREATE TABLE IF NOT EXISTS op_journal(
  kid TEXT NOT NULL, jti TEXT NOT NULL, payload_sha256 BLOB NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('admitted','dispatching','done','uncertain','failed')),
  result TEXT, session_id TEXT NOT NULL, admitted_at INTEGER NOT NULL,
  PRIMARY KEY(kid, jti));
-- Stream-class frames (keystrokes, resize, repaint) are not journaled as
-- operations, but each frame's jti is consumed durably BEFORE its effect, so a
-- frame is delivered at most once across host restarts. Rows are only needed
-- while the frame could still verify (exp + skew) and are pruned on use.
CREATE TABLE IF NOT EXISTS stream_frames(
  kid TEXT NOT NULL, jti TEXT NOT NULL, exp INTEGER NOT NULL,
  PRIMARY KEY(kid, jti)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS stream_frames_by_exp ON stream_frames(exp);
-- Passkey ceremonies. A challenge row holds the library's opaque ceremony state
-- and the IMMUTABLE request it was issued for; finishing takes only the row id.
CREATE TABLE IF NOT EXISTS challenges(
  id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('enroll','delegate','browser_trust')),
  state TEXT NOT NULL, params TEXT NOT NULL,
  created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, consumed_at INTEGER);
-- Verified registrations awaiting LOCAL approval of the actual credential.
CREATE TABLE IF NOT EXISTS pending_credentials(
  cred_id TEXT PRIMARY KEY, kind TEXT NOT NULL, label TEXT NOT NULL, grants TEXT NOT NULL,
  rp_id TEXT NOT NULL, passkey TEXT NOT NULL, created_at INTEGER NOT NULL,
  vouch_host_id TEXT, vouch_host_key TEXT);
-- Temporary browser signing keys. Authority = caps ∩ the parent's CURRENT grants.
CREATE TABLE IF NOT EXISTS delegations(
  dlg_id TEXT PRIMARY KEY, parent_cred TEXT NOT NULL REFERENCES credentials(cred_id),
  browser_kid TEXT NOT NULL, browser_pub BLOB NOT NULL, alg TEXT NOT NULL CHECK(alg = 'es256'),
  caps TEXT NOT NULL, issued_at INTEGER NOT NULL, not_after INTEGER NOT NULL, revoked_at INTEGER);
-- Canonical local session record: where it runs, which native agent session it
-- resumes, and how it was launched. Written only by this host (signed start,
-- wrapper registration, adoption of local checkpoints), never from a remote frame.
CREATE TABLE IF NOT EXISTS sessions(
  session_id TEXT PRIMARY KEY, agent TEXT NOT NULL, cwd TEXT NOT NULL, resume_id TEXT,
  launcher TEXT NOT NULL, adk_statusline INTEGER NOT NULL DEFAULT 0,
  origin TEXT NOT NULL CHECK(origin IN ('signed_start','adopted')),
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS remote_imports(
  session_id TEXT PRIMARY KEY REFERENCES sessions(session_id) ON DELETE CASCADE,
  resume_mode TEXT NOT NULL CHECK(resume_mode IN ('native','continuation','unsupported')));
-- Restore intent is separate from canonical metadata: closing a session keeps
-- its history and resume identity without making it reopen at startup.
CREATE TABLE IF NOT EXISTS local_restore(
  session_id TEXT PRIMARY KEY REFERENCES sessions(session_id) ON DELETE CASCADE,
  server TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS local_restore_imports(server TEXT PRIMARY KEY);
-- Pull requests THIS host was told, by a signed operation, to work on for a
-- session. Automatic polling reads only these rows: a server-supplied list never
-- adds one. Written by this host only.
CREATE TABLE IF NOT EXISTS session_pr_targets(
  session_id TEXT NOT NULL, owner TEXT NOT NULL, repo TEXT NOT NULL, number INTEGER NOT NULL,
  added_at INTEGER NOT NULL, PRIMARY KEY(session_id, owner, repo, number));
-- Agent messages this host admitted from a signed `agent.message`. The text,
-- sender key, signed expiry and request digest are what the signature covered;
-- nothing in a row comes from the server. Delivery re-checks the sender's CURRENT
-- grant for the recipient session, so a removed grant stops queued items.
-- `message_id` is derived from (kid, jti): each signer has its own id space.
-- `jti` and `source_host` (the sender's signed own host id) are added below.
CREATE TABLE IF NOT EXISTS agent_inbox(
  message_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, source_session TEXT NOT NULL,
  kid TEXT NOT NULL, text TEXT NOT NULL, reply_to TEXT, signed_exp INTEGER NOT NULL,
  payload_sha256 BLOB NOT NULL, admitted_at INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'queued', state_at INTEGER NOT NULL);
-- Sender side: this host's agent signing key (distinct from the host identity key).
CREATE TABLE IF NOT EXISTS agent_key(
  id INTEGER PRIMARY KEY CHECK(id = 1), pkcs8 BLOB NOT NULL, public_key BLOB NOT NULL, created_at INTEGER NOT NULL);
-- Sender side: recipients the local user paired by hand. host_key is the pinned
-- public key of the recipient host; central discovery never writes here.
CREATE TABLE IF NOT EXISTS agent_targets(
  session_id TEXT PRIMARY KEY, host_id TEXT NOT NULL, host_key BLOB NOT NULL, label TEXT NOT NULL, added_at INTEGER NOT NULL);
-- Sender side: one row per logical send (source, target, idempotency key). The
-- FIRST signed envelope is stored before it is sent and reused byte-for-byte on
-- retry; `request_sha256` binds the semantic request so a different body, reply,
-- source or target under the same key is refused.
CREATE TABLE IF NOT EXISTS agent_sends(
  source_session TEXT NOT NULL, target_session TEXT NOT NULL, idem TEXT NOT NULL,
  request_sha256 BLOB NOT NULL, attempt INTEGER NOT NULL, message_id TEXT NOT NULL,
  payload BLOB NOT NULL, sig BLOB NOT NULL, kid TEXT NOT NULL, host_id TEXT NOT NULL,
  exp INTEGER NOT NULL, state TEXT NOT NULL, detail TEXT,
  PRIMARY KEY(source_session, target_session, idem));
-- Native agent identity of a local session, bound by a local process that proved
-- it (wrapper environment / owned endpoint). Never written from server metadata.
-- A native id belongs to at most one session and a session keeps its first one.
CREATE TABLE IF NOT EXISTS native_bindings(
  session_id TEXT PRIMARY KEY, native TEXT NOT NULL UNIQUE, bound_at INTEGER NOT NULL);
-- Which signed authorities put content into a session's terminal, so a
-- revocation can interrupt the work they started. Written by this host BEFORE
-- the effect is handed to the terminal; no age or count limit; kept across host
-- restarts (a revocation made while no host ran is acted on when the wrapper
-- reconnects); cleared when a fresh agent process registers for the session.
CREATE TABLE IF NOT EXISTS session_interactions(
  session_id TEXT NOT NULL, kid TEXT NOT NULL, dlg TEXT, cap TEXT NOT NULL, epoch INTEGER,
  recorded_at INTEGER NOT NULL);
CREATE UNIQUE INDEX IF NOT EXISTS session_interactions_by_authority
  ON session_interactions(session_id, kid, IFNULL(dlg, ''), cap, IFNULL(epoch, -1));
-- Same-machine handoffs requested over the local socket (idempotent per source+key).
CREATE TABLE IF NOT EXISTS agent_handoffs(
  source_session TEXT NOT NULL, idem TEXT NOT NULL, child TEXT NOT NULL, agent TEXT NOT NULL,
  brief_sha256 BLOB NOT NULL, state TEXT NOT NULL, error TEXT, created_at INTEGER NOT NULL,
  PRIMARY KEY(source_session, idem));
-- One-use challenges for private channel offers. A challenge is consumed by the
-- first offer that names it, whatever the outcome, and every open challenge is
-- consumed when the host starts: none survives a restart.
-- Machines of the same owner, paired by the owner here (locally, or by a
-- signed `machine.pair` from a key with full control). The machine's agent key
-- is an owner credential with full control on this host while it is paired;
-- unpairing revokes that credential and keeps the row (`unpaired_at`).
CREATE TABLE IF NOT EXISTS paired_machines(
  host_id TEXT PRIMARY KEY, host_key BLOB NOT NULL, agent_kid TEXT NOT NULL,
  label TEXT NOT NULL, paired_at INTEGER NOT NULL, unpaired_at INTEGER);
-- Machines the owner refused at the startup pairing prompt. Bound to the
-- exact identity key: a new key under the same name is a new candidate and
-- is offered again. A later `machine pair` for the same key clears the row.
CREATE TABLE IF NOT EXISTS refused_machines(
  host_id TEXT PRIMARY KEY, host_key BLOB NOT NULL,
  label TEXT NOT NULL, refused_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS peer_challenges(
  id TEXT PRIMARY KEY, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
  consumed_at INTEGER, kid TEXT, offer_sha256 BLOB);
"#;

/// How long a private channel challenge can be used.
pub const PEER_CHALLENGE_TTL_SECS: i64 = 60;
/// Most unused, unexpired private channel challenges at once.
const MAX_OPEN_PEER_CHALLENGES: i64 = 16;

/// Host-wide scope marker in `grants.session_id`.
pub const ANY_SESSION: &str = "*";

/// What a paired machine holds here, host-wide: everything its owner can do.
pub const FULL_CONTROL: [Cap; 10] = [
    Cap::HistoryRead,
    Cap::SessionWrite,
    Cap::SessionStart,
    Cap::SessionReopen,
    Cap::SessionManageSharing,
    Cap::PrComment,
    Cap::SettingsRead,
    Cap::SettingsWrite,
    Cap::PasskeyManage,
    Cap::BrowserTrust,
];

/// A machine name as shown and stored: printable, at most 64 characters.
pub fn machine_label(label: &str) -> String {
    let label: String = conversations_core::host_relay::clean_text(label.trim())
        .chars()
        .take(64)
        .collect();
    if label.trim().is_empty() {
        "Unnamed machine".to_owned()
    } else {
        label.trim().to_owned()
    }
}

/// One machine paired on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedMachine {
    pub host_id: String,
    pub host_key: Vec<u8>,
    pub agent_kid: String,
    pub label: String,
    pub paired_at: i64,
    pub approver: Option<String>,
}

/// One colleague host pinned locally for read-only MCP search inside one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPeer {
    pub project_id: String,
    pub host_id: String,
    pub host_key: Vec<u8>,
    pub label: String,
    pub added_at: i64,
}

/// One machine permanently refused here from the startup pairing prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedMachine {
    pub host_id: String,
    pub host_key: Vec<u8>,
    pub label: String,
    pub refused_at: i64,
}

/// One browser key permanently refused here from the startup approval prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedBrowserKey {
    pub kid: String,
    pub label: String,
    pub refused_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Owner,
    Agent,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Owner => "owner",
            Kind::Agent => "agent",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "owner" => Some(Kind::Owner),
            "agent" => Some(Kind::Agent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub cap: Cap,
    /// `None` = host-wide.
    pub session: Option<String>,
    /// `ceiling:<cap>`: approve the capability CATEGORY for this credential
    /// without granting it on any session. Sessions are added later by an owner
    /// signing `grant.add`; the ceiling bounds what they can ever add.
    pub ceiling_only: bool,
}

impl Grant {
    /// `session.start` (host-wide), `session.write:<uuid>`, or `ceiling:<cap>`.
    pub fn parse(value: &str) -> Result<Self> {
        if let Some(name) = value.strip_prefix("ceiling:") {
            let cap = Cap::parse(name).with_context(|| format!("unknown capability `{name}`"))?;
            return Ok(Self {
                cap,
                session: None,
                ceiling_only: true,
            });
        }
        let (cap, session) = match value.split_once(':') {
            Some((cap, session)) => (cap, Some(session)),
            None => (value, None),
        };
        let cap = Cap::parse(cap).with_context(|| format!("unknown capability `{cap}`"))?;
        if let Some(session) = session {
            if let Some(project_id) = super::envelope::parse_project_grant_scope(session) {
                ensure!(
                    super::envelope::valid_session_id(project_id),
                    "grant project must be a lowercase UUID"
                );
                ensure!(
                    super::envelope::project_grantable_cap(cap),
                    "{} cannot be scoped to a project",
                    cap.as_str()
                );
            } else {
                ensure!(
                    super::envelope::valid_session_id(session),
                    "grant session must be a lowercase UUID"
                );
                ensure!(
                    !cap.creates_sessions() && !cap.host_scoped(),
                    "{} cannot be scoped to one session",
                    cap.as_str()
                );
            }
        }
        Ok(Self {
            cap,
            session: session.map(str::to_owned),
            ceiling_only: false,
        })
    }
}

/// Where a journaled operation is in its lifecycle: `Admitted` (journaled, effect
/// not started) -> `dispatching` (effect may be in progress, entered only through
/// [`Store::begin`]) -> one settled state.
/// `Uncertain` is settled for replay (never re-run) but a connected wrapper can
/// still resolve an uncertain start to `Done` ([`Store::confirm_start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalState {
    Done,
    Uncertain,
    Failed,
}

impl JournalState {
    pub fn as_str(self) -> &'static str {
        match self {
            JournalState::Done => "done",
            JournalState::Uncertain => "uncertain",
            JournalState::Failed => "failed",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    /// Admitted under grant activation `epoch` (and project `membership_epoch`
    /// when authorized through a project grant).
    New {
        epoch: i64,
        membership_epoch: Option<i64>,
    },
    /// The operation was applied inside the admission transaction (a local
    /// authority change); there is no separate effect to run.
    Applied(&'static str),
    PairedStartOutcome(&'static str),
    Duplicate {
        state: String,
        result: Option<String>,
    },
    PayloadMismatch,
    Denied(&'static str),
}

#[derive(Debug)]
pub struct PairedSourceRefused(anyhow::Error);

impl std::fmt::Display for PairedSourceRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for PairedSourceRefused {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

/// What one [`Store::revoke_credential`] changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revocation {
    /// The credential was already revoked before this call.
    pub already: bool,
    pub grants: usize,
    pub delegations: usize,
    pub messages: usize,
    /// Browser keys that signed under this credential's delegations: their
    /// queued effects are revoked with it.
    pub browser_keys: Vec<String>,
}

/// The result of [`Store::rotate_agent_key`].
#[derive(Debug)]
pub struct AgentKeyRotation {
    pub old: Option<String>,
    pub new: String,
    /// `None` when the old key was not approved here (already revoked or never used).
    pub revoked: Option<Revocation>,
    /// Paired machines, `(host id, label)`, that still trust the old key.
    pub machines: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct InboxRow {
    pub message_id: String,
    pub session_id: String,
    pub source_session: String,
    pub kid: String,
    pub text: String,
    pub reply_to: Option<String>,
    pub admitted_at: i64,
    pub state: String,
}

impl InboxRow {
    /// The shape the harness delivery consumers expect.
    pub fn into_agent_message(self) -> conversations_core::messaging::AgentMessage {
        use conversations_core::messaging::{AgentMessage, AgentMessageStatus};
        AgentMessage {
            id: self.message_id.clone(),
            project_id: None,
            sender_session_id: self.source_session,
            sender_owner_email: None,
            recipient_session_id: self.session_id,
            text: self.text,
            reply_to: self.reply_to,
            idempotency_key: self.message_id,
            created_at: super::super::agent_link::iso(self.admitted_at),
            received_at: (self.state == "received")
                .then(|| super::super::agent_link::iso(self.admitted_at)),
            acknowledged_at: None,
            status: if self.state == "received" {
                AgentMessageStatus::Received
            } else {
                AgentMessageStatus::Queued
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct SendRow {
    pub source: String,
    pub target: String,
    pub idem: String,
    pub request_sha256: Vec<u8>,
    pub attempt: i64,
    pub message_id: String,
    pub payload: Vec<u8>,
    pub sig: Vec<u8>,
    pub kid: String,
    pub host_id: String,
    pub exp: i64,
    pub state: String,
    pub detail: Option<String>,
    /// When the recipient host last vouched for `state` (signed answer).
    pub checked_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct HandoffRow {
    pub child: String,
    pub agent: String,
    pub brief_sha256: Vec<u8>,
    pub state: String,
    pub error: Option<String>,
}

/// A matched (source_host, source_session, idem) reservation on the target.
///
/// Reservations start in `pending`, become `started` once the local launch
/// records and (where applicable) confirms the child session, and become
/// `failed` on a definite launch failure. End authority and the origin APIs
/// accept only `started`: a bare reservation does not authorize end nor
/// attribute an existing local session to a paired machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedStartRow {
    pub child: String,
    pub agent: String,
    pub cwd: String,
    pub admitted_at: i64,
    pub state: String,
    pub detail: Option<String>,
}

/// The full durable record of a remote start on this host, used for the UI
/// origin row of a paired-started session and for the paired-end authority
/// (via a scoped SQL query).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedStartRecord {
    pub source_host: String,
    pub source_session: String,
    pub idem: String,
    pub child: String,
    pub agent: String,
    pub cwd: String,
    pub admitted_at: i64,
}

/// Source-side durable record of one paired-start request this machine sent to
/// a paired target. The signed bytes are stored before the first send and
/// reused byte-for-byte on retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedStartSendRow {
    pub source_session: String,
    pub host_id: String,
    pub idem: String,
    pub request_sha256: Vec<u8>,
    pub child: String,
    pub payload: Vec<u8>,
    pub sig: Vec<u8>,
    pub kid: String,
    pub exp: i64,
    pub state: String,
    pub detail: Option<String>,
}

pub struct Store {
    pub(super) conn: Connection,
    pub(super) dir: std::path::PathBuf,
}

/// PKCS#8 v1 prefix of an Ed25519 seed (RFC 8410), for test identities.
#[cfg(test)]
fn hex_prefix() -> [u8; 16] {
    [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ]
}

pub fn now_secs() -> i64 {
    #[cfg(test)]
    if let Some(fixed) = test_clock::get() {
        return fixed;
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Open (creating if needed) an owner-only SQLite file `<dir>/<file>`. The
/// parent must already be an owner-only directory; the database and its WAL/SHM
/// files are 0600. Shared by the authority and local-history databases.
pub(crate) fn open_private(dir: &Path, file: &str) -> Result<Connection> {
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    let meta = std::fs::symlink_metadata(dir)
        .with_context(|| format!("host runtime directory {}", dir.display()))?;
    ensure!(
        meta.is_dir() && meta.uid() == euid && meta.mode() & 0o077 == 0,
        "host runtime directory must be an owner-only directory: {}",
        dir.display()
    );
    // Serialize the brief create/open boundary within this process: no other
    // thread may open SQLite on a newly created file before its creator closes
    // the raw descriptor. SQLite connections remain concurrent after open.
    static OPEN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let opening = OPEN
        .lock()
        .map_err(|_| anyhow::anyhow!("private database open lock poisoned"))?;
    let path = dir.join(file);
    // Never raw-open an EXISTING SQLite inode. POSIX close() releases every
    // fcntl lock this process holds on that inode, including locks belonging to
    // other live SQLite connections. That can permit another process to remove
    // WAL/SHM files still in use and corrupt the database.
    // Exclusive creation also sets final permissions before SQLite touches it;
    // SQLite gives the WAL/SHM files the main database's permissions.
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(created) => drop(created),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let meta = std::fs::symlink_metadata(&path)?;
    ensure!(
        meta.is_file() && meta.uid() == euid && meta.mode() & 0o077 == 0,
        "authority database must be an owner-only file: {}",
        path.display()
    );
    let conn = Connection::open(&path)?;
    drop(opening);
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let journal: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    if !journal.eq_ignore_ascii_case("wal") {
        // SQLite's initial journal-mode change can return BUSY without using
        // its busy timeout. Serialize only this cold transition across CLI
        // processes, then recheck in case another opener already completed it.
        // A separate file avoids interfering with SQLite's own database locks.
        let initialization = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join(format!("{file}.init.lock")))?;
        // SAFETY: initialization is an open descriptor, closed after this branch.
        if unsafe { libc::flock(initialization.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error()).context("initializing WAL journal");
        }
        let journal: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        if !journal.eq_ignore_ascii_case("wal") {
            conn.pragma_update(None, "journal_mode", "WAL")?;
        }
    }
    // Replay and revocation records must survive power loss.
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(conn)
}

/// Rules every credential approval obeys, whatever its key type.
pub fn validate_enrollment(kind: Kind, label: &str, grants: &[Grant]) -> Result<()> {
    ensure!(
        !label.is_empty() && label.len() <= 64 && !label.chars().any(char::is_control),
        "label must be 1-64 printable characters"
    );
    ensure!(!grants.is_empty(), "enroll at least one grant");
    if kind == Kind::Agent {
        ensure!(
            grants.iter().all(|g| !g.cap.creates_sessions()),
            "agent keys cannot be granted session.start or session.reopen"
        );
        ensure!(
            grants.iter().all(|g| g.cap != Cap::SessionManageSharing),
            "agent keys cannot manage sharing"
        );
        ensure!(
            grants.iter().all(|g| !g.cap.owner_only()),
            "agent keys cannot hold pull-request or host-settings capabilities"
        );
        ensure!(
            grants.iter().all(|g| g.ceiling_only || g.session.is_some()),
            "agent keys need an explicit session for every grant (session.write:<uuid>)"
        );
    }
    Ok(())
}

/// The parent credential of a live delegation, or why it is not usable now.
/// Expiry, revocation and the delegation's own scope are checked here, inside
/// the admission transaction.
pub(super) fn delegated_parent(
    tx: &rusqlite::Connection,
    kid: &str,
    cap: Cap,
    session_id: &str,
    dlg: &str,
    now: i64,
) -> Result<std::result::Result<String, &'static str>> {
    Ok(delegated_parent_activation(tx, kid, cap, session_id, dlg, now)?.map(|(parent, _)| parent))
}

/// Like [`delegated_parent`], also returning `Some(membership_epoch)` when the
/// delegation only authorizes `session_id` via a `project:<uuid>` scope.
pub(super) fn delegated_parent_activation(
    tx: &rusqlite::Connection,
    kid: &str,
    cap: Cap,
    session_id: &str,
    dlg: &str,
    now: i64,
) -> Result<std::result::Result<(String, Option<i64>), &'static str>> {
    let row: Option<(String, String, String, i64, Option<i64>)> = tx
        .query_row(
            "SELECT parent_cred, browser_kid, caps, not_after, revoked_at FROM delegations WHERE dlg_id = ?1",
            params![dlg],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((parent, browser_kid, caps, not_after, revoked)) = row else {
        return Ok(Err("unknown delegation"));
    };
    if browser_kid != kid {
        return Ok(Err("delegation belongs to another key"));
    }
    if revoked.is_some() {
        return Ok(Err("delegation revoked"));
    }
    if now > not_after {
        return Ok(Err("delegation expired"));
    }
    let parsed: Vec<Grant> = caps
        .split(',')
        .filter_map(|grant| Grant::parse(grant).ok())
        .filter(|grant| grant.cap == cap)
        .collect();
    let direct_match = parsed.iter().any(|grant| match &grant.session {
        None => true,
        // A listing is filtered per session afterwards.
        Some(_) if cap == Cap::HistoryRead && session_id == super::envelope::HOST_SCOPE => true,
        Some(session) => {
            !cap.creates_sessions()
                && !cap.host_scoped()
                && super::envelope::parse_project_grant_scope(session).is_none()
                && *session == session_id
        }
    });
    if direct_match {
        return Ok(Ok((parent, None)));
    }
    if !cap.creates_sessions() && !cap.host_scoped() && super::envelope::project_grantable_cap(cap)
    {
        for grant in &parsed {
            let Some(project_id) = grant
                .session
                .as_deref()
                .and_then(super::envelope::parse_project_grant_scope)
            else {
                continue;
            };
            let membership: Option<i64> = tx
                .query_row(
                    "SELECT membership_epoch FROM session_projects WHERE session_id = ?1 AND project_id = ?2",
                    params![session_id, project_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(me) = membership {
                return Ok(Ok((parent, Some(me))));
            }
        }
    }
    Ok(Err("operation outside the delegation's scope"))
}

fn unknown_session(tx: &rusqlite::Connection, session_id: &str) -> Result<Option<&'static str>> {
    let known: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sessions WHERE session_id = ?1",
        params![session_id],
        |r| r.get(0),
    )?;
    Ok((known == 0).then_some("unknown local session"))
}

/// Checks that bind a paired-machine start or end to the pairing, the
/// originating source session and the guest-typing rule AS THEY STAND NOW.
/// Called from admission, from the pre-effect recheck in [`Store::begin`],
/// and when an exact duplicate would replay a stored outcome to a signer
/// whose pairing or lineage may have changed. A paired op never travels
/// through a browser delegation, so `via_delegation` is also refused here.
pub(super) fn paired_operation_denial(
    tx: &rusqlite::Connection,
    cred_id: &str,
    op: &Verified,
    via_delegation: bool,
    now: i64,
) -> Result<Option<&'static str>> {
    match &op.op {
        Operation::PairedAgentStart { source_host, .. }
        | Operation::PairedStartOutcome { source_host, .. } => {
            let paired: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM paired_machines WHERE agent_kid=?1 AND unpaired_at IS NULL AND host_id=?2)",
                params![cred_id, source_host], |row| row.get(0))?;
            if via_delegation || !paired {
                return Ok(Some(
                    "only a currently paired machine may start a session here",
                ));
            }
            Ok(None)
        }
        Operation::PairedAgentEnd {
            session,
            source,
            source_host,
        } => {
            let paired: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM paired_machines WHERE agent_kid=?1 AND unpaired_at IS NULL AND host_id=?2)",
                params![cred_id, source_host], |row| row.get(0))?;
            if via_delegation || !paired {
                return Ok(Some(
                    "only a currently paired machine may end a session it started here",
                ));
            }
            // End requires a CONFIRMED start by this paired machine's source
            // session: a bare reservation left behind by a failed start, or a
            // collision with an existing local session, does not authorize end.
            let started: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM paired_session_starts
                 WHERE child_session_id=?1 AND source_host=?2 AND source_session=?3 AND state='started')",
                params![session, source_host, source],
                |row| row.get(0),
            )?;
            if !started {
                return Ok(Some(
                    "this paired machine did not start the session it names",
                ));
            }
            if !paired_tools_allowed(tx, session, now)? {
                return Ok(Some("recipient session allows guest typing"));
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Whether credential `cred_id` currently holds the authority `op` needs: not
/// revoked, an allowed kind, inside its approved ceiling, and a present grant
/// for this capability (and session). `via_delegation` additionally requires
/// the credential to be a passkey, the only kind that can parent a delegation.
fn authority_denial(
    tx: &rusqlite::Connection,
    cred_id: &str,
    op: &Verified,
    via_delegation: bool,
    now: i64,
) -> Result<Option<&'static str>> {
    let paired_host = match &op.op {
        Operation::AgentMessage {
            paired: true,
            source_host,
            ..
        } => Some(Some(source_host)),
        Operation::AgentStatus {
            source: Some(_), ..
        } => Some(None),
        _ => None,
    };
    if let Some(host) = paired_host {
        if !paired_tools_allowed(tx, op.op.session_id(), now)? {
            return Ok(Some("recipient session allows guest typing"));
        }
        let paired: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM paired_machines WHERE agent_kid=?1 AND unpaired_at IS NULL AND (?2 IS NULL OR host_id=?2))",
            params![cred_id, host], |row| row.get(0))?;
        if via_delegation || !paired {
            return Ok(Some(
                "only a currently paired machine may message a private session",
            ));
        }
    }
    if let Operation::AgentMessage {
        source,
        paired: false,
        ..
    } = &op.op
    {
        if local_agent_key_id(tx)?.as_deref() == Some(cred_id)
            && !local_message_allowed(tx, source, op.op.session_id(), now)?
        {
            return Ok(Some(
                "local agent messaging requires matching sharing permissions",
            ));
        }
    }
    if matches!(
        op.op,
        Operation::PairedAgentStart { .. }
            | Operation::PairedStartOutcome { .. }
            | Operation::PairedAgentEnd { .. }
    ) {
        if let Some(reason) = paired_operation_denial(tx, cred_id, op, via_delegation, now)? {
            return Ok(Some(reason));
        }
    }
    if matches!(op.op, Operation::SessionRename { .. }) || op.op.owner_metadata() {
        match credential_allows(tx, cred_id, op.op.capability(), via_delegation)? {
            Ok(Kind::Owner) => {}
            Ok(_) => return Ok(Some("only an owner credential may change session metadata")),
            Err(reason) => return Ok(Some(reason)),
        }
    }
    if matches!(
        op.op,
        Operation::SessionsList {
            paired_source: Some(_),
            ..
        }
    ) {
        let paired = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM paired_machines WHERE agent_kid = ?1 AND unpaired_at IS NULL)",
            params![cred_id],
            |row| row.get::<_, bool>(0),
        )?;
        if via_delegation || !paired {
            return Ok(Some(
                "only a currently paired machine may discover agent sessions",
            ));
        }
    }
    if op.is_listing() {
        return Ok(credential_allows(tx, cred_id, op.op.capability(), via_delegation)?.err());
    }
    holds_authority(
        tx,
        cred_id,
        op.op.capability(),
        Some(op.op.session_id()),
        via_delegation,
    )
}

/// The CURRENT authority of `op`'s signer, with the same delegation, parent,
/// grant and session rules as admission: the refusal, or the exact rows the
/// authority rests on now (see [`authority_rows`]).
pub(super) fn current(
    tx: &rusqlite::Transaction<'_>,
    op: &Verified,
    now: i64,
) -> Result<std::result::Result<String, &'static str>> {
    let parent = match &op.dlg {
        None => op.kid.clone(),
        Some(dlg) => match delegated_parent(
            tx,
            &op.kid,
            op.op.capability(),
            op.op.session_id(),
            dlg,
            now,
        )? {
            Ok(parent) => parent,
            Err(reason) => return Ok(Err(reason)),
        },
    };
    if let Some(reason) = authority_denial(tx, &parent, op, op.dlg.is_some(), now)? {
        return Ok(Err(reason));
    }
    // A failed start may already have removed its provisional session record.
    // Reopen still requires the existing session at revalidation.
    if op.op.capability() != Cap::SessionStart
        && !op.op.capability().host_scoped()
        && !op.is_listing()
        && !op.op.global_owner_metadata()
    {
        if let Some(reason) = unknown_session(tx, op.op.session_id())? {
            return Ok(Err(reason));
        }
    }
    Ok(Ok(authority_rows(tx, &parent, op)?))
}

/// The authority rows `op` rests on, as one comparable value: the parent
/// credential, the delegation (if any) and every live grant row that could
/// authorize it, with their never-reused activation epochs. Any revocation,
/// removal/re-grant (including in the same second), ceiling or delegation
/// change invalidates a queued read. Listing snapshots conservatively bind all
/// eligible grants; each returned session is also checked independently.
fn authority_rows(tx: &rusqlite::Transaction<'_>, parent: &str, op: &Verified) -> Result<String> {
    type Row5<A, B, C> = Option<(A, B, C, i64, Option<i64>)>;
    let credential: Row5<String, String, String> = tx
        .query_row(
            "SELECT kind, ceiling, auth, approved_at, revoked_at FROM credentials WHERE cred_id = ?1",
            params![parent],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let delegation: Row5<String, String, i64> = match &op.dlg {
        None => None,
        Some(dlg) => tx
            .query_row(
                "SELECT browser_kid, caps, issued_at, not_after, revoked_at FROM delegations WHERE dlg_id = ?1",
                params![dlg],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?,
    };
    let session_project: Option<(String, i64)> = if !op.is_listing()
        && !op.op.global_owner_metadata()
        && !op.op.capability().host_scoped()
    {
        tx.query_row(
            "SELECT project_id, membership_epoch FROM session_projects WHERE session_id = ?1",
            params![op.op.session_id()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    } else {
        None
    };
    let session_project_scope = session_project
        .as_ref()
        .map(|(project_id, _)| super::envelope::project_grant_scope(project_id));
    let mut statement = tx.prepare(
        "SELECT session_id, COALESCE(epoch, 0) FROM grants
         WHERE cred_id = ?1 AND cap = ?2 AND revoked_at IS NULL
           AND (?3 OR session_id = ?4 OR session_id = ?5 OR (?6 IS NOT NULL AND session_id = ?6))
         ORDER BY session_id",
    )?;
    let grants = statement
        .query_map(
            params![
                parent,
                op.op.capability().as_str(),
                op.is_listing() || matches!(op.op, Operation::CommunicationsList { .. }),
                ANY_SESSION,
                op.op.session_id(),
                session_project_scope,
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let listing_project_epoch: Option<(i64, i64)> = if op.is_listing() {
        Some(tx.query_row(
            "SELECT COUNT(*), COALESCE(MAX(membership_epoch), 0) FROM session_projects",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    } else {
        None
    };
    let project_write_grants = if matches!(op.op, Operation::SessionsList { projects: true, .. }) {
        let mut stmt = tx.prepare(
            "SELECT session_id, COALESCE(epoch, 0) FROM grants
             WHERE cred_id = ?1 AND cap = ?2 AND revoked_at IS NULL
               AND (session_id = ?3 OR session_id = ?4)
             ORDER BY session_id",
        )?;
        let rows = stmt
            .query_map(
                params![
                    parent,
                    Cap::SessionWrite.as_str(),
                    ANY_SESSION,
                    super::envelope::HOST_SCOPE
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    } else {
        Vec::new()
    };
    let pairing_epoch = match &op.op {
        Operation::PairedAgentStart { source_host, .. }
        | Operation::PairedStartOutcome { source_host, .. }
        | Operation::PairedAgentEnd { source_host, .. } => tx
            .query_row(
                "SELECT epoch FROM pairing_activations WHERE host_id=?1",
                params![source_host],
                |r| r.get::<_, i64>(0),
            )
            .optional()?,
        _ => None,
    };
    Ok(serde_json::to_string(&(
        parent,
        credential,
        delegation,
        grants,
        project_write_grants,
        pairing_epoch,
        session_project,
        listing_project_epoch,
    ))?)
}

pub(super) fn same_authority(
    tx: &rusqlite::Transaction<'_>,
    op: &Verified,
    now: i64,
) -> Result<bool> {
    let Some(admitted) = &op.admitted_under else {
        return Ok(false);
    };
    if now > op.exp {
        return Ok(false);
    }
    Ok(current(tx, op, now)?.is_ok_and(|rows| rows == *admitted))
}

/// One local session in a private listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSession {
    pub session_id: String,
    pub agent: String,
    pub cwd: String,
    pub created_at: i64,
}

/// `scope`: `Some(session)` = authority over that session (a host-wide grant
/// also counts); `None` = host-wide authority is required (used when issuing a
/// delegation that is itself host-wide). Session-creating capabilities are
/// always host-wide.
pub(super) fn holds_authority(
    tx: &rusqlite::Connection,
    cred_id: &str,
    cap: Cap,
    scope: Option<&str>,
    via_delegation: bool,
) -> Result<Option<&'static str>> {
    Ok(current_grant(tx, cred_id, cap, scope, via_delegation, None)?.err())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct GrantActivation {
    pub epoch: i64,
    pub membership_epoch: Option<i64>,
}

/// [`holds_authority`], returning the epoch of the grant activation that gives
/// it (the highest, if several rows do). `epoch: Some(e)` counts only the
/// activation `e`: a grant removed and granted again is a different one.
pub(super) fn current_grant(
    tx: &rusqlite::Connection,
    cred_id: &str,
    cap: Cap,
    scope: Option<&str>,
    via_delegation: bool,
    epoch: Option<i64>,
) -> Result<std::result::Result<i64, &'static str>> {
    Ok(
        current_grant_activation(tx, cred_id, cap, scope, via_delegation, epoch, None)?
            .map(|activation| activation.epoch),
    )
}

/// Like [`current_grant`], also returning (and optionally verifying) the exact
/// `session_projects.membership_epoch` when authority comes from a project grant.
pub(super) fn current_grant_activation(
    tx: &rusqlite::Connection,
    cred_id: &str,
    cap: Cap,
    scope: Option<&str>,
    via_delegation: bool,
    epoch: Option<i64>,
    membership_epoch: Option<i64>,
) -> Result<std::result::Result<GrantActivation, &'static str>> {
    let kind = match credential_allows(tx, cred_id, cap, via_delegation)? {
        Ok(kind) => kind,
        Err(reason) => return Ok(Err(reason)),
    };
    // An agent's authority is only ever explicit sessions/projects, never a host-wide row.
    let host_wide = if kind == Kind::Agent {
        "\u{0}none"
    } else {
        ANY_SESSION
    };
    // Creating a session has no pre-existing session to scope to: host-wide only.
    let session = if cap.creates_sessions() || cap.host_scoped() || scope.is_none() {
        host_wide
    } else {
        scope.unwrap_or(host_wide)
    };
    if membership_epoch.is_none() {
        let direct: Option<i64> = tx.query_row(
            "SELECT MAX(COALESCE(epoch, 0)) FROM grants WHERE cred_id = ?1 AND cap = ?2 AND revoked_at IS NULL
               AND (session_id = ?3 OR session_id = ?4)
               AND (?5 IS NULL OR COALESCE(epoch, 0) = ?5)",
            params![cred_id, cap.as_str(), host_wide, session, epoch],
            |r| r.get(0),
        )?;
        if let Some(e) = direct {
            return Ok(Ok(GrantActivation {
                epoch: e,
                membership_epoch: None,
            }));
        }
    }
    let allow_project_grant = !cap.creates_sessions()
        && !cap.host_scoped()
        && scope.is_some()
        && super::envelope::project_grantable_cap(cap);
    if allow_project_grant {
        let via_project: Option<(i64, i64)> = tx
            .query_row(
                "SELECT COALESCE(g.epoch, 0), sp.membership_epoch
                   FROM session_projects sp
                   JOIN grants g ON g.session_id = ('project:' || sp.project_id)
                  WHERE sp.session_id = ?1 AND g.cred_id = ?2 AND g.cap = ?3
                    AND g.revoked_at IS NULL
                    AND (?4 IS NULL OR COALESCE(g.epoch, 0) = ?4)
                    AND (?5 IS NULL OR sp.membership_epoch = ?5)",
                params![session, cred_id, cap.as_str(), epoch, membership_epoch],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((e, me)) = via_project {
            return Ok(Ok(GrantActivation {
                epoch: e,
                membership_epoch: Some(me),
            }));
        }
    }
    Ok(Err("no current grant"))
}

/// Everything about a credential that does not depend on a session: it exists,
/// is not revoked, may parent a delegation if asked to, has the kind the
/// capability needs, and the capability is inside its approved ceiling.
/// Returns the credential's kind.
pub(super) fn credential_allows(
    tx: &rusqlite::Connection,
    cred_id: &str,
    cap: Cap,
    via_delegation: bool,
) -> Result<std::result::Result<Kind, &'static str>> {
    let credential: Option<(String, String, String, Option<i64>)> = tx
        .query_row(
            "SELECT kind, ceiling, auth, revoked_at FROM credentials WHERE cred_id = ?1",
            params![cred_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((kind, ceiling, auth, revoked)) = credential else {
        return Ok(Err("unknown credential"));
    };
    if revoked.is_some() {
        return Ok(Err("credential revoked"));
    }
    if via_delegation && auth != "passkey" {
        return Ok(Err("delegation parent is not a passkey"));
    }
    let Some(kind) = Kind::parse(&kind) else {
        return Ok(Err("unknown credential kind"));
    };
    // Session creation and sharing management are owner-only no matter what
    // labels or grants say.
    if cap.creates_sessions() && kind != Kind::Owner {
        return Ok(Err("this key kind cannot create sessions"));
    }
    if cap == Cap::SessionManageSharing && kind != Kind::Owner {
        return Ok(Err("this key kind cannot manage sharing"));
    }
    if cap.owner_only() && kind != Kind::Owner {
        return Ok(Err("this key kind cannot hold this capability"));
    }
    if !ceiling.split(',').any(|c| c == cap.as_str()) {
        let vouched = kind == Kind::Owner
            && auth == "raw_key"
            && super::vouch::VOUCHED_CAPS.contains(&cap)
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM vouched_browser_keys v JOIN paired_machines p
                   ON p.host_id=v.source_host_id AND p.unpaired_at IS NULL
                   WHERE v.cred_id=?1 AND v.withdrawn_at IS NULL)",
                [cred_id],
                |row| row.get::<_, bool>(0),
            )?;
        if !vouched {
            return Ok(Err("capability outside credential ceiling"));
        }
    }
    Ok(Ok(kind))
}

pub(super) fn local_agent_key_id(conn: &Connection) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT public_key FROM agent_key WHERE id=1", [], |row| {
            row.get::<_, Vec<u8>>(0)
        })
        .optional()?
        .map(|key| key_id(&key)))
}

fn agent_key_in(conn: &Connection) -> Result<(Vec<u8>, Vec<u8>)> {
    if let Some(row) = conn
        .query_row(
            "SELECT pkcs8, public_key FROM agent_key WHERE id = 1",
            [],
            |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?
    {
        return Ok(row);
    }
    let (pkcs8, public) = generate_agent_key()?;
    conn.execute(
        "INSERT INTO agent_key(id, pkcs8, public_key, created_at) VALUES(1, ?1, ?2, ?3)",
        params![pkcs8, public, now_secs()],
    )?;
    Ok((pkcs8, public))
}

fn generate_agent_key() -> Result<(Vec<u8>, Vec<u8>)> {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| anyhow::anyhow!("key generation failed"))?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| anyhow::anyhow!("key generation failed"))?;
    Ok((pkcs8.as_ref().to_vec(), pair.public_key().as_ref().to_vec()))
}

fn credential_active(conn: &Connection, cred_id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM credentials WHERE cred_id=?1 AND revoked_at IS NULL)",
        [cred_id],
        |r| r.get(0),
    )?)
}

const ROTATE_AGENT_KEY: &str = "Run `conversations credential rotate-agent-key` to replace it.";

fn guest_writes_draining(conn: &Connection, session: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_interactions WHERE session_id=?1 AND drain_pending=1)",
        [session],
        |r| r.get(0),
    )?)
}

/// Paired tools require every effective writer to hold host-wide owner access.
pub(super) fn paired_tools_allowed(conn: &Connection, session: &str, now: i64) -> Result<bool> {
    if guest_writes_draining(conn, session)? {
        return Ok(false);
    }
    let local_agent = local_agent_key_id(conn)?;
    let mut candidates = conn.prepare(
        "SELECT DISTINCT c.cred_id FROM credentials c JOIN grants g USING(cred_id)
         WHERE c.revoked_at IS NULL AND g.revoked_at IS NULL AND g.cap='session.write'
           AND (g.session_id IN ('*', ?1)
                OR g.session_id = ('project:' || (SELECT project_id FROM session_projects WHERE session_id = ?1)))",
    )?;
    for kid in candidates.query_map([session], |row| row.get::<_, String>(0))? {
        let kid = kid?;
        // The host's own agent key is local authority, not a guest writer.
        if local_agent.as_deref() == Some(&kid)
            || current_grant(conn, &kid, Cap::SessionWrite, Some(session), false, None)?.is_err()
        {
            continue;
        }
        for cap in super::vouch::VOUCHED_CAPS {
            if current_grant(conn, &kid, cap, None, false, None)?.is_err() {
                return Ok(false);
            }
        }
        let mut delegations = conn.prepare("SELECT dlg_id, browser_kid, caps FROM delegations WHERE parent_cred=?1 AND revoked_at IS NULL AND not_after>=?2")?;
        for row in delegations.query_map(params![kid, now], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (id, browser, caps) = row?;
            if delegated_parent(conn, &browser, Cap::SessionWrite, session, &id, now)?.is_ok()
                && !super::vouch::VOUCHED_CAPS
                    .iter()
                    .all(|cap| caps.split(',').any(|grant| grant == cap.as_str()))
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[derive(Debug, PartialEq, Eq)]
enum LocalMessageAccess {
    OwnerOnly,
    Shared(Vec<u8>),
}

/// Compare the two session-scoped audiences on this host. Wildcard grants
/// apply to both. The shared audience fingerprint also tracks grant activations
/// and delegation IDs so a queued message cannot cross a sharing change.
fn local_message_access(
    conn: &Connection,
    source: &str,
    target: &str,
    now: i64,
) -> Result<Option<LocalMessageAccess>> {
    match (
        paired_tools_allowed(conn, source, now)?,
        paired_tools_allowed(conn, target, now)?,
    ) {
        (true, true) => return Ok(Some(LocalMessageAccess::OwnerOnly)),
        (false, false) => {}
        _ => return Ok(None),
    }
    if guest_writes_draining(conn, source)? || guest_writes_draining(conn, target)? {
        return Ok(None);
    }
    let local_agent = local_agent_key_id(conn)?;
    let mut scoped = conn.prepare(
        "SELECT g.cred_id,g.cap,MAX(COALESCE(g.epoch,0)) FROM grants g JOIN credentials c USING(cred_id)
         WHERE (g.session_id=?1
                OR (g.cap IN ('history.read','session.write')
                    AND g.session_id = ('project:' || (SELECT project_id FROM session_projects WHERE session_id = ?1))))
           AND g.revoked_at IS NULL AND c.revoked_at IS NULL
           AND g.cred_id IS NOT ?2
         GROUP BY g.cred_id,g.cap
         ORDER BY g.cred_id,g.cap",
    )?;
    let grants =
        |session: &str, stmt: &mut rusqlite::Statement<'_>| -> Result<Vec<(String, String, i64)>> {
            let rows = stmt.query_map(params![session, local_agent], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
    let source_grants = grants(source, &mut scoped)?;
    let target_grants = grants(target, &mut scoped)?;
    if !source_grants
        .iter()
        .map(|(kid, cap, _)| (kid, cap))
        .eq(target_grants.iter().map(|(kid, cap, _)| (kid, cap)))
    {
        return Ok(None);
    }
    let source_project: Option<(String, i64)> = conn
        .query_row(
            "SELECT project_id, membership_epoch FROM session_projects WHERE session_id = ?1",
            [source],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let target_project: Option<(String, i64)> = conn
        .query_row(
            "SELECT project_id, membership_epoch FROM session_projects WHERE session_id = ?1",
            [target],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let mut delegations = conn.prepare(
        "SELECT d.parent_cred,d.browser_kid,d.caps,d.dlg_id FROM delegations d
         JOIN credentials c ON c.cred_id=d.parent_cred
         WHERE d.revoked_at IS NULL AND c.revoked_at IS NULL AND d.not_after>=?1",
    )?;
    let mut source_scopes = std::collections::BTreeSet::new();
    let mut target_scopes = std::collections::BTreeSet::new();
    for row in delegations.query_map([now], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (parent, browser, caps, delegation) = row?;
        for grant in caps.split(',').filter_map(|cap| Grant::parse(cap).ok()) {
            let Some(scope) = grant.session.as_deref() else {
                continue;
            };
            let proj = super::envelope::parse_project_grant_scope(scope);
            let matches_source = scope == source
                || (proj.is_some()
                    && super::envelope::project_grantable_cap(grant.cap)
                    && proj == source_project.as_ref().map(|(pid, _)| pid.as_str()));
            let matches_target = scope == target
                || (proj.is_some()
                    && super::envelope::project_grantable_cap(grant.cap)
                    && proj == target_project.as_ref().map(|(pid, _)| pid.as_str()));
            if matches_source {
                source_scopes.insert((
                    parent.clone(),
                    browser.clone(),
                    grant.cap.as_str(),
                    delegation.clone(),
                ));
            }
            if matches_target {
                target_scopes.insert((
                    parent.clone(),
                    browser.clone(),
                    grant.cap.as_str(),
                    delegation.clone(),
                ));
            }
        }
    }
    let viewers = |scopes: &std::collections::BTreeSet<(String, String, &str, String)>| {
        scopes
            .iter()
            .map(|(parent, browser, cap, _)| (parent.clone(), browser.clone(), cap.to_string()))
            .collect::<std::collections::BTreeSet<_>>()
    };
    if viewers(&source_scopes) != viewers(&target_scopes) {
        return Ok(None);
    }
    let snapshot = serde_json::to_vec(&(
        source_grants,
        target_grants,
        source_scopes,
        target_scopes,
        source_project,
        target_project,
        grants("*", &mut scoped)?,
    ))?;
    Ok(Some(LocalMessageAccess::Shared(
        ring::digest::digest(&ring::digest::SHA256, &snapshot)
            .as_ref()
            .to_vec(),
    )))
}

pub(super) fn local_message_allowed(
    conn: &Connection,
    source: &str,
    target: &str,
    now: i64,
) -> Result<bool> {
    Ok(local_message_access(conn, source, target, now)?.is_some())
}

fn local_message_access_unchanged(
    conn: &Connection,
    id: &str,
    source: &str,
    target: &str,
    now: i64,
) -> Result<bool> {
    let sealed: Option<Vec<u8>> = conn
        .query_row(
            "SELECT fingerprint FROM local_message_audiences WHERE message_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match local_message_access(conn, source, target, now)? {
        Some(LocalMessageAccess::OwnerOnly) => sealed.is_none(),
        Some(LocalMessageAccess::Shared(current)) => sealed.as_ref() == Some(&current),
        None => false,
    })
}

pub(super) fn shared_message_authority_allowed(
    conn: &Connection,
    id: &str,
    kid: &str,
    target: &str,
    now: i64,
) -> Result<bool> {
    let source = conn
        .query_row(
            "SELECT source_session FROM agent_inbox JOIN local_message_audiences USING(message_id)
         WHERE message_id=?1 AND kid=?2 AND session_id=?3",
            params![id, kid, target],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    match source {
        Some(source) => local_message_access_unchanged(conn, id, &source, target, now),
        None => Ok(false),
    }
}

impl Store {
    /// Open (creating if needed) `<dir>/authz.db`. The parent must already be
    /// an owner-only directory; the database and its WAL/SHM files are 0600.
    /// Current databases need no schema or identity writes. Independent CLI
    /// processes can initialize an older database through the same cold path.
    pub fn open(dir: &Path) -> Result<Self> {
        let mut conn = open_private(dir, "authz.db")?;
        Self::initialize(&mut conn, dir)?;
        Ok(Self {
            conn,
            dir: dir.to_owned(),
        })
    }

    /// Migration and identity creation share one writer transaction. Re-read
    /// the version after taking the lock: another process may have initialized
    /// the database while this one waited. A crash rolls the whole upgrade back.
    fn initialize(conn: &mut Connection, dir: &Path) -> Result<()> {
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(
            version <= SCHEMA_VERSION,
            "authority database was written by a newer host (schema {version})"
        );
        if version == SCHEMA_VERSION {
            return Ok(());
        }

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(
            version <= SCHEMA_VERSION,
            "authority database was written by a newer host (schema {version})"
        );
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        if version < 25 {
            Self::migrate_through_v24(&tx, version)?;
            tx.execute_batch(PAIRED_VOUCH_SCHEMA)?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS op_journal_unsettled_starts ON op_journal(session_id)
             WHERE cap = 'session.start' AND state NOT IN ('done', 'failed');",
        )?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS local_message_audiences(
                message_id TEXT PRIMARY KEY REFERENCES agent_inbox(message_id),
                fingerprint BLOB NOT NULL);",
        )?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS session_projects(
                session_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                membership_epoch INTEGER NOT NULL DEFAULT 0);
             CREATE INDEX IF NOT EXISTS session_projects_by_project
                ON session_projects(project_id, session_id);
             CREATE TABLE IF NOT EXISTS session_interaction_projects(
                session_id TEXT NOT NULL,
                kid TEXT NOT NULL,
                dlg TEXT NOT NULL,
                cap TEXT NOT NULL,
                epoch INTEGER NOT NULL,
                membership_epoch INTEGER NOT NULL,
                PRIMARY KEY(session_id, kid, dlg, cap, epoch, membership_epoch));
             CREATE TABLE IF NOT EXISTS agent_inbox_authority(
                message_id TEXT PRIMARY KEY REFERENCES agent_inbox(message_id),
                grant_epoch INTEGER NOT NULL,
                membership_epoch INTEGER);
             CREATE TABLE IF NOT EXISTS project_sync_pending(
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL CHECK(kind IN ('assign','delete')),
                target_id TEXT NOT NULL,
                project_id TEXT);
             CREATE TABLE IF NOT EXISTS project_peers(
                project_id TEXT NOT NULL,
                host_id TEXT NOT NULL,
                host_key BLOB NOT NULL,
                label TEXT NOT NULL,
                added_at INTEGER NOT NULL,
                PRIMARY KEY(project_id, host_id));",
        )?;
        if version < 28 && dir.join("projects.db").is_file() {
            let pconn = open_private(dir, "projects.db")?;
            let has_table: bool = pconn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='project_sessions')",
                [],
                |r| r.get(0),
            )?;
            if has_table {
                let mut stmt =
                    pconn.prepare("SELECT session_id, project_id FROM project_sessions")?;
                let pairs: Vec<(String, String)> = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                for (session_id, project_id) in pairs {
                    tx.execute(
                        "INSERT OR IGNORE INTO session_projects(session_id, project_id, membership_epoch)
                         VALUES(?1, ?2, 0)",
                        params![session_id, project_id],
                    )?;
                }
            }
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(())
    }

    fn migrate_through_v24(tx: &rusqlite::Transaction<'_>, version: i64) -> Result<()> {
        if version == PAIRED_START_SCHEMA_VERSION {
            // Repair the unreleased v24 layout, which lacked admissions.
            if !tx
                .prepare("SELECT 1 FROM sqlite_schema WHERE name='paired_start_admissions'")?
                .exists([])?
            {
                tx.execute_batch(PAIRED_START_ADMISSIONS_SCHEMA)?;
            }
            return Ok(());
        }
        // v21 only existed on unreleased branches, in two different layouts
        // (the pre-rebase paired-start branch, and the lineage branch before
        // its approver columns moved to v22). Neither shape is in use; refuse
        // with a clear message rather than carrying brittle special cases.
        ensure!(
            version != 21,
            "authority database schema v21 is unsupported because it was only used on unreleased branches"
        );
        tx.execute_batch("CREATE TABLE IF NOT EXISTS independent_pairings(
            host_id TEXT PRIMARY KEY, agent_kid TEXT NOT NULL UNIQUE, approver TEXT,
            prior_kind TEXT NOT NULL, prior_ceiling TEXT NOT NULL, prior_label TEXT NOT NULL, base_revoked_at INTEGER);
            CREATE TABLE IF NOT EXISTS grant_approvals(
            approval_id INTEGER PRIMARY KEY, cred_id TEXT NOT NULL, session_id TEXT NOT NULL,
            cap TEXT NOT NULL, epoch INTEGER NOT NULL, approver TEXT);
            CREATE INDEX IF NOT EXISTS grant_approvals_by_epoch ON grant_approvals(cred_id,session_id,cap,epoch);
            CREATE TABLE IF NOT EXISTS legacy_credentials(cred_id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS pairing_activations(
            epoch INTEGER PRIMARY KEY AUTOINCREMENT, host_id TEXT UNIQUE NOT NULL);
            CREATE TABLE IF NOT EXISTS channel_generations(
            cred_id TEXT PRIMARY KEY, generation INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS legacy_grant_epochs(
            cred_id TEXT NOT NULL, session_id TEXT NOT NULL, cap TEXT NOT NULL, epoch INTEGER NOT NULL,
            PRIMARY KEY(cred_id, session_id, cap, epoch))")?;
        tx.execute_batch(BROWSER_REFUSALS_SCHEMA)?;
        tx.execute_batch(PAIRED_MESSAGING_SCHEMA)?;
        // v23 was briefly on this branch with an earlier paired-start shape
        // (no reservation state, and a source-side PK that included host_id).
        // Drop both to let PAIRED_START_SCHEMA below create them in the v24
        // shape; v23 is unreleased so no live data is lost.
        if version == 23 {
            tx.execute_batch(
                "DROP TABLE IF EXISTS paired_session_starts;
                 DROP TABLE IF EXISTS paired_start_sends;",
            )?;
        }
        tx.execute_batch(PAIRED_START_SCHEMA)?;
        tx.execute_batch(PAIRED_START_ADMISSIONS_SCHEMA)?;
        if version == 22 || version == 23 {
            // v22 (lineage, PR #43) is the full v22 schema; v23 is v22 plus the
            // earlier paired-start tables which were dropped just above. The
            // remaining step to v24 is the new paired-start tables, which
            // PAIRED_START_SCHEMA has created in the v24 shape above.
            tx.pragma_update(None, "user_version", PAIRED_START_SCHEMA_VERSION)?;
            return Ok(());
        }
        if version >= 18 {
            tx.execute_batch("INSERT INTO legacy_credentials SELECT cred_id FROM credentials;
                INSERT INTO pairing_activations(host_id) SELECT host_id FROM paired_machines WHERE unpaired_at IS NULL")?;
            tx.execute_batch("ALTER TABLE session_interactions ADD COLUMN drain_pending INTEGER NOT NULL DEFAULT 0")?;
        }
        if version >= 18 {
            // v18..v20: PR #43 added the approver columns and the legacy-grant
            // epoch table at v22. These databases still need those additions.
            // v21 was refused above; v22 and v23 were short-circuited above.
            tx.execute_batch(
                "ALTER TABLE credentials ADD COLUMN approver TEXT;
                              ALTER TABLE grants ADD COLUMN approver TEXT;",
            )?;
            tx.execute_batch("INSERT OR IGNORE INTO legacy_grant_epochs
                SELECT cred_id, session_id, cap, COALESCE(epoch,0) FROM grants WHERE revoked_at IS NULL")?;
            tx.pragma_update(None, "user_version", PAIRED_START_SCHEMA_VERSION)?;
            return Ok(());
        }
        tx.execute_batch(SCHEMA)?;
        if version > 0 {
            tx.execute_batch("INSERT INTO legacy_credentials SELECT cred_id FROM credentials;
                INSERT INTO pairing_activations(host_id) SELECT host_id FROM paired_machines WHERE unpaired_at IS NULL")?;
        }
        // Preserve outstanding and consumed enrollment and delegation challenges.
        if version > 0 && version < 16 {
            tx.execute_batch(
                "ALTER TABLE challenges RENAME TO challenges_v15;
                 CREATE TABLE challenges(
  id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('enroll','delegate','browser_trust')),
  state TEXT NOT NULL, params TEXT NOT NULL,
  created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, consumed_at INTEGER);
                 INSERT INTO challenges SELECT id, kind, state, params, created_at, expires_at, consumed_at
                     FROM challenges_v15;
                 DROP TABLE challenges_v15;",
            )?;
        }
        // v1 journals had no operation kind; their only operation was a start.
        let has_cap: bool = tx
            .prepare("SELECT 1 FROM pragma_table_info('op_journal') WHERE name = 'cap'")?
            .exists([])?;
        if !has_cap {
            tx.execute(
                "ALTER TABLE op_journal ADD COLUMN cap TEXT NOT NULL DEFAULT 'session.start'",
                [],
            )?;
        }
        for (table, column, ddl) in [
            (
                "session_interactions",
                "drain_pending",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            ("sessions", "handoff_model", "TEXT"),
            ("credentials", "approver", "TEXT"),
            ("grants", "approver", "TEXT"),
            ("credentials", "auth", "TEXT NOT NULL DEFAULT 'raw_key'"),
            ("credentials", "webauthn", "TEXT"),
            ("credentials", "rp_id", "TEXT"),
            ("op_journal", "dlg", "TEXT"),
            ("op_journal", "parent_cred", "TEXT"),
            ("agent_inbox", "jti", "TEXT"),
            ("agent_inbox", "source_host", "TEXT"),
            ("agent_sends", "checked_at", "INTEGER"),
            ("session_pr_targets", "kid", "TEXT"),
            ("session_pr_targets", "dlg", "TEXT"),
            ("session_pr_targets", "cap", "TEXT"),
            ("session_pr_targets", "epoch", "INTEGER"),
            // v14: per-target gradual backoff for the host poll loop.
            // next_poll_at = 0 polls immediately (the default for both
            // migrated rows and newly recorded targets). current_delay_secs
            // starts at the minimum and doubles on unchanged/transient
            // failures up to PR_POLL_MAX_DELAY_SECS. fingerprint is a
            // SHA-256 over the meaningful PR metadata (status + comment
            // ids and bodies), so comparing it between polls tells
            // "actually changed" from "we just happened to re-read".
            (
                "session_pr_targets",
                "next_poll_at",
                "INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "session_pr_targets",
                "current_delay_secs",
                "INTEGER NOT NULL DEFAULT 60",
            ),
            ("session_pr_targets", "fingerprint", "TEXT"),
            ("grants", "epoch", "INTEGER"),
            ("pending_credentials", "vouch_host_id", "TEXT"),
            ("pending_credentials", "vouch_host_key", "TEXT"),
            ("credentials", "vouch_host_id", "TEXT"),
            ("credentials", "vouch_host_key", "TEXT"),
        ] {
            let present: bool = tx
                .prepare(&format!(
                    "SELECT 1 FROM pragma_table_info('{table}') WHERE name = '{column}'"
                ))?
                .exists([])?;
            if !present {
                tx.execute(
                    &format!("ALTER TABLE {table} ADD COLUMN {column} {ddl}"),
                    [],
                )?;
            }
        }
        // Every activation of a grant (first insert, or re-grant after removal)
        // gets a new, never reused epoch. Work queued under an earlier
        // activation names that epoch and so never revives on a re-grant.
        // Rows from before epochs existed are epoch 0 until re-activated.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS grant_epochs(epoch INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL);
             CREATE TRIGGER IF NOT EXISTS grant_activated AFTER INSERT ON grants
             BEGIN
               INSERT INTO grant_epochs(at) VALUES(NEW.granted_at);
               UPDATE grants SET epoch = (SELECT MAX(epoch) FROM grant_epochs) WHERE rowid = NEW.rowid;
             END;
             CREATE TRIGGER IF NOT EXISTS grant_reactivated AFTER UPDATE OF revoked_at ON grants
             WHEN OLD.revoked_at IS NOT NULL AND NEW.revoked_at IS NULL
             BEGIN
               INSERT INTO grant_epochs(at) VALUES(NEW.granted_at);
               UPDATE grants SET epoch = (SELECT MAX(epoch) FROM grant_epochs) WHERE rowid = NEW.rowid;
             END;",
        )?;
        // v6 inbox rows were keyed by the bare operation id; it stays their
        // message id (what their agent was shown) and becomes their `jti`.
        tx.execute_batch(
            "UPDATE agent_inbox SET jti = message_id WHERE jti IS NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS agent_inbox_by_operation ON agent_inbox(kid, jti);",
        )?;
        // v13: PR refresh follows session.write. Rewrite the capability recorded
        // against every remembered PR target so the background poll re-checks
        // under the recording credential's CURRENT session.write authority. A
        // legacy owner credential enrolled with the four-cap set (which already
        // includes session.write) keeps polling; a credential that held only
        // session.pr_sync no longer keeps a target alive on its own.
        let legacy_targets: Vec<(String, String, String, i64, String, Option<String>)> = {
            let mut stmt = tx.prepare(
                "SELECT session_id,owner,repo,number,kid,dlg FROM session_pr_targets
                 WHERE cap='session.pr_sync' AND kid IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        for (session, owner, repo, number, kid, dlg) in legacy_targets {
            let authority = super::cutover::Authority {
                kid,
                dlg,
                session: session.clone(),
                cap: Cap::SessionWrite.as_str().into(),
                epoch: None,
                membership_epoch: None,
                exp: None,
            };
            // Resolve both direct and delegated authority through normal admission.
            // Missing/revoked write access stays unbound and cannot poll later.
            let epoch = super::cutover::current_epoch(tx, &authority, now_secs())?;
            tx.execute(
                "UPDATE session_pr_targets SET cap='session.write',epoch=?5
                 WHERE session_id=?1 AND owner=?2 AND repo=?3 AND number=?4",
                params![session, owner, repo, number, epoch],
            )?;
        }
        let has_identity: bool = tx
            .prepare("SELECT 1 FROM host_identity WHERE id = 1")?
            .exists([])?;
        if !has_identity {
            let rng = ring::rand::SystemRandom::new();
            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
                .map_err(|_| anyhow::anyhow!("generating host identity"))?;
            let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
                .map_err(|_| anyhow::anyhow!("host identity key"))?;
            tx.execute(
                "INSERT INTO host_identity(id, pkcs8, public_key, created_at) VALUES(1, ?1, ?2, ?3)",
                params![pkcs8.as_ref(), pair.public_key().as_ref(), now_secs()],
            )?;
        }
        tx.pragma_update(None, "user_version", PAIRED_START_SCHEMA_VERSION)?;
        Ok(())
    }

    /// This host's stable audience id: base64url(SHA-256(identity public key)).
    pub fn host_id(&mut self) -> Result<String> {
        Ok(key_id(&self.host_public_key()?))
    }

    /// The identity public key created during database initialization.
    pub fn host_public_key(&mut self) -> Result<Vec<u8>> {
        Ok(self.conn.query_row(
            "SELECT public_key FROM host_identity WHERE id = 1",
            [],
            |r| r.get(0),
        )?)
    }

    /// Sign `message` with the host identity key (Ed25519).
    pub fn host_sign(&mut self, message: &[u8]) -> Result<Vec<u8>> {
        let pkcs8: Vec<u8> =
            self.conn
                .query_row("SELECT pkcs8 FROM host_identity WHERE id = 1", [], |r| {
                    r.get(0)
                })?;
        let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&pkcs8)
            .map_err(|_| anyhow::anyhow!("host identity key is unreadable"))?;
        Ok(pair.sign(message).as_ref().to_vec())
    }

    /// Locally approve a credential and its grants. `kind=agent` can never hold a
    /// session-creating capability: the rule is stored data (ceiling) AND
    /// re-checked at admission, so neither a label nor a later grant changes it.
    pub fn enroll(
        &mut self,
        kind: Kind,
        alg: Alg,
        public_key: &[u8],
        label: &str,
        grants: &[Grant],
    ) -> Result<String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if local_agent_key_id(&tx)?.as_deref() == Some(key_id(public_key).as_str()) {
            bail!(
                "This is this machine's own agent key. Sessions on this machine are approved to message each other automatically, so it needs no approval here. If their messages are refused because the key was revoked, run `conversations credential rotate-agent-key` instead."
            );
        }
        Self::check_project_grants_exist(&tx, &self.dir, grants)?;
        let cred_id = if kind == Kind::Owner && alg == Alg::Es256 {
            match super::vouch::approve_independently(&tx, public_key, label, grants, now_secs())? {
                Some(kid) => kid,
                None => Self::insert_credential(&tx, kind, alg, public_key, label, grants)?,
            }
        } else {
            Self::insert_credential(&tx, kind, alg, public_key, label, grants)?
        };
        if kind == Kind::Owner && alg == Alg::Es256 {
            tx.execute(
                "DELETE FROM refused_browser_keys WHERE kid = ?1",
                params![cred_id],
            )?;
        }
        super::vouch::queue_grants(&tx, Some(&cred_id), None, now_secs())?;
        tx.commit()?;
        Ok(cred_id)
    }

    /// Ensure every `project:<uuid>` grant refers to an existing local project that
    /// is not pending deletion, preventing dangling grants from activating if that
    /// UUID is later created.
    pub(super) fn check_project_grants_exist(
        tx: &rusqlite::Transaction<'_>,
        dir: &Path,
        grants: &[Grant],
    ) -> Result<()> {
        for grant in grants {
            if let Some(project_id) = grant
                .session
                .as_deref()
                .and_then(super::envelope::parse_project_grant_scope)
            {
                let pending_delete: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_sync_pending WHERE kind = 'delete' AND target_id = ?1)",
                    [project_id],
                    |r| r.get(0),
                )?;
                let exists = !pending_delete
                    && super::super::projects::Projects::project_exists_raw(dir, project_id)?;
                ensure!(exists, "unknown local project");
            }
        }
        Ok(())
    }

    pub(super) fn approval_source(tx: &Connection, op: &Verified) -> Result<String> {
        if op.dlg.is_some() {
            return Ok(op.approval_parent());
        }
        let pairing: Option<String> = tx
            .query_row(
                "SELECT 'pairing:' || host_id FROM independent_pairings WHERE agent_kid=?1",
                [&op.kid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(pairing.unwrap_or_else(|| op.kid.clone()))
    }

    pub(super) fn set_enrollment_parent(
        tx: &rusqlite::Transaction<'_>,
        kid: &str,
        approver: &str,
    ) -> Result<()> {
        tx.execute(
            "UPDATE credentials SET approver=?2 WHERE cred_id=?1",
            [kid, approver],
        )?;
        tx.execute(
            "UPDATE grants SET approver=?2 WHERE cred_id=?1",
            [kid, approver],
        )?;
        Ok(())
    }

    pub(super) fn insert_credential(
        tx: &rusqlite::Transaction<'_>,
        kind: Kind,
        alg: Alg,
        public_key: &[u8],
        label: &str,
        grants: &[Grant],
    ) -> Result<String> {
        ensure!(
            alg.valid_public_key(public_key),
            "public key is not a valid {} key",
            alg.as_str()
        );
        validate_enrollment(kind, label, grants)?;
        let cred_id = key_id(public_key);
        let mut ceiling: Vec<&str> = grants.iter().map(|g| g.cap.as_str()).collect();
        ceiling.sort_unstable();
        ceiling.dedup();
        let now = now_secs();
        if tx.execute(
            "INSERT OR IGNORE INTO credentials(cred_id, kind, alg, public_key, label, ceiling, approved_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![cred_id, kind.as_str(), alg.as_str(), public_key, label, ceiling.join(","), now],
        )? == 0
        {
            bail!("credential {cred_id} is already enrolled");
        }
        for grant in grants.iter().filter(|g| !g.ceiling_only) {
            tx.execute(
                "INSERT OR IGNORE INTO grants(cred_id, session_id, cap, granted_at) VALUES(?1, ?2, ?3, ?4)",
                params![
                    cred_id,
                    grant.session.as_deref().unwrap_or(ANY_SESSION),
                    grant.cap.as_str(),
                    now
                ],
            )?;
        }
        Ok(cred_id)
    }

    /// Add owner-only capabilities (held host-wide) to an EXISTING owner
    /// credential without revoking or re-enrolling it. The caller is the local
    /// management web server, authorized by the owner's one-use loopback
    /// cookie. Agent credentials are refused by [`credential_allows`]'s own
    /// owner-only check elsewhere; here we gate once at the entry point too.
    ///
    /// Returns the caps that were newly added (not caps that were already
    /// held). Caps already held are no-ops. Ceiling is extended with the same
    /// caps so `credential_allows` admits them to a browser delegation.
    pub fn grant_owner_only_caps(&mut self, cred_id: &str, caps: &[Cap]) -> Result<Vec<Cap>> {
        ensure!(!caps.is_empty(), "name at least one capability to add");
        ensure!(
            caps.iter().all(|c| c.owner_only()),
            "this path only adds owner-only capabilities"
        );
        let now = now_secs();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String, Option<i64>)> = tx
            .query_row(
                "SELECT kind, ceiling, revoked_at FROM credentials WHERE cred_id = ?1",
                params![cred_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((kind, ceiling, revoked)) = row else {
            bail!("no credential with that id");
        };
        ensure!(revoked.is_none(), "credential is revoked");
        ensure!(
            Kind::parse(&kind) == Some(Kind::Owner),
            "only an owner credential can hold these capabilities"
        );
        let mut current: std::collections::BTreeSet<String> =
            ceiling.split(',').map(str::to_owned).collect();
        let mut added = Vec::new();
        for cap in caps {
            let active: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM grants WHERE cred_id=?1 AND session_id=?2 AND cap=?3 AND revoked_at IS NULL)",
                params![cred_id, ANY_SESSION, cap.as_str()],
                |row| row.get(0),
            )?;
            if current.insert(cap.as_str().to_owned()) || !active {
                added.push(*cap);
            }
            tx.execute(
                "INSERT INTO grants(cred_id, session_id, cap, granted_at) VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(cred_id, session_id, cap) DO UPDATE SET revoked_at=NULL, granted_at=excluded.granted_at, approver=NULL
                 WHERE grants.revoked_at IS NOT NULL",
                params![cred_id, ANY_SESSION, cap.as_str(), now],
            )?;
        }
        if !added.is_empty() {
            let ceiling = current.into_iter().collect::<Vec<_>>().join(",");
            tx.execute(
                "UPDATE credentials SET ceiling = ?2 WHERE cred_id = ?1",
                params![cred_id, ceiling],
            )?;
        }
        tx.commit()?;
        Ok(added)
    }

    /// The key a frame must verify against: a directly enrolled raw key, or the
    /// browser key of a live delegation. Passkeys never sign operations; they
    /// only authorize delegations.
    pub fn signing_key(
        &self,
        kid: &str,
        dlg: Option<&str>,
        now: i64,
    ) -> Result<Option<(Alg, Vec<u8>)>> {
        let row: Option<(String, Vec<u8>)> = match dlg {
            None => self
                .conn
                .query_row(
                    "SELECT alg, public_key FROM credentials WHERE cred_id = ?1 AND auth = 'raw_key' AND revoked_at IS NULL",
                    params![kid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?,
            Some(dlg) => self
                .conn
                .query_row(
                    "SELECT alg, browser_pub FROM delegations WHERE dlg_id = ?1 AND browser_kid = ?2 AND revoked_at IS NULL AND not_after >= ?3",
                    params![dlg, kid, now],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?,
        };
        Ok(row.and_then(|(alg, key)| Alg::parse(&alg).map(|alg| (alg, key))))
    }

    /// Bind an open channel to its parent's current grant generation. A direct
    /// key may stay enrolled after another credential's removal takes away a
    /// grant, so checking just the signing key misses that cutover.
    pub fn channel_generation(&self, kid: &str, dlg: Option<&str>) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE((SELECT generation FROM channel_generations WHERE cred_id =
               CASE WHEN ?2 IS NULL THEN ?1 ELSE
                 (SELECT parent_cred FROM delegations WHERE dlg_id=?2 AND browser_kid=?1) END), 0)",
            params![kid, dlg],
            |row| row.get(0),
        )?)
    }

    /// A fresh one-use challenge for a private channel offer, or `None` when
    /// too many are open. Returns `(id, expires_at)`.
    pub fn issue_peer_challenge(&mut self, now: i64) -> Result<Option<(String, i64)>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM peer_challenges WHERE expires_at < ?1",
            params![now - 3600],
        )?;
        let open: i64 = tx.query_row(
            "SELECT COUNT(*) FROM peer_challenges WHERE consumed_at IS NULL AND expires_at >= ?1",
            params![now],
            |r| r.get(0),
        )?;
        if open >= MAX_OPEN_PEER_CHALLENGES {
            return Ok(None);
        }
        let mut bytes = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
            .map_err(|_| anyhow::anyhow!("no randomness"))?;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let expires = now + PEER_CHALLENGE_TTL_SECS;
        tx.execute(
            "INSERT INTO peer_challenges(id, created_at, expires_at) VALUES(?1, ?2, ?3)",
            params![id, now, expires],
        )?;
        tx.commit()?;
        Ok(Some((id, expires)))
    }

    /// Consume the challenge a verified offer names, then decide whether its
    /// signer may open a channel at all. The challenge is spent even when the
    /// answer is no. Returns the refusal reason, if any.
    pub fn admit_peer_offer(
        &mut self,
        offer: &super::envelope::PeerOffer,
        now: i64,
    ) -> Result<Option<&'static str>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let consumed = tx.execute(
            "UPDATE peer_challenges SET consumed_at = ?2, kid = ?3, offer_sha256 = ?4
             WHERE id = ?1 AND consumed_at IS NULL AND expires_at >= ?2",
            params![offer.challenge, now, offer.kid, offer.payload_sha256],
        )?;
        let denial = if consumed != 1 {
            Some("unknown, used or expired challenge")
        } else {
            match &offer.dlg {
                // `signing_key` already required an unrevoked raw-key credential.
                None => None,
                Some(dlg) => {
                    let parent: Option<(Option<i64>, String)> = tx
                        .query_row(
                            "SELECT c.revoked_at, c.auth FROM delegations d JOIN credentials c ON c.cred_id = d.parent_cred
                             WHERE d.dlg_id = ?1 AND d.browser_kid = ?2 AND d.revoked_at IS NULL AND d.not_after >= ?3",
                            params![dlg, offer.kid, now],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    match parent {
                        Some((None, auth)) if auth == "passkey" => None,
                        Some(_) => Some("delegation parent is revoked or not a passkey"),
                        None => Some("unknown, revoked or expired delegation"),
                    }
                }
            }
        };
        tx.commit()?;
        Ok(denial)
    }

    /// The CURRENT authority of a verified operation's signer, with the same
    /// delegation, parent, grant and session rules as admission. Used when an
    /// answer carries content: a journal row from an earlier admission is never
    /// enough to deliver it. Returns the refusal reason, if any.
    pub fn current_authority(&mut self, op: &Verified, now: i64) -> Result<Option<&'static str>> {
        let tx = self.conn.transaction()?;
        let denial = current(&tx, op, now)?.err();
        tx.commit()?;
        Ok(denial)
    }

    /// Whether `op` still rests on EXACTLY the authority it was admitted under
    /// (`Verified::admitted_under`): the same parent, delegation and grant
    /// activations, and its signed expiry not passed.
    pub fn still_admitted(&mut self, op: &Verified, now: i64) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let same = same_authority(&tx, op, now)?;
        tx.commit()?;
        Ok(same)
    }

    /// The final authority check of a private reply and its hand-off, in ONE
    /// immediate transaction on `authz.db`: `deliver` runs only while `op`
    /// still rests on exactly the authority it was admitted under, and holding
    /// the database write lock across it orders it against every authority
    /// change committed by ANY process (the host, `credential revoke`, a
    /// grant change from the CLI): a change committed first is seen here and the
    /// reply is withheld; a change attempted meanwhile waits until the reply is
    /// handed off. `deliver` must not block on anything else (no awaits); it is
    /// the hand-off to the encrypted connection, which cannot be recalled.
    /// Returns `None` when the reply was withheld.
    pub fn with_current_authority<R>(
        &mut self,
        op: &Verified,
        now: i64,
        paired_sessions: &[String],
        deliver: impl FnOnce() -> R,
    ) -> Result<Option<R>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !same_authority(&tx, op, now)? {
            return Ok(None);
        }
        for session in paired_sessions {
            if !paired_tools_allowed(&tx, session, now)? {
                return Ok(None);
            }
        }
        let delivered = deliver();
        tx.commit()?;
        Ok(Some(delivered))
    }

    pub(in crate::commands::local_host) fn session_can_write(
        &mut self,
        op: &Verified,
        session: &str,
        now: i64,
    ) -> Result<bool> {
        let mut probe = op.clone();
        probe.op = Operation::SessionResize {
            session: session.to_owned(),
            ch: String::new(),
            seq: 0,
            cols: 80,
            rows: 24,
            interaction_ms: None,
        };
        Ok(current(&self.conn.transaction()?, &probe, now)?.is_ok())
    }

    pub(in crate::commands::local_host) fn can_read_projects(
        &mut self,
        op: &Verified,
        now: i64,
    ) -> Result<bool> {
        let mut probe = op.clone();
        probe.op = Operation::ProjectsList { colors: false };
        Ok(current(&self.conn.transaction()?, &probe, now)?.is_ok())
    }

    /// Project UUIDs for which `op`'s effective credential (and delegation, if any)
    /// currently holds a live `history.read` project grant.
    pub(in crate::commands::local_host) fn granted_project_ids(
        &mut self,
        op: &Verified,
        now: i64,
    ) -> Result<std::collections::HashSet<String>> {
        let tx = self.conn.transaction()?;
        let parent = match &op.dlg {
            None => op.kid.clone(),
            Some(dlg) => match delegated_parent(
                &tx,
                &op.kid,
                Cap::HistoryRead,
                super::envelope::HOST_SCOPE,
                dlg,
                now,
            )? {
                Ok(parent) => parent,
                Err(_) => return Ok(std::collections::HashSet::new()),
            },
        };
        if credential_allows(&tx, &parent, Cap::HistoryRead, op.dlg.is_some())?.is_err() {
            return Ok(std::collections::HashSet::new());
        }
        let delegation_caps: Option<String> = match &op.dlg {
            None => None,
            Some(dlg) => tx
                .query_row(
                    "SELECT caps FROM delegations WHERE dlg_id = ?1 AND revoked_at IS NULL AND not_after >= ?2",
                    params![dlg, now],
                    |r| r.get(0),
                )
                .optional()?,
        };
        let mut stmt = tx.prepare(
            "SELECT session_id FROM grants
             WHERE cred_id = ?1 AND cap = 'history.read' AND revoked_at IS NULL
               AND session_id LIKE 'project:%'",
        )?;
        let scopes: Vec<String> = stmt
            .query_map([&parent], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut ids = std::collections::HashSet::new();
        for scope in scopes {
            let Some(project_id) = super::envelope::parse_project_grant_scope(&scope) else {
                continue;
            };
            if let Some(caps) = &delegation_caps {
                let allowed_by_dlg = caps
                    .split(',')
                    .filter_map(|entry| Grant::parse(entry).ok())
                    .any(|grant| {
                        grant.cap == Cap::HistoryRead
                            && match grant.session.as_deref() {
                                None => true,
                                Some(s) => s == scope,
                            }
                    });
                if !allowed_by_dlg {
                    continue;
                }
            }
            ids.insert(project_id.to_owned());
        }
        Ok(ids)
    }

    /// The local sessions `op` (a listing) may read now, newest first, after the
    /// keyset cursor `after` (`<created_at>:<session id>`), at most `limit`, and
    /// the cursor of the last one when more follow. Each session is authorized
    /// on its own, exactly as a `history.get` for it would be.
    pub fn readable_sessions(
        &mut self,
        op: &Verified,
        after: Option<&str>,
        limit: u32,
        now: i64,
        running: Option<&[String]>,
    ) -> Result<(Vec<ListedSession>, Option<String>)> {
        anyhow::ensure!(op.is_listing(), "not a listing");
        let (at, id) = match after.and_then(|a| a.split_once(':')) {
            Some((at, id)) => (at.parse::<i64>().context("cursor")?, id.to_owned()),
            None => (i64::MAX, String::new()),
        };
        let tx = self.conn.transaction()?;
        let rows: Vec<ListedSession> = if let Some(ids) = running {
            super::sessions::running_sessions(&tx, ids, after)?
        } else {
            let mut statement = tx.prepare(
                "SELECT session_id, agent, cwd, created_at FROM sessions
                 WHERE ?1 = '' OR created_at < ?2 OR (created_at = ?2 AND session_id < ?1)
                 ORDER BY created_at DESC, session_id DESC",
            )?;
            let rows = statement
                .query_map(params![id, at], |r| {
                    Ok(ListedSession {
                        session_id: r.get(0)?,
                        agent: r.get(1)?,
                        cwd: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut readable = Vec::new();
        let mut next = None;
        let paired = matches!(
            op.op,
            Operation::SessionsList {
                paired_source: Some(_),
                ..
            }
        );
        for row in rows {
            if paired && !paired_tools_allowed(&tx, &row.session_id, now)? {
                continue;
            }
            let mut probe = op.clone();
            probe.op = Operation::HistoryGet {
                session: row.session_id.clone(),
                after: 0,
                limit: 1,
                digest: false,
            };
            if current(&tx, &probe, now)?.is_err() {
                continue;
            }
            if readable.len() == limit as usize {
                next = readable
                    .last()
                    .map(|last: &ListedSession| format!("{}:{}", last.created_at, last.session_id));
                break;
            }
            readable.push(row);
        }
        tx.commit()?;
        Ok((readable, next))
    }

    /// Spend every open private channel challenge (host start): an offer made
    /// for a previous host process is never accepted.
    pub fn expire_peer_challenges(&mut self, now: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE peer_challenges SET consumed_at = ?1 WHERE consumed_at IS NULL",
            params![now],
        )?;
        Ok(())
    }

    /// Replay check, authority check and journal insert in one immediate
    /// transaction. A duplicate `(kid, jti)` never re-authorizes or re-executes.
    pub fn admit(&mut self, op: &mut Verified, now: i64) -> Result<Admission> {
        if matches!(
            op.op,
            Operation::AttentionRequest { .. } | Operation::NotificationMark { .. }
        ) {
            super::human::ensure_schema(&self.conn)?;
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, Option<String>, Vec<u8>)> = tx
            .query_row(
                "SELECT state, result, payload_sha256 FROM op_journal WHERE kid = ?1 AND jti = ?2",
                params![op.kid, op.jti],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((state, result, sha)) = existing {
            // A lost reply can be retried with the original envelope. Recheck
            // pairing even though the journal will never repeat its effect: a
            // signer whose pairing was removed since admission, or a paired-end
            // whose originating start no longer exists or is now guest-writable,
            // must not learn the earlier outcome back.
            if matches!(
                op.op,
                Operation::AgentMessage { paired: true, .. }
                    | Operation::AgentStatus {
                        source: Some(_),
                        ..
                    }
                    | Operation::PairedAgentStart { .. }
                    | Operation::PairedAgentEnd { .. }
            ) {
                match current(&tx, op, now)? {
                    Ok(snapshot) => op.admitted_under = Some(snapshot),
                    Err(reason) => return Ok(Admission::Denied(reason)),
                }
            }
            tx.commit()?;
            return Ok(if sha == op.payload_sha256 {
                Admission::Duplicate { state, result }
            } else {
                Admission::PayloadMismatch
            });
        }
        // Whose authority applies: the signing key itself, or (for a browser key)
        // the parent credential, re-read from the CURRENT rows. Nothing about the
        // parent's grants is copied into the delegation.
        let (parent, dlg_membership_epoch) = match &op.dlg {
            None => (op.kid.clone(), None),
            Some(dlg) => match delegated_parent_activation(
                &tx,
                &op.kid,
                op.op.capability(),
                op.op.session_id(),
                dlg,
                now,
            )? {
                Ok(pair) => pair,
                Err(reason) => return Ok(Admission::Denied(reason)),
            },
        };
        if let Some(reason) = authority_denial(&tx, &parent, op, op.dlg.is_some(), now)? {
            return Ok(Admission::Denied(reason));
        }
        if let Operation::PairedStartOutcome {
            session,
            source,
            source_host,
            idem,
            ..
        }
        | Operation::PairedAgentStart {
            session,
            source,
            source_host,
            idem,
            ..
        } = &op.op
        {
            let state: Option<String> = tx
                .query_row(
                    "SELECT state FROM paired_session_starts
                     WHERE source_host=?1 AND source_session=?2 AND idem=?3 AND child_session_id=?4",
                    params![source_host, source, idem, session],
                    |row| row.get(0),
                )
                .optional()?;
            if state.is_some() || matches!(op.op, Operation::PairedStartOutcome { .. }) {
                let outcome = match (state.as_deref(), &op.op) {
                    (Some("started"), _) => "started",
                    (Some("failed"), _) => "failed",
                    (None, Operation::PairedStartOutcome { start_sha256, .. }) => {
                        // Preflight can fail after admission but before a child
                        // is claimed. Recover that exact refusal from the
                        // signer's journal without creating any origin record.
                        let failed: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM op_journal j JOIN paired_start_admissions a USING(kid,jti)
                             WHERE j.kid=?1 AND j.session_id=?2 AND j.payload_sha256=?3
                               AND j.cap='session.start' AND j.state='failed' AND j.dlg IS NULL
                               AND a.kind='agent.paired.start' AND a.source_host=?4
                               AND a.source_session=?5 AND a.idem=?6)",
                            params![op.kid, session, start_sha256.as_slice(), source_host, source, idem],
                            |row| row.get(0),
                        )?;
                        if failed {
                            "failed"
                        } else {
                            "uncertain"
                        }
                    }
                    _ => "uncertain",
                };
                op.admitted_under = Some(authority_rows(&tx, &parent, op)?);
                tx.commit()?;
                return Ok(Admission::PairedStartOutcome(outcome));
            }
        }
        // A start names the session it creates. Another start for the same id
        // (under a fresh operation id) must not run unless the earlier one
        // never took effect.
        // Migration chunks use creation authority, but are not terminal starts.
        if matches!(
            op.op,
            Operation::SessionStart { .. } | Operation::PairedAgentStart { .. }
        ) {
            let earlier: i64 = tx.query_row(
                "SELECT COUNT(*) FROM op_journal WHERE session_id = ?1 AND cap = 'session.start' AND state != 'failed'",
                params![op.op.session_id()],
                |r| r.get(0),
            )?;
            if earlier > 0 {
                return Ok(Admission::Denied("session was already started"));
            }
        }
        // Everything but a start acts on a session this host already knows.
        if op.op.capability() != Cap::SessionStart
            && op.op.capability() != Cap::SessionReopen
            && !op.op.capability().host_scoped()
            && !op.is_listing()
            && !op.op.global_owner_metadata()
        {
            if let Some(reason) = unknown_session(&tx, op.op.session_id())? {
                return Ok(Admission::Denied(reason));
            }
        }
        if let Operation::NotificationMark {
            session,
            id,
            resolve,
        } = &op.op
        {
            let viewer = conversations_core::attention::Subject::Credential {
                kid: parent.clone(),
            };
            if let Some(reason) = super::human::mark(&tx, &viewer, session, id, *resolve, now)? {
                return Ok(Admission::Denied(reason));
            }
            tx.execute("INSERT INTO op_journal(kid,jti,payload_sha256,state,result,session_id,admitted_at,cap,dlg,parent_cred) VALUES(?1,?2,?3,'done','notification updated',?4,?5,?6,?7,?8)",params![op.kid,op.jti,op.payload_sha256,session,now,op.op.capability().as_str(),op.dlg,parent])?;
            tx.commit()?;
            return Ok(Admission::Applied("notification updated"));
        }
        if let Operation::AttentionRequest { session, input } = &op.op {
            let sender = conversations_core::attention::Subject::Credential {
                kid: parent.clone(),
            };
            if let Some(reason) = super::human::request(&tx, &sender, session, input, now)? {
                return Ok(Admission::Denied(reason));
            }
            tx.execute("INSERT INTO op_journal(kid,jti,payload_sha256,state,result,session_id,admitted_at,cap,dlg,parent_cred) VALUES(?1,?2,?3,'done','attention requested',?4,?5,?6,?7,?8)",params![op.kid,op.jti,op.payload_sha256,session,now,op.op.capability().as_str(),op.dlg,parent])?;
            tx.commit()?;
            return Ok(Admission::Applied("attention requested"));
        }
        if let super::envelope::Operation::GrantAdd {
            recipient, caps, ..
        } = &op.op
        {
            if let Some(reason) = change_session_grants(
                &tx,
                op.op.session_id(),
                recipient,
                caps,
                false,
                now,
                Some(&Self::approval_source(&tx, op)?),
            )? {
                return Ok(Admission::Denied(reason));
            }
            tx.execute(
                "INSERT INTO op_journal(kid, jti, payload_sha256, state, result, session_id, admitted_at, cap, dlg, parent_cred)
                 VALUES(?1, ?2, ?3, 'done', 'granted', ?4, ?5, ?6, ?7, ?8)",
                params![
                    op.kid,
                    op.jti,
                    op.payload_sha256,
                    op.op.session_id(),
                    now,
                    op.op.capability().as_str(),
                    op.dlg,
                    parent
                ],
            )?;
            tx.commit()?;
            return Ok(Admission::Applied("granted"));
        }
        if let super::envelope::Operation::GrantRemove {
            recipient, caps, ..
        } = &op.op
        {
            if let Some(reason) =
                change_session_grants(&tx, op.op.session_id(), recipient, caps, true, now, None)?
            {
                return Ok(Admission::Denied(reason));
            }
            tx.execute(
                "INSERT INTO op_journal(kid, jti, payload_sha256, state, result, session_id, admitted_at, cap, dlg, parent_cred)
                 VALUES(?1, ?2, ?3, 'done', 'removed', ?4, ?5, ?6, ?7, ?8)",
                params![
                    op.kid,
                    op.jti,
                    op.payload_sha256,
                    op.op.session_id(),
                    now,
                    op.op.capability().as_str(),
                    op.dlg,
                    parent
                ],
            )?;
            tx.commit()?;
            return Ok(Admission::Applied("removed"));
        }
        if let super::envelope::Operation::ProjectGrantAdd {
            project_id,
            recipient,
            caps,
        } = &op.op
        {
            let pending_delete: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_sync_pending WHERE kind = 'delete' AND target_id = ?1)",
                [project_id],
                |r| r.get(0),
            )?;
            let known_project = !pending_delete
                && super::super::projects::Projects::project_exists_raw(&self.dir, project_id)?;
            if !known_project {
                return Ok(Admission::Denied("unknown local project"));
            }
            let scope = super::envelope::project_grant_scope(project_id);
            if let Some(reason) = change_session_grants(
                &tx,
                &scope,
                recipient,
                caps,
                false,
                now,
                Some(&Self::approval_source(&tx, op)?),
            )? {
                return Ok(Admission::Denied(reason));
            }
            tx.execute(
                "INSERT INTO op_journal(kid, jti, payload_sha256, state, result, session_id, admitted_at, cap, dlg, parent_cred)
                 VALUES(?1, ?2, ?3, 'done', 'granted', ?4, ?5, ?6, ?7, ?8)",
                params![
                    op.kid,
                    op.jti,
                    op.payload_sha256,
                    scope,
                    now,
                    op.op.capability().as_str(),
                    op.dlg,
                    parent
                ],
            )?;
            tx.commit()?;
            return Ok(Admission::Applied("granted"));
        }
        if let super::envelope::Operation::ProjectGrantRemove {
            project_id,
            recipient,
            caps,
        } = &op.op
        {
            let scope = super::envelope::project_grant_scope(project_id);
            if let Some(reason) =
                change_session_grants(&tx, &scope, recipient, caps, true, now, None)?
            {
                return Ok(Admission::Denied(reason));
            }
            tx.execute(
                "INSERT INTO op_journal(kid, jti, payload_sha256, state, result, session_id, admitted_at, cap, dlg, parent_cred)
                 VALUES(?1, ?2, ?3, 'done', 'removed', ?4, ?5, ?6, ?7, ?8)",
                params![
                    op.kid,
                    op.jti,
                    op.payload_sha256,
                    scope,
                    now,
                    op.op.capability().as_str(),
                    op.dlg,
                    parent
                ],
            )?;
            tx.commit()?;
            return Ok(Admission::Applied("removed"));
        }
        if op.op.capability() == Cap::SessionReopen {
            let known: i64 = tx.query_row(
                "SELECT COUNT(*) FROM sessions WHERE session_id = ?1",
                params![op.op.session_id()],
                |r| r.get(0),
            )?;
            if known == 0 {
                return Ok(Admission::Denied("unknown local session"));
            }
            // Continuing an import creates a fresh native session. Until its
            // identity is bound, an uncertain previous reopen cannot be retried
            // under a new operation ID without potentially forking twice.
            let unsettled_continuation: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN remote_imports r USING(session_id)
                 JOIN op_journal j USING(session_id)
                 WHERE s.session_id = ?1 AND s.resume_id IS NULL
                   AND r.resume_mode = 'continuation' AND j.cap = 'session.reopen'
                   AND j.state NOT IN ('done', 'failed'))",
                params![op.op.session_id()],
                |r| r.get(0),
            )?;
            if unsettled_continuation {
                return Ok(Admission::Denied(
                    "imported continuation outcome is unknown",
                ));
            }
            // A start whose outcome is unknown must not be papered over by a
            // reopen: only an explicit local decision resolves it.
            let unsettled: i64 = tx.query_row(
                "SELECT COUNT(*) FROM op_journal WHERE session_id = ?1 AND cap = 'session.start' AND state NOT IN ('done', 'failed')",
                params![op.op.session_id()],
                |r| r.get(0),
            )?;
            if unsettled > 0 {
                return Ok(Admission::Denied("session start outcome is unknown"));
            }
        }
        tx.execute(
            "INSERT INTO op_journal(kid, jti, payload_sha256, state, session_id, admitted_at, cap, dlg, parent_cred)
             VALUES(?1, ?2, ?3, 'admitted', ?4, ?5, ?6, ?7, ?8)",
            params![
                op.kid,
                op.jti,
                op.payload_sha256,
                op.op.session_id(),
                now,
                op.op.capability().as_str(),
                op.dlg,
                parent
            ],
        )?;
        if let Operation::PairedAgentStart {
            source_host,
            source,
            idem,
            ..
        } = &op.op
        {
            tx.execute(
                "INSERT INTO paired_start_admissions(kid,jti,kind,source_host,source_session,idem,launch_token)
                 VALUES(?1,?2,'agent.paired.start',?3,?4,?5,?6)",
                params![op.kid, op.jti, source_host, source, idem, uuid::Uuid::new_v4().to_string()],
            )?;
        }
        let activation = current_grant_activation(
            &tx,
            &parent,
            op.op.capability(),
            Some(op.op.session_id()),
            op.dlg.is_some(),
            None,
            None,
        )?
        .unwrap_or(GrantActivation {
            epoch: 0,
            membership_epoch: None,
        });
        op.admitted_under = Some(authority_rows(&tx, &parent, op)?);
        tx.commit()?;
        Ok(Admission::New {
            epoch: activation.epoch,
            membership_epoch: activation.membership_epoch.or(dlg_membership_epoch),
        })
    }

    /// Admission for a stream-class frame: the same delegation, parent and
    /// grant rules as [`Store::admit`], evaluated against CURRENT rows on every
    /// frame, plus durable at-most-once consumption of the frame's `jti`.
    ///
    /// The `jti` is recorded in the same transaction as the decision and BEFORE
    /// the caller performs the effect. A frame from a known signer is consumed
    /// even when authority is denied (a denied frame must not become valid
    /// later). A crash between this commit and the effect LOSES that frame; it
    /// is never delivered twice. This is at-most-once, not exactly-once.
    /// Returns the grant activation it was admitted under, or the refusal reason.
    pub(super) fn authorize_stream(
        &mut self,
        op: &Verified,
        now: i64,
    ) -> Result<std::result::Result<GrantActivation, &'static str>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (parent, dlg_membership_epoch) = match &op.dlg {
            None => {
                let known: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM credentials WHERE cred_id = ?1",
                    params![op.kid],
                    |r| r.get(0),
                )?;
                if known == 0 {
                    return Ok(Err("unknown credential"));
                }
                (op.kid.clone(), None)
            }
            Some(dlg) => match delegated_parent_activation(
                &tx,
                &op.kid,
                op.op.capability(),
                op.op.session_id(),
                dlg,
                now,
            )? {
                Ok(pair) => pair,
                Err(reason) => return Ok(Err(reason)),
            },
        };
        tx.execute(
            "DELETE FROM stream_frames WHERE exp < ?1",
            params![now - super::envelope::SKEW_SECS],
        )?;
        let fresh = tx.execute(
            "INSERT OR IGNORE INTO stream_frames(kid, jti, exp) VALUES(?1, ?2, ?3)",
            params![op.kid, op.jti, op.exp],
        )?;
        let decision = if fresh == 0 {
            Err("frame already used")
        } else {
            match current_grant_activation(
                &tx,
                &parent,
                op.op.capability(),
                Some(op.op.session_id()),
                op.dlg.is_some(),
                None,
                None,
            )? {
                Err(reason) => Err(reason),
                Ok(activation) => match unknown_session(&tx, op.op.session_id())? {
                    Some(reason) => Err(reason),
                    None => Ok(GrantActivation {
                        epoch: activation.epoch,
                        membership_epoch: activation.membership_epoch.or(dlg_membership_epoch),
                    }),
                },
            }
        };
        tx.commit()?;
        Ok(decision)
    }

    /// Persist the wrapper-bound End next to its replay journal entry.
    pub fn queue_paired_end(&mut self, op: &Verified, pid: u32) -> Result<PairedEnd> {
        let Operation::PairedAgentEnd {
            session,
            source,
            source_host,
        } = &op.op
        else {
            bail!("expected paired End");
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !same_authority(&tx, op, now_secs())? {
            return Err(
                super::dispatch::Revoked("paired authority changed before queueing End").into(),
            );
        }
        ensure!(
            Self::read_pending_paired_end(&tx, session)?.is_none(),
            "another paired End is awaiting delivery"
        );
        let end = PairedEnd {
            pid,
            kid: op.kid.clone(),
            jti: op.jti.clone(),
            exp: op.exp,
            admitted_under: op
                .admitted_under
                .clone()
                .context("missing paired End authority")?,
            source: source.clone(),
            source_host: source_host.clone(),
        };
        ensure!(
            tx.execute(
                "UPDATE op_journal SET result=?3
             WHERE kid=?1 AND jti=?2 AND state='dispatching'",
                params![
                    end.kid,
                    end.jti,
                    format!("pending_paired_end:{}", serde_json::to_string(&end)?)
                ],
            )? == 1,
            "paired End journal entry is unavailable"
        );
        tx.commit()?;
        Ok(end)
    }

    fn read_pending_paired_end(conn: &Connection, session: &str) -> Result<Option<PairedEnd>> {
        let marker: Option<String> = conn
            .query_row(
                "SELECT result FROM op_journal WHERE session_id=?1 AND cap='session.write'
             AND state IN ('dispatching', 'uncertain') AND result GLOB 'pending_paired_end:*'",
                [session],
                |row| row.get(0),
            )
            .optional()?;
        marker
            .map(|value| {
                Ok(serde_json::from_str(
                    value
                        .strip_prefix("pending_paired_end:")
                        .context("invalid paired End marker")?,
                )?)
            })
            .transpose()
    }

    pub fn pending_paired_end(&self, session: &str) -> Result<Option<PairedEnd>> {
        Self::read_pending_paired_end(&self.conn, session)
    }

    pub fn paired_end_delivery(&self, op: &Verified) -> Result<Option<bool>> {
        Ok(self
            .conn
            .query_row(
                "SELECT CASE WHEN state='done' THEN 1
                         WHEN result='paired_end_refused_at_delivery' THEN 0 END
             FROM op_journal WHERE kid=?1 AND jti=?2",
                params![op.kid, op.jti],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    /// The wrapper calls this at the terminal effect. A queued message alone
    /// confers no authority, and the same marker can only settle once.
    pub fn apply_paired_end(
        &mut self,
        session: &str,
        pid: Option<u32>,
        end: &PairedEnd,
        hangup: impl FnOnce(),
    ) -> Result<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if Self::read_pending_paired_end(&tx, session)?.as_ref() != Some(end) {
            return Ok(false);
        }
        let op = Verified {
            kid: end.kid.clone(),
            jti: end.jti.clone(),
            dlg: None,
            iat: 0,
            exp: end.exp,
            payload_sha256: Vec::new(),
            op: Operation::PairedAgentEnd {
                session: session.into(),
                source: end.source.clone(),
                source_host: end.source_host.clone(),
            },
            grant_epoch: 0,
            membership_epoch: None,
            admitted_under: Some(end.admitted_under.clone()),
        };
        let allowed = pid == Some(end.pid) && same_authority(&tx, &op, now_secs())?;
        let (state, result) = if allowed {
            tx.execute("DELETE FROM local_restore WHERE session_id=?1", [session])?;
            (
                "done",
                serde_json::json!({
                    "event": "paired_end",
                    "source_host": end.source_host,
                    "source_session": end.source,
                    "child_session": session,
                })
                .to_string(),
            )
        } else {
            ("failed", "paired_end_refused_at_delivery".into())
        };
        tx.execute(
            "UPDATE op_journal SET state=?3, result=?4 WHERE kid=?1 AND jti=?2",
            params![end.kid, end.jti, state, result],
        )?;
        if allowed {
            hangup();
        }
        tx.commit()?;
        Ok(allowed)
    }

    /// Move an OPEN entry (`admitted` or `dispatching`) to `state`. A settled entry
    /// never changes here: in particular a start that its connected wrapper already
    /// confirmed (see [`Store::confirm_start`]) is not regressed to `uncertain` by
    /// the launch wait that gave up a moment earlier.
    pub fn mark(
        &mut self,
        kid: &str,
        jti: &str,
        state: JournalState,
        result: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE op_journal SET state = ?3,
               result = CASE WHEN ?3='uncertain' AND result GLOB 'pending_paired_end:*'
                             THEN result ELSE ?4 END
             WHERE kid = ?1 AND jti = ?2 AND state IN ('admitted', 'dispatching')",
            params![kid, jti, state.as_str(), result],
        )?;
        Ok(())
    }

    /// The effect of an admitted operation is about to start. In ONE immediate
    /// transaction (serialized against [`Store::revoke_credential`] and
    /// `grant.remove`), the authority it was admitted under is re-checked against
    /// the current rows: still held, the entry becomes `dispatching`; no longer
    /// held, it fails as `authority_revoked` and the reason is returned.
    pub fn begin(&mut self, op: &Verified, now: i64) -> Result<Option<&'static str>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let denial = if op.is_listing() {
            // A list has no host-wide read grant: its results are filtered per
            // session. Bind the admitted set of epoch-bearing grants instead,
            // rather than demanding a wildcard or widening scoped authority.
            (!same_authority(&tx, op, now)?)
                .then_some("listing authority changed before the effect")
        } else if matches!(
            op.op,
            Operation::PairedAgentStart { .. } | Operation::PairedAgentEnd { .. }
        ) {
            match current(&tx, op, now)? {
                Err(reason) => Some(reason),
                Ok(snapshot) => (now > op.exp || op.admitted_under.as_ref() != Some(&snapshot))
                    .then_some("paired authority changed before the effect"),
            }
        } else {
            super::cutover::current_denial(&tx, &super::cutover::Authority::of(op), now)?
        };
        let (state, result) = match denial {
            None => ("dispatching", None),
            Some(_) => ("failed", Some("authority_revoked")),
        };
        tx.execute(
            "UPDATE op_journal SET state = ?3, result = ?4
             WHERE kid = ?1 AND jti = ?2 AND state IN ('admitted', 'dispatching')",
            params![op.kid, op.jti, state, result],
        )?;
        tx.commit()?;
        Ok(denial)
    }

    /// Permanently revoke a locally approved credential, in one immediate
    /// transaction: the credential, every grant it holds, every browser
    /// delegation it parents, and its undelivered agent messages. Records are
    /// kept (marked, never deleted). Idempotent: revoking again changes nothing.
    /// Local-owner mutation: never manufactures a signed credential or journal entry.
    pub fn owner_change_grants(
        &mut self,
        session: &str,
        recipient: &str,
        caps: &[Cap],
        remove: bool,
        now: i64,
    ) -> Result<Option<&'static str>> {
        if !super::envelope::valid_session_id(session)
            || !super::envelope::valid_key_id(recipient)
            || caps.is_empty()
            || caps.len() > super::envelope::MAX_GRANT_CAPS
            || caps.iter().any(|cap| !cap.grantable())
            || caps
                .windows(2)
                .any(|pair| pair[0].as_str() >= pair[1].as_str())
        {
            return Ok(Some("invalid session, recipient or capabilities"));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(reason) = unknown_session(&tx, session)? {
            return Ok(Some(reason));
        }
        if let Some(reason) =
            change_session_grants(&tx, session, recipient, caps, remove, now, None)?
        {
            return Ok(Some(reason));
        }
        tx.commit()?;
        Ok(None)
    }

    /// Local-owner project grant mutation (authenticated loopback management UI).
    pub fn owner_change_project_grants(
        &mut self,
        project_id: &str,
        recipient: &str,
        caps: &[Cap],
        remove: bool,
        now: i64,
    ) -> Result<Option<&'static str>> {
        if !super::envelope::valid_session_id(project_id)
            || !super::envelope::valid_key_id(recipient)
            || caps.is_empty()
            || caps.len() > super::envelope::MAX_GRANT_CAPS
            || caps
                .iter()
                .any(|cap| !super::envelope::project_grantable_cap(*cap))
            || caps
                .windows(2)
                .any(|pair| pair[0].as_str() >= pair[1].as_str())
        {
            return Ok(Some("invalid project, recipient or capabilities"));
        }
        let scope = super::envelope::project_grant_scope(project_id);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !remove {
            let pending_delete: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM project_sync_pending WHERE kind = 'delete' AND target_id = ?1)",
                [project_id],
                |r| r.get(0),
            )?;
            let known_project = !pending_delete
                && super::super::projects::Projects::project_exists_raw(&self.dir, project_id)?;
            if !known_project {
                return Ok(Some("unknown local project"));
            }
        }
        if let Some(reason) =
            change_session_grants(&tx, &scope, recipient, caps, remove, now, None)?
        {
            return Ok(Some(reason));
        }
        tx.commit()?;
        Ok(None)
    }

    /// Withdraw just the session approval while an independent machine pairing
    /// still authorizes the capability. The normal remove-access operation
    /// continues to refuse when it cannot end effective access.
    pub fn paired_session_approval(
        &mut self,
        kid: &str,
        session: &str,
        cap: Cap,
        confirmed: Option<&[String]>,
    ) -> Result<Vec<String>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (epoch, host): (i64, String) = tx.query_row(
            "SELECT COALESCE(g.epoch,0),p.host_id FROM grants g JOIN independent_pairings p ON p.agent_kid=g.cred_id
             WHERE g.cred_id=?1 AND g.session_id=?2 AND g.cap=?3 AND g.revoked_at IS NULL AND g.session_id<>'*'
             AND EXISTS(SELECT 1 FROM grants w WHERE w.cred_id=g.cred_id AND w.session_id='*' AND w.cap=g.cap AND w.revoked_at IS NULL)",
            params![kid,session,cap.as_str()], |r| Ok((r.get(0)?,r.get(1)?))).optional()?
            .context("no separate session approval covered by an active pairing")?;
        let mut statement=tx.prepare("SELECT approval_id,approver FROM grant_approvals WHERE cred_id=?1 AND session_id=?2 AND cap=?3 AND epoch=?4 ORDER BY approval_id")?;
        let approvals = statement
            .query_map(params![kid, session, cap.as_str(), epoch], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        let mut preview=vec![format!("Session approval for {kid} on {session} for {} (epoch {epoch}). Machine {host} will still have this capability.",cap.as_str())];
        preview.extend(approvals.into_iter().map(|(id, parent)| {
            format!(
                "approval {id} from {}",
                parent.as_deref().unwrap_or("local owner")
            )
        }));
        if let Some(expected) = confirmed {
            ensure!(
                expected == preview,
                "affected approvals changed; review the session approval again"
            );
            tx.execute(
                "UPDATE grants SET revoked_at=?4 WHERE cred_id=?1 AND session_id=?2 AND cap=?3",
                params![kid, session, cap.as_str(), now_secs()],
            )?;
            tx.commit()?;
        }
        Ok(preview)
    }

    #[cfg(test)]
    pub fn revoke_credential(&mut self, cred_id: &str, now: i64) -> Result<Revocation> {
        self.revoke_confirmed(cred_id, now, None)
    }

    pub fn revoke_confirmed(
        &mut self,
        cred_id: &str,
        now: i64,
        expected: Option<&[String]>,
    ) -> Result<Revocation> {
        ensure!(
            super::envelope::valid_key_id(cred_id),
            "invalid credential id"
        );
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = Self::revoke_in(&tx, cred_id, now, expected)?;
        tx.commit()?;
        Ok(result)
    }

    fn revoke_in(
        tx: &rusqlite::Transaction<'_>,
        cred_id: &str,
        now: i64,
        expected: Option<&[String]>,
    ) -> Result<Revocation> {
        if let Some(expected) = expected {
            ensure!(
                Self::preview_in(tx, cred_id)? == expected,
                "affected approvals changed; review the revocation again"
            );
        }
        tx.execute(
            "INSERT INTO refused_browser_keys(kid,label,refused_at)
             SELECT cred_id,label,?2 FROM credentials WHERE cred_id=?1 AND EXISTS(
                SELECT 1 FROM vouched_browser_keys WHERE cred_id=?1)
             ON CONFLICT(kid) DO NOTHING",
            params![cred_id, now],
        )?;
        tx.execute("DELETE FROM vouch_reapproval WHERE cred_id=?1", [cred_id])?;
        Self::revoke_tree(tx, cred_id, now)
    }

    fn collect_tree(tx: &rusqlite::Transaction<'_>, cred_id: &str) -> Result<()> {
        // A delegation is an approval in its own right. Its signing browser may also
        // hold unrelated delegations, so use the specific delegation ID as the edge.
        tx.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS revoked_tree(id TEXT PRIMARY KEY);
                          DELETE FROM revoked_tree;",
        )?;
        tx.execute("WITH RECURSIVE tree(id) AS (
            VALUES(?1)
            UNION SELECT CASE WHEN EXISTS(SELECT 1 FROM independent_pairings p WHERE p.agent_kid=c.cred_id)
                THEN 'base:' || c.cred_id ELSE c.cred_id END FROM credentials c JOIN tree t ON c.approver=t.id OR 'base:' || c.approver=t.id
                WHERE NOT EXISTS(SELECT 1 FROM vouched_browser_keys v
                    WHERE v.cred_id=c.cred_id AND c.approver='pairing:' || v.source_host_id)
            UNION SELECT 'pairing:' || p.host_id FROM independent_pairings p JOIN tree t ON p.approver=t.id OR p.agent_kid=t.id OR 'base:' || p.approver=t.id
            UNION SELECT 'delegation:' || d.dlg_id FROM delegations d JOIN tree t ON d.parent_cred=t.id
        ) INSERT INTO revoked_tree SELECT id FROM tree", [cred_id])?;
        tx.execute("INSERT OR IGNORE INTO revoked_tree SELECT p.agent_kid FROM independent_pairings p
            WHERE 'pairing:' || p.host_id IN revoked_tree AND (p.base_revoked_at IS NOT NULL OR 'base:' || p.agent_kid IN revoked_tree)", [])?;
        Ok(())
    }

    fn preview_in(tx: &rusqlite::Transaction<'_>, kid: &str) -> Result<Vec<String>> {
        // Run the actual removal under a savepoint. The confirmation must not
        // independently predict which of several approvals will carry a grant.
        fn active(tx: &Connection) -> Result<std::collections::BTreeSet<String>> {
            let mut stmt=tx.prepare("SELECT 'credential ' || cred_id || ' ' || COALESCE((SELECT prior_label FROM independent_pairings WHERE agent_kid=c.cred_id),label) FROM credentials c WHERE revoked_at IS NULL
                UNION ALL SELECT 'key enrollment ' || cred_id FROM credentials c WHERE revoked_at IS NULL AND NOT EXISTS(SELECT 1 FROM independent_pairings p WHERE p.agent_kid=c.cred_id AND p.base_revoked_at IS NOT NULL)
                UNION ALL SELECT 'delegation ' || dlg_id || ' browser ' || browser_kid FROM delegations WHERE revoked_at IS NULL
                UNION ALL SELECT 'grant ' || cred_id || ' ' || session_id || ' ' || cap || ' (epoch ' || COALESCE(epoch,0) || ')' ||
                CASE WHEN EXISTS(SELECT 1 FROM legacy_grant_epochs l WHERE l.cred_id=g.cred_id AND l.session_id=g.session_id AND l.cap=g.cap AND l.epoch=COALESCE(g.epoch,0))
                    THEN ' (legacy approval history unavailable)' ELSE '' END FROM grants g WHERE revoked_at IS NULL
                UNION ALL SELECT 'approval ' || a.approval_id || ' from ' || COALESCE(a.approver,'local owner') || ' for ' || a.cred_id || ' ' || a.session_id || ' ' || a.cap
                    FROM grant_approvals a JOIN grants g USING(cred_id,session_id,cap)
                    WHERE a.epoch=COALESCE(g.epoch,0) AND g.revoked_at IS NULL
                UNION ALL SELECT 'browser ' || c.label || ' (' || c.cred_id || ') vouched by ' || p.label
                    FROM vouched_browser_keys v JOIN credentials c USING(cred_id)
                    JOIN paired_machines p ON p.host_id=v.source_host_id
                    WHERE v.withdrawn_at IS NULL AND p.unpaired_at IS NULL AND c.revoked_at IS NULL
                UNION ALL SELECT 'machine ' || host_id || ' ' || label || ' (agent ' || agent_kid || ')' FROM paired_machines WHERE unpaired_at IS NULL")?;
            let rows = stmt
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        }
        let before = active(tx)?;
        tx.execute_batch("SAVEPOINT preview_removal")?;
        Self::revoke_tree(tx, kid, now_secs())?;
        let after = active(tx)?;
        tx.execute_batch("ROLLBACK TO preview_removal; RELEASE preview_removal")?;
        Ok(before.difference(&after).cloned().collect())
    }

    pub fn revocation_preview(&mut self, kid: &str) -> Result<Vec<String>> {
        ensure!(super::envelope::valid_key_id(kid), "invalid credential id");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::preview_in(&tx, kid)
    }

    fn revoke_tree(tx: &rusqlite::Transaction<'_>, cred_id: &str, now: i64) -> Result<Revocation> {
        let result = Self::revoke_lineage(tx, cred_id, now)?;
        super::vouch::withdraw_unpaired(tx, now)?;
        super::vouch::queue_withdrawals(tx, now)?;
        Ok(result)
    }

    pub(super) fn revoke_lineage(
        tx: &rusqlite::Transaction<'_>,
        cred_id: &str,
        now: i64,
    ) -> Result<Revocation> {
        let earlier: Option<i64> = tx
            .query_row(
                "SELECT revoked_at FROM credentials WHERE cred_id=?1
                 UNION ALL SELECT NULL FROM independent_pairings WHERE 'pairing:' || host_id=?1",
                [cred_id],
                |r| r.get(0),
            )
            .optional()?
            .context("unknown credential")?;
        Self::collect_tree(tx, cred_id)?;
        tx.execute("UPDATE independent_pairings SET base_revoked_at=?1 WHERE base_revoked_at IS NULL AND 'base:' || agent_kid IN revoked_tree", [now])?;
        tx.execute("UPDATE credentials SET revoked_at=?1 WHERE revoked_at IS NULL AND cred_id IN revoked_tree", [now])?;
        tx.execute("UPDATE paired_machines SET unpaired_at=?1 WHERE unpaired_at IS NULL AND (agent_kid IN revoked_tree OR 'pairing:' || host_id IN revoked_tree)", [now])?;
        tx.execute("UPDATE credentials AS c SET (kind,ceiling,label)=(SELECT prior_kind,prior_ceiling,prior_label
            FROM independent_pairings WHERE agent_kid=c.cred_id) WHERE cred_id IN
            (SELECT agent_kid FROM independent_pairings WHERE 'pairing:' || host_id IN revoked_tree)", [])?;

        // Keep the same effective epoch while an independent approval survives.
        tx.execute(
            "DELETE FROM grant_approvals WHERE approver IN revoked_tree OR 'base:' || approver IN revoked_tree
                OR ('base:' || cred_id IN revoked_tree AND approver IS NOT ('pairing:' || (SELECT host_id FROM independent_pairings WHERE agent_kid=grant_approvals.cred_id)))",
            [],
        )?;
        tx.execute("UPDATE grants AS g SET approver='base:' || cred_id WHERE revoked_at IS NULL AND 'base:' || cred_id IN revoked_tree
            AND approver IS NOT ('pairing:' || (SELECT host_id FROM independent_pairings WHERE agent_kid=g.cred_id))", [])?;
        tx.execute("UPDATE grants AS g SET approver=(SELECT a.approver FROM grant_approvals a
                WHERE a.cred_id=g.cred_id AND a.session_id=g.session_id AND a.cap=g.cap
                  AND a.epoch=COALESCE(g.epoch,0) ORDER BY a.approval_id LIMIT 1)
            WHERE g.revoked_at IS NULL AND (g.approver IN revoked_tree OR 'base:' || g.approver IN revoked_tree) AND EXISTS(
                SELECT 1 FROM grant_approvals a WHERE a.cred_id=g.cred_id AND a.session_id=g.session_id
                  AND a.cap=g.cap AND a.epoch=COALESCE(g.epoch,0))", [])?;
        tx.execute(
            "INSERT INTO channel_generations(cred_id, generation)
            SELECT DISTINCT cred_id, 1 FROM grants
            WHERE revoked_at IS NULL AND (approver IN revoked_tree OR 'base:' || approver IN revoked_tree)
            UNION SELECT cred_id, 1 FROM credentials WHERE cred_id IN revoked_tree
            ON CONFLICT(cred_id) DO UPDATE SET generation=generation+1",
            [],
        )?;
        let grants = tx.execute(
            "UPDATE grants SET revoked_at=?1 WHERE revoked_at IS NULL
            AND (cred_id IN revoked_tree OR approver IN revoked_tree OR 'base:' || approver IN revoked_tree)",
            [now],
        )?;
        tx.execute(
            "DELETE FROM independent_pairings WHERE 'pairing:' || host_id IN revoked_tree",
            [],
        )?;
        let delegations = tx.execute("UPDATE delegations SET revoked_at=?1 WHERE revoked_at IS NULL AND parent_cred IN revoked_tree", [now])?;
        let messages = tx.execute("UPDATE agent_inbox SET state='revoked',state_at=?1 WHERE state IN ('queued','received')
            AND (kid IN revoked_tree OR EXISTS (SELECT 1 FROM grants g WHERE g.cred_id=agent_inbox.kid
              AND (g.session_id IN ('*',agent_inbox.session_id)
                   OR g.session_id = ('project:' || (SELECT project_id FROM session_projects WHERE session_id = agent_inbox.session_id)))
              AND g.cap='session.write'
              AND (g.approver IN revoked_tree OR 'base:' || g.approver IN revoked_tree) AND g.revoked_at=?1
              AND NOT EXISTS(SELECT 1 FROM grants active JOIN credentials c USING(cred_id) WHERE active.cred_id=agent_inbox.kid
                AND active.cap='session.write' AND active.revoked_at IS NULL AND c.revoked_at IS NULL
                AND (active.session_id=agent_inbox.session_id
                     OR (active.session_id='*' AND c.kind='owner')
                     OR active.session_id = ('project:' || (SELECT project_id FROM session_projects WHERE session_id = agent_inbox.session_id)))
                AND instr(',' || c.ceiling || ',', ',session.write,')>0))
              OR EXISTS (SELECT 1 FROM agent_message_audit a JOIN paired_machines p ON p.host_id=a.source_machine
                WHERE a.message_id=agent_inbox.message_id AND a.paired=1 AND p.unpaired_at=?1
                AND (p.agent_kid IN revoked_tree OR 'pairing:' || p.host_id IN revoked_tree)))", [now])?;
        // An admitted PTY write may still own the wrapper writer after commit.
        // Its durable attribution predates the hand-off. Keep the source gated
        // until the wrapper acknowledges that it acquired that same writer.
        tx.execute("UPDATE session_interactions AS i SET drain_pending=1
            WHERE (dlg IS NULL AND kid IN revoked_tree) OR ('delegation:' || dlg) IN revoked_tree
            OR (i.cap='agent.paired.message' AND EXISTS(SELECT 1 FROM paired_machines p WHERE p.agent_kid=i.kid
                AND p.unpaired_at=?1 AND (p.agent_kid IN revoked_tree OR 'pairing:' || p.host_id IN revoked_tree))) OR EXISTS (
                SELECT 1 FROM grants g WHERE g.cred_id=COALESCE((SELECT parent_cred FROM delegations WHERE dlg_id=i.dlg),i.kid)
                AND g.cap=i.cap AND (g.session_id IN ('*',i.session_id)
                  OR (g.session_id LIKE 'project:%' AND EXISTS(
                      SELECT 1 FROM session_interaction_projects sip
                      WHERE sip.session_id=i.session_id AND sip.kid=i.kid AND sip.dlg=IFNULL(i.dlg,'')
                        AND sip.cap=i.cap AND sip.epoch=IFNULL(i.epoch,-1))))
                AND COALESCE(g.epoch,0)=i.epoch AND g.revoked_at IS NOT NULL)", [now])?;
        let mut stmt = tx.prepare("SELECT DISTINCT browser_kid FROM delegations WHERE parent_cred IN revoked_tree ORDER BY browser_kid")?;
        let browser_keys = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        tx.execute(
            "UPDATE vouched_browser_keys SET withdrawn_at=?1
             WHERE withdrawn_at IS NULL AND cred_id IN revoked_tree",
            [now],
        )?;
        Ok(Revocation {
            already: earlier.is_some(),
            grants,
            delegations,
            messages,
            browser_keys,
        })
    }

    /// Attribute content `authority` put into `session`'s terminal (idempotent).
    pub fn record_interaction(
        &self,
        session: &str,
        authority: &super::cutover::Authority,
        now: i64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO session_interactions(session_id, kid, dlg, cap, epoch, recorded_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![session, authority.kid, authority.dlg, authority.cap, authority.epoch, now],
        )?;
        if let (Some(epoch), Some(membership_epoch)) = (authority.epoch, authority.membership_epoch)
        {
            self.conn.execute(
                "INSERT OR IGNORE INTO session_interaction_projects(session_id, kid, dlg, cap, epoch, membership_epoch)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    session,
                    authority.kid,
                    authority.dlg.as_deref().unwrap_or(""),
                    authority.cap,
                    epoch,
                    membership_epoch
                ],
            )?;
        }
        Ok(())
    }

    /// Every authority attributed to `session`, as standing records (no expiry:
    /// an expired input is not a revoked one).
    pub fn interactions(&self, session: &str) -> Result<Vec<super::cutover::Authority>> {
        let mut statement = self.conn.prepare(
            "SELECT i.kid, i.dlg, i.cap, i.epoch, sip.membership_epoch
             FROM session_interactions i
             LEFT JOIN session_interaction_projects sip
               ON sip.session_id = i.session_id AND sip.kid = i.kid
              AND sip.dlg = IFNULL(i.dlg, '') AND sip.cap = i.cap
              AND sip.epoch = IFNULL(i.epoch, -1)
             WHERE i.session_id = ?1
             ORDER BY i.rowid, sip.membership_epoch",
        )?;
        let rows = statement.query_map([session], |row| {
            Ok(super::cutover::Authority {
                kid: row.get(0)?,
                dlg: row.get(1)?,
                session: session.to_owned(),
                cap: row.get(2)?,
                epoch: row.get(3)?,
                membership_epoch: row.get(4)?,
                exp: None,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Drop attributions whose interruption was handed to the terminal.
    pub fn forget_interactions(
        &mut self,
        session: &str,
        authorities: &[super::cutover::Authority],
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for authority in authorities {
            if let (Some(epoch), Some(membership_epoch)) =
                (authority.epoch, authority.membership_epoch)
            {
                tx.execute(
                    "DELETE FROM session_interaction_projects
                     WHERE session_id = ?1 AND kid = ?2 AND dlg = ?3 AND cap = ?4
                       AND epoch = ?5 AND membership_epoch = ?6",
                    params![
                        session,
                        authority.kid,
                        authority.dlg.as_deref().unwrap_or(""),
                        authority.cap,
                        epoch,
                        membership_epoch
                    ],
                )?;
                let remaining: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM session_interaction_projects
                     WHERE session_id = ?1 AND kid = ?2 AND dlg = ?3 AND cap = ?4 AND epoch = ?5",
                    params![
                        session,
                        authority.kid,
                        authority.dlg.as_deref().unwrap_or(""),
                        authority.cap,
                        epoch
                    ],
                    |r| r.get(0),
                )?;
                if remaining > 0 {
                    continue;
                }
            }
            tx.execute(
                "DELETE FROM session_interactions WHERE session_id = ?1 AND kid = ?2
                   AND IFNULL(dlg, '') = IFNULL(?3, '') AND cap = ?4 AND IFNULL(epoch, -1) = IFNULL(?5, -1)",
                params![session, authority.kid, authority.dlg, authority.cap, authority.epoch],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// A fresh agent process registered for `session`: nothing earlier runs in it.
    pub fn clear_interactions(&self, session: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM session_interaction_projects WHERE session_id = ?1",
            [session],
        )?;
        self.conn.execute(
            "DELETE FROM session_interactions WHERE session_id = ?1",
            [session],
        )?;
        Ok(())
    }

    /// Why `authority` does not hold right now (see [`super::cutover::current_denial`]).
    pub fn authority_denial(
        &self,
        authority: &super::cutover::Authority,
        now: i64,
    ) -> Result<Option<&'static str>> {
        let snapshot = self.conn.unchecked_transaction()?;
        super::cutover::current_denial(&snapshot, authority, now)
    }

    /// The epoch of the grant activation `authority` (whatever epoch it names)
    /// rests on right now, or `None` when it holds no current grant.
    pub fn current_epoch(
        &self,
        authority: &super::cutover::Authority,
        now: i64,
    ) -> Result<Option<i64>> {
        let snapshot = self.conn.unchecked_transaction()?;
        let any = super::cutover::Authority {
            epoch: None,
            ..authority.clone()
        };
        super::cutover::current_epoch(&snapshot, &any, now)
    }

    /// Startup recovery. `dispatching` may or may not have had its effect, so it
    /// becomes `uncertain` and is never retried automatically. `admitted` never
    /// started its effect: it fails, and the client signs a new operation.
    pub fn recover(&mut self) -> Result<usize> {
        let uncertain = self.conn.execute(
            "UPDATE op_journal SET state = 'uncertain' WHERE state = 'dispatching'",
            [],
        )?;
        let failed = self.conn.execute(
            "UPDATE op_journal SET state = 'failed', result = 'not_started_after_restart' WHERE state = 'admitted'",
            [],
        )?;
        Ok(uncertain + failed)
    }

    /// True when the journal holds an operation for this session that is not
    /// settled as `done`: its effect may or may not have happened, so state
    /// derived from it (a restore checkpoint) cannot be trusted to re-run it.
    pub fn session_unsettled(&self, session_id: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM op_journal WHERE session_id = ?1 AND cap = 'session.start' AND state NOT IN ('done', 'failed')",
            params![session_id],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    /// A wrapper for `session_id` is connected: that is the evidence a signed start
    /// was waiting for, so a start still `dispatching` (its launch wait has not
    /// recorded an outcome yet, or the host crashed first) or already `uncertain`
    /// (the wait gave up, or startup recovery) settles as `done`. One statement, so
    /// it cannot interleave with [`Store::mark`], which never moves a settled entry.
    ///
    /// Only the record the start itself wrote counts, and only when the wrapper
    /// matches it: a record a registration adopted for itself, another agent or
    /// another directory settles nothing.
    pub fn confirm_start(
        &mut self,
        session_id: &str,
        agent: conversations_core::AgentKind,
        cwd: &str,
    ) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE op_journal
             SET result = CASE state WHEN 'uncertain' THEN 'registered_after_deadline' ELSE 'started' END,
                 state = 'done'
             WHERE session_id = ?1 AND cap = 'session.start' AND state IN ('dispatching', 'uncertain')
               AND NOT EXISTS (SELECT 1 FROM paired_session_starts p WHERE p.child_session_id = ?1)
               AND EXISTS (SELECT 1 FROM sessions s WHERE s.session_id = ?1
                           AND s.origin = 'signed_start' AND s.agent = ?2 AND s.cwd = ?3)",
            params![session_id, agent.as_str(), cwd],
        )? > 0)
    }

    /// Remember that a signed operation named this pull request for this session.
    /// Bounded per session and per host so a stream of signed operations cannot
    /// grow the polling set without limit. When a limit is hit, the oldest
    /// non-live-session, discovered target is evicted to make room — never a
    /// row of `session`, and never a signed target in favour of a discovered one.
    ///
    /// `authority` is the signed operation that named it: the poll re-reads the
    /// target only while that authority still holds (the latest signer wins).
    #[allow(clippy::too_many_arguments)]
    pub fn record_pr_target(
        &mut self,
        session: &str,
        owner: &str,
        repo: &str,
        number: i64,
        authority: Option<&super::cutover::Authority>,
        live_sessions: &std::collections::HashSet<String>,
        now: i64,
    ) -> Result<Option<PrTargetEviction>> {
        self.record_pr_target_inner(
            session,
            owner,
            repo,
            number,
            authority,
            live_sessions,
            now,
            true,
        )
    }

    /// Local transcript discovery can add a target but never replace its provenance or schedule.
    pub fn discover_pr_target(
        &mut self,
        session: &str,
        owner: &str,
        repo: &str,
        number: i64,
        live_sessions: &std::collections::HashSet<String>,
        now: i64,
    ) -> Result<Option<PrTargetEviction>> {
        self.record_pr_target_inner(
            session,
            owner,
            repo,
            number,
            None,
            live_sessions,
            now,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_pr_target_inner(
        &mut self,
        session: &str,
        owner: &str,
        repo: &str,
        number: i64,
        authority: Option<&super::cutover::Authority>,
        live_sessions: &std::collections::HashSet<String>,
        now: i64,
        replace: bool,
    ) -> Result<Option<PrTargetEviction>> {
        const PER_SESSION: i64 = 20;
        const PER_HOST: i64 = 200;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let known: i64 = tx.query_row(
            "SELECT COUNT(*) FROM session_pr_targets WHERE session_id = ?1 AND owner = ?2 AND repo = ?3 AND number = ?4",
            params![session, owner, repo, number],
            |r| r.get(0),
        )?;
        if !replace {
            if known != 0 {
                return Ok(None);
            }
            let local = tx
                .query_row(
                    "SELECT 1 FROM sessions WHERE session_id=?1",
                    [session],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            ensure!(local, "PR discovery requires a local session");
        }
        let mut eviction: Option<PrTargetEviction> = None;
        if known == 0 {
            let (in_session, in_host): (i64, i64) = tx.query_row(
                "SELECT (SELECT COUNT(*) FROM session_pr_targets WHERE session_id = ?1),
                        (SELECT COUNT(*) FROM session_pr_targets)",
                params![session],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let new_is_signed = authority.is_some();
            if in_session >= PER_SESSION {
                // Make room in the asking session itself — never in another.
                eviction = evict_one_pr_target(
                    &tx,
                    session,
                    EvictionScope::WithinAsking,
                    new_is_signed,
                    live_sessions,
                )?;
                ensure!(
                    eviction.is_some(),
                    "too many tracked pull requests for session {session} (session limit \
                     {PER_SESSION}); every candidate for eviction is protected (signed targets \
                     cannot be dropped in favour of a discovered one)"
                );
            } else if in_host >= PER_HOST {
                // Host full but this session has headroom: evict from another session.
                eviction = evict_one_pr_target(
                    &tx,
                    session,
                    EvictionScope::OtherSessions,
                    new_is_signed,
                    live_sessions,
                )?;
                ensure!(
                    eviction.is_some(),
                    "too many tracked pull requests for host (host limit {PER_HOST}, {in_host} \
                     tracked); every candidate for eviction is protected"
                );
            }
        }
        // Any signed `pr.sync` or `pr.comment` is the user explicitly asking
        // for this target to be fresh: reset the per-target backoff to the
        // floor so the next host poll pass runs it immediately. A newly
        // inserted row inherits the column defaults (next_poll_at = 0,
        // current_delay_secs = 60). On conflict we also wipe `fingerprint`
        // so the fetch right after a manual refresh does not treat its
        // first result as "unchanged" and immediately double the delay.
        tx.execute(
            "INSERT INTO session_pr_targets(session_id, owner, repo, number, added_at, kid, dlg, cap, epoch)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(session_id, owner, repo, number)
             DO UPDATE SET kid = excluded.kid, dlg = excluded.dlg, cap = excluded.cap,
                           epoch = excluded.epoch, next_poll_at = 0,
                           current_delay_secs = ?10, fingerprint = NULL",
            params![
                session,
                owner,
                repo,
                number,
                now,
                authority.map(|a| &a.kid),
                authority.and_then(|a| a.dlg.as_ref()),
                authority.map(|a| &a.cap),
                authority.and_then(|a| a.epoch),
                PR_POLL_MIN_DELAY_SECS,
            ],
        )?;
        tx.commit()?;
        Ok(eviction)
    }

    /// Reconcile the discovered PR targets of `session` to `desired`. A
    /// repeated call with an unchanged `desired` is a strict no-op: no
    /// delete, no insert, no reset of `next_poll_at`, `current_delay_secs`
    /// or `fingerprint`, no `PrTargetEviction` returned. That is what keeps
    /// the background discovery pass stable when a session's transcript
    /// mentions more pull requests than the limit — the alternative
    /// (per-URL `discover_pr_target` in a loop) evicts a tracked row only
    /// to rediscover it on the next pass, rotating the tracked set and
    /// wiping per-target backoff state on every rotation.
    ///
    /// Rule:
    ///   * Signed rows are never touched. They count against the per-session
    ///     limit first; what is left over is the discovered budget.
    ///   * Discovered budget is `PER_SESSION - signed_count`. The function
    ///     keeps the *last* `budget` entries of `desired` that are not
    ///     already present as signed rows. `desired` is expected in the
    ///     caller's "oldest first, newest last" order, so taking the tail
    ///     means "the most recently mentioned". That is a stable function
    ///     of the transcript — the only input to the loop.
    ///   * Rows for this session's discovered set that fall outside the
    ///     kept window are deleted. Rows already present AND in the kept
    ///     window are left exactly as they are (polling state included).
    ///   * For each addition, the per-host limit is checked once. When the
    ///     asker is live AND the host is full, one row from a non-live
    ///     session's discovered set (oldest `added_at`) is drained to make
    ///     room. When no victim is available, the addition is skipped
    ///     (the caller logs at most one line per pass, see
    ///     `host_cap_skipped`), never swapped for a protected row.
    pub fn reconcile_discovered_pr_targets(
        &mut self,
        session: &str,
        desired: &[(String, String, i64)],
        live_sessions: &std::collections::HashSet<String>,
        now: i64,
    ) -> Result<PrTargetsReconciled> {
        const PER_SESSION: i64 = 20;
        const PER_HOST: i64 = 200;
        let mut outcome = PrTargetsReconciled::default();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // PR discovery is only ever run for a locally-managed session. A
        // mistake here is a programmer error rather than user input.
        ensure!(
            tx.query_row(
                "SELECT 1 FROM sessions WHERE session_id=?1",
                params![session],
                |_| Ok(()),
            )
            .optional()?
            .is_some(),
            "PR discovery requires a local session"
        );
        type Row = (String, String, i64, Option<String>);
        let mut stmt = tx.prepare(
            "SELECT owner, repo, number, kid FROM session_pr_targets WHERE session_id=?1",
        )?;
        let rows: Vec<Row> = stmt
            .query_map(params![session], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        drop(stmt);
        let signed_keys: std::collections::HashSet<(String, String, i64)> = rows
            .iter()
            .filter(|(_, _, _, kid)| kid.is_some())
            .map(|(o, r, n, _)| (o.clone(), r.clone(), *n))
            .collect();
        let discovered_keys: std::collections::HashSet<(String, String, i64)> = rows
            .iter()
            .filter(|(_, _, _, kid)| kid.is_none())
            .map(|(o, r, n, _)| (o.clone(), r.clone(), *n))
            .collect();
        let signed_count = i64::try_from(signed_keys.len()).unwrap_or(PER_SESSION);
        let budget = (PER_SESSION - signed_count).max(0) as usize;
        // Preserve `desired`'s order (oldest first, newest last) so that the
        // tail is the most recently mentioned. Deduplicate while preserving
        // first occurrence; exclude anything already tracked as signed
        // (signed rows are kept via `signed_keys`, they must not be
        // re-counted against the discovered budget).
        let mut seen = std::collections::HashSet::new();
        let desired_filtered: Vec<(String, String, i64)> = desired
            .iter()
            .filter(|key| !signed_keys.contains(*key))
            .filter(|key| seen.insert((*key).clone()))
            .cloned()
            .collect();
        let start = desired_filtered.len().saturating_sub(budget);
        let desired_kept: Vec<(String, String, i64)> = desired_filtered[start..].to_vec();
        let desired_kept_set: std::collections::HashSet<(String, String, i64)> =
            desired_kept.iter().cloned().collect();
        // Remove discovered rows that fell out of the kept window. Signed
        // rows cannot match `kid IS NULL` so they are safe regardless.
        for key in &discovered_keys {
            if !desired_kept_set.contains(key) {
                tx.execute(
                    "DELETE FROM session_pr_targets
                     WHERE session_id=?1 AND owner=?2 AND repo=?3 AND number=?4 AND kid IS NULL",
                    params![session, key.0, key.1, key.2],
                )?;
                outcome.removed.push(key.clone());
            }
        }
        // Add each missing row. Check the per-host cap only when adding: a
        // reconciliation that shrinks never trips it.
        let asker_is_live = live_sessions.contains(session);
        for key in &desired_kept {
            if discovered_keys.contains(key) {
                continue;
            }
            let host_total: i64 =
                tx.query_row("SELECT COUNT(*) FROM session_pr_targets", [], |r| r.get(0))?;
            if host_total >= PER_HOST {
                if asker_is_live {
                    // Deterministic: oldest added_at first, then session_id,
                    // then owner/repo/number. Only non-live discovered rows
                    // qualify; the asker's own (live) session is excluded.
                    let victim: Option<(String, String, String, i64, i64, bool)> = tx
                        .query_row(
                            // SQLite tolerates the `WHERE session_id <> ?1`
                            // comparison with NULL, but all rows have a
                            // non-null session_id so no NULL-handling is
                            // needed.
                            &format!(
                                "SELECT session_id, owner, repo, number, added_at, (kid IS NOT NULL)
                                 FROM session_pr_targets
                                 WHERE session_id <> ?1 AND kid IS NULL
                                   AND session_id NOT IN ({placeholders})
                                 ORDER BY added_at, session_id, owner, repo, number
                                 LIMIT 1",
                                placeholders = (0..live_sessions.len())
                                    .map(|i| format!("?{}", i + 2))
                                    .collect::<Vec<_>>()
                                    .join(",")
                            ),
                            rusqlite::params_from_iter(
                                std::iter::once(session.to_string())
                                    .chain(live_sessions.iter().cloned()),
                            ),
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                ))
                            },
                        )
                        .optional()?;
                    let Some((v_sess, v_owner, v_repo, v_number, v_added, v_signed)) = victim
                    else {
                        outcome.host_cap_skipped += 1;
                        continue;
                    };
                    tx.execute(
                        "DELETE FROM session_pr_targets
                         WHERE session_id=?1 AND owner=?2 AND repo=?3 AND number=?4",
                        params![v_sess, v_owner, v_repo, v_number],
                    )?;
                    outcome.drained.push(PrTargetEviction {
                        limit: PrTargetLimit::PerHost,
                        was_signed: v_signed,
                        was_live: false,
                        session: v_sess,
                        owner: v_owner,
                        repo: v_repo,
                        number: v_number,
                        added_at: v_added,
                    });
                } else {
                    outcome.host_cap_skipped += 1;
                    continue;
                }
            }
            tx.execute(
                "INSERT INTO session_pr_targets(session_id, owner, repo, number, added_at,
                                                kid, dlg, cap, epoch, current_delay_secs)
                 VALUES(?1, ?2, ?3, ?4, ?5, NULL, NULL, NULL, NULL, ?6)",
                params![session, key.0, key.1, key.2, now, PR_POLL_MIN_DELAY_SECS],
            )?;
            outcome.added.push(key.clone());
        }
        tx.commit()?;
        Ok(outcome)
    }

    /// Record the outcome of one background-poll pass against one target so
    /// the next pass picks the right interval. `changed = true` means the PR's
    /// meaningful metadata (status + comments) differs from what was last
    /// seen; in that case the delay resets to the floor. `changed = false`
    /// (including a transient failure reported by `transient = true`) doubles
    /// the delay up to the ceiling. The caller passes the newly-computed
    /// fingerprint; on a transient failure pass `None` to keep the previous
    /// fingerprint so the next successful read can still see "actually
    /// changed vs. the last good read".
    #[allow(clippy::too_many_arguments)]
    pub fn apply_pr_poll_outcome(
        &mut self,
        session: &str,
        owner: &str,
        repo: &str,
        number: i64,
        new_fingerprint: Option<&str>,
        changed: bool,
        now: i64,
    ) -> Result<()> {
        let current: Option<i64> = self
            .conn
            .query_row(
                "SELECT current_delay_secs FROM session_pr_targets
                 WHERE session_id = ?1 AND owner = ?2 AND repo = ?3 AND number = ?4",
                params![session, owner, repo, number],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = current else {
            return Ok(());
        };
        let next_delay = if changed {
            PR_POLL_MIN_DELAY_SECS
        } else {
            (current.max(PR_POLL_MIN_DELAY_SECS) * 2).min(PR_POLL_MAX_DELAY_SECS)
        };
        if let Some(fp) = new_fingerprint {
            self.conn.execute(
                "UPDATE session_pr_targets
                 SET next_poll_at = ?5, current_delay_secs = ?6, fingerprint = ?7
                 WHERE session_id = ?1 AND owner = ?2 AND repo = ?3 AND number = ?4",
                params![
                    session,
                    owner,
                    repo,
                    number,
                    now + next_delay,
                    next_delay,
                    fp
                ],
            )?;
        } else {
            self.conn.execute(
                "UPDATE session_pr_targets
                 SET next_poll_at = ?5, current_delay_secs = ?6
                 WHERE session_id = ?1 AND owner = ?2 AND repo = ?3 AND number = ?4",
                params![session, owner, repo, number, now + next_delay, next_delay],
            )?;
        }
        Ok(())
    }

    /// Pull requests recorded for `session` whose recording authority still
    /// holds now AND whose per-target schedule says they are due now. Returns
    /// each target with its last-seen fingerprint, so the caller can tell a
    /// changed result from a repeated one without reading the local cache.
    /// Targets to poll for `session`. With `explicit=true`, ignores the backoff
    /// schedule and returns every recorded target whose authority still holds —
    /// what a user-initiated `pr sync` wants (manual bypass).
    pub fn pr_targets_poll_candidates(
        &self,
        session: &str,
        now: i64,
        explicit: bool,
    ) -> Result<Vec<PrPollCandidate>> {
        type Row = (
            String,
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
        );
        let snapshot = self.conn.unchecked_transaction()?;
        let rows: Vec<Row> = if explicit {
            let mut stmt = snapshot.prepare(
                "SELECT owner, repo, number, kid, dlg, cap, epoch, fingerprint
                 FROM session_pr_targets WHERE session_id = ?1
                 ORDER BY added_at, owner, repo, number",
            )?;
            let rows = stmt.query_map(params![session], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        } else {
            let mut stmt = snapshot.prepare(
                "SELECT owner, repo, number, kid, dlg, cap, epoch, fingerprint
                 FROM session_pr_targets WHERE session_id = ?1 AND next_poll_at <= ?2
                 ORDER BY added_at, owner, repo, number",
            )?;
            let rows = stmt.query_map(params![session, now], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        // Owner-recorded targets (kid IS NULL) are polled if the session is
        // locally managed. This covers PRs the owner synced directly via the
        // web UI without a signed operation. No authority recheck is needed:
        // the host owns these sessions and the user explicitly recorded them.
        let session_is_local: bool = snapshot
            .query_row(
                "SELECT 1 FROM sessions WHERE session_id = ?1",
                params![session],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        let mut due = Vec::new();
        for (owner, repo, number, kid, dlg, cap, epoch, fingerprint) in rows {
            let (Some(kid), Some(cap)) = (kid, cap) else {
                // No recorded authority — include only when the session is local
                // (owner-initiated target) and the schedule is due. Legacy rows
                // on sessions the host does not own are still skipped.
                if session_is_local {
                    due.push((owner, repo, number, fingerprint));
                }
                continue;
            };
            let authority = super::cutover::Authority {
                kid,
                dlg,
                session: session.into(),
                cap,
                epoch,
                membership_epoch: None,
                exp: None,
            };
            if super::cutover::current_denial(&snapshot, &authority, now)?.is_none() {
                due.push((owner, repo, number, fingerprint));
            }
        }
        Ok(due)
    }

    /// Pull requests recorded for `session` whose recording authority still
    /// holds now. A row without provenance (recorded before provenance existed)
    /// is never polled; a new signed sync or comment records it again.
    pub fn pr_targets(&self, session: &str, now: i64) -> Result<Vec<(String, String, i64)>> {
        type Row = (
            String,
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
        );
        let snapshot = self.conn.unchecked_transaction()?;
        let rows: Vec<Row> = {
            let mut stmt = snapshot.prepare(
                "SELECT owner, repo, number, kid, dlg, cap, epoch FROM session_pr_targets WHERE session_id = ?1
                 ORDER BY added_at, owner, repo, number",
            )?;
            let rows = stmt.query_map(params![session], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?;
            rows.collect::<std::result::Result<_, _>>()?
        };
        let mut current = Vec::new();
        for (owner, repo, number, kid, dlg, cap, epoch) in rows {
            let (Some(kid), Some(cap)) = (kid, cap) else {
                continue;
            };
            // A standing target: bound to the grant activation that recorded
            // it, not to the recording operation's expiry.
            let authority = super::cutover::Authority {
                kid,
                dlg,
                session: session.into(),
                cap,
                epoch,
                membership_epoch: None,
                exp: None,
            };
            if super::cutover::current_denial(&snapshot, &authority, now)?.is_none() {
                current.push((owner, repo, number));
            }
        }
        Ok(current)
    }

    /// Admit one signed agent message into the local inbox under its
    /// signer-scoped id. Re-admitting the same operation is a no-op; any other
    /// row already holding that id or that (kid, jti) is a conflict, never a
    /// silent success.
    pub fn inbox_admit(
        &mut self,
        op: &Verified,
        source: &str,
        source_host: &str,
        text: &str,
        reply_to: Option<&str>,
        now: i64,
    ) -> Result<String> {
        let id = super::envelope::agent_message_id(&op.kid, &op.jti);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Err(reason) = current(&tx, op, now)? {
            anyhow::bail!("{reason}");
        }
        let inserted = tx.execute(
            "INSERT INTO agent_inbox(message_id, session_id, source_session, kid, text, reply_to, signed_exp, payload_sha256, admitted_at, state_at, jti, source_host)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?11) ON CONFLICT DO NOTHING",
            params![id, op.op.session_id(), source, op.kid, text, reply_to, op.exp, op.payload_sha256, now, op.jti, source_host],
        )?;
        if inserted == 0 {
            let same: bool = tx
                .query_row(
                    "SELECT message_id = ?1 AND kid = ?2 AND jti = ?3 AND session_id = ?4 AND payload_sha256 = ?5
                     FROM agent_inbox WHERE message_id = ?1 OR (kid = ?2 AND jti = ?3)",
                    params![id, op.kid, op.jti, op.op.session_id(), op.payload_sha256],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(false);
            ensure!(same, "message id already holds another message");
        }
        if inserted == 1 {
            let paired = matches!(op.op, Operation::AgentMessage { paired: true, .. });
            let count = tx.execute("INSERT INTO agent_message_audit SELECT ?1, ?2, ?3, ?4, session_id, agent, cwd, ?6 FROM sessions WHERE session_id=?5",
                params![id, source_host, source, now, op.op.session_id(), paired])?;
            ensure!(count == 1, "recipient has no local registration");
            if !paired && local_agent_key_id(&tx)?.as_deref() == Some(op.kid.as_str()) {
                let access = local_message_access(&tx, source, op.op.session_id(), now)?
                    .context("local agent messaging requires matching sharing permissions")?;
                if let LocalMessageAccess::Shared(fingerprint) = access {
                    tx.execute(
                        "INSERT INTO local_message_audiences(message_id,fingerprint) VALUES(?1,?2)",
                        params![id, fingerprint],
                    )?;
                }
            }
            if !paired {
                tx.execute(
                    "INSERT INTO agent_inbox_authority(message_id, grant_epoch, membership_epoch) VALUES(?1, ?2, ?3)",
                    params![id, op.grant_epoch, op.membership_epoch],
                )?;
            }
        }
        tx.commit()?;
        Ok(id)
    }

    /// Capture the exact grant or machine pairing before looking up a message.
    /// A later approval for the same key cannot authorize this queued hand-off.
    pub fn inbox_authority(
        &self,
        session: &str,
        message: &str,
        now: i64,
        deadline: i64,
    ) -> Result<Option<super::cutover::Authority>> {
        type Row = (String, bool, Option<i64>, bool, Option<i64>, Option<i64>);
        let row: Option<Row> = self.conn.query_row(
            "SELECT m.kid,COALESCE(a.paired,0),e.epoch,s.message_id IS NOT NULL,ia.grant_epoch,ia.membership_epoch
             FROM agent_inbox m
             LEFT JOIN local_message_audiences s USING(message_id)
             LEFT JOIN agent_inbox_authority ia USING(message_id)
             LEFT JOIN agent_message_audit a USING(message_id)
             LEFT JOIN paired_machines p ON p.host_id=a.source_machine AND p.agent_kid=m.kid AND p.unpaired_at IS NULL
             LEFT JOIN pairing_activations e ON e.host_id=p.host_id WHERE m.session_id=?1 AND m.message_id=?2",
            params![session,message],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
        ).optional()?;
        let Some((kid, paired, activation, shared, admitted_epoch, admitted_membership)) = row
        else {
            return Ok(None);
        };
        let mut authority = super::cutover::Authority::sender(&kid, session, None, Some(deadline));
        if paired {
            authority.cap = super::cutover::PAIRED_MESSAGE.into();
            authority.epoch = activation;
        } else {
            if shared {
                authority.cap = format!("{}{message}", super::cutover::LOCAL_SHARED_MESSAGE);
            }
            if let Some(grant_epoch) = admitted_epoch {
                authority.epoch = Some(grant_epoch);
                authority.membership_epoch = admitted_membership;
                if self.authority_denial(&authority, now)?.is_some() {
                    return Ok(None);
                }
            } else {
                authority.epoch = self.current_epoch(&authority, now)?;
            }
        }
        Ok(authority.epoch.map(|_| authority))
    }

    /// Messages for `session` that may still be delivered, oldest first. Any item
    /// whose sender no longer holds a current grant is marked `revoked` and
    /// withheld; items older than a day are marked `expired`.
    pub fn inbox_deliverable(
        &mut self,
        session: &str,
        now: i64,
        limit: usize,
    ) -> Result<Vec<InboxRow>> {
        const TTL_SECS: i64 = 24 * 3600;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows: Vec<InboxRow> = {
            let mut stmt = tx.prepare(
                "SELECT message_id, session_id, source_session, kid, text, reply_to, admitted_at, state
                 FROM agent_inbox WHERE session_id = ?1 AND state IN ('queued','received')
                 ORDER BY admitted_at, message_id LIMIT ?2",
            )?;
            let iter = stmt.query_map(params![session, limit as i64], |r| {
                Ok(InboxRow {
                    message_id: r.get(0)?,
                    session_id: r.get(1)?,
                    source_session: r.get(2)?,
                    kid: r.get(3)?,
                    text: r.get(4)?,
                    reply_to: r.get(5)?,
                    admitted_at: r.get(6)?,
                    state: r.get(7)?,
                })
            })?;
            iter.collect::<std::result::Result<_, _>>()?
        };
        let mut out = Vec::new();
        let local_agent = local_agent_key_id(&tx)?;
        for row in rows {
            let paired: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_message_audit WHERE message_id=?1 AND paired=1)",
                [&row.message_id],
                |r| r.get(0),
            )?;
            let local = local_agent.as_deref() == Some(&row.kid);
            let sharing_denied = (paired && !paired_tools_allowed(&tx, session, now)?)
                || (local
                    && !local_message_access_unchanged(
                        &tx,
                        &row.message_id,
                        &row.source_session,
                        session,
                        now,
                    )?);
            let saved_authority: Option<(i64, Option<i64>)> = tx
                .query_row(
                    "SELECT grant_epoch, membership_epoch FROM agent_inbox_authority WHERE message_id = ?1",
                    [&row.message_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let authority_denied = match saved_authority {
                Some((grant_epoch, membership_epoch)) => current_grant_activation(
                    &tx,
                    &row.kid,
                    Cap::SessionWrite,
                    Some(session),
                    false,
                    Some(grant_epoch),
                    membership_epoch,
                )?
                .is_err(),
                None => holds_authority(&tx, &row.kid, Cap::SessionWrite, Some(session), false)?
                    .is_some(),
            };
            let verdict = if now - row.admitted_at > TTL_SECS {
                Some("expired")
            } else if sharing_denied || authority_denied {
                Some("revoked")
            } else {
                None
            };
            match verdict {
                Some(state) => {
                    tx.execute(
                        "UPDATE agent_inbox SET state = ?2, state_at = ?3 WHERE message_id = ?1",
                        params![row.message_id, state, now],
                    )?;
                }
                None => out.push(row),
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// One deliverable message by id for `session` (same checks as the list).
    pub fn inbox_message(
        &mut self,
        session: &str,
        message_id: &str,
        now: i64,
    ) -> Result<Option<InboxRow>> {
        Ok(self
            .inbox_deliverable(session, now, 200)?
            .into_iter()
            .find(|row| row.message_id == message_id))
    }

    pub fn inbox_mark(
        &mut self,
        session: &str,
        ids: &[String],
        state: &str,
        now: i64,
    ) -> Result<usize> {
        let mut changed = 0;
        for id in ids {
            changed += self.conn.execute(
                "UPDATE agent_inbox SET state = ?3, state_at = ?4 WHERE message_id = ?1 AND session_id = ?2
                 AND state IN ('queued','received')",
                params![id, session, state, now],
            )?;
        }
        Ok(changed)
    }

    /// `(state, sender session)` of a message `session` received.
    pub fn inbox_received(
        &self,
        session: &str,
        message_id: &str,
    ) -> Result<Option<(String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT state, source_session FROM agent_inbox WHERE message_id = ?1 AND session_id = ?2",
                params![message_id, session],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Who sent a message `session` received: `(source session, signed source
    /// host)`. Rows from before hosts signed their own id have no host.
    pub fn inbox_origin(
        &self,
        session: &str,
        message_id: &str,
    ) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT source_session, source_host FROM agent_inbox WHERE message_id = ?1 AND session_id = ?2",
                params![message_id, session],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Native identity for a local session: an explicit local binding, else the
    /// native id the host recorded from the agent (Claude: the session id).
    pub fn native_for(&self, session: &str) -> Result<Option<String>> {
        if let Some(native) = self
            .conn
            .query_row(
                "SELECT native FROM native_bindings WHERE session_id = ?1",
                params![session],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok(Some(native));
        }
        Ok(self.session(session)?.and_then(|s| s.resume_id))
    }

    /// Bind `native` to `session`, once. Rebinding to the same value is a no-op;
    /// a different value, or a native id already owned by another session, fails.
    pub fn bind_native(&mut self, session: &str, native: &str) -> Result<()> {
        if let Some(existing) = self.native_for(session)? {
            ensure!(
                existing == native,
                "this session already belongs to another native session"
            );
            return Ok(());
        }
        let owner: Option<String> = self
            .conn
            .query_row(
                "SELECT session_id FROM native_bindings WHERE native = ?1
                 UNION SELECT session_id FROM sessions WHERE resume_id = ?1 LIMIT 1",
                params![native],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(
            owner.is_none(),
            "that native session already belongs to another Conversations session"
        );
        self.conn.execute(
            "INSERT INTO native_bindings(session_id, native, bound_at) VALUES(?1, ?2, ?3)",
            params![session, native, now_secs()],
        )?;
        Ok(())
    }

    pub fn local_agent_key_id(&self) -> Result<Option<String>> {
        local_agent_key_id(&self.conn)
    }

    /// This host's agent signing key (generated once, 0600 with the database).
    pub fn agent_key(&mut self) -> Result<(Vec<u8>, Vec<u8>)> {
        agent_key_in(&self.conn)
    }

    /// What replacing this machine's agent key would revoke: empty unless the
    /// key is still approved here.
    pub fn agent_key_rotation_preview(&mut self) -> Result<Vec<String>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match local_agent_key_id(&tx)? {
            Some(old) if credential_active(&tx, &old)? => Self::preview_in(&tx, &old),
            _ => Ok(Vec::new()),
        }
    }

    /// Replace this machine's agent key in one transaction. The old credential
    /// is revoked (and kept) if still active, so anything signed with the old
    /// key stays refused here. The next same-host message approves the new key.
    pub fn rotate_agent_key(&mut self, now: i64, expected: &[String]) -> Result<AgentKeyRotation> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = local_agent_key_id(&tx)?;
        let revoked = match &old {
            Some(old) if credential_active(&tx, old)? => {
                Some(Self::revoke_in(&tx, old, now, Some(expected))?)
            }
            _ => {
                ensure!(
                    expected.is_empty(),
                    "affected approvals changed; review the revocation again"
                );
                None
            }
        };
        let (pkcs8, public) = generate_agent_key()?;
        tx.execute(
            "INSERT INTO agent_key(id, pkcs8, public_key, created_at) VALUES(1, ?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET pkcs8=excluded.pkcs8, public_key=excluded.public_key, created_at=excluded.created_at",
            params![pkcs8, public, now],
        )?;
        let machines = {
            let mut stmt = tx.prepare(
                "SELECT host_id, label FROM paired_machines WHERE unpaired_at IS NULL ORDER BY label, host_id",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            rows
        };
        tx.commit()?;
        Ok(AgentKeyRotation {
            old,
            new: key_id(&public),
            revoked,
            machines,
        })
    }

    pub fn target_add(
        &mut self,
        session: &str,
        host_id: &str,
        host_key: &[u8],
        label: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO agent_targets(session_id, host_id, host_key, label, added_at) VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(session_id) DO UPDATE SET host_id = ?2, host_key = ?3, label = ?4, added_at = ?5",
            params![session, host_id, host_key, label, now_secs()],
        )?;
        Ok(())
    }

    pub fn target_remove(&mut self, session: &str) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM agent_targets WHERE session_id = ?1",
            params![session],
        )? > 0)
    }

    pub fn target(&self, session: &str) -> Result<Option<(String, Vec<u8>, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT host_id, host_key, label FROM agent_targets WHERE session_id = ?1",
                params![session],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }

    pub fn targets(&self) -> Result<Vec<(String, String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT session_id, host_id, label FROM agent_targets ORDER BY added_at")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Exclude local links and all machine pairings, including revoked ones.
    /// Older clients also persisted paired directory results in agent_targets.
    pub fn remote_peer_pins(&mut self, source: &str) -> Result<Vec<(String, String, String)>> {
        let own = self.host_id()?;
        let mut stmt = self.conn.prepare(
            "SELECT session_id, host_id, label FROM agent_targets t
             WHERE session_id <> ?1 AND host_id <> ?2
             AND NOT EXISTS (SELECT 1 FROM paired_machines m WHERE m.host_id = t.host_id)
             ORDER BY added_at, session_id",
        )?;
        let rows = stmt.query_map(params![source, own], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn send_get(&self, source: &str, target: &str, idem: &str) -> Result<Option<SendRow>> {
        self.send_where(
            "source_session = ?1 AND target_session = ?2 AND idem = ?3",
            params![source, target, idem],
        )
    }

    /// The send `source` made under message id `message_id`.
    pub fn send_by_id(&self, source: &str, message_id: &str) -> Result<Option<SendRow>> {
        self.send_where(
            "source_session = ?1 AND message_id = ?2",
            params![source, message_id],
        )
    }

    fn send_where(&self, filter: &str, args: impl rusqlite::Params) -> Result<Option<SendRow>> {
        select_send(&self.conn, filter, args)
    }

    pub fn send_put(&mut self, row: &SendRow) -> Result<()> {
        let inserted = self.conn.execute(
            "INSERT INTO agent_sends(source_session, target_session, idem, request_sha256, attempt, message_id, payload, sig, kid, host_id, exp, state, detail, checked_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
             ON CONFLICT(source_session, target_session, idem) DO NOTHING",
            params![row.source, row.target, row.idem, row.request_sha256, row.attempt, row.message_id,
                    row.payload, row.sig, row.kid, row.host_id, row.exp, row.state, row.detail, row.checked_at],
        )?;
        ensure!(
            inserted == 1,
            "another send reserved this idempotency key; retry with the same key"
        );
        Ok(())
    }

    /// Record a state the recipient host vouched for on attempt `row.message_id`
    /// and return the send as it is now stored. An answer for another attempt
    /// changes nothing, and a slower answer never moves the state back: a
    /// recipient only goes queued -> received -> a final state. While the stored
    /// attempt is admitted, `reply` (the message this send answers) is
    /// acknowledged in the SAME transaction, so neither is kept without the other.
    pub fn send_settle(
        &mut self,
        row: &SendRow,
        state: &str,
        now: i64,
        reply: Option<&str>,
    ) -> Result<Option<SendRow>> {
        const RANK: &str =
            "CASE {} WHEN 'prepared' THEN 0 WHEN 'queued' THEN 1 WHEN 'received' THEN 2 ELSE 3 END";
        let keys = "source_session = ?1 AND target_session = ?2 AND idem = ?3";
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            &format!(
                "UPDATE agent_sends SET state = ?5, checked_at = ?6
                 WHERE {keys} AND message_id = ?4 AND (state = ?5 OR {} < {})",
                RANK.replace("{}", "state"),
                RANK.replace("{}", "?5"),
            ),
            params![row.source, row.target, row.idem, row.message_id, state, now],
        )?;
        let stored = select_send(&tx, keys, params![row.source, row.target, row.idem])?;
        if let (Some(stored), Some(reply)) = (&stored, reply) {
            if stored.message_id == row.message_id
                && ["queued", "received", "acknowledged"].contains(&stored.state.as_str())
            {
                tx.execute(
                    "UPDATE agent_inbox SET state = 'acknowledged', state_at = ?3
                     WHERE message_id = ?1 AND session_id = ?2 AND state IN ('queued','received')",
                    params![reply, row.source, now],
                )?;
            }
        }
        tx.commit()?;
        Ok(stored)
    }

    /// State of the message `kid` sent to `session` as operation `jti`, as this
    /// host recorded it. Only that signer's own operations are visible to it.
    pub fn inbox_state(
        &self,
        kid: &str,
        session: &str,
        jti: &str,
        source: Option<&str>,
    ) -> Result<String> {
        Ok(self
            .conn
            .query_row(
                "SELECT state FROM agent_inbox WHERE kid = ?1 AND jti = ?2 AND session_id = ?3 AND (?4 IS NULL OR source_session = ?4)",
                params![kid, jti, session, source],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_else(|| "absent".to_owned()))
    }

    /// Look up an existing same-machine handoff record without reserving one.
    pub fn handoff_get(&self, source: &str, idem: &str) -> Result<Option<HandoffRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT child, agent, brief_sha256, state, error FROM agent_handoffs WHERE source_session = ?1 AND idem = ?2",
                params![source, idem],
                |r| {
                    Ok(HandoffRow {
                        child: r.get(0)?,
                        agent: r.get(1)?,
                        brief_sha256: r.get(2)?,
                        state: r.get(3)?,
                        error: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    /// Reserve (or find) a same-machine handoff. `Ok(Err(row))` = this source and
    /// key were used before: the recorded child and state.
    pub fn handoff_reserve(
        &mut self,
        source: &str,
        idem: &str,
        child: &str,
        agent: &str,
        brief_sha256: &[u8],
    ) -> Result<std::result::Result<(), HandoffRow>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior = tx.query_row(
            "SELECT child, agent, brief_sha256, state, error FROM agent_handoffs WHERE source_session = ?1 AND idem = ?2",
            params![source, idem],
            |r| Ok(HandoffRow { child: r.get(0)?, agent: r.get(1)?, brief_sha256: r.get(2)?, state: r.get(3)?, error: r.get(4)? }),
        ).optional()?;
        if let Some(prior) = prior {
            return Ok(Err(prior));
        }
        tx.execute(
            "INSERT INTO agent_handoffs(source_session, idem, child, agent, brief_sha256, state, created_at) VALUES(?1, ?2, ?3, ?4, ?5, 'starting', ?6)",
            params![source, idem, child, agent, brief_sha256, now_secs()],
        )?;
        tx.commit()?;
        Ok(Ok(()))
    }

    /// Pair one of the owner's machines: its agent key becomes an owner
    /// credential with [`FULL_CONTROL`] here, host-wide, so every session,
    /// including ones started later, is reachable without another approval.
    /// The caller has authenticated `host_key` (the owner compared it, or a key
    /// with full control here vouched for it) and verified that it signed the
    /// card naming `agent_key`. Pairing again after an unpair reinstates the
    /// credential with new grant activations: work queued under the earlier
    /// pairing never revives. Returns the machine's credential id.
    pub fn pair_machine(
        &mut self,
        host_key: &[u8],
        agent_key: &[u8],
        label: &str,
        now: i64,
    ) -> Result<String> {
        self.pair_machine_approved(host_key, agent_key, label, now, None)
    }

    pub fn pair_machine_approved(
        &mut self,
        host_key: &[u8],
        agent_key: &[u8],
        label: &str,
        now: i64,
        approval: Option<&Verified>,
    ) -> Result<String> {
        ensure!(
            Alg::Ed25519.valid_public_key(host_key) && Alg::Ed25519.valid_public_key(agent_key),
            "machine keys must be Ed25519"
        );
        let host_id = key_id(host_key);
        ensure!(host_id != self.host_id()?, "this is this machine");
        let own_agent = key_id(&self.agent_key()?.1);
        let cred_id = key_id(agent_key);
        ensure!(cred_id != own_agent, "that is this machine's own agent key");
        let label = machine_label(label);
        let full: Vec<&str> = FULL_CONTROL.iter().map(|c| c.as_str()).collect();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A machine re-paired with a new agent key loses the old key's authority.
        let previous: Option<String> = tx
            .query_row(
                "SELECT agent_kid FROM paired_machines WHERE host_id = ?1 AND unpaired_at IS NULL",
                params![host_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(previous) = previous.filter(|p| *p != cred_id) {
            Self::revoke_tree(&tx, &previous, now)?;
        }
        if let Some(op) = approval {
            ensure!(
                op.dlg.is_none() && same_authority(&tx, op, now)?,
                "pairing authority changed"
            );
            for cap in FULL_CONTROL {
                ensure!(
                    current_grant(&tx, &op.kid, cap, None, false, None)?.is_ok(),
                    "pairing authority changed"
                );
            }
        }
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT alg, ceiling FROM credentials WHERE cred_id = ?1",
                params![cred_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let credential_label = format!("Machine: {label}");
        match existing {
            None => {
                let grants: Vec<Grant> = FULL_CONTROL
                    .iter()
                    .map(|cap| Grant {
                        cap: *cap,
                        session: None,
                        ceiling_only: false,
                    })
                    .collect();
                Self::insert_credential(
                    &tx,
                    Kind::Owner,
                    Alg::Ed25519,
                    agent_key,
                    &credential_label,
                    &grants,
                )?;
                if let Some(op) = approval {
                    Self::set_enrollment_parent(&tx, &cred_id, &Self::approval_source(&tx, op)?)?;
                }
            }
            Some((alg, ceiling)) => {
                let paired: Option<String> = tx.query_row(
                    "SELECT host_id FROM paired_machines WHERE agent_kid=?1 AND unpaired_at IS NULL",
                    [&cred_id], |r| r.get(0)).optional()?;
                if let Some(paired) = paired {
                    ensure!(
                        paired == host_id,
                        "agent key already belongs to another paired machine"
                    );
                    // Propagating an existing card never adds a new approval.
                    return Ok(cred_id);
                }
                let active: bool = tx.query_row(
                    "SELECT revoked_at IS NULL FROM credentials WHERE cred_id=?1",
                    [&cred_id],
                    |r| r.get(0),
                )?;
                ensure!(
                    active || approval.is_none(),
                    "approve this revoked machine key locally"
                );
                let node = format!("pairing:{host_id}");
                if active {
                    let parent = approval
                        .map(|op| Self::approval_source(&tx, op))
                        .transpose()?;
                    ensure!(
                        parent.as_deref() != Some(&cred_id),
                        "a key cannot approve its own pairing"
                    );
                    tx.execute("INSERT INTO independent_pairings(host_id,agent_kid,approver,prior_kind,prior_ceiling,prior_label)
                        SELECT ?1,cred_id,?3,kind,ceiling,label FROM credentials WHERE cred_id=?2",
                        params![host_id,cred_id,parent])?;
                }
                ensure!(
                    alg == Alg::Ed25519.as_str(),
                    "that key is enrolled here with another algorithm"
                );
                let mut caps: std::collections::BTreeSet<String> = ceiling
                    .split(',')
                    .filter(|c| !c.is_empty())
                    .map(str::to_owned)
                    .collect();
                caps.extend(full.iter().map(|c| (*c).to_owned()));
                let ceiling = caps.into_iter().collect::<Vec<_>>().join(",");
                tx.execute(
                    "UPDATE credentials SET kind = 'owner', ceiling = ?2, label = ?3, approver = CASE WHEN revoked_at IS NULL THEN approver ELSE NULL END, revoked_at = NULL
                     WHERE cred_id = ?1",
                    params![cred_id, ceiling, credential_label],
                )?;
                for cap in &full {
                    tx.execute(
                        "INSERT INTO grants(cred_id, session_id, cap, granted_at, approver) VALUES(?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(cred_id, session_id, cap) DO UPDATE SET revoked_at = NULL,
                           granted_at = excluded.granted_at, approver = excluded.approver
                         WHERE grants.revoked_at IS NOT NULL",
                        params![cred_id, ANY_SESSION, cap, now, active.then_some(&node)],
                    )?;
                    if active {
                        tx.execute(
                            "INSERT INTO grant_approvals(cred_id,session_id,cap,epoch,approver)
                            SELECT cred_id,session_id,cap,COALESCE(epoch,0),?3 FROM grants
                            WHERE cred_id=?1 AND session_id='*' AND cap=?2 AND approver IS NOT ?3",
                            params![cred_id, cap, node],
                        )?;
                    }
                }
            }
        }
        tx.execute(
            "INSERT INTO paired_machines(host_id, host_key, agent_kid, label, paired_at, unpaired_at)
             VALUES(?1, ?2, ?3, ?4, ?5, NULL)
             ON CONFLICT(host_id) DO UPDATE SET host_key = excluded.host_key,
               agent_kid = excluded.agent_kid, label = excluded.label,
               paired_at = excluded.paired_at, unpaired_at = NULL",
            params![host_id, host_key, cred_id, label, now],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO pairing_activations(host_id) VALUES(?1)",
            [host_id],
        )?;
        tx.commit()?;
        Ok(cred_id)
    }

    /// The machines paired here now, by label.
    pub fn paired_machines(&self) -> Result<Vec<PairedMachine>> {
        let mut stmt = self.conn.prepare(
            "SELECT host_id, host_key, agent_kid, label, paired_at, CASE WHEN EXISTS(SELECT 1 FROM independent_pairings i WHERE i.host_id=p.host_id)
             THEN (SELECT approver FROM independent_pairings i WHERE i.host_id=p.host_id)
             ELSE (SELECT approver FROM credentials WHERE cred_id=p.agent_kid) END FROM paired_machines p
             WHERE unpaired_at IS NULL ORDER BY label, host_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PairedMachine {
                host_id: r.get(0)?,
                host_key: r.get(1)?,
                agent_kid: r.get(2)?,
                label: r.get(3)?,
                paired_at: r.get(4)?,
                approver: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The paired machine `host_id`, if it is paired now.
    pub fn paired_machine(&self, host_id: &str) -> Result<Option<PairedMachine>> {
        Ok(self
            .paired_machines()?
            .into_iter()
            .find(|m| m.host_id == host_id))
    }

    /// Remember the machines that answered for these IDs. A relay hiding a
    /// previously seen host cannot redirect a later send to another host that
    /// also has a copy of the same session.
    pub fn remember_session_routes<'a>(
        &mut self,
        source: &str,
        host: &str,
        targets: impl Iterator<Item = &'a str>,
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut insert = tx.prepare("INSERT OR IGNORE INTO paired_session_routes(source,target,host_id) VALUES(?1,?2,?3)")?;
            for target in targets {
                insert.execute(params![source, target, host])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn conflicting_session_route(
        &self,
        source: &str,
        target: &str,
        host: &str,
    ) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM paired_session_routes WHERE source=?1 AND target=?2 AND host_id<>?3)",
            params![source, target, host], |row| row.get(0))?)
    }

    /// Older clients persisted routes suggested by the server as session pins.
    /// Such a pin must never outlive the machine pairing that produced it.
    pub fn machine_unpaired(&self, host_id: &str) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS(SELECT 1 FROM paired_machines WHERE host_id=?1 AND unpaired_at IS NOT NULL)", [host_id], |row| row.get(0))?)
    }

    /// Unpair `host_id`: revoke its credential (as `credential revoke` does)
    /// and mark the row. `None` when it was not paired.
    pub fn unpair_preview(&mut self, host_id: &str) -> Result<Vec<String>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let root = Self::unpair_root(&tx, host_id)?.context("machine is no longer paired")?;
        Self::preview_in(&tx, &root)
    }

    fn unpair_root(tx: &Connection, host_id: &str) -> Result<Option<String>> {
        Ok(tx.query_row("SELECT CASE WHEN EXISTS(SELECT 1 FROM independent_pairings i WHERE i.host_id=p.host_id)
             AND p.agent_kid NOT IN legacy_credentials THEN 'pairing:' || host_id ELSE agent_kid END FROM paired_machines p WHERE host_id=?1 AND unpaired_at IS NULL",
            [host_id], |r| r.get(0)).optional()?)
    }

    pub fn unpair_machine(&mut self, host_id: &str, now: i64) -> Result<Option<Revocation>> {
        self.unpair_machine_confirmed(host_id, now, None)
    }

    pub fn unpair_machine_confirmed(
        &mut self,
        host_id: &str,
        now: i64,
        expected: Option<&[String]>,
    ) -> Result<Option<Revocation>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(kid) = Self::unpair_root(&tx, host_id)? else {
            return Ok(None);
        };
        if let Some(expected) = expected {
            ensure!(
                Self::preview_in(&tx, &kid)? == expected,
                "affected approvals changed; review the unpairing again"
            );
        }
        let revoked = Self::revoke_tree(&tx, &kid, now)?;
        tx.commit()?;
        Ok(Some(revoked))
    }

    /// Record that the owner permanently refused pairing with `host_key`, as a
    /// reply to a startup prompt that showed that key. The row is keyed by the
    /// identity key, so a new key under the same name is a fresh candidate.
    pub fn refuse_machine(&mut self, host_key: &[u8], label: &str, now: i64) -> Result<()> {
        ensure!(
            Alg::Ed25519.valid_public_key(host_key),
            "machine keys must be Ed25519"
        );
        let host_id = key_id(host_key);
        ensure!(host_id != self.host_id()?, "this is this machine");
        let label = machine_label(label);
        self.conn.execute(
            "INSERT INTO refused_machines(host_id, host_key, label, refused_at)
             VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(host_id) DO UPDATE SET host_key = excluded.host_key,
               label = excluded.label, refused_at = excluded.refused_at",
            params![host_id, host_key, label, now],
        )?;
        Ok(())
    }

    /// The machines permanently refused here, by label.
    pub fn refused_machines(&self) -> Result<Vec<RefusedMachine>> {
        let mut stmt = self.conn.prepare(
            "SELECT host_id, host_key, label, refused_at FROM refused_machines
             ORDER BY label, host_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(RefusedMachine {
                host_id: r.get(0)?,
                host_key: r.get(1)?,
                label: r.get(2)?,
                refused_at: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Forget a permanent refusal for `host_id`. Returns `true` if a row was
    /// removed. `machine pair` calls this so it can clear a refusal.
    pub fn clear_machine_refusal(&mut self, host_id: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "DELETE FROM refused_machines WHERE host_id = ?1",
            params![host_id],
        )?;
        Ok(changed > 0)
    }

    /// Record that the owner permanently refused approval of `kid`, as a reply
    /// to a startup prompt that showed that exact key. The row is keyed by the
    /// credential id (SHA-256 of the public key), so a new key under the same
    /// label is a fresh candidate and is offered again.
    pub fn refuse_browser_key(&mut self, kid: &str, label: &str, now: i64) -> Result<()> {
        ensure!(
            super::envelope::valid_key_id(kid),
            "that is not a credential id"
        );
        let label = machine_label(label);
        self.conn.execute(
            "INSERT INTO refused_browser_keys(kid, label, refused_at)
             VALUES(?1, ?2, ?3)
             ON CONFLICT(kid) DO UPDATE SET label = excluded.label,
               refused_at = excluded.refused_at",
            params![kid, label, now],
        )?;
        Ok(())
    }

    /// Recheck a startup candidate just before showing its fingerprint.
    pub fn browser_key_waiting(&self, kid: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM credentials WHERE cred_id=?1
              UNION ALL SELECT 1 FROM refused_browser_keys WHERE kid=?1)",
            [kid],
            |row| row.get(0),
        )?)
    }

    /// The browser keys permanently refused here, ordered by label.
    pub fn refused_browser_keys(&self) -> Result<Vec<RefusedBrowserKey>> {
        let mut stmt = self.conn.prepare(
            "SELECT kid, label, refused_at FROM refused_browser_keys
             ORDER BY label, kid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(RefusedBrowserKey {
                kid: r.get(0)?,
                label: r.get(1)?,
                refused_at: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn paired_tools_allowed(&self, session: &str, now: i64) -> Result<bool> {
        if self.conn.is_autocommit() {
            let snapshot = self.conn.unchecked_transaction()?;
            return paired_tools_allowed(&snapshot, session, now);
        }
        paired_tools_allowed(&self.conn, session, now)
    }

    pub fn local_message_allowed(&self, source: &str, target: &str, now: i64) -> Result<bool> {
        let snapshot = self.conn.unchecked_transaction()?;
        local_message_allowed(&snapshot, source, target, now)
    }

    /// Serialize the last source and pairing check with the encrypted channel write.
    pub fn with_paired_source<R>(
        &self,
        session: &str,
        host: &str,
        key: &[u8],
        deliver: impl FnOnce() -> Result<R>,
    ) -> Result<R> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        self.require_paired_tools(session)
            .map_err(PairedSourceRefused)?;
        if self.paired_machine(host)?.is_none_or(|m| m.host_key != key) {
            return Err(PairedSourceRefused(anyhow::anyhow!(
                "machine pairing changed during the exchange"
            ))
            .into());
        }
        let result = deliver()?;
        tx.commit()?;
        Ok(result)
    }

    /// Serialize the last source and project-peer check with the encrypted
    /// channel write for a pinned colleague project host.
    pub fn with_project_peer_source<R>(
        &self,
        session: &str,
        project_id: &str,
        host: &str,
        key: &[u8],
        deliver: impl FnOnce() -> Result<R>,
    ) -> Result<R> {
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        self.require_paired_tools(session)
            .map_err(PairedSourceRefused)?;
        let stored: Option<Vec<u8>> = tx
            .query_row(
                "SELECT host_key FROM project_peers WHERE project_id = ?1 AND host_id = ?2",
                params![project_id, host],
                |r| r.get(0),
            )
            .optional()?;
        if stored.as_deref() != Some(key) {
            return Err(PairedSourceRefused(anyhow::anyhow!(
                "project peer pin changed during the exchange"
            ))
            .into());
        }
        let result = deliver()?;
        tx.commit()?;
        Ok(result)
    }

    /// Pin a colleague's host (`host_id`, 32-byte Ed25519 `host_key`) for
    /// read-only MCP search inside `project_id`.
    pub fn project_peer_add(
        &self,
        project_id: &str,
        host_id: &str,
        host_key: &[u8],
        label: &str,
        now: i64,
    ) -> Result<()> {
        ensure!(
            super::envelope::valid_session_id(project_id),
            "project_id must be a lowercase UUID"
        );
        ensure!(
            host_key.len() == 32 && key_id(host_key) == host_id,
            "project peer key does not match host_id"
        );
        let clean_label = label.trim();
        ensure!(
            !clean_label.is_empty()
                && clean_label.len() <= 64
                && !clean_label.chars().any(char::is_control),
            "label must be 1–64 printable characters"
        );
        self.conn.execute(
            "INSERT INTO project_peers(project_id, host_id, host_key, label, added_at)
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(project_id, host_id)
             DO UPDATE SET host_key = excluded.host_key, label = excluded.label, added_at = excluded.added_at",
            params![project_id, host_id, host_key, clean_label, now],
        )?;
        Ok(())
    }

    pub fn project_peer_remove(&self, project_id: &str, host_id: &str) -> Result<bool> {
        let deleted = self.conn.execute(
            "DELETE FROM project_peers WHERE project_id = ?1 AND host_id = ?2",
            params![project_id, host_id],
        )?;
        Ok(deleted > 0)
    }

    pub fn project_peers(&self, project_id: &str) -> Result<Vec<ProjectPeer>> {
        let mut stmt = self.conn.prepare(
            "SELECT project_id, host_id, host_key, label, added_at
             FROM project_peers WHERE project_id = ?1 ORDER BY added_at, host_id",
        )?;
        let rows = stmt
            .query_map([project_id], |r| {
                Ok(ProjectPeer {
                    project_id: r.get(0)?,
                    host_id: r.get(1)?,
                    host_key: r.get(2)?,
                    label: r.get(3)?,
                    added_at: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn require_paired_tools(&self, session: &str) -> Result<()> {
        ensure!(self.paired_tools_allowed(session, now_secs())?, "Other people can type into this session, so it cannot act on the owner's other machines. Tell the human.");
        Ok(())
    }

    /// Whether `kid` holds every [`FULL_CONTROL`] capability here, host-wide,
    /// directly (never through a delegation): only such a key may pair another
    /// machine, which receives exactly that.
    pub fn holds_full_control(&self, kid: &str) -> Result<bool> {
        for cap in FULL_CONTROL {
            if current_grant(&self.conn, kid, cap, None, false, None)?.is_err() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Let a same-machine handoff child and its source message each other: pin
    /// both sessions to this host and grant this host's own agent key
    /// `session.write` on each. That key never leaves this machine, so this
    /// grants nothing a local process could not already do. A revoked agent
    /// credential or grant stays revoked.
    pub fn link_handoff(&mut self, source: &str, child: &str) -> Result<()> {
        self.link_local_recipients(
            &[(source, "Handoff source"), (child, "Handoff child")],
            None,
        )
    }

    pub fn link_local_recipient(&mut self, source: &str, target: &str) -> Result<()> {
        self.link_local_recipients(&[(target, "This machine")], Some(source))
    }

    fn link_local_recipients(
        &mut self,
        recipients: &[(&str, &str)],
        source: Option<&str>,
    ) -> Result<()> {
        let host_key = self.host_public_key()?;
        let host_id = key_id(&host_key);
        let now = now_secs();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Read inside the transaction: a concurrent rotation is seen whole.
        let (_, agent_public) = agent_key_in(&tx)?;
        let agent_id = key_id(&agent_public);
        if let Some(source) = source {
            for (target, _) in recipients {
                ensure!(
                    local_message_allowed(&tx, source, target, now)?,
                    "local agent messaging requires matching sharing permissions"
                );
                let pin: Option<String> = tx
                    .query_row(
                        "SELECT host_id FROM agent_targets WHERE session_id=?1",
                        [target],
                        |row| row.get(0),
                    )
                    .optional()?;
                ensure!(
                    pin.is_none_or(|pin| pin == host_id),
                    "local recipient conflicts with a pinned host"
                );
            }
        }
        for (session, label) in recipients {
            tx.execute(
                "INSERT OR IGNORE INTO agent_targets(session_id, host_id, host_key, label, added_at) VALUES(?1, ?2, ?3, ?4, ?5)",
                params![session, host_id, host_key, label, now],
            )?;
        }
        let credential: Option<(String, String, Option<i64>)> = tx
            .query_row(
                "SELECT kind, ceiling, revoked_at FROM credentials WHERE cred_id = ?1",
                params![agent_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        // A handoff still starts; its first message gets this refusal.
        if source.is_some() {
            match &credential {
                Some((_, _, Some(revoked))) => bail!(
                    "This machine's agent key ({agent_id}) was revoked on {}, so sessions on this machine cannot message each other. {ROTATE_AGENT_KEY}",
                    chrono::DateTime::from_timestamp(*revoked, 0)
                        .map_or_else(|| "an unknown date".into(), |t| t.format("%-d %b %Y").to_string())
                ),
                Some((kind, _, None)) if Kind::parse(kind) != Some(Kind::Agent) => bail!(
                    "This machine's agent key ({agent_id}) is approved here as a {kind} credential instead of this machine's agents, so sessions on this machine cannot message each other. {ROTATE_AGENT_KEY}"
                ),
                _ => {}
            }
        }
        let grants: Vec<_> = recipients
            .iter()
            .map(|(session, _)| Grant {
                cap: Cap::SessionWrite,
                session: Some((*session).to_owned()),
                ceiling_only: false,
            })
            .collect();
        match credential {
            None => {
                Self::insert_credential(
                    &tx,
                    Kind::Agent,
                    Alg::Ed25519,
                    &agent_public,
                    "This machine's agents",
                    &grants,
                )?;
            }
            Some((kind, ceiling, None)) if Kind::parse(&kind) == Some(Kind::Agent) => {
                if !ceiling
                    .split(',')
                    .any(|cap| cap == Cap::SessionWrite.as_str())
                {
                    let mut caps: Vec<&str> =
                        ceiling.split(',').filter(|c| !c.is_empty()).collect();
                    caps.push(Cap::SessionWrite.as_str());
                    caps.sort_unstable();
                    tx.execute(
                        "UPDATE credentials SET ceiling = ?2 WHERE cred_id = ?1",
                        params![agent_id, caps.join(",")],
                    )?;
                }
                for (session, _) in recipients {
                    tx.execute(
                        "INSERT OR IGNORE INTO grants(cred_id, session_id, cap, granted_at) VALUES(?1, ?2, ?3, ?4)",
                        params![agent_id, session, Cap::SessionWrite.as_str(), now],
                    )?;
                }
            }
            Some(_) => {}
        }
        tx.commit()?;
        Ok(())
    }

    pub fn handoff_child_state(&self, source: &str, child: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT state FROM agent_handoffs WHERE source_session = ?1 AND child = ?2",
                params![source, child],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn handoff_finish(
        &mut self,
        source: &str,
        idem: &str,
        state: &str,
        error: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE agent_handoffs SET state = ?3, error = ?4 WHERE source_session = ?1 AND idem = ?2",
            params![source, idem, state, error],
        )?;
        Ok(())
    }

    /// Reserve (source_host, source_session, idem) → `child` on the target.
    ///
    /// Return values:
    /// - `Ok(Ok(()))` — a FRESH reservation (`state='pending'`) was written.
    ///   The caller must launch and then call [`Store::paired_start_confirm`]
    ///   on success or [`Store::paired_start_fail`] on a definite failure.
    /// - `Ok(Err(row))` — this key was already reserved. The caller returns the
    ///   stored outcome rather than launching: `row.state` is `pending`
    ///   (the previous attempt's outcome is unknown; the authenticated outcome
    ///   lookup carries the retry), `started` (replay success), or `failed`
    ///   (hard-fail with the stored detail).
    ///
    /// The reservation also claims the child session UUID atomically against
    /// (a) any other paired reservation and (b) any local session on this host.
    /// A collision is a hard error and leaves nothing behind, so a start
    /// rejected because the signed child id already names a local session
    /// cannot later authorize an end nor attribute that session to a paired
    /// machine.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn paired_start_reserve(
        &mut self,
        source_host: &str,
        source_session: &str,
        idem: &str,
        child: &str,
        agent: &str,
        cwd: &str,
        now: i64,
    ) -> Result<std::result::Result<(), PairedStartRow>> {
        self.reserve_paired_start(
            source_host,
            source_session,
            idem,
            child,
            agent,
            cwd,
            now,
            None,
        )
    }

    pub fn claim_paired_start(
        &mut self,
        source_host: &str,
        source_session: &str,
        idem: &str,
        session: &super::sessions::LocalSession,
        model: Option<&conversations_core::messaging::HandoffModel>,
        now: i64,
    ) -> Result<std::result::Result<(), PairedStartRow>> {
        self.reserve_paired_start(
            source_host,
            source_session,
            idem,
            &session.session_id,
            session.agent.as_str(),
            &session.cwd,
            now,
            Some((session, model)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn reserve_paired_start(
        &mut self,
        source_host: &str,
        source_session: &str,
        idem: &str,
        child: &str,
        agent: &str,
        cwd: &str,
        now: i64,
        claim: Option<(
            &super::sessions::LocalSession,
            Option<&conversations_core::messaging::HandoffModel>,
        )>,
    ) -> Result<std::result::Result<(), PairedStartRow>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prior: Option<PairedStartRow> = tx
            .query_row(
                "SELECT child_session_id, agent, cwd, admitted_at, state, failed_detail
                 FROM paired_session_starts
                 WHERE source_host = ?1 AND source_session = ?2 AND idem = ?3",
                params![source_host, source_session, idem],
                |r| {
                    Ok(PairedStartRow {
                        child: r.get(0)?,
                        agent: r.get(1)?,
                        cwd: r.get(2)?,
                        admitted_at: r.get(3)?,
                        state: r.get(4)?,
                        detail: r.get(5)?,
                    })
                },
            )
            .optional()?;
        if let Some(prior) = prior {
            ensure!(
                prior.child == child && prior.agent == agent && prior.cwd == cwd,
                "idempotency key already used for a different paired start"
            );
            tx.commit()?;
            return Ok(Err(prior));
        }
        let child_taken_remote: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM paired_session_starts WHERE child_session_id = ?1)",
            params![child],
            |r| r.get(0),
        )?;
        ensure!(
            !child_taken_remote,
            "child session id already assigned to another paired start"
        );
        let child_taken_local: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE session_id = ?1)",
            params![child],
            |r| r.get(0),
        )?;
        ensure!(
            !child_taken_local,
            "child session id collides with an existing local session"
        );
        tx.execute(
            "INSERT INTO paired_session_starts(source_host, source_session, idem, child_session_id, agent, cwd, admitted_at, state)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending')",
            params![source_host, source_session, idem, child, agent, cwd, now],
        )?;
        if let Some((session, model)) = claim {
            ensure!(
                super::sessions::insert_session(&tx, session, "signed_start")?,
                "a local record for this session already exists"
            );
            if let Some(model) = model {
                tx.execute(
                    "UPDATE sessions SET handoff_model=?2 WHERE session_id=?1",
                    params![session.session_id, serde_json::to_string(model)?],
                )?;
            }
        }
        tx.commit()?;
        Ok(Ok(()))
    }

    pub fn paired_start_token(&self, op: &Verified) -> Result<String> {
        Ok(self.conn.query_row(
            "SELECT launch_token FROM paired_start_admissions WHERE kid=?1 AND jti=?2",
            params![op.kid, op.jti],
            |row| row.get(0),
        )?)
    }

    /// Authenticate the registering wrapper against the original launch.
    /// For a model handoff, keep both records pending until its plugin confirms.
    /// Returns `None` for an unrelated or already settled registration,
    /// `Some(false)` while waiting for the plugin, or `Some(true)` after settlement.
    pub(in crate::commands::local_host) fn reconcile_paired_start(
        &mut self,
        launch: &crate::commands::local_host::protocol::Launch,
        token: &str,
        plugin: Option<&std::result::Result<(), super::super::opencode_bridge::PluginFailure>>,
        restore_server: Option<&str>,
    ) -> Result<Option<bool>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let evidence: Option<(String, String, bool)> = tx.query_row(
            "SELECT j.kid, j.jti, s.agent='opencode' AND s.handoff_model IS NOT NULL
             FROM paired_start_admissions a JOIN op_journal j USING(kid,jti)
             JOIN paired_session_starts p ON p.source_host=a.source_host
                 AND p.source_session=a.source_session AND p.idem=a.idem AND p.child_session_id=j.session_id
             JOIN sessions s ON s.session_id=p.child_session_id
             WHERE a.launch_token=?1 AND a.kind='agent.paired.start' AND j.cap='session.start'
               AND s.session_id=?2 AND s.agent=?3 AND s.cwd=?4
               AND s.origin='signed_start' AND p.state='pending'
               AND j.state IN ('dispatching','uncertain')",
            params![token, launch.id, launch.agent.as_str(), launch.cwd.to_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?;
        let Some((kid, jti, requires_plugin)) = evidence else {
            return Ok(None);
        };
        if let Some(server) = restore_server {
            tx.execute(
                "INSERT OR IGNORE INTO local_restore(session_id, server) VALUES (?1,?2)",
                params![launch.id, server.trim_end_matches('/')],
            )?;
        }
        let failure = match (requires_plugin, plugin) {
            (false, _) | (true, Some(Ok(()))) => None,
            (true, Some(Err(failure))) if !failure.session_exists => Some(failure.message.as_str()),
            (true, _) => {
                tx.commit()?;
                return Ok(Some(false));
            }
        };
        if let Some(detail) = failure {
            tx.execute(
                "DELETE FROM local_restore WHERE session_id=?1",
                [&launch.id],
            )?;
            tx.execute(
                "UPDATE paired_session_starts SET state='failed', failed_detail=?2
                WHERE child_session_id=?1",
                params![launch.id, detail],
            )?;
            tx.execute(
                "UPDATE op_journal SET state='failed', result=?3 WHERE kid=?1 AND jti=?2",
                params![kid, jti, detail],
            )?;
        } else {
            tx.execute(
                "UPDATE paired_session_starts SET state='started', confirmed_at=?2
                WHERE child_session_id=?1",
                params![launch.id, now_secs()],
            )?;
            tx.execute("UPDATE op_journal SET state='done',
                result=CASE state WHEN 'uncertain' THEN 'registered_after_deadline' ELSE 'started' END
                WHERE kid=?1 AND jti=?2", params![kid, jti])?;
        }
        tx.commit()?;
        Ok(Some(true))
    }

    /// Mark a `pending` reservation as `started` once the local launch has
    /// been recorded. End authority and the origin APIs accept only `started`.
    #[cfg(test)]
    pub fn paired_start_confirm(&mut self, child: &str, now: i64) -> Result<()> {
        let updated = self.conn.execute(
            "UPDATE paired_session_starts
             SET state='started', confirmed_at=?2
             WHERE child_session_id=?1 AND state='pending'",
            params![child, now],
        )?;
        ensure!(
            updated == 1,
            "no pending reservation for child {child} to confirm"
        );
        Ok(())
    }

    /// Mark a reservation as `failed` after a definite launch failure. The
    /// stored detail is what later retries see, so they report the real
    /// outcome instead of success-because-a-reservation-matches.
    pub fn paired_start_fail(&mut self, child: &str, detail: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE paired_session_starts
             SET state='failed', failed_detail=?2
             WHERE child_session_id=?1 AND state='pending'",
            params![child, detail],
        )?;
        Ok(())
    }

    /// The CONFIRMED reservation row for `child`, when one exists. Used to
    /// resolve a child's remote origin for the UI and to render the
    /// `paired_source` field in session listings. A bare `pending` reservation
    /// is not attributed: a session launched locally must never be shown as
    /// paired-originated just because a failed paired start reserved its UUID.
    pub fn paired_start_state(&self, child: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT state FROM paired_session_starts WHERE child_session_id=?1",
                [child],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn paired_start_by_child(&self, child: &str) -> Result<Option<PairedStartRecord>> {
        Ok(self
            .conn
            .query_row(
                "SELECT source_host, source_session, idem, child_session_id, agent, cwd, admitted_at
                 FROM paired_session_starts WHERE child_session_id = ?1 AND state='started'",
                params![child],
                |r| {
                    Ok(PairedStartRecord {
                        source_host: r.get(0)?,
                        source_session: r.get(1)?,
                        idem: r.get(2)?,
                        child: r.get(3)?,
                        agent: r.get(4)?,
                        cwd: r.get(5)?,
                        admitted_at: r.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    /// Fetch this host's row for a paired start it requested by the signed
    /// child session UUID; used to route `sessions_end` for a child that was
    /// started on a paired machine.
    pub fn paired_start_send_by_child(&self, child: &str) -> Result<Option<PairedStartSendRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT source_session,host_id,idem,request_sha256,child_session_id,payload,sig,kid,exp,state,detail
                 FROM paired_start_sends WHERE child_session_id=?1",
                params![child],
                |r| {
                    Ok(PairedStartSendRow {
                        source_session: r.get(0)?,
                        host_id: r.get(1)?,
                        idem: r.get(2)?,
                        request_sha256: r.get(3)?,
                        child: r.get(4)?,
                        payload: r.get(5)?,
                        sig: r.get(6)?,
                        kid: r.get(7)?,
                        exp: r.get(8)?,
                        state: r.get(9)?,
                        detail: r.get(10)?,
                    })
                },
            )
            .optional()?)
    }

    /// Fetch the winning row regardless of which target the caller requested.
    pub fn paired_start_send_get(
        &self,
        source: &str,
        idem: &str,
    ) -> Result<Option<PairedStartSendRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT source_session,host_id,idem,request_sha256,child_session_id,payload,sig,kid,exp,state,detail
                 FROM paired_start_sends WHERE source_session=?1 AND idem=?2",
                params![source, idem],
                |r| {
                    Ok(PairedStartSendRow {
                        source_session: r.get(0)?,
                        host_id: r.get(1)?,
                        idem: r.get(2)?,
                        request_sha256: r.get(3)?,
                        child: r.get(4)?,
                        payload: r.get(5)?,
                        sig: r.get(6)?,
                        kid: r.get(7)?,
                        exp: r.get(8)?,
                        state: r.get(9)?,
                        detail: r.get(10)?,
                    })
                },
            )
            .optional()?)
    }

    /// Keep the first envelope when concurrent callers reserve the same key.
    pub fn paired_start_send_put(&mut self, row: &PairedStartSendRow) -> Result<bool> {
        Ok(self.conn.execute(
            "INSERT INTO paired_start_sends(source_session,host_id,idem,request_sha256,child_session_id,payload,sig,kid,exp,state,detail)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(source_session, idem) DO NOTHING",
            params![
                row.source_session,
                row.host_id,
                row.idem,
                row.request_sha256,
                row.child,
                row.payload,
                row.sig,
                row.kid,
                row.exp,
                row.state,
                row.detail,
            ],
        )? == 1)
    }

    /// Advance a stored row to a terminal state (the target vouched for it).
    pub fn paired_start_send_settle(
        &mut self,
        source: &str,
        idem: &str,
        state: &str,
        detail: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE paired_start_sends SET state=?3, detail=?4
             WHERE source_session=?1 AND idem=?2 AND state IN ('prepared', 'uncertain')",
            params![source, idem, state, detail],
        )?;
        Ok(())
    }

    /// Fixed host identity so signatures captured from a real browser can be
    /// replayed against a host whose audience id is known in advance.
    #[cfg(test)]
    pub(crate) fn install_test_identity(&mut self, seed: &[u8; 32]) -> Result<String> {
        let pair =
            Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| anyhow::anyhow!("seed"))?;
        let public = pair.public_key().as_ref().to_vec();
        // PKCS#8 v1 wrapper of the seed (RFC 8410), as ring accepts for signing.
        let mut pkcs8 = hex_prefix().to_vec();
        pkcs8.extend_from_slice(seed);
        self.conn.execute(
            "INSERT OR REPLACE INTO host_identity(id, pkcs8, public_key, created_at) VALUES(1, ?2, ?1, 1)",
            params![public, pkcs8],
        )?;
        Ok(key_id(&public))
    }

    #[cfg(test)]
    pub(crate) fn install_legacy_test_schema(&self, version: i64) {
        assert!(matches!(version, 18..=20));
        self
            .conn
            .execute_batch(
                "ALTER TABLE session_interactions DROP COLUMN drain_pending; DROP TABLE independent_pairings; DROP TABLE grant_approvals; DROP TABLE pairing_activations; DROP TABLE channel_generations; DROP TABLE legacy_credentials; DROP TABLE legacy_grant_epochs;
                 ALTER TABLE credentials DROP COLUMN approver;
            ALTER TABLE grants DROP COLUMN approver;",
            )
            .unwrap();
        if version < 20 {
            self.conn
                .execute_batch("DROP TABLE paired_session_routes; DROP TABLE agent_message_audit")
                .unwrap();
        }
        if version == 18 {
            self.conn
                .execute_batch("DROP TABLE refused_browser_keys")
                .unwrap();
        }
        self.conn
            .pragma_update(None, "user_version", version)
            .unwrap();
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }

    pub(crate) fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

fn select_send(
    conn: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> Result<Option<SendRow>> {
    Ok(conn.query_row(
        &format!(
            "SELECT source_session, target_session, idem, request_sha256, attempt, message_id, payload, sig, kid, host_id, exp, state, detail, checked_at
             FROM agent_sends WHERE {filter}"
        ),
        args,
        |r| Ok(SendRow {
            source: r.get(0)?, target: r.get(1)?, idem: r.get(2)?,
            request_sha256: r.get(3)?, attempt: r.get(4)?, message_id: r.get(5)?, payload: r.get(6)?,
            sig: r.get(7)?, kid: r.get(8)?, host_id: r.get(9)?, exp: r.get(10)?, state: r.get(11)?,
            detail: r.get(12)?, checked_at: r.get(13)?,
        }),
    ).optional()?)
}

/// A settable clock for tests that run in their own process (`isolated`); it
/// lets fixtures signed for a fixed time and expiry rules be exercised exactly.
#[cfg(test)]
pub(crate) mod test_clock {
    use std::sync::atomic::{AtomicI64, Ordering};
    static NOW: AtomicI64 = AtomicI64::new(0);
    pub fn set(now: i64) {
        NOW.store(now, Ordering::SeqCst);
    }
    pub fn get() -> Option<i64> {
        match NOW.load(Ordering::SeqCst) {
            0 => None,
            now => Some(now),
        }
    }
}

#[cfg(test)]
#[test]
fn legacy_host_keeps_unknown_approvals_as_local_roots() {
    use std::os::unix::fs::PermissionsExt;
    for version in [18, 19, 20] {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = Store::open(temp.path()).unwrap();
        let first = store
            .pair_machine(&[1; 32], &[2; 32], "Laptop", 10)
            .unwrap();
        let second = store
            .pair_machine(&[3; 32], &[4; 32], "Laptop", 10)
            .unwrap();
        for kid in [&first, &second] {
            store
                .conn
                .execute(
                    "INSERT INTO grants(cred_id,session_id,cap,granted_at)
                 VALUES(?1,'session-A','session.write',11)",
                    [kid],
                )
                .unwrap();
        }
        let later_paired = store
            .enroll(
                Kind::Agent,
                Alg::Ed25519,
                &[6; 32],
                "Earlier key",
                &[Grant::parse("session.write:aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").unwrap()],
            )
            .unwrap();
        store.install_legacy_test_schema(version);
        drop(store);
        let mut upgraded = Store::open(temp.path()).unwrap();
        assert!(upgraded.refused_browser_keys().unwrap().is_empty());
        assert!(upgraded
            .paired_machines()
            .unwrap()
            .iter()
            .all(|m| m.approver.is_none()));
        assert!(upgraded.holds_full_control(&first).unwrap());
        upgraded
            .pair_machine(&[7; 32], &[6; 32], "New machine card", 19)
            .unwrap();
        let later_host = key_id(&[7; 32]);
        let preview = upgraded.unpair_preview(&later_host).unwrap();
        assert!(preview.iter().any(|row| row.contains(&later_paired)
            && row.contains("legacy approval history unavailable")));
        upgraded
            .unpair_machine_confirmed(&later_host, 20, Some(&preview))
            .unwrap()
            .unwrap();
        assert!(upgraded
            .signing_key(&later_paired, None, 21)
            .unwrap()
            .is_none());
        for kid in [&first, &second] {
            let preview = upgraded.revocation_preview(kid).unwrap();
            assert!(
                preview
                    .iter()
                    .any(|line| line.contains("session-A session.write")
                        && line.contains("legacy approval history unavailable")),
                "schema {version}"
            );
        }
        upgraded.revoke_credential(&first, 20).unwrap();
        assert!(upgraded.holds_full_control(&second).unwrap());
        assert_eq!(upgraded.paired_machines().unwrap().len(), 1);
        upgraded
            .unpair_machine(&key_id(&[3; 32]), 21)
            .unwrap()
            .unwrap();
        for kid in [&first, &second] {
            let active: i64 = upgraded
                .conn
                .query_row(
                    "SELECT (SELECT count(*) FROM grants WHERE cred_id=?1 AND revoked_at IS NULL)
                 + (SELECT count(*) FROM credentials WHERE cred_id=?1 AND revoked_at IS NULL)",
                    [kid],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(active, 0, "schema {version} retained authority");
        }
    }
}

#[test]
fn paired_tools_resume_after_guest_write_revocation_commits() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut store = Store::open(temp.path()).unwrap();
    let approver = store
        .pair_machine(&[1; 32], &[2; 32], "Approver", 10)
        .unwrap();
    store
        .pair_machine(&[3; 32], &[4; 32], "Other machine", 10)
        .unwrap();
    let guest = store
        .enroll(
            Kind::Agent,
            Alg::Ed25519,
            &[5; 32],
            "Guest",
            &[Grant {
                cap: Cap::SessionWrite,
                session: None,
                ceiling_only: true,
            }],
        )
        .unwrap();
    const SESSION: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let tx = store.conn.transaction().unwrap();
    tx.execute(
        "INSERT INTO sessions(session_id,agent,cwd,launcher,origin,created_at,updated_at)
                VALUES(?1,'codex','/tmp','codex','adopted',9,9)",
        [SESSION],
    )
    .unwrap();
    assert_eq!(
        change_session_grants(
            &tx,
            SESSION,
            &guest,
            &[Cap::SessionWrite],
            false,
            11,
            Some(&approver)
        )
        .unwrap(),
        None
    );
    tx.commit().unwrap();
    let reader = Store::open(temp.path()).unwrap();
    let check = |conn: &Connection, writable: bool| {
        assert_eq!(
            current_grant(conn, &guest, Cap::SessionWrite, Some(SESSION), false, None)
                .unwrap()
                .is_ok(),
            writable
        );
        assert_eq!(paired_tools_allowed(conn, SESSION, 12).unwrap(), !writable);
    };
    let generation = reader.channel_generation(&guest, None).unwrap();
    check(&reader.conn, true);
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let removed = Store::revoke_tree(&tx, &approver, 12).unwrap();
    assert!(removed.grants > 0);
    check(&tx, false);
    check(&reader.conn, true);
    tx.commit().unwrap();
    check(&reader.conn, false);
    assert_ne!(reader.channel_generation(&guest, None).unwrap(), generation);
    reader
        .with_paired_source(SESSION, &key_id(&[3; 32]), &[3; 32], || Ok(()))
        .unwrap();
    assert!(reader.paired_machine(&key_id(&[3; 32])).unwrap().is_some());
}

#[test]
fn independent_session_approvers_in_both_removal_orders() {
    use std::os::unix::fs::PermissionsExt;
    const SESSION: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    for order in [[0, 1], [1, 0]] {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = Store::open(temp.path()).unwrap();
        let parents = [
            store.pair_machine(&[1; 32], &[2; 32], "First", 1).unwrap(),
            store.pair_machine(&[3; 32], &[4; 32], "Second", 2).unwrap(),
        ];
        let guest = store
            .enroll(
                Kind::Agent,
                Alg::Ed25519,
                &[5; 32],
                "Guest",
                &[Grant::parse("ceiling:session.write").unwrap()],
            )
            .unwrap();
        for parent in &parents {
            let tx = store.conn.transaction().unwrap();
            assert_eq!(
                change_session_grants(
                    &tx,
                    SESSION,
                    &guest,
                    &[Cap::SessionWrite],
                    false,
                    3,
                    Some(parent)
                )
                .unwrap(),
                None
            );
            tx.commit().unwrap();
        }
        for (step, index) in order.into_iter().enumerate() {
            let preview = store.revocation_preview(&parents[index]).unwrap();
            assert_eq!(
                preview.iter().any(
                    |line| line.starts_with(&format!("grant {guest} {SESSION} session.write "))
                ),
                step == 1
            );
            store
                .revoke_confirmed(&parents[index], 4, Some(&preview))
                .unwrap();
            assert_eq!(
                current_grant(
                    &store.conn,
                    &guest,
                    Cap::SessionWrite,
                    Some(SESSION),
                    false,
                    None
                )
                .unwrap()
                .is_ok(),
                step == 0
            );
        }
    }
}

#[test]
fn withdrawing_local_session_grant_and_unpairing_in_both_orders() {
    use std::os::unix::fs::PermissionsExt;
    const SESSION: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    for machine_first in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = Store::open(temp.path()).unwrap();
        let guest = store
            .enroll(
                Kind::Agent,
                Alg::Ed25519,
                &[5; 32],
                "Guest",
                &[Grant::parse(&format!("session.write:{SESSION}")).unwrap()],
            )
            .unwrap();
        let host = key_id(&[3; 32]);
        store
            .pair_machine(&[3; 32], &[5; 32], "Machine", 2)
            .unwrap();
        let unpair = |store: &mut Store| {
            let expected = store.unpair_preview(&host).unwrap();
            assert!(!expected.iter().any(|s| s.contains(SESSION)));
            store
                .unpair_machine_confirmed(&host, 3, Some(&expected))
                .unwrap()
                .unwrap();
        };
        if machine_first {
            unpair(&mut store);
            assert!(!store.holds_full_control(&guest).unwrap());
            assert!(current_grant(
                &store.conn,
                &guest,
                Cap::SessionWrite,
                Some(SESSION),
                false,
                None
            )
            .unwrap()
            .is_ok());
            let tx = store.conn.transaction().unwrap();
            assert_eq!(
                change_session_grants(&tx, SESSION, &guest, &[Cap::SessionWrite], true, 4, None)
                    .unwrap(),
                None
            );
            tx.commit().unwrap();
        } else {
            let preview = store
                .paired_session_approval(&guest, SESSION, Cap::SessionWrite, None)
                .unwrap();
            store
                .paired_session_approval(&guest, SESSION, Cap::SessionWrite, Some(&preview))
                .unwrap();
            assert!(store.holds_full_control(&guest).unwrap());
            unpair(&mut store);
        }
        assert!(current_grant(
            &store.conn,
            &guest,
            Cap::SessionWrite,
            Some(SESSION),
            false,
            None
        )
        .unwrap()
        .is_err());
    }
}

#[test]
fn queued_paired_message_cannot_use_a_surviving_session_grant() {
    use std::os::unix::fs::PermissionsExt;
    const SESSION: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut store = Store::open(temp.path()).unwrap();
    let kid = store
        .enroll(
            Kind::Agent,
            Alg::Ed25519,
            &[5; 32],
            "Guest",
            &[Grant::parse(&format!("session.write:{SESSION}")).unwrap()],
        )
        .unwrap();
    store
        .pair_machine(&[3; 32], &[5; 32], "Machine", 2)
        .unwrap();
    let host = key_id(&[3; 32]);
    for (message, paired) in [("paired", true), ("independent", false)] {
        store.conn.execute("INSERT INTO agent_inbox(message_id,session_id,source_session,kid,text,signed_exp,payload_sha256,admitted_at,state_at)
            VALUES(?1,?2,'source',?3,'message',100,x'00',3,3)",params![message,SESSION,kid]).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO agent_message_audit VALUES(?1,?2,'source',3,?3,'codex','/',?4)",
                params![message, host, SESSION, paired],
            )
            .unwrap();
    }
    let admitted = store
        .inbox_authority(SESSION, "paired", 3, 99)
        .unwrap()
        .unwrap();
    assert!(store.authority_denial(&admitted, 3).unwrap().is_none());
    store.unpair_machine(&host, 4).unwrap().unwrap();
    assert!(store.authority_denial(&admitted, 4).unwrap().is_some());
    assert!(store
        .inbox_message(SESSION, "independent", 4)
        .unwrap()
        .is_some());
    store
        .pair_machine(&[3; 32], &[5; 32], "Machine", 5)
        .unwrap();
    assert!(store.authority_denial(&admitted, 5).unwrap().is_some());
    assert!(store.inbox_message(SESSION, "paired", 5).unwrap().is_none());
}

#[cfg(test)]
#[test]
fn upgraded_v22_host_can_record_paired_starts() {
    let temp = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = Store::open(temp.path()).unwrap();
    // v22 shipped the approval-lineage tables and paired-messaging tables, but
    // not the paired-starts tables that v24 adds.
    store
        .conn
        .execute_batch(
            "DROP TABLE paired_session_starts;
             DROP TABLE paired_start_sends;
             DROP TABLE paired_start_admissions;
             PRAGMA user_version=22",
        )
        .unwrap();
    drop(store);
    // Re-opening upgrades to the current schema: the paired-starts tables are
    // created so a v22 host picks up the feature without manual intervention.
    let mut upgraded = Store::open(temp.path()).unwrap();
    assert!(upgraded
        .paired_start_by_child("df0b57b8-8dd1-4aa0-9b2d-f1b8a51c0001")
        .unwrap()
        .is_none());
    let reservation = upgraded
        .paired_start_reserve(
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c0002",
            "k",
            "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c0003",
            "claude",
            "/tmp",
            1,
        )
        .unwrap();
    assert_eq!(reservation, Ok(()));
}

#[cfg(test)]
#[test]
fn upgraded_v23_host_adds_reservation_state_and_source_key() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let store = Store::open(temp.path()).unwrap();
    // v23 was briefly on this branch with an earlier paired-start shape:
    // no reservation state and a source-side PK that included host_id.
    store
        .conn
        .execute_batch(
            "DROP TABLE paired_session_starts;
             DROP TABLE paired_start_sends;
             CREATE TABLE paired_session_starts(
               source_host TEXT NOT NULL, source_session TEXT NOT NULL, idem TEXT NOT NULL,
               child_session_id TEXT NOT NULL, agent TEXT NOT NULL, cwd TEXT NOT NULL,
               admitted_at INTEGER NOT NULL,
               PRIMARY KEY(source_host, source_session, idem));
             CREATE UNIQUE INDEX paired_session_starts_by_child
               ON paired_session_starts(child_session_id);
             CREATE TABLE paired_start_sends(
               source_session TEXT NOT NULL, host_id TEXT NOT NULL, idem TEXT NOT NULL,
               request_sha256 BLOB NOT NULL, child_session_id TEXT NOT NULL,
               payload BLOB NOT NULL, sig BLOB NOT NULL, kid TEXT NOT NULL,
               exp INTEGER NOT NULL, state TEXT NOT NULL, detail TEXT,
               PRIMARY KEY(source_session, host_id, idem));
             PRAGMA user_version=23",
        )
        .unwrap();
    drop(store);
    // Re-opening replaces the old-shape tables with the v24 shape so the
    // reservation state column and the stricter source-side (session, idem)
    // key become available.
    let mut upgraded = Store::open(temp.path()).unwrap();
    let source_host = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c4001";
    let child = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c4002";
    upgraded
        .paired_start_reserve(source_host, source, "k", child, "claude", "/tmp", 50)
        .unwrap()
        .unwrap();
    // State column is in place: a fresh reservation starts `pending`.
    let state: String = upgraded
        .conn
        .query_row(
            "SELECT state FROM paired_session_starts WHERE child_session_id=?1",
            params![child],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "pending");
}

#[cfg(test)]
#[test]
fn paired_start_reserve_is_idempotent_and_refuses_key_or_child_reuse() {
    let temp = tempfile::tempdir().unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut store = Store::open(temp.path()).unwrap();
    let source_host = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1001";
    let child = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1002";
    assert_eq!(
        store
            .paired_start_reserve(source_host, source, "k", child, "claude", "/project", 10)
            .unwrap(),
        Ok(())
    );
    // Same inputs: idempotent, returns the prior row.
    let repeat = store
        .paired_start_reserve(source_host, source, "k", child, "claude", "/project", 11)
        .unwrap();
    match repeat {
        Err(row) => {
            assert_eq!(row.child, child);
            assert_eq!(row.agent, "claude");
            assert_eq!(row.cwd, "/project");
            assert_eq!(row.admitted_at, 10);
            assert_eq!(row.state, "pending");
        }
        other => panic!("expected replay, got {other:?}"),
    }
    // Same key, mismatched agent: refused, no write.
    assert!(store
        .paired_start_reserve(source_host, source, "k", child, "codex", "/project", 12)
        .is_err());
    // Same key, mismatched cwd: refused.
    assert!(store
        .paired_start_reserve(source_host, source, "k", child, "claude", "/other", 13)
        .is_err());
    // Same key, mismatched child: refused.
    let other_child = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1003";
    assert!(store
        .paired_start_reserve(
            source_host,
            source,
            "k",
            other_child,
            "claude",
            "/project",
            14
        )
        .is_err());
    // A fresh key but a child id already claimed by another key: refused.
    let other_source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c1004";
    assert!(store
        .paired_start_reserve(
            source_host,
            other_source,
            "k",
            child,
            "claude",
            "/project",
            15
        )
        .is_err());
    // A fresh key with a fresh child is reserved on its own row.
    assert_eq!(
        store
            .paired_start_reserve(
                source_host,
                other_source,
                "k",
                other_child,
                "claude",
                "/project",
                16
            )
            .unwrap(),
        Ok(())
    );
    // A bare reservation does NOT yet count as a confirmed origin: the UI
    // lookup and end authorization both require the child to have launched.
    assert!(store.paired_start_by_child(child).unwrap().is_none());
    store.paired_start_confirm(child, 20).unwrap();
    let record = store.paired_start_by_child(child).unwrap().unwrap();
    assert_eq!(record.source_host, source_host);
    assert_eq!(record.source_session, source);
    assert_eq!(record.idem, "k");
    assert_eq!(record.admitted_at, 10);
    // And after confirmation, a mismatch is still refused and a replay
    // reports the real stored state.
    let after = store
        .paired_start_reserve(source_host, source, "k", child, "claude", "/project", 21)
        .unwrap();
    match after {
        Err(row) => assert_eq!(row.state, "started"),
        other => panic!("expected started replay, got {other:?}"),
    }
}

#[cfg(test)]
#[test]
fn paired_start_send_keeps_the_first_target_child_and_envelope() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut first = Store::open(temp.path()).unwrap();
    let mut second = Store::open(temp.path()).unwrap();
    let row = |target: &str, child: &str, marker: u8| PairedStartSendRow {
        source_session: "source".into(),
        host_id: target.into(),
        idem: "one logical request".into(),
        request_sha256: vec![marker; 32],
        child: child.into(),
        payload: vec![marker],
        sig: vec![marker; 64],
        kid: "signer".into(),
        exp: 120,
        state: "prepared".into(),
        detail: None,
    };
    let winner = row("first", "child-one", 1);
    let competitor = row("second", "child-two", 2);
    assert!(first
        .paired_start_send_get("source", &winner.idem)
        .unwrap()
        .is_none());
    assert!(second
        .paired_start_send_get("source", &winner.idem)
        .unwrap()
        .is_none());
    assert!(first.paired_start_send_put(&winner).unwrap());
    assert!(!second.paired_start_send_put(&competitor).unwrap());
    let stored = second
        .paired_start_send_get("source", &winner.idem)
        .unwrap()
        .unwrap();
    assert_eq!(stored.host_id, winner.host_id);
    assert_eq!(stored.child, winner.child);
    assert_eq!(stored.payload, winner.payload);
    assert_eq!(stored.sig, winner.sig);
}

#[cfg(test)]
#[test]
fn paired_start_reserve_refuses_when_child_collides_with_a_local_session() {
    use crate::commands::local_host::authz::sessions::LocalSession;
    use conversations_core::{AgentKind, AgentLauncher};
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut store = Store::open(temp.path()).unwrap();
    let source_host = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c2001";
    let collide = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c2002";
    super::record_started(
        temp.path(),
        &LocalSession {
            session_id: collide.into(),
            agent: AgentKind::Claude,
            cwd: "/tmp".into(),
            resume_id: Some(collide.into()),
            launcher: AgentLauncher::Opencode,
            adk_statusline: false,
        },
    )
    .unwrap();
    // The signed child UUID names an existing local session. Reservation must
    // refuse, and must leave no row behind — so a later end authorization
    // cannot find a reservation and attribute the local session to a paired
    // machine.
    let refused =
        store.paired_start_reserve(source_host, source, "k", collide, "claude", "/project", 30);
    assert!(refused.is_err());
    let present: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM paired_session_starts
             WHERE source_host=?1 AND source_session=?2 AND idem='k'",
            params![source_host, source],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(present, 0);
    assert!(store.paired_start_by_child(collide).unwrap().is_none());
}

#[cfg(test)]
#[test]
fn paired_start_fail_reports_failure_to_retries() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut store = Store::open(temp.path()).unwrap();
    let source_host = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let source = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c3001";
    let child = "df0b57b8-8dd1-4aa0-9b2d-f1b8a51c3002";
    store
        .paired_start_reserve(source_host, source, "k", child, "claude", "/project", 40)
        .unwrap()
        .unwrap();
    store
        .paired_start_fail(child, "the launcher refused the directory")
        .unwrap();
    // A retry under a fresh nonce reads the real outcome rather than treating
    // any matching reservation row as success.
    let retry = store
        .paired_start_reserve(source_host, source, "k", child, "claude", "/project", 41)
        .unwrap();
    match retry {
        Err(row) => {
            assert_eq!(row.state, "failed");
            assert_eq!(
                row.detail.as_deref(),
                Some("the launcher refused the directory")
            );
        }
        other => panic!("expected failed replay, got {other:?}"),
    }
    // A failed reservation does not authorize end nor expose paired origin.
    assert!(store.paired_start_by_child(child).unwrap().is_none());
}

#[cfg(test)]
#[test]
fn released_pre_paired_start_schemas_upgrade_to_current() {
    for version in [18, 19, 20, 22] {
        assert_browser_vouch_upgrade(version);
    }
}

#[cfg(test)]
#[test]
fn v24_adds_vouch_tables_and_restore_index_and_reopen_is_read_only() {
    assert_browser_vouch_upgrade(24);
}

#[cfg(test)]
fn assert_browser_vouch_upgrade(version: i64) {
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    const VOUCH_TABLES: [&str; 5] = [
        "vouch_outbox",
        "vouch_reapproval",
        "vouch_rx_seq",
        "vouch_tx_seq",
        "vouched_browser_keys",
    ];

    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut conn = open_private(dir.path(), "authz.db").unwrap();
    let tx = conn.transaction().unwrap();
    Store::migrate_through_v24(&tx, 0).unwrap();
    let rng = ring::rand::SystemRandom::new();
    let algorithm = &ECDSA_P256_SHA256_FIXED_SIGNING;
    let key = EcdsaKeyPair::generate_pkcs8(algorithm, &rng).unwrap();
    let browser = EcdsaKeyPair::from_pkcs8(algorithm, key.as_ref(), &rng).unwrap();
    Store::insert_credential(
        &tx,
        Kind::Owner,
        Alg::Es256,
        browser.public_key().as_ref(),
        "Existing browser",
        &[Grant {
            cap: Cap::SessionWrite,
            session: Some("3f1d2c9e-6f2a-4a53-9a0c-0c6d6f1d9b11".into()),
            ceiling_only: false,
        }],
    )
    .unwrap();

    tx.commit().unwrap();
    let mut store = Store {
        conn,
        dir: dir.path().to_owned(),
    };
    let host = store.host_id().unwrap();

    if version < 22 {
        store.install_legacy_test_schema(version);
    }
    let conn = store.connection();
    if version < 24 {
        conn.execute_batch(
            "DROP TABLE paired_session_starts;
             DROP TABLE paired_start_sends;
             DROP TABLE paired_start_admissions;",
        )
        .unwrap();
    }
    conn.pragma_update(None, "user_version", version).unwrap();

    let browser_state = |conn: &rusqlite::Connection| {
        let credential = conn
            .query_row(
                "SELECT cred_id, kind, alg, public_key, label, ceiling, approved_at, revoked_at
                 FROM credentials WHERE alg = 'es256'",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                    ))
                },
            )
            .unwrap();
        let grant = conn
            .query_row(
                "SELECT session_id, cap, granted_at, revoked_at, epoch
                 FROM grants WHERE cred_id = ?1",
                [&credential.0],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                    ))
                },
            )
            .unwrap();
        (credential, grant)
    };
    let schema = |conn: &rusqlite::Connection| {
        conn.prepare("SELECT name, sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let before = browser_state(conn);
    let schema_before = schema(conn);
    drop(store);

    let mut upgraded = Store::open(dir.path()).unwrap();
    assert_eq!(upgraded.host_id().unwrap(), host, "from schema {version}");
    let conn = upgraded.connection();
    let pragma = |conn: &rusqlite::Connection, name| {
        conn.pragma_query_value::<i64, _>(None, name, |r| r.get(0))
            .unwrap()
    };
    assert_eq!(
        pragma(conn, "user_version"),
        SCHEMA_VERSION,
        "from schema {version}"
    );
    assert_eq!(browser_state(conn), before, "from schema {version}");
    let (vouch_objects, existing_objects): (Vec<_>, Vec<_>) = schema(conn)
        .into_iter()
        .partition(|(name, _)| VOUCH_TABLES.contains(&name.as_str()));
    assert_eq!(
        vouch_objects
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        VOUCH_TABLES,
        "from schema {version}",
    );
    if version == 24 {
        let added = [
            "op_journal_unsettled_starts",
            "local_message_audiences",
            "session_projects",
            "session_projects_by_project",
            "session_interaction_projects",
            "agent_inbox_authority",
            "project_sync_pending",
            "project_peers",
        ];
        let unchanged: Vec<_> = existing_objects
            .iter()
            .filter(|(name, _)| !added.contains(&name.as_str()))
            .cloned()
            .collect();
        assert_eq!(unchanged, schema_before);
        assert_eq!(existing_objects.len(), schema_before.len() + added.len());
    }
    for table in [
        "paired_session_starts",
        "paired_start_sends",
        "paired_start_admissions",
    ] {
        assert!(existing_objects.iter().any(|(name, _)| name == table));
    }

    let data_version = pragma(conn, "data_version");
    let reopened = Store::open(dir.path()).unwrap();
    assert_eq!(pragma(conn, "data_version"), data_version);
    assert_eq!(
        pragma(reopened.connection(), "user_version"),
        SCHEMA_VERSION
    );
    assert_eq!(browser_state(reopened.connection()), before);
    assert_eq!(schema(reopened.connection()), schema(conn));
}
